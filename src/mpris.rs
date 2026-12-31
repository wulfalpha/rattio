#[cfg(not(target_os = "linux"))]
use std::sync::mpsc;

use crate::audio::{PlayerState, PlayerStatus};
use crate::library::stations::Station;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaCommand {
    Play,
    Pause,
    PlayPause,
    Stop,
    Next,
    Previous,
    SetVolume(u8),
    Quit,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MprisSnapshot {
    pub state: PlayerState,
    pub title: String,
    pub station_name: String,
    pub art_url: String,
    pub volume: u8,
    pub muted: bool,
    pub has_stations: bool,
}

impl MprisSnapshot {
    pub fn from_app(
        status: &PlayerStatus,
        station: Option<&Station>,
        has_stations: bool,
    ) -> Self {
        let station_name = station
            .map(|s| s.name.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| status.now_playing.station.clone());
        let art_url = station
            .map(|s| s.favicon.clone())
            .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
            .unwrap_or_default();
        Self {
            state: status.state,
            title: status.now_playing.title.clone(),
            station_name,
            art_url,
            volume: status.volume,
            muted: status.muted,
            has_stations,
        }
    }

    pub fn effective_volume(&self) -> f64 {
        if self.muted {
            0.0
        } else {
            (self.volume.min(100) as f64) / 100.0
        }
    }
}

pub fn split_artist_and_title(raw_title: &str, station_name: &str) -> (String, Vec<String>) {
    let trimmed = raw_title.trim();
    if trimmed.is_empty() {
        let title = if station_name.is_empty() {
            "rattio".to_string()
        } else {
            station_name.to_string()
        };
        let artists = if station_name.is_empty() {
            Vec::new()
        } else {
            vec![station_name.to_string()]
        };
        return (title, artists);
    }

    if let Some((artist, track)) = trimmed.split_once(" - ") {
        let a = artist.trim();
        let t = track.trim();
        if !a.is_empty() && !t.is_empty() {
            return (t.to_string(), vec![a.to_string()]);
        }
    }

    let artists = if station_name.is_empty() {
        Vec::new()
    } else {
        vec![station_name.to_string()]
    };
    (trimmed.to_string(), artists)
}

#[cfg(target_os = "linux")]
pub use linux_impl::MprisHandle;

#[cfg(not(target_os = "linux"))]
pub struct MprisHandle;

#[cfg(not(target_os = "linux"))]
impl MprisHandle {
    pub fn start(
        _rt: &tokio::runtime::Handle,
        _enabled: bool,
    ) -> (Self, mpsc::Receiver<MediaCommand>) {
        let (_tx, rx) = mpsc::channel();
        (Self, rx)
    }

    pub fn update(&mut self, _snapshot: MprisSnapshot) {}
    pub fn shutdown(&mut self) {}
}

#[cfg(target_os = "linux")]
mod linux_impl {
    use std::sync::{Arc, Mutex, mpsc};

    use mpris_server::zbus::{Result as ZbusResult, fdo};
    use mpris_server::{
        LoopStatus, Metadata, PlaybackRate, PlaybackStatus, PlayerInterface, Property,
        RootInterface, Server, Time, TrackId, Volume,
    };
    use tokio::sync::mpsc as tokio_mpsc;

    use super::{MediaCommand, MprisSnapshot, split_artist_and_title};
    use crate::audio::PlayerState;

    struct SharedMpris {
        state: Mutex<MprisSnapshot>,
        cmd_tx: mpsc::Sender<MediaCommand>,
    }

    struct RattioMpris {
        shared: Arc<SharedMpris>,
    }

    impl RattioMpris {
        fn snapshot(&self) -> MprisSnapshot {
            self.shared
                .state
                .lock()
                .map(|g| g.clone())
                .unwrap_or(MprisSnapshot {
                    state: PlayerState::Idle,
                    title: String::new(),
                    station_name: String::new(),
                    art_url: String::new(),
                    volume: 80,
                    muted: false,
                    has_stations: false,
                })
        }

        fn send(&self, cmd: MediaCommand) {
            let _ = self.shared.cmd_tx.send(cmd);
        }
    }

    impl RootInterface for RattioMpris {
        async fn raise(&self) -> fdo::Result<()> {
            Ok(())
        }

        async fn quit(&self) -> fdo::Result<()> {
            self.send(MediaCommand::Quit);
            Ok(())
        }

        async fn can_quit(&self) -> fdo::Result<bool> {
            Ok(true)
        }

        async fn fullscreen(&self) -> fdo::Result<bool> {
            Ok(false)
        }

        async fn set_fullscreen(&self, _fullscreen: bool) -> ZbusResult<()> {
            Ok(())
        }

        async fn can_set_fullscreen(&self) -> fdo::Result<bool> {
            Ok(false)
        }

        async fn can_raise(&self) -> fdo::Result<bool> {
            Ok(false)
        }

        async fn has_track_list(&self) -> fdo::Result<bool> {
            Ok(false)
        }

        async fn identity(&self) -> fdo::Result<String> {
            Ok("rattio".into())
        }

        async fn desktop_entry(&self) -> fdo::Result<String> {
            Ok("rattio".into())
        }

        async fn supported_uri_schemes(&self) -> fdo::Result<Vec<String>> {
            Ok(vec!["http".into(), "https".into()])
        }

        async fn supported_mime_types(&self) -> fdo::Result<Vec<String>> {
            Ok(vec![
                "audio/mpeg".into(),
                "audio/aac".into(),
                "audio/aacp".into(),
                "audio/ogg".into(),
                "audio/flac".into(),
            ])
        }
    }

    impl PlayerInterface for RattioMpris {
        async fn next(&self) -> fdo::Result<()> {
            self.send(MediaCommand::Next);
            Ok(())
        }

        async fn previous(&self) -> fdo::Result<()> {
            self.send(MediaCommand::Previous);
            Ok(())
        }

        async fn pause(&self) -> fdo::Result<()> {
            self.send(MediaCommand::Pause);
            Ok(())
        }

        async fn play_pause(&self) -> fdo::Result<()> {
            self.send(MediaCommand::PlayPause);
            Ok(())
        }

        async fn stop(&self) -> fdo::Result<()> {
            self.send(MediaCommand::Stop);
            Ok(())
        }

        async fn play(&self) -> fdo::Result<()> {
            self.send(MediaCommand::Play);
            Ok(())
        }

        async fn seek(&self, _offset: Time) -> fdo::Result<()> {
            Ok(())
        }

        async fn set_position(&self, _track_id: TrackId, _position: Time) -> fdo::Result<()> {
            Ok(())
        }

        async fn open_uri(&self, _uri: String) -> fdo::Result<()> {
            Ok(())
        }

        async fn playback_status(&self) -> fdo::Result<PlaybackStatus> {
            Ok(to_playback_status(self.snapshot().state))
        }

        async fn loop_status(&self) -> fdo::Result<LoopStatus> {
            Ok(LoopStatus::None)
        }

        async fn set_loop_status(&self, _loop_status: LoopStatus) -> ZbusResult<()> {
            Ok(())
        }

        async fn rate(&self) -> fdo::Result<PlaybackRate> {
            Ok(1.0)
        }

        async fn set_rate(&self, _rate: PlaybackRate) -> ZbusResult<()> {
            Ok(())
        }

        async fn shuffle(&self) -> fdo::Result<bool> {
            Ok(false)
        }

        async fn set_shuffle(&self, _shuffle: bool) -> ZbusResult<()> {
            Ok(())
        }

        async fn metadata(&self) -> fdo::Result<Metadata> {
            Ok(build_metadata(&self.snapshot()))
        }

        async fn volume(&self) -> fdo::Result<Volume> {
            Ok(self.snapshot().effective_volume())
        }

        async fn set_volume(&self, volume: Volume) -> ZbusResult<()> {
            let pct = (volume.clamp(0.0, 1.0) * 100.0).round() as u8;
            self.send(MediaCommand::SetVolume(pct));
            Ok(())
        }

        async fn position(&self) -> fdo::Result<Time> {
            Ok(Time::ZERO)
        }

        async fn minimum_rate(&self) -> fdo::Result<PlaybackRate> {
            Ok(1.0)
        }

        async fn maximum_rate(&self) -> fdo::Result<PlaybackRate> {
            Ok(1.0)
        }

        async fn can_go_next(&self) -> fdo::Result<bool> {
            Ok(self.snapshot().has_stations)
        }

        async fn can_go_previous(&self) -> fdo::Result<bool> {
            Ok(self.snapshot().has_stations)
        }

        async fn can_play(&self) -> fdo::Result<bool> {
            Ok(self.snapshot().has_stations)
        }

        async fn can_pause(&self) -> fdo::Result<bool> {
            Ok(true)
        }

        async fn can_seek(&self) -> fdo::Result<bool> {
            Ok(false)
        }

        async fn can_control(&self) -> fdo::Result<bool> {
            Ok(true)
        }
    }

    pub struct MprisHandle {
        update_tx: Option<tokio_mpsc::UnboundedSender<MprisSnapshot>>,
        last_sent: Option<MprisSnapshot>,
    }

    impl MprisHandle {
        pub fn start(
            rt: &tokio::runtime::Handle,
            enabled: bool,
        ) -> (Self, mpsc::Receiver<MediaCommand>) {
            let (cmd_tx, cmd_rx) = mpsc::channel();
            if !enabled {
                return (
                    Self {
                        update_tx: None,
                        last_sent: None,
                    },
                    cmd_rx,
                );
            }

            let (update_tx, mut update_rx) = tokio_mpsc::unbounded_channel::<MprisSnapshot>();
            let initial = MprisSnapshot {
                state: PlayerState::Idle,
                title: String::new(),
                station_name: String::new(),
                art_url: String::new(),
                volume: 80,
                muted: false,
                has_stations: false,
            };
            let shared = Arc::new(SharedMpris {
                state: Mutex::new(initial.clone()),
                cmd_tx,
            });

            rt.spawn(async move {
                let server = match start_server(Arc::clone(&shared)).await {
                    Some(s) => s,
                    None => return, // No session D-Bus (e.g. headless SSH) — silently skip.
                };

                let mut prev = initial;
                while let Some(next) = update_rx.recv().await {
                    if let Ok(mut guard) = shared.state.lock() {
                        *guard = next.clone();
                    }

                    let mut changed = Vec::new();
                    if to_playback_status(next.state) != to_playback_status(prev.state) {
                        changed.push(Property::PlaybackStatus(to_playback_status(next.state)));
                    }
                    if next.title != prev.title
                        || next.station_name != prev.station_name
                        || next.art_url != prev.art_url
                        || (next.state == PlayerState::Idle) != (prev.state == PlayerState::Idle)
                    {
                        changed.push(Property::Metadata(build_metadata(&next)));
                    }
                    if (next.effective_volume() - prev.effective_volume()).abs() > 0.001 {
                        changed.push(Property::Volume(next.effective_volume()));
                    }
                    if next.has_stations != prev.has_stations {
                        changed.push(Property::CanGoNext(next.has_stations));
                        changed.push(Property::CanGoPrevious(next.has_stations));
                        changed.push(Property::CanPlay(next.has_stations));
                    }

                    if !changed.is_empty() {
                        let _ = server.properties_changed(changed).await;
                    }
                    prev = next;
                }

                let _ = server.release_bus_name().await;
            });

            (
                Self {
                    update_tx: Some(update_tx),
                    last_sent: None,
                },
                cmd_rx,
            )
        }

        pub fn update(&mut self, snapshot: MprisSnapshot) {
            if self.last_sent.as_ref() == Some(&snapshot) {
                return;
            }
            if let Some(tx) = &self.update_tx {
                let _ = tx.send(snapshot.clone());
            }
            self.last_sent = Some(snapshot);
        }

        pub fn shutdown(&mut self) {
            self.update_tx.take();
        }
    }

    async fn start_server(shared: Arc<SharedMpris>) -> Option<Server<RattioMpris>> {
        // Prefer `org.mpris.MediaPlayer2.rattio`; if a second instance is running,
        // fall back cleanly to `org.mpris.MediaPlayer2.rattio.instance<pid>`.
        let first = Server::new(
            "rattio",
            RattioMpris {
                shared: Arc::clone(&shared),
            },
        )
        .await;
        if let Ok(srv) = first {
            return Some(srv);
        }
        let unique = format!("rattio.instance{}", std::process::id());
        Server::new(&unique, RattioMpris { shared }).await.ok()
    }

    fn to_playback_status(state: PlayerState) -> PlaybackStatus {
        match state {
            PlayerState::Playing | PlayerState::Buffering => PlaybackStatus::Playing,
            PlayerState::Paused => PlaybackStatus::Paused,
            PlayerState::Idle | PlayerState::Error => PlaybackStatus::Stopped,
        }
    }

    fn build_metadata(snap: &MprisSnapshot) -> Metadata {
        let mut meta = Metadata::new();
        if snap.state == PlayerState::Idle && snap.station_name.is_empty() {
            meta.set_trackid(Some(TrackId::NO_TRACK));
            return meta;
        }
        if let Ok(tid) = TrackId::try_from("/org/mpris/MediaPlayer2/rattio/track/1") {
            meta.set_trackid(Some(tid));
        }
        let (title, artists) = split_artist_and_title(&snap.title, &snap.station_name);
        meta.set_title(Some(title));
        if !artists.is_empty() {
            meta.set_artist(Some(artists));
        }
        if !snap.station_name.is_empty() {
            meta.set_album(Some(snap.station_name.clone()));
        }
        if !snap.art_url.is_empty() {
            meta.set_art_url(Some(snap.art_url.clone()));
        }
        meta
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_artist_and_track_or_falls_back_to_station() {
        let (title, artists) = split_artist_and_title("Mordi - Kramut", "SLAY Radio");
        assert_eq!(title, "Kramut");
        assert_eq!(artists, vec!["Mordi"]);

        let (title2, artists2) = split_artist_and_title("", "SomaFM Groove Salad");
        assert_eq!(title2, "SomaFM Groove Salad");
        assert_eq!(artists2, vec!["SomaFM Groove Salad"]);
    }

    #[test]
    fn muted_reports_zero_mpris_volume() {
        let mut snap = MprisSnapshot {
            state: PlayerState::Playing,
            title: String::new(),
            station_name: "SomaFM".into(),
            art_url: String::new(),
            volume: 75,
            muted: false,
            has_stations: true,
        };
        assert!((snap.effective_volume() - 0.75).abs() < 1e-6);
        snap.muted = true;
        assert_eq!(snap.effective_volume(), 0.0);
    }
}
