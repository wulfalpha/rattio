use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

use chrono::Local;
use directories::UserDirs;

use crate::library::config::expand_tilde;

pub const RECORDINGS_ENV_VAR: &str = "RATTIO_RECORDINGS_DIR";
/// Keep up to 24 MiB of the current track in RAM (~25 minutes at 128 kbps)
/// so pressing `R` mid-song captures it from the very beginning.
const MAX_ROLLING_BYTES: usize = 24 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingStatus {
    pub active: bool,
    pub track_mode: bool,
    pub elapsed_secs: u64,
    pub path: Option<PathBuf>,
}

impl RecordingStatus {
    pub fn badge_text(&self) -> Option<String> {
        if !self.active {
            return None;
        }
        let mins = self.elapsed_secs / 60;
        let secs = self.elapsed_secs % 60;
        if self.track_mode {
            Some(format!("REC TRACK {mins:02}:{secs:02}"))
        } else {
            Some(format!("REC {mins:02}:{secs:02}"))
        }
    }
}

#[derive(Debug, Clone)]
pub enum RecordingEvent {
    FinishedTrack(PathBuf),
    Error(String),
}

struct CueEntry {
    offset_secs: u64,
    title: String,
}

struct ActiveCapture {
    file: File,
    path: PathBuf,
    station: String,
    started_at: Instant,
    track_mode: bool,
    cues: Vec<CueEntry>,
}

/// Manages both the continuous rolling current-track buffer and any active
/// bit-exact file capture (`r` stream + `.cue` or `R` single-track).
pub struct StreamRecorder {
    station: String,
    extension: String,
    current_title: String,
    rolling_buf: Vec<u8>,
    rolling_truncated: bool,
    active: Option<ActiveCapture>,
    last_event: Option<RecordingEvent>,
}

impl StreamRecorder {
    pub fn new(station: String, extension: String) -> Self {
        Self {
            station,
            extension,
            current_title: String::new(),
            rolling_buf: Vec::with_capacity(256 * 1024),
            rolling_truncated: false,
            active: None,
            last_event: None,
        }
    }

    pub fn recordings_dir() -> PathBuf {
        if let Ok(override_dir) = std::env::var(RECORDINGS_ENV_VAR)
            && !override_dir.trim().is_empty()
        {
            return expand_tilde(&override_dir);
        }
        if let Some(ud) = UserDirs::new()
            && let Some(audio) = ud.audio_dir()
        {
            return audio.join("rattio");
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join("Music").join("rattio");
        }
        PathBuf::from("recordings")
    }

    pub fn status(&self) -> RecordingStatus {
        match &self.active {
            Some(cap) => RecordingStatus {
                active: true,
                track_mode: cap.track_mode,
                elapsed_secs: cap.started_at.elapsed().as_secs(),
                path: Some(cap.path.clone()),
            },
            None => RecordingStatus {
                active: false,
                track_mode: false,
                elapsed_secs: 0,
                path: None,
            },
        }
    }

    pub fn take_event(&mut self) -> Option<RecordingEvent> {
        self.last_event.take()
    }

    pub fn on_audio_bytes(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }

        // Maintain rolling buffer for the current track (`R`).
        if self.rolling_buf.len() + bytes.len() <= MAX_ROLLING_BYTES {
            self.rolling_buf.extend_from_slice(bytes);
        } else {
            self.rolling_truncated = true;
            let keep = MAX_ROLLING_BYTES.saturating_sub(bytes.len());
            let drop_n = self.rolling_buf.len().saturating_sub(keep);
            if drop_n > 0 {
                self.rolling_buf.drain(..drop_n);
            }
            if bytes.len() <= MAX_ROLLING_BYTES {
                self.rolling_buf.extend_from_slice(bytes);
            }
        }

