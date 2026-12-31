use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Datelike, Local};
use directories::ProjectDirs;
use serde::Serialize;

use crate::library::config::expand_tilde;

pub const HISTORY_ENV_VAR: &str = "RATTIO_HISTORY_FILE";
const KEEP: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TrackEntry {
    pub time: String,
    pub station: String,
    pub title: String,
}

impl TrackEntry {
    pub fn when_short(&self) -> String {
        let Ok(parsed) = DateTime::parse_from_rfc3339(&self.time) else {
            return self.time.chars().take(16).collect();
        };
        let local = parsed.with_timezone(&Local);
        let now = Local::now();
        if local.date_naive() == now.date_naive() {
            local.format("%H:%M").to_string()
        } else if local.year() == now.year() {
            local.format("%b %e %H:%M").to_string()
        } else {
            local.format("%Y-%m-%d %H:%M").to_string()
        }
    }
}

#[derive(Debug, Clone)]
pub struct TrackHistory {
    path: PathBuf,
    persist: bool,
    entries: VecDeque<TrackEntry>,
}

impl TrackHistory {
    pub fn default_path() -> PathBuf {
        if let Ok(override_path) = std::env::var(HISTORY_ENV_VAR)
            && !override_path.trim().is_empty()
        {
            return expand_tilde(&override_path);
        }
        data_dir().join("history.csv")
    }

    pub fn load(path: Option<PathBuf>, persist: bool) -> Self {
        let path = path.unwrap_or_else(Self::default_path);
        let mut history = Self {
            path,
            persist,
            entries: VecDeque::with_capacity(KEEP),
        };
        if !persist {
            return history;
        }
        let Ok(raw) = fs::read_to_string(&history.path) else {
            return history;
        };
        let trimmed = raw.trim_start_matches('\u{feff}');
        let mut reader = csv::ReaderBuilder::new()
            .flexible(true)
            .from_reader(trimmed.as_bytes());

        for rec in reader.records().flatten() {
            let time = rec.get(0).unwrap_or("").trim().to_string();
            let station = rec.get(1).unwrap_or("").trim().to_string();
            let title = rec.get(2).unwrap_or("").trim().to_string();
            if time.is_empty() || title.is_empty() {
                continue;
            }
            if history.entries.len() >= KEEP {
                history.entries.pop_front();
            }
            history.entries.push_back(TrackEntry {
                time,
                station,
                title,
            });
        }
        history
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn entries(&self) -> &VecDeque<TrackEntry> {
        &self.entries
    }

    /// Returns tracks newest-first for the history modal.
    pub fn recent(&self) -> Vec<TrackEntry> {
        self.entries.iter().rev().cloned().collect()
    }

    /// Records a newly announced track title. Returns `Ok(true)` if newly added.
    pub fn record(&mut self, station: &str, title: &str) -> Result<bool, std::io::Error> {
        let title = title.trim();
        let station = station.trim();
        if title.is_empty() {
            return Ok(false);
        }
        if let Some(last) = self.entries.back()
            && last.station == station
            && last.title == title
        {
            return Ok(false);
        }

        let entry = TrackEntry {
            time: Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false),
            station: station.to_string(),
            title: title.to_string(),
        };
        if self.entries.len() >= KEEP {
            self.entries.pop_front();
        }
        self.entries.push_back(entry.clone());

        if self.persist {
            self.append(&entry)?;
        }
        Ok(true)
    }

    fn append(&self, entry: &TrackEntry) -> Result<(), std::io::Error> {
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let needs_header = fs::metadata(&self.path)
            .map(|m| m.len() == 0)
            .unwrap_or(true);

        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        let mut wtr = csv::WriterBuilder::new()
            .has_headers(false)
            .from_writer(file);
        if needs_header {
            wtr.write_record(["time", "station", "title"])
                .map_err(std::io::Error::other)?;
        }
        wtr.write_record([&entry.time, &entry.station, &entry.title])
            .map_err(std::io::Error::other)?;
        wtr.flush()?;
        Ok(())
    }
}

fn data_dir() -> PathBuf {
    if let Some(dirs) = ProjectDirs::from("", "", "rattio") {
        dirs.data_dir().to_path_buf()
    } else if let Ok(home) = std::env::var("HOME") {
        PathBuf::from(home).join(".local").join("share").join("rattio")
    } else {
        PathBuf::from(".rattio-data")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deduplicates_consecutive_and_persists_csv() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.csv");
        let mut hist = TrackHistory::load(Some(path.clone()), true);

        assert!(hist.record("SomaFM", "Track A").unwrap());
        assert!(!hist.record("SomaFM", "Track A").unwrap());
        assert!(hist.record("SomaFM", "Track B").unwrap());

        let reloaded = TrackHistory::load(Some(path), true);
        let recent = reloaded.recent();
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0].title, "Track B");
        assert_eq!(recent[1].title, "Track A");
    }
}
