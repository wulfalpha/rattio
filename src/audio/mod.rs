pub mod icy;
pub mod mpv_ipc;
pub mod native;
pub mod output;
pub mod recorder;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::Serialize;

use crate::audio::recorder::{RecordingEvent, RecordingStatus};

pub const METER_FLOOR_DB: f32 = -55.0;
pub const WAVEFORM_SAMPLES: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PlayerState {
    #[default]
    Idle,
    Buffering,
    Playing,
    Paused,
    Error,
}

impl PlayerState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Buffering => "buffering",
            Self::Playing => "playing",
            Self::Paused => "paused",
            Self::Error => "error",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct NowPlaying {
    pub station: String,
    pub title: String,
    pub stream_name: String,
    pub genre: String,
    pub bitrate: Option<u32>,
    pub codec: String,
}

impl NowPlaying {
    pub fn display(&self) -> &str {
        if !self.title.is_empty() {
            &self.title
        } else if !self.stream_name.is_empty() {
            &self.stream_name
        } else if !self.station.is_empty() {
            &self.station
        } else {
            "Nothing playing"
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PlayerStatus {
    pub state: PlayerState,
    pub now_playing: NowPlaying,
    pub volume: u8,
    pub muted: bool,
    pub cache_seconds: f32,
    pub error: String,
    pub backend_label: String,
}

impl Default for PlayerStatus {
    fn default() -> Self {
        Self {
            state: PlayerState::Idle,
            now_playing: NowPlaying::default(),
            volume: 80,
            muted: false,
            cache_seconds: 0.0,
            error: String::new(),
            backend_label: "NATIVE".into(),
        }
    }
}

impl PlayerStatus {
    pub fn is_active(&self) -> bool {
        matches!(
            self.state,
            PlayerState::Playing | PlayerState::Paused | PlayerState::Buffering
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    pub recording: bool,
    pub waveform_pcm: bool,
    pub pre_volume_rms: bool,
}

#[derive(Debug, Clone, Default)]
pub struct MeterSnapshot {
    pub rms: Option<f32>,
    pub waveform: Vec<f32>,
}

#[derive(Debug, Default)]
pub struct SharedMeter {
    inner: Mutex<MeterSnapshot>,
}

impl SharedMeter {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(MeterSnapshot {
                rms: None,
                waveform: vec![0.0; WAVEFORM_SAMPLES],
            }),
        })
    }

    pub fn update(&self, rms: Option<f32>, waveform: Option<&[f32]>) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.rms = rms;
            if let Some(wave) = waveform {
                guard.waveform.clear();
                guard.waveform.extend_from_slice(wave);
            }
        }
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.rms = None;
            guard.waveform.fill(0.0);
        }
    }

    pub fn snapshot(&self) -> MeterSnapshot {
        self.inner
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| MeterSnapshot::default())
    }
}

/// Maps an RMS linear amplitude (0.0..=1.0) onto 0.0..=1.0 with a -55 dBFS floor.
pub fn normalize_rms_linear(rms: f32) -> f32 {
    if !rms.is_finite() || rms <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * rms.log10();
    normalize_db(db)
}

/// Maps an astats / dBFS value onto 0.0..=1.0 with a -55 dBFS floor.
pub fn normalize_db(db: f32) -> f32 {
    if !db.is_finite() || db <= METER_FLOOR_DB {
        return 0.0;
    }
    if db >= 0.0 {
        return 1.0;
    }
    ((db - METER_FLOOR_DB) / -METER_FLOOR_DB).clamp(0.0, 1.0)
}

pub trait PlayerBackend: Send {
    fn play(&mut self, url: &str, station_name: &str);
    fn stop(&mut self);
    fn toggle_pause(&mut self);
    fn set_volume(&mut self, volume: u8);
    fn adjust_volume(&mut self, delta: i16) {
        let current = self.status().volume as i16;
        let next = (current + delta).clamp(0, 100) as u8;
        self.set_volume(next);
    }
    fn toggle_mute(&mut self);
    fn status(&self) -> PlayerStatus;
    fn meter(&self) -> MeterSnapshot;
    fn capabilities(&self) -> Capabilities;
    fn start_recording(&mut self) -> Result<PathBuf, String> {
        Err("Recording is only available on the native pure-Rust backend.".into())
    }
    fn record_current_track(&mut self) -> Result<(PathBuf, bool), String> {
        Err("Recording is only available on the native pure-Rust backend.".into())
    }
    fn stop_recording(&mut self) -> Option<PathBuf> {
        None
    }
    fn recording_status(&self) -> RecordingStatus {
        RecordingStatus {
            active: false,
            track_mode: false,
            elapsed_secs: 0,
            path: None,
        }
    }
    fn poll_recording_event(&mut self) -> Option<RecordingEvent> {
        None
    }
    fn shutdown(&mut self);
}
