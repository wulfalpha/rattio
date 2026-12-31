use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::audio::icy::repair_mojibake;
use crate::audio::{
    Capabilities, MeterSnapshot, NowPlaying, PlayerBackend, PlayerState, PlayerStatus, SharedMeter,
    normalize_db,
};

const METER_LABEL: &str = "rattiometer";

/// Optional backup backend talking to a local `mpv` process over `--input-ipc-server`.
/// Recording and raw PCM waveform scope are intentionally unsupported on this backend.
pub struct MpvIpcPlayer {
    child: Option<Child>,
    socket_path: PathBuf,
    status: Arc<Mutex<PlayerStatus>>,
    meter: Arc<SharedMeter>,
    last_poll: Mutex<Instant>,
    silent: bool,
}

impl MpvIpcPlayer {
    pub fn spawn(volume: u8, silent: bool) -> Result<Self, String> {
        let pid = std::process::id();
        let socket_path = std::env::temp_dir().join(format!("rattio-mpv-{pid}.sock"));
        let _ = std::fs::remove_file(&socket_path);

        let mut cmd = Command::new("mpv");
        cmd.args([
            "--no-video",
            "--no-terminal",
            "--idle=yes",
            "--ytdl=no",
            "--stream-lavf-o=reconnect=1,reconnect_streamed=1,reconnect_delay_max=5",
            &format!("--volume={}", volume.min(100)),
            &format!("--input-ipc-server={}", socket_path.display()),
        ]);
        if silent {
            cmd.arg("--ao=null");
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let child = cmd
            .spawn()
            .map_err(|e| format!("could not launch local mpv ({e}) — is mpv installed on PATH?"))?;

        // Wait briefly for the IPC socket to come online.
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if socket_path.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }

        let player = Self {
            child: Some(child),
            socket_path,
            status: Arc::new(Mutex::new(PlayerStatus {
                volume: volume.min(100),
                backend_label: "MPV".into(),
                ..PlayerStatus::default()
            })),
            meter: SharedMeter::new(),
            last_poll: Mutex::new(Instant::now() - Duration::from_secs(1)),
            silent,
        };

        // Best-effort SHOUTcast v1 workaround & pre-volume astats meter.
        let _ = player.send_command(&json!(["set_property", "curl-enabled", false]));
        let _ = player.send_command(&json!([
            "af",
            "set",
            format!("@{METER_LABEL}:lavfi=[astats=metadata=1:reset=1]")
        ]));

        Ok(player)
    }

    #[cfg(unix)]
    fn send_command(&self, cmd: &Value) -> Option<Value> {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixStream;

        let mut stream = UnixStream::connect(&self.socket_path).ok()?;
        let _ = stream.set_read_timeout(Some(Duration::from_millis(120)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(120)));
        let mut line = cmd.to_string();
        line.push('\n');
        stream.write_all(line.as_bytes()).ok()?;

        let mut reader = BufReader::new(stream);
        let mut resp = String::new();
        for _ in 0..8 {
            resp.clear();
            if reader.read_line(&mut resp).ok()? == 0 {
                return None;
            }
            if let Ok(val) = serde_json::from_str::<Value>(&resp)
                && val.get("error").is_some()
            {
                return Some(val);
            }
        }
        None
    }

    #[cfg(not(unix))]
    fn send_command(&self, _cmd: &Value) -> Option<Value> {
        None
    }

    fn get_property(&self, name: &str) -> Option<Value> {
        self.send_command(&json!(["get_property", name]))
            .and_then(|v| v.get("data").cloned())
    }

    fn refresh_if_due(&self) {
        // Lightweight property sync when status/meter is queried.
        let idle = self
            .get_property("core-idle")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let paused = self
            .get_property("pause")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let muted = self
            .get_property("mute")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let codec = self
            .get_property("audio-codec-name")
            .and_then(|v| v.as_str().map(|s| s.to_ascii_uppercase()))
            .unwrap_or_default();
        let cache = self
            .get_property("demuxer-cache-duration")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0) as f32;