        // Tee straight to disk when recording is active.
        if let Some(cap) = self.active.as_mut()
            && let Err(err) = cap.file.write_all(bytes)
        {
            let msg = format!("recording write failed: {err}");
            let _ = self.stop();
            self.last_event = Some(RecordingEvent::Error(msg));
        }
    }

    pub fn on_title_change(&mut self, new_title: &str) {
        let cleaned = new_title.trim();
        if cleaned.is_empty() || cleaned == self.current_title {
            return;
        }

        let had_previous_title = !self.current_title.is_empty();
        self.current_title = cleaned.to_string();

        // If recording just this track (`R`), auto-finalize when the next track begins!
        if had_previous_title
            && self
                .active
                .as_ref()
                .is_some_and(|cap| cap.track_mode)
        {
            if let Some(saved) = self.stop() {
                self.last_event = Some(RecordingEvent::FinishedTrack(saved));
            }
        } else if let Some(cap) = self.active.as_mut()
            && !cap.track_mode
        {
            cap.cues.push(CueEntry {
                offset_secs: cap.started_at.elapsed().as_secs(),
                title: cleaned.to_string(),
            });
        }

        // Reset rolling buffer for the newly started track.
        self.rolling_buf.clear();
        self.rolling_truncated = false;
    }

    pub fn start_stream(&mut self) -> Result<PathBuf, String> {
        if let Some(cap) = &self.active {
            return Ok(cap.path.clone());
        }
        let dir = Self::recordings_dir();
        fs::create_dir_all(&dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;

        let stamp = Local::now().format("%Y-%m-%d_%H-%M-%S");
        let safe_station = sanitize_filename(&self.station);
        let path = unique_path(&dir, &format!("{stamp}_{safe_station}"), &self.extension);

        let file = File::create(&path)
            .map_err(|e| format!("could not create {}: {e}", path.display()))?;

        let mut cues = Vec::new();
        if !self.current_title.is_empty() {
            cues.push(CueEntry {
                offset_secs: 0,
                title: self.current_title.clone(),
            });
        }

        self.active = Some(ActiveCapture {
            file,
            path: path.clone(),
            station: self.station.clone(),
            started_at: Instant::now(),
            track_mode: false,
            cues,
        });
        Ok(path)
    }

    pub fn start_current_track(&mut self) -> Result<(PathBuf, bool), String> {
        if let Some(cap) = &self.active {
            return Ok((cap.path.clone(), false));
        }
        let dir = Self::recordings_dir();
        fs::create_dir_all(&dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;

        let stamp = Local::now().format("%Y-%m-%d");
        let label = if !self.current_title.is_empty() {
            sanitize_filename(&self.current_title)
        } else {
            sanitize_filename(&self.station)
        };
        let path = unique_path(&dir, &format!("{stamp}_{label}"), &self.extension);

        let mut file = File::create(&path)
            .map_err(|e| format!("could not create {}: {e}", path.display()))?;

        if !self.rolling_buf.is_empty() {
            file.write_all(&self.rolling_buf)
                .map_err(|e| format!("could not flush buffered track: {e}"))?;
        }

        self.active = Some(ActiveCapture {
            file,
            path: path.clone(),
            station: self.station.clone(),
            started_at: Instant::now(),
            track_mode: true,
            cues: Vec::new(),
        });
        Ok((path, self.rolling_truncated))
    }

    pub fn stop(&mut self) -> Option<PathBuf> {
        let mut cap = self.active.take()?;
        let _ = cap.file.flush();
        if !cap.track_mode && !cap.cues.is_empty() {
            let _ = write_cue_sheet(&cap.path, &cap.station, &cap.cues);
        }
        Some(cap.path)
    }
}

impl Drop for StreamRecorder {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn write_cue_sheet(audio_path: &Path, station: &str, cues: &[CueEntry]) -> std::io::Result<()> {
    let cue_path = audio_path.with_extension("cue");
    let filename = audio_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("recording");
    let ext = audio_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_uppercase();
    let file_type = if ext == "MP3" { "MP3" } else { "BINARY" };

    let mut out = String::new();
    out.push_str(&format!(
        "TITLE \"{}\"\n",
        escape_cue(station)
    ));
    out.push_str(&format!("FILE \"{}\" {file_type}\n", escape_cue(filename)));

    for (idx, cue) in cues.iter().enumerate() {
        let track_no = idx + 1;
        let mins = cue.offset_secs / 60;
        let secs = cue.offset_secs % 60;
        let (performer, title) = split_artist_title(&cue.title);
        out.push_str(&format!("  TRACK {track_no:02} AUDIO\n"));
        out.push_str(&format!("    TITLE \"{}\"\n", escape_cue(title)));
        if let Some(perf) = performer {
            out.push_str(&format!("    PERFORMER \"{}\"\n", escape_cue(perf)));
        }
        out.push_str(&format!("    INDEX 01 {mins:02}:{secs:02}:00\n"));
    }

    fs::write(cue_path, out)
}

fn split_artist_title(raw: &str) -> (Option<&str>, &str) {
    if let Some((artist, title)) = raw.split_once(" - ") {
        let a = artist.trim();
        let t = title.trim();
        if !a.is_empty() && !t.is_empty() {
            return (Some(a), t);
        }
    }
    (None, raw.trim())
}

fn escape_cue(s: &str) -> String {
    s.replace('"', "'")
}

pub fn extension_for_stream(content_type: &str, url: &str) -> String {
    let ct = content_type.to_ascii_lowercase();
    if ct.contains("aac") {
        "aac".into()
    } else if ct.contains("ogg") {
        "ogg".into()
    } else if ct.contains("flac") {
        "flac".into()
    } else if ct.contains("mpeg") || ct.contains("mp3") {
        "mp3".into()
    } else if let Some(ext) = url
        .split('?')
        .next()
        .and_then(|p| p.rsplit('.').next())
        .filter(|e| matches!(e.to_ascii_lowercase().as_str(), "mp3" | "aac" | "ogg" | "flac"))
    {
        ext.to_ascii_lowercase()
    } else {
        "mp3".into()
    }
}

fn sanitize_filename(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_alphanumeric() || matches!(ch, ' ' | '-' | '_' | '.') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim().trim_matches('.');
    let collapsed: String = trimmed.split_whitespace().collect::<Vec<_>>().join("_");
    let limited: String = collapsed.chars().take(80).collect();
    if limited.is_empty() {
        "stream".into()
    } else {
        limited
    }
}

fn unique_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let first = dir.join(format!("{stem}.{ext}"));
    if !first.exists() {
        return first;
    }
    for n in 2..=999 {
        let cand = dir.join(format!("{stem}_{n}.{ext}"));
        if !cand.exists() {
            return cand;
        }
    }
    dir.join(format!("{stem}_overflow.{ext}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cue_sheet_splits_artist_and_title() {
        let dir = tempfile::tempdir().unwrap();
        let audio = dir.path().join("set.mp3");
        let cues = vec![
            CueEntry {
                offset_secs: 0,
                title: "D. Batistatos - This Road".into(),
            },
            CueEntry {
                offset_secs: 185,
                title: "Instrumental Interlude".into(),
            },
        ];
        write_cue_sheet(&audio, "SomaFM Groove Salad", &cues).unwrap();
        let content = fs::read_to_string(audio.with_extension("cue")).unwrap();
        assert!(content.contains("PERFORMER \"D. Batistatos\""));
        assert!(content.contains("TITLE \"This Road\""));
        assert!(content.contains("INDEX 01 03:05:00"));
    }

    #[test]
    fn rolling_track_buffer_flushes_and_autostops_on_next_track() {
        let dir = tempfile::tempdir().unwrap();
        let prev = std::env::var(RECORDINGS_ENV_VAR).ok();
        unsafe {
            std::env::set_var(RECORDINGS_ENV_VAR, dir.path());
        }

        let mut rec = StreamRecorder::new("SLAY Radio".into(), "aac".into());
        rec.on_title_change("Mordi - Kramut");
        rec.on_audio_bytes(b"INTRO_BYTES_");
        let (path, truncated) = rec.start_current_track().unwrap();
        assert!(!truncated);
        rec.on_audio_bytes(b"REST_OF_SONG");
        rec.on_title_change("Next Artist - Next Track");

        assert!(!rec.status().active);
        assert!(matches!(rec.take_event(), Some(RecordingEvent::FinishedTrack(p)) if p == path));
        assert_eq!(fs::read(&path).unwrap(), b"INTRO_BYTES_REST_OF_SONG");

        unsafe {
            if let Some(p) = prev {
                std::env::set_var(RECORDINGS_ENV_VAR, p);
            } else {
                std::env::remove_var(RECORDINGS_ENV_VAR);
            }
        }
    }
}