        if let Some(meta) = self.get_property("metadata").and_then(|v| v.as_object().cloned())
            && let Ok(mut st) = self.status.lock()
        {
            if let Some(t) = meta.get("icy-title").and_then(|v| v.as_str()) {
                st.now_playing.title = repair_mojibake(t.trim());
            }
            if let Some(n) = meta.get("icy-name").and_then(|v| v.as_str()) {
                st.now_playing.stream_name = repair_mojibake(n.trim());
            }
            if let Some(g) = meta.get("icy-genre").and_then(|v| v.as_str()) {
                st.now_playing.genre = repair_mojibake(g.trim());
            }
            if let Some(br) = meta
                .get("icy-br")
                .and_then(|v| v.as_str())
                .and_then(|s| s.trim().parse::<u32>().ok())
            {
                st.now_playing.bitrate = Some(br);
            }
        }

        if let Ok(mut st) = self.status.lock() {
            st.muted = muted;
            st.cache_seconds = cache;
            if !codec.is_empty() {
                st.now_playing.codec = codec;
            }
            if st.state != PlayerState::Idle && st.state != PlayerState::Error {
                st.state = if paused {
                    PlayerState::Paused
                } else if idle {
                    PlayerState::Buffering
                } else {
                    PlayerState::Playing
                };
            }
        }

        let rms = self
            .get_property(&format!("af-metadata/{METER_LABEL}"))
            .and_then(|v| {
                v.get("lavfi.astats.Overall.RMS_level")
                    .and_then(|x| x.as_str().and_then(|s| s.parse::<f32>().ok()).or_else(|| x.as_f64().map(|f| f as f32)))
            })
            .map(normalize_db);
        self.meter.update(rms, None);
    }
}

impl PlayerBackend for MpvIpcPlayer {
    fn play(&mut self, url: &str, station_name: &str) {
        self.meter.clear();
        if let Ok(mut st) = self.status.lock() {
            st.state = PlayerState::Buffering;
            st.error.clear();
            st.now_playing = NowPlaying {
                station: station_name.to_string(),
                ..NowPlaying::default()
            };
        }
        let _ = self.send_command(&json!(["loadfile", url, "replace"]));
        let _ = self.send_command(&json!(["set_property", "pause", false]));
        let _ = self.silent;
    }

    fn stop(&mut self) {
        let _ = self.send_command(&json!(["stop"]));
        self.meter.clear();
        if let Ok(mut st) = self.status.lock() {
            st.state = PlayerState::Idle;
            st.now_playing = NowPlaying::default();
            st.error.clear();
            st.cache_seconds = 0.0;
        }
    }

    fn toggle_pause(&mut self) {
        let _ = self.send_command(&json!(["cycle", "pause"]));
    }

    fn set_volume(&mut self, volume: u8) {
        let clamped = volume.min(100);
        let _ = self.send_command(&json!(["set_property", "volume", clamped]));
        if let Ok(mut st) = self.status.lock() {
            st.volume = clamped;
        }
    }

    fn toggle_mute(&mut self) {
        let _ = self.send_command(&json!(["cycle", "mute"]));
    }

    fn status(&self) -> PlayerStatus {
        let should_poll = self
            .last_poll
            .lock()
            .map(|mut last| {
                if last.elapsed() >= Duration::from_millis(80) {
                    *last = Instant::now();
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if should_poll {
            self.refresh_if_due();
        }
        self.status
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| PlayerStatus::default())
    }

    fn meter(&self) -> MeterSnapshot {
        self.meter.snapshot()
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            recording: false,
            waveform_pcm: false,
            pre_volume_rms: true,
        }
    }

    fn shutdown(&mut self) {
        let _ = self.send_command(&json!(["quit"]));
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

impl Drop for MpvIpcPlayer {
    fn drop(&mut self) {
        self.shutdown();
    }
}
