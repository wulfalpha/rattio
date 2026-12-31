use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::Result;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::audio::recorder::RecordingEvent;
use crate::audio::{PlayerBackend, PlayerState, PlayerStatus};
use crate::browser::{Country, RadioBrowser, Tag};
use crate::keys::{Action, map_key};
use crate::library::config::{Config, KeymapKind, VisualiserMode};
use crate::library::history::TrackHistory;
use crate::library::stations::{Station, StationLibrary};
use crate::mpris::{MediaCommand, MprisHandle, MprisSnapshot};
use crate::sleep::{SleepTick, SleepTimer};
use crate::theme::{Theme, ThemeRegistry};
use crate::ui::clipboard::copy_to_clipboard;
use crate::ui::modals::{ActiveModal, BrowseLevel, DirectoryModal, HistoryModal, ThemeModal};
use crate::ui::nixie::NixieReadout;
use crate::ui::tuner::TunerState;
use crate::ui::{CrtEffects, RenderView, render};

const ACTIVE_FRAME: Duration = Duration::from_millis(33); // ~30 FPS while active/animating
const IDLE_FRAME: Duration = Duration::from_millis(120);
const LIBRARY_POLL: Duration = Duration::from_secs(2);
const METER_STEP: Duration = Duration::from_millis(100);
const RECONNECT_DELAYS_SECS: [u64; 5] = [1, 2, 4, 8, 15];
const STABLE_SECONDS: Duration = Duration::from_secs(30);

enum BgMessage {
    DirectoryStations {
        req_id: u64,
        heading: String,
        result: Result<(Vec<Station>, Option<String>), String>,
    },
    DirectoryTags {
        req_id: u64,
        result: Result<Vec<Tag>, String>,
    },
    DirectoryCountries {
        req_id: u64,
        result: Result<Vec<Country>, String>,
    },
    StationRepaired {
        key: String,
        fresh: Station,
    },
}

pub struct App {
    rt: tokio::runtime::Handle,
    api: RadioBrowser,
    bg_tx: mpsc::Sender<BgMessage>,
    bg_rx: mpsc::Receiver<BgMessage>,
    next_req_id: u64,
    active_dir_req: u64,

    library: StationLibrary,
    history: TrackHistory,
    history_error_shown: bool,
    config: Config,
    config_path: PathBuf,
    themes: ThemeRegistry,
    theme: Theme,
    player: Box<dyn PlayerBackend>,

    selected: usize,
    favourites_only: bool,
    playing_key: Option<String>,
    removed: Option<(Station, usize)>,

    tuner: TunerState,
    crt: CrtEffects,
    sleep: SleepTimer,
    mpris: MprisHandle,
    media_rx: mpsc::Receiver<MediaCommand>,
    modal: Option<ActiveModal>,
    pending_edit_library: bool,

    // Nixie transient flash (e.g. show CH 04 briefly when tuning, then back to VOL).
    nixie_override: Option<(NixieReadout, Instant)>,
    nixie_pulse_until: Option<Instant>,

    // Reconnect & repair tracking.
    last_state: PlayerState,
    playing_since: Option<Instant>,
    reconnect_attempt: usize,
    reconnect_at: Option<Instant>,
    repair_tried: bool,
    notice: String,

    // Toast & periodic housekeeping.
    toast: Option<(String, Instant)>,
    last_library_poll: Instant,
    last_meter_push: Instant,
    config_dirty_since: Option<Instant>,
    library_conflict: bool,
    quitting: bool,
}

impl App {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        rt: tokio::runtime::Handle,
        library: StationLibrary,
        history: TrackHistory,
        config: Config,
        config_path: PathBuf,
        themes: ThemeRegistry,
        player: Box<dyn PlayerBackend>,
        autoplay: Option<Station>,
        sleep_minutes: Option<u16>,
        media_keys: bool,
    ) -> Self {
        let theme = themes
            .get(&config.theme)
            .map(|e| e.theme.clone())
            .unwrap_or_else(Theme::receiver);
        let (bg_tx, bg_rx) = mpsc::channel();
        let (mpris, media_rx) = MprisHandle::start(&rt, media_keys);

        let mut app = Self {
            rt,
            api: RadioBrowser::new(),
            bg_tx,
            bg_rx,
            next_req_id: 1,
            active_dir_req: 0,
            library,
            history,
            history_error_shown: false,
            config,
            config_path,
            themes,
            theme,
            player,
            selected: 0,
            favourites_only: false,
            playing_key: None,
            removed: None,
            tuner: TunerState::default(),
            crt: CrtEffects::default(),
            sleep: SleepTimer::default(),
            mpris,
            media_rx,
            modal: None,
            pending_edit_library: false,
            nixie_override: None,
            nixie_pulse_until: None,
            last_state: PlayerState::Idle,
            playing_since: None,
            reconnect_attempt: 0,
            reconnect_at: None,
            repair_tried: false,
            notice: String::new(),
            toast: None,
            last_library_poll: Instant::now(),
            last_meter_push: Instant::now(),
            config_dirty_since: None,
            library_conflict: false,
            quitting: false,
        };

        if let Some(mins) = sleep_minutes
            && mins > 0
        {
            app.sleep.set_minutes(mins);
        }
        if app.config.animations {
            app.crt.trigger_power_on(&app.theme);
        }
        if let Some(station) = autoplay {
            app.start_station(station, true);
        }
        app
    }

    pub fn run(&mut self) -> Result<()> {
        let mut terminal = ratatui::init();
        let res = self.event_loop(&mut terminal);
        ratatui::restore();
        self.flush_config_if_dirty();
        self.mpris.shutdown();
        self.player.shutdown();
        res
    }

    fn event_loop(&mut self, terminal: &mut ratatui::DefaultTerminal) -> Result<()> {
        let mut last_frame = Instant::now();

        loop {
            if self.pending_edit_library {
                self.pending_edit_library = false;
                self.run_external_editor(terminal);
                last_frame = Instant::now();
            }

            let now = Instant::now();
            let dt = now.saturating_duration_since(last_frame);
            last_frame = now;

            self.tick(now, dt);

            let status = self.player.status();
            let meter = self.player.meter();
            let nixie = self.current_nixie(&status, now);
            let nixie_pulse = self.nixie_pulse_strength(now);
            let supports_waveform = self.player.capabilities().waveform_pcm;
            let visible: Vec<&Station> = if self.favourites_only {
                self.library.favorites()
            } else {
                self.library.stations().iter().collect()
            };
            let playing_station = self
                .playing_key
                .as_deref()
                .and_then(|k| self.library.find_by_key(k));
            let toast_text = self
                .toast
                .as_ref()
                .filter(|(_, until)| *until > now)
                .map(|(msg, _)| msg.as_str());
            let rec_badge = self.player.recording_status().badge_text();
            let sleep_badge = self.sleep.label(now);

            let view = RenderView {
                stations: &visible,
                selected: self.selected,
                playing_key: self.playing_key.as_deref(),
                playing_station,
                favourites_only: self.favourites_only,
                total_station_count: self.library.len(),
                status: &status,
                meter: &meter,
                tuner: &self.tuner,
                vis_mode: self.config.visualiser,
                supports_waveform,
                nixie,
                nixie_pulse,
                keymap: self.config.keymap,
                theme: &self.theme,
                notice: &self.notice,
                toast: toast_text,
                rec_label: rec_badge.as_deref(),
                sleep_label: sleep_badge.as_deref(),
                reconnecting: self.reconnect_at.is_some(),
                animations: self.config.animations,
                modal: self.modal.as_ref(),
            };

            let animations = self.config.animations;
            let crt = &mut self.crt;
            terminal.draw(|frame| {
                render(frame, &view);
                if animations && crt.is_running() {
                    crt.process(dt, frame);
                }
            })?;

            if self.quitting && (!self.config.animations || !self.crt.is_running()) {
                break;
            }

            let is_busy = status.is_active()
                || self.reconnect_at.is_some()
                || self.crt.is_running()
                || self.tuner.needle_vel.abs() > 0.01
                || matches!(self.modal, Some(ActiveModal::Directory(ref d)) if d.loading);
            let wait = if is_busy { ACTIVE_FRAME } else { IDLE_FRAME };

            if event::poll(wait)?
                && let Event::Key(key) = event::read()?
                && key.kind == KeyEventKind::Press
            {
                if self.quitting {
                    break;
                }
                self.handle_key(key);
            }
        }
        Ok(())
    }

    fn run_external_editor(&mut self, terminal: &mut ratatui::DefaultTerminal) {
        let editor = std::env::var("VISUAL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("EDITOR")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or_else(|| "vi".to_string());

        let parts: Vec<&str> = editor.split_whitespace().collect();
        let Some((bin, extra_args)) = parts.split_first() else {
            self.set_toast("No editor configured ($VISUAL / $EDITOR).");
            return;
        };

        ratatui::restore();
        let status = Command::new(bin)
            .args(extra_args)
            .arg(self.library.path())
            .status();
        *terminal = ratatui::init();

        match status {
            Ok(s) if s.success() => {
                self.poll_library_edits();
                self.set_toast(format!(
                    "Reloaded {} after editing.",
                    self.library
                        .path()
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("stations.toml")
                ));
            }
            Ok(s) => {
                self.set_toast(format!("Editor exited with status {s}."));
            }
            Err(err) => {
                self.set_toast(format!("Could not launch editor '{bin}': {err}"));
            }
        }
    }

    fn tick(&mut self, now: Instant, dt: Duration) {
        self.drain_bg_messages();
        self.drain_media_commands();
        self.tuner.step(dt.as_secs_f32(), self.config.animations);

        let status = self.player.status();
        let meter = self.player.meter();
        let active_station = self
            .playing_key
            .as_deref()
            .and_then(|k| self.library.find_by_key(k));
        self.mpris.update(MprisSnapshot::from_app(
            &status,
            active_station,
            !self.library.is_empty(),
        ));

        if now.duration_since(self.last_meter_push) >= METER_STEP {
            self.last_meter_push = now;
            if status.is_active() {
                self.tuner.push_rms(meter.rms);
            }
        }

        // Poll native recording events (e.g. single-track auto-finish).
        if let Some(ev) = self.player.poll_recording_event() {
            match ev {
                RecordingEvent::FinishedTrack(path) => {
                    let name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("track");
                    self.set_toast(format!("Saved track: {name}"));
                }
                RecordingEvent::Error(err) => {
                    self.set_toast(err);
                }
            }
        }

        // Sleep timer tick & 30-second fade-out.
        match self.sleep.tick(now, status.volume) {
            SleepTick::None => {}
            SleepTick::SetVolume(vol) => {
                self.player.set_volume(vol);
            }
            SleepTick::Expired { restore_volume } => {
                self.cancel_reconnect();
                self.player.stop();
                self.player.set_volume(restore_volume);
                self.playing_key = None;
                self.playing_since = None;
                self.tuner.clear_signal();
                self.tuner.set_target(None, self.config.animations);
                self.set_toast("Sleep timer finished — receiver off air.");
            }
        }

        // Record newly announced ICY track titles to track history.
        if !status.now_playing.title.is_empty() {
            let station_name = self
                .playing_key
                .as_deref()
                .and_then(|k| self.library.find_by_key(k))
                .map(|s| s.name.clone())
                .unwrap_or_else(|| status.now_playing.station.clone());
            if !station_name.is_empty()
                && let Err(err) = self.history.record(&station_name, &status.now_playing.title)
                && !self.history_error_shown
            {
                self.history_error_shown = true;
                self.set_toast(format!("Could not save track history: {err}"));
            }
        }

        // Track connection stability and auto-reconnect on unexpected drop.
        if status.state == PlayerState::Playing && self.playing_since.is_none() {
            self.playing_since = Some(now);
            self.notice.clear();
        }
        if status.state == PlayerState::Error && self.last_state != PlayerState::Error {
            self.on_stream_error(&status, now);
        }
        self.last_state = status.state;

        if let Some(due) = self.reconnect_at
            && now >= due
        {
            self.reconnect_at = None;
            if let Some(station) = self
                .playing_key
                .as_deref()
                .and_then(|k| self.library.find_by_key(k))
                .cloned()
            {
                self.start_station(station, false);
            }
        }

        // Poll stations.toml for outside edits every 2s.
        if now.duration_since(self.last_library_poll) >= LIBRARY_POLL {
            self.last_library_poll = now;
            self.poll_library_edits();
        }

        // Debounced config persistence.
        if let Some(dirty_since) = self.config_dirty_since
            && now.duration_since(dirty_since) >= Duration::from_millis(600)
        {
            self.flush_config_if_dirty();
        }
    }

    fn drain_media_commands(&mut self) {
        while let Ok(cmd) = self.media_rx.try_recv() {
            match cmd {
                MediaCommand::Play => {
                    let st = self.player.status();
                    if st.state == PlayerState::Paused {
                        self.player.toggle_pause();
                    } else if st.state != PlayerState::Playing
                        && st.state != PlayerState::Buffering
                        && let Some(station) = self.selected_station().cloned()
                    {
                        self.start_station(station, true);
                    }
                }
                MediaCommand::Pause => {
                    if self.player.status().state == PlayerState::Playing {
                        self.player.toggle_pause();
                    }
                }
                MediaCommand::PlayPause => {
                    let st = self.player.status();
                    if st.is_active() {
                        self.player.toggle_pause();
                    } else if let Some(station) = self.selected_station().cloned() {
                        self.start_station(station, true);
                    }
                }
                MediaCommand::Stop => {
                    self.cancel_reconnect();
                    self.player.stop();
                    self.playing_key = None;
                    self.playing_since = None;
                    self.tuner.clear_signal();
                    self.tuner.set_target(None, self.config.animations);
                }
                MediaCommand::Next => self.step_station(1),
                MediaCommand::Previous => self.step_station(-1),
                MediaCommand::SetVolume(vol) => {
                    if self.sleep.is_fading() {
                        let _ = self.sleep.cancel();
                        self.set_toast("Sleep fade cancelled.");
                    }
                    let clamped = vol.min(100);
                    let cur = self.player.status();
                    if clamped > 0 && cur.muted {
                        self.player.toggle_mute();
                    }
                    self.player.set_volume(clamped);
                    self.config.volume = clamped;
                    self.config_dirty_since = Some(Instant::now());
                    self.nixie_override = None;
                    self.pulse_nixie();
                }
                MediaCommand::Quit => {
                    self.modal = None;
                    self.quitting = true;
                    if self.config.animations {
                        self.crt.trigger_power_off(&self.theme);
                    }
                }
            }
        }
    }

    fn step_station(&mut self, delta: isize) {
        let visible = self.visible_stations();
        if visible.is_empty() {
            return;
        }
        let base = self
            .playing_key
            .as_deref()
            .and_then(|k| visible.iter().position(|s| s.key() == k))
            .unwrap_or(self.selected.min(visible.len() - 1));
        let next_idx = (base as isize + delta).rem_euclid(visible.len() as isize) as usize;
        let station = visible[next_idx].clone();
        self.selected = next_idx;
        self.start_station(station, true);
    }

    fn drain_bg_messages(&mut self) {
        while let Ok(msg) = self.bg_rx.try_recv() {
            match msg {
                BgMessage::DirectoryStations {
                    req_id,
                    heading,
                    result,
                } => {
                    if req_id != self.active_dir_req {
                        continue;
                    }
                    if let Some(ActiveModal::Directory(dir)) = self.modal.as_mut() {
                        dir.loading = false;
                        match result {
                            Ok((items, custom_msg)) => {
                                let count = items.len();
                                dir.push_level(BrowseLevel::Stations { heading, items });
                                dir.status = custom_msg.unwrap_or_else(|| {
                                    if count == 0 {
                                        "Nothing found. Press Esc to go back.".into()
                                    } else {
                                        format!(
                                            "{count} stations · Enter adds · Space auditions · Esc back"
                                        )
                                    }
                                });
                            }
                            Err(err) => {
                                dir.status = err;
                            }
                        }
                    }
                }
                BgMessage::DirectoryTags { req_id, result } => {
                    if req_id != self.active_dir_req {
                        continue;
                    }
                    if let Some(ActiveModal::Directory(dir)) = self.modal.as_mut() {
                        dir.loading = false;
                        match result {
                            Ok(tags) => {
                                let count = tags.len();
                                dir.push_level(BrowseLevel::Tags(tags));
                                dir.status = format!("{count} genres · Enter opens · Esc back");
                            }
                            Err(err) => dir.status = err,
                        }
                    }
                }
                BgMessage::DirectoryCountries { req_id, result } => {
                    if req_id != self.active_dir_req {
                        continue;
                    }
                    if let Some(ActiveModal::Directory(dir)) = self.modal.as_mut() {
                        dir.loading = false;
                        match result {
                            Ok(countries) => {
                                let count = countries.len();
                                dir.push_level(BrowseLevel::Countries(countries));
                                dir.status =
                                    format!("{count} countries · Enter opens · Esc back");
                            }
                            Err(err) => dir.status = err,
                        }
                    }
                }
                BgMessage::StationRepaired { key, fresh } => {
                    let updated = self.library.edit_and_save(|lib| {
                        lib.update_stream_details(
                            &key,
                            fresh.url.clone(),
                            if fresh.codec.is_empty() {
                                None
                            } else {
                                Some(fresh.codec.clone())
                            },
                            fresh.bitrate,
                        )
                    });
                    if let Ok(Some(repaired)) = updated {
                        let name = repaired.name.clone();
                        let still_err = self.player.status().state == PlayerState::Error;
                        if self.playing_key.as_deref() == Some(&key) && still_err {
                            self.set_toast(format!(
                                "{name} moved — saved new address and retrying."
                            ));
                            self.start_station(repaired, false);
                        } else {
                            self.set_toast(format!("{name} moved — saved new address."));
                        }
                    }
                }
            }
        }
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.modal = None;
            self.quitting = true;
            if self.config.animations {
                self.crt.trigger_power_off(&self.theme);
            }
            return;
        }

        if self.modal.is_some() {
            self.handle_modal_key(key);
            return;
        }

        let Some(action) = map_key(key, self.config.keymap) else {
            return;
        };

        match action {
            Action::CursorUp => {
                if self.selected > 0 {
                    self.selected -= 1;
                }
            }
            Action::CursorDown => {
                let len = self.visible_stations().len();
                if len > 0 && self.selected + 1 < len {
                    self.selected += 1;
                }
            }
            Action::Play => {
                if let Some(station) = self.selected_station().cloned() {
                    self.start_station(station, true);
                } else {
                    self.set_toast("No station selected. Press / to search radio-browser.info.");
                }
            }
            Action::Preset(idx) => {
                let target = self.visible_stations().get(idx).copied().cloned();
                if let Some(station) = target {
                    self.selected = idx;
                    self.start_station(station, true);
                } else {
                    self.set_toast(format!("No station in preset slot {:02}.", idx + 1));
                }
            }
            Action::Stop => {
                self.cancel_reconnect();
                self.player.stop();
                self.playing_key = None;
                self.playing_since = None;
                self.tuner.clear_signal();
                self.tuner.set_target(None, self.config.animations);
            }
            Action::TogglePause => {
                let st = self.player.status();
                if st.state == PlayerState::Error
                    && let Some(station) = self
                        .playing_key
                        .as_deref()
                        .and_then(|k| self.library.find_by_key(k))
                        .cloned()
                {
                    self.start_station(station, true);
                    return;
                }
                self.player.toggle_pause();
            }
            Action::MoveUp => self.reorder_selected(-1),
            Action::MoveDown => self.reorder_selected(1),
            Action::ToggleFavorite => self.toggle_favorite_selected(),
            Action::FilterFavorites => {
                let prev_key = self.selected_station().map(Station::key);
                self.favourites_only = !self.favourites_only;
                self.clamp_selection(prev_key.as_deref());
                self.sync_dial();
            }
            Action::Remove => self.remove_selected(),
            Action::UndoRemove => self.undo_remove(),
            Action::EditLibrary => {
                self.pending_edit_library = true;
            }
            Action::ToggleMute => {
                self.player.toggle_mute();
                self.nixie_override = None;
                self.pulse_nixie();
            }
            Action::VolumeUp => {
                if self.sleep.is_fading() {
                    if let Some(base) = self.sleep.cancel() {
                        self.player.set_volume(base);
                    }
                    self.set_toast("Sleep fade cancelled.");
                }
                self.player.adjust_volume(5);
                self.config.volume = self.player.status().volume;
                self.config_dirty_since = Some(Instant::now());
                self.nixie_override = None;
                self.pulse_nixie();
            }
            Action::VolumeDown => {
                if self.sleep.is_fading() {
                    if let Some(base) = self.sleep.cancel() {
                        self.player.set_volume(base);
                    }
                    self.set_toast("Sleep fade cancelled.");
                }
                self.player.adjust_volume(-5);
                self.config.volume = self.player.status().volume;
                self.config_dirty_since = Some(Instant::now());
                self.nixie_override = None;
                self.pulse_nixie();
            }
            Action::RecordStream => {
                if !self.player.capabilities().recording {
                    self.set_toast("Recording is only available on the native pure-Rust backend.");
                    return;
                }
                if self.player.recording_status().active {
                    if let Some(path) = self.player.stop_recording() {
                        let name = path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("recording");
                        self.set_toast(format!("Recording stopped: {name}"));
                    }
                } else {
                    match self.player.start_recording() {
                        Ok(path) => {
                            let name = path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("recording");
                            self.set_toast(format!("Recording stream -> {name}"));
                        }
                        Err(err) => self.set_toast(err),
                    }
                }
            }
            Action::RecordTrack => {
                if !self.player.capabilities().recording {
                    self.set_toast("Recording is only available on the native pure-Rust backend.");
                    return;
                }
                if self.player.recording_status().active {
                    if let Some(path) = self.player.stop_recording() {
                        let name = path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("track");
                        self.set_toast(format!("Recording stopped: {name}"));
                    }
                } else {
                    match self.player.record_current_track() {
                        Ok((path, truncated)) => {
                            let name = path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("track");
                            if truncated {
                                self.set_toast(format!(
                                    "Recording track (trimmed buffer) -> {name}"
                                ));
                            } else {
                                self.set_toast(format!(
                                    "Recording track from start -> {name}"
                                ));
                            }
                        }
                        Err(err) => self.set_toast(err),
                    }
                }
            }
            Action::SleepTimer => {
                let was_fading = self.sleep.is_fading();
                let next = self.sleep.cycle();
                if let Some(mins) = next {
                    self.nixie_override = Some((
                        NixieReadout::Sleep(mins),
                        Instant::now() + Duration::from_millis(1600),
                    ));
                    self.pulse_nixie();
                    self.set_toast(format!("Sleep timer set: {mins}m (30s fade-out)."));
                } else {
                    if was_fading {
                        self.player.set_volume(self.config.volume);
                    }
                    self.nixie_override = None;
                    self.set_toast("Sleep timer off.");
                }
            }
            Action::History => {
                let entries = self.history.recent();
                self.modal = Some(ActiveModal::History(HistoryModal::new(entries)));
            }
            Action::CopyTitle => {
                let title = self.player.status().now_playing.title;
                if title.trim().is_empty() {
                    self.set_toast("This station has not announced a track title yet.");
                } else {
                    copy_to_clipboard(&title);
                    self.set_toast(format!("Copied: {title}"));
                }
            }
            Action::CycleVisualiser => {
                let supports_wave = self.player.capabilities().waveform_pcm;
                self.config.visualiser = self.config.visualiser.cycle(supports_wave);
                self.config_dirty_since = Some(Instant::now());
                self.set_toast(format!("Visualiser: {}", self.config.visualiser.label()));
            }
            Action::OpenThemes => {
                self.themes = ThemeRegistry::load(None);
                let warn = self.themes.warnings().first().cloned();
                let entries = self.themes.entries().to_vec();
                self.modal = Some(ActiveModal::Themes(Box::new(ThemeModal::new(
                    entries,
                    self.theme.clone(),
                    warn,
                ))));
            }
            Action::ToggleAnimations => {
                self.config.animations = !self.config.animations;
                self.config_dirty_since = Some(Instant::now());
                self.set_toast(if self.config.animations {
                    "CRT animations: on"
                } else {
                    "CRT animations: off"
                });
            }
            Action::Search => {
                let prior = self
                    .playing_key
                    .as_deref()
                    .and_then(|k| self.library.find_by_key(k))
                    .cloned();
                self.modal = Some(ActiveModal::Directory(Box::new(DirectoryModal::new(prior))));
            }
            Action::ToggleHelp => {
                self.modal = Some(ActiveModal::Help);
            }
            Action::Quit => {
                self.quitting = true;
                if self.config.animations {
                    self.crt.trigger_power_off(&self.theme);
                }
            }
        }
    }

    fn handle_modal_key(&mut self, key: KeyEvent) {
        let Some(modal) = self.modal.take() else {
            return;
        };

        match modal {
            ActiveModal::Help => {
                if !matches!(key.code, KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q')) {
                    self.modal = Some(ActiveModal::Help);
                }
            }
            ActiveModal::History(mut hist) => {
                let vim = self.config.keymap == KeymapKind::Vim;
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => return,
                    KeyCode::Up => hist.selected = hist.selected.saturating_sub(1),
                    KeyCode::Down => {
                        if !hist.entries.is_empty() && hist.selected + 1 < hist.entries.len() {
                            hist.selected += 1;
                        }
                    }
                    KeyCode::Char('k') if vim => hist.selected = hist.selected.saturating_sub(1),
                    KeyCode::Char('j') if vim => {
                        if !hist.entries.is_empty() && hist.selected + 1 < hist.entries.len() {
                            hist.selected += 1;
                        }
                    }
                    KeyCode::Enter | KeyCode::Char('c') => {
                        if let Some(entry) = hist.entries.get(hist.selected) {
                            copy_to_clipboard(&entry.title);
                            self.set_toast(format!("Copied: {}", entry.title));
                        }
                    }
                    _ => {}
                }
                self.modal = Some(ActiveModal::History(hist));
            }
            ActiveModal::Themes(mut tm) => {
                let vim = self.config.keymap == KeymapKind::Vim;
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => {
                        self.theme = tm.original_theme;
                        self.config.theme = tm.original_name;
                        return;
                    }
                    KeyCode::Up => {
                        tm.selected = tm.selected.saturating_sub(1);
                        if let Some(entry) = tm.entries.get(tm.selected) {
                            self.theme = entry.theme.clone();
                        }
                    }
                    KeyCode::Down => {
                        if !tm.entries.is_empty() && tm.selected + 1 < tm.entries.len() {
                            tm.selected += 1;
                            if let Some(entry) = tm.entries.get(tm.selected) {
                                self.theme = entry.theme.clone();
                            }
                        }
                    }
                    KeyCode::Char('k') if vim => {
                        tm.selected = tm.selected.saturating_sub(1);
                        if let Some(entry) = tm.entries.get(tm.selected) {
                            self.theme = entry.theme.clone();
                        }
                    }
                    KeyCode::Char('j') if vim => {
                        if !tm.entries.is_empty() && tm.selected + 1 < tm.entries.len() {
                            tm.selected += 1;
                            if let Some(entry) = tm.entries.get(tm.selected) {
                                self.theme = entry.theme.clone();
                            }
                        }
                    }
                    KeyCode::Enter => {
                        if let Some(entry) = tm.entries.get(tm.selected) {
                            self.theme = entry.theme.clone();
                            self.config.theme = entry.info.name.clone();
                            self.config_dirty_since = Some(Instant::now());
                            self.set_toast(format!("Theme saved: {}", entry.info.name));
                        }
                        return;
                    }
                    _ => {}
                }
                self.modal = Some(ActiveModal::Themes(tm));
            }
            ActiveModal::Directory(mut dir) => {
                if self.handle_directory_key(key, &mut dir) {
                    self.modal = Some(ActiveModal::Directory(dir));
                } else {
                    self.close_directory_modal(*dir);
                }
            }
        }
    }

    /// Returns `true` to keep the directory modal open, `false` to close it.
    fn handle_directory_key(&mut self, key: KeyEvent, dir: &mut DirectoryModal) -> bool {
        let vim = self.config.keymap == KeymapKind::Vim;

        match key.code {
            KeyCode::Esc => {
                if dir.pop_level() {
                    dir.status = "Enter selects · Space auditions · Esc back".into();
                    return true;
                }
                return false;
            }
            KeyCode::Tab => {
                dir.input_focused = !dir.input_focused;
                return true;
            }
            _ => {}
        }

        if dir.input_focused {
            match key.code {
                KeyCode::Down => {
                    dir.input_focused = false;
                }
                KeyCode::Backspace => {
                    dir.query.pop();
                }
                KeyCode::Enter => {
                    let q = dir.query.trim().to_string();
                    if !q.is_empty() {
                        self.spawn_dir_search(dir, q);
                    } else {
                        dir.input_focused = false;
                    }
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    dir.query.push(c);
                }
                _ => {}
            }
            return true;
        }

        // List focused
        let len = dir.list_len();
        match key.code {
            KeyCode::Up => {
                if dir.selected == 0 {
                    dir.input_focused = true;
                } else {
                    dir.selected -= 1;
                }
            }
            KeyCode::Down => {
                if len > 0 && dir.selected + 1 < len {
                    dir.selected += 1;
                }
            }
            KeyCode::Char('k') if vim => {
                if dir.selected == 0 {
                    dir.input_focused = true;
                } else {
                    dir.selected -= 1;
                }
            }
            KeyCode::Char('j') if vim => {
                if len > 0 && dir.selected + 1 < len {
                    dir.selected += 1;
                }
            }
            KeyCode::Char('/') => {
                dir.input_focused = true;
            }
            KeyCode::Char(' ') => {
                // Live audition the highlighted station!
                if let Some(st) = dir.highlighted_station().cloned() {
                    dir.auditioned_key = Some(st.key());
                    dir.status = format!(
                        "Auditioning {} · Enter adds · Esc restores",
                        st.name
                    );
                    self.player.play(&st.url, &st.name);
                    self.playing_key = Some(st.key());
                    self.tuner.clear_signal();
                    self.tuner.set_target(Some(0.5), self.config.animations);
                }
            }
            KeyCode::Enter => {
                if dir.loading {
                    return true;
                }
                match dir.level.clone() {
                    BrowseLevel::Menu => match dir.selected {
                        0 => self.spawn_dir_top_clicked(dir),
                        1 => self.spawn_dir_top_voted(dir),
                        2 => self.spawn_dir_tags(dir),
                        3 => self.spawn_dir_countries(dir),
                        _ => {}
                    },
                    BrowseLevel::Tags(tags) => {
                        if let Some(tag) = tags.get(dir.selected) {
                            self.spawn_dir_by_tag(dir, tag.name.clone());
                        }
                    }
                    BrowseLevel::Countries(countries) => {
                        if let Some(c) = countries.get(dir.selected) {
                            self.spawn_dir_by_country(dir, c.name.clone(), c.code.clone());
                        }
                    }
                    BrowseLevel::Stations { items, .. } => {
                        if let Some(station) = items.get(dir.selected).cloned() {
                            let key = station.key();
                            let name = station.name.clone();
                            match self.library.edit_and_save(|lib| lib.add(station)) {
                                Ok(true) => {
                                    dir.added_keys.push(key);
                                    dir.status = format!("Added {name} to stations.toml.");
                                }
                                Ok(false) => {
                                    dir.status = format!("{name} is already in your library.");
                                }
                                Err(err) => {
                                    dir.status = format!("Could not save {name}: {err}");
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        true
    }

    fn close_directory_modal(&mut self, dir: DirectoryModal) {
        let added_count = dir.added_keys.len();
        if let Some(aud_key) = dir.auditioned_key {
            let kept = dir.added_keys.iter().any(|k| k == &aud_key)
                || self.library.find_by_key(&aud_key).is_some();
            if kept {
                self.playing_key = Some(aud_key.clone());
                self.clamp_selection(Some(&aud_key));
                self.sync_dial();
            } else if let Some(prior) = dir.prior_station {
                self.start_station(prior, false);
            } else {
                self.player.stop();
                self.playing_key = None;
                self.tuner.clear_signal();
                self.tuner.set_target(None, self.config.animations);
            }
        }
        if added_count > 0 {
            self.set_toast(format!(
                "Added {added_count} station{} to stations.toml.",
                if added_count == 1 { "" } else { "s" }
            ));
        }
    }

    fn next_dir_req(&mut self) -> u64 {
        let id = self.next_req_id;
        self.next_req_id += 1;
        self.active_dir_req = id;
        id
    }

    fn spawn_dir_search(&mut self, dir: &mut DirectoryModal, query: String) {
        let req_id = self.next_dir_req();
        dir.loading = true;
        dir.status = format!("Searching radio-browser.info for '{query}'…");
        let api = self.api.clone();
        let tx = self.bg_tx.clone();
        self.rt.spawn(async move {
            let res = api.search_name_or_tag(&query, 60).await;
            let mapped = match res {
                Ok((items, used_tag)) => {
                    let msg = if used_tag && !items.is_empty() {
                        Some(format!(
                            "No station named '{query}' — showing '{query}' genre ({} found). Enter adds · Space auditions",
                            items.len()
                        ))
                    } else {
                        None
                    };
                    Ok((items, msg))
                }
                Err(e) => Err(e.to_string()),
            };
            let _ = tx.send(BgMessage::DirectoryStations {
                req_id,
                heading: format!("SEARCH: {query}"),
                result: mapped,
            });
        });
    }

    fn spawn_dir_top_clicked(&mut self, dir: &mut DirectoryModal) {
        let req_id = self.next_dir_req();
        dir.loading = true;
        dir.status = "Loading popular stations…".into();
        let api = self.api.clone();
        let tx = self.bg_tx.clone();
        self.rt.spawn(async move {
            let result = api
                .top_clicked(60)
                .await
                .map(|items| (items, None))
                .map_err(|e| e.to_string());
            let _ = tx.send(BgMessage::DirectoryStations {
                req_id,
                heading: "POPULAR".into(),
                result,
            });
        });
    }

    fn spawn_dir_top_voted(&mut self, dir: &mut DirectoryModal) {
        let req_id = self.next_dir_req();
        dir.loading = true;
        dir.status = "Loading top voted stations…".into();
        let api = self.api.clone();
        let tx = self.bg_tx.clone();
        self.rt.spawn(async move {
            let result = api
                .top_voted(60)
                .await
                .map(|items| (items, None))
                .map_err(|e| e.to_string());
            let _ = tx.send(BgMessage::DirectoryStations {
                req_id,
                heading: "TOP VOTED".into(),
                result,
            });
        });
    }

    fn spawn_dir_tags(&mut self, dir: &mut DirectoryModal) {
        let req_id = self.next_dir_req();
        dir.loading = true;
        dir.status = "Loading genres…".into();
        let api = self.api.clone();
        let tx = self.bg_tx.clone();
        self.rt.spawn(async move {
            let result = api.tags(100).await.map_err(|e| e.to_string());
            let _ = tx.send(BgMessage::DirectoryTags { req_id, result });
        });
    }

    fn spawn_dir_countries(&mut self, dir: &mut DirectoryModal) {
        let req_id = self.next_dir_req();
        dir.loading = true;
        dir.status = "Loading countries…".into();
        let api = self.api.clone();
        let tx = self.bg_tx.clone();
        self.rt.spawn(async move {
            let result = api.countries().await.map_err(|e| e.to_string());
            let _ = tx.send(BgMessage::DirectoryCountries { req_id, result });
        });
    }

    fn spawn_dir_by_tag(&mut self, dir: &mut DirectoryModal, tag: String) {
        let req_id = self.next_dir_req();
        dir.loading = true;
        dir.status = format!("Loading '{tag}' stations…");
        let api = self.api.clone();
        let tx = self.bg_tx.clone();
        self.rt.spawn(async move {
            let result = api
                .by_tag_exact(&tag, 60)
                .await
                .map(|items| (items, None))
                .map_err(|e| e.to_string());
            let _ = tx.send(BgMessage::DirectoryStations {
                req_id,
                heading: format!("GENRE: {tag}"),
                result,
            });
        });
    }

    fn spawn_dir_by_country(&mut self, dir: &mut DirectoryModal, name: String, code: String) {
        let req_id = self.next_dir_req();
        dir.loading = true;
        dir.status = format!("Loading stations in {name}…");
        let api = self.api.clone();
        let tx = self.bg_tx.clone();
        self.rt.spawn(async move {
            let result = api
                .by_country_code(&code, 60)
                .await
                .map(|items| (items, None))
                .map_err(|e| e.to_string());
            let _ = tx.send(BgMessage::DirectoryStations {
                req_id,
                heading: format!("COUNTRY: {name}"),
                result,
            });
        });
    }

    fn start_station(&mut self, station: Station, user: bool) {
        if user {
            self.cancel_reconnect();
            self.repair_tried = false;
            if let Some(idx) = self
                .visible_stations()
                .iter()
                .position(|s| s.key() == station.key())
            {
                self.selected = idx;
                self.nixie_override = Some((
                    NixieReadout::Channel(idx + 1),
                    Instant::now() + Duration::from_millis(1600),
                ));
                self.pulse_nixie();
            }
            if !station.stationuuid.is_empty() {
                let api = self.api.clone();
                let uuid = station.stationuuid.clone();
                self.rt.spawn(async move {
                    api.register_click(&uuid).await;
                });
            }
        } else {
            self.reconnect_at = None;
            self.notice.clear();
        }

        self.playing_since = None;
        self.playing_key = Some(station.key());
        self.last_state = PlayerState::Buffering;
        self.tuner.clear_signal();
        self.sync_dial();
        self.player.play(&station.url, &station.name);
    }

    fn on_stream_error(&mut self, status: &PlayerStatus, now: Instant) {
        let played_for = self.playing_since.map(|since| now.saturating_duration_since(since));
        self.playing_since = None;

        if self.last_state == PlayerState::Paused {
            self.set_toast("Stream dropped while paused. Press Space to resume.");
            return;
        }

        let Some(station) = self
            .playing_key
            .as_deref()
            .and_then(|k| self.library.find_by_key(k))
            .cloned()
        else {
            return;
        };
        let name = station.name.clone();

        if played_for.is_some() || self.reconnect_attempt > 0 {
            if played_for.is_some_and(|d| d >= STABLE_SECONDS) {
                self.reconnect_attempt = 0;
            }
            if self.reconnect_attempt < RECONNECT_DELAYS_SECS.len() {
                let delay = RECONNECT_DELAYS_SECS[self.reconnect_attempt];
                self.reconnect_attempt += 1;
                let total = RECONNECT_DELAYS_SECS.len();
                self.notice = format!(
                    "Connection lost. Reconnecting ({}/{total}) in {delay}s…",
                    self.reconnect_attempt
                );
                self.reconnect_at = Some(now + Duration::from_secs(delay));
                if self.reconnect_attempt == 1 {
                    self.set_toast(format!("Lost {name}. Reconnecting in {delay}s."));
                }
                return;
            }
            self.reconnect_attempt = 0;
            self.notice.clear();
            self.set_toast(format!(
                "{name}: {}. Gave up after {} attempts.",
                status.error,
                RECONNECT_DELAYS_SECS.len()
            ));
            return;
        }

        // Stream failed before ever playing: check radio-browser.info by UUID in case it moved.
        if !station.stationuuid.is_empty() && !self.repair_tried {
            self.repair_tried = true;
            let api = self.api.clone();
            let tx = self.bg_tx.clone();
            let key = station.key();
            let old_url = station.url.trim_end_matches('/').to_string();
            let uuid = station.stationuuid.clone();
            self.rt.spawn(async move {
                if let Ok(Some(fresh)) = api.by_uuid(&uuid).await
                    && fresh.url.trim_end_matches('/') != old_url
                {
                    let _ = tx.send(BgMessage::StationRepaired { key, fresh });
                }
            });
        }
    }

    fn cancel_reconnect(&mut self) {
        self.reconnect_at = None;
        self.reconnect_attempt = 0;
        self.notice.clear();
    }

    fn sync_dial(&mut self) {
        let total = self.library.len();
        let pos = self
            .playing_key
            .as_deref()
            .and_then(|k| self.library.index_of_key(k))
            .map(|idx| {
                if total <= 1 {
                    0.5
                } else {
                    idx as f32 / (total - 1) as f32
                }
            });
        self.tuner.set_target(pos, self.config.animations);
    }

    fn visible_stations(&self) -> Vec<&Station> {
        if self.favourites_only {
            self.library.favorites()
        } else {
            self.library.stations().iter().collect()
        }
    }

    fn selected_station(&self) -> Option<&Station> {
        self.visible_stations().get(self.selected).copied()
    }

    fn clamp_selection(&mut self, keep_key: Option<&str>) {
        let visible = self.visible_stations();
        if let Some(key) = keep_key
            && let Some(pos) = visible.iter().position(|s| s.key() == key)
        {
            self.selected = pos;
            return;
        }
        if visible.is_empty() {
            self.selected = 0;
        } else if self.selected >= visible.len() {
            self.selected = visible.len() - 1;
        }
    }

    fn reorder_selected(&mut self, delta: isize) {
        let visible = self.visible_stations();
        let target_vis = self.selected as isize + delta;
        if target_vis < 0 || target_vis as usize >= visible.len() {
            return;
        }
        let cur_key = visible[self.selected].key();
        let neighbor_key = visible[target_vis as usize].key();

        let res = self.library.edit_and_save(|lib| {
            if let (Some(a), Some(b)) = (lib.index_of_key(&cur_key), lib.index_of_key(&neighbor_key))
            {
                lib.move_index(a, b);
            }
        });
        match res {
            Ok(()) => {
                self.clamp_selection(Some(&cur_key));
                self.sync_dial();
            }
            Err(err) => self.set_toast(format!("Could not save order: {err}")),
        }
    }

    fn toggle_favorite_selected(&mut self) {
        let Some(key) = self.selected_station().map(Station::key) else {
            return;
        };
        match self.library.edit_and_save(|lib| lib.toggle_favorite(&key)) {
            Ok(_) => self.clamp_selection(Some(&key)),
            Err(err) => self.set_toast(format!("Could not save favourite: {err}")),
        }
    }

    fn remove_selected(&mut self) {
        let Some(key) = self.selected_station().map(Station::key) else {
            return;
        };
        match self.library.edit_and_save(|lib| lib.remove_by_key(&key)) {
            Ok(Some((station, idx))) => {
                let name = station.name.clone();
                self.removed = Some((station, idx));
                if self.playing_key.as_deref() == Some(&key) {
                    self.cancel_reconnect();
                    self.player.stop();
                    self.playing_key = None;
                    self.tuner.clear_signal();
                }
                self.clamp_selection(None);
                self.sync_dial();
                self.set_toast(format!("Removed {name}. Press u to undo."));
            }
            Ok(None) => {}
            Err(err) => self.set_toast(format!("Could not remove station: {err}")),
        }
    }

    fn undo_remove(&mut self) {
        let Some((station, idx)) = self.removed.clone() else {
            self.set_toast("Nothing to restore.");
            return;
        };
        let key = station.key();
        let name = station.name.clone();
        match self
            .library
            .edit_and_save(|lib| lib.insert_at(idx, station))
        {
            Ok(true) => {
                self.removed = None;
                self.clamp_selection(Some(&key));
                self.sync_dial();
                self.set_toast(format!("Restored {name}."));
            }
            Ok(false) => {
                self.removed = None;
                self.set_toast(format!("{name} is already in your library."));
            }
            Err(err) => self.set_toast(format!("Could not restore {name}: {err}")),
        }
    }

    fn poll_library_edits(&mut self) {
        let prev_key = self.selected_station().map(Station::key);
        match self.library.reload_if_changed() {
            Ok(true) => {
                self.library_conflict = false;
                self.clamp_selection(prev_key.as_deref());
                self.sync_dial();
                self.set_toast("Reloaded stations.toml (changed on disk).");
            }
            Ok(false) => {
                self.library_conflict = false;
            }
            Err(err) => {
                if !self.library_conflict {
                    self.library_conflict = true;
                    self.set_toast(err.to_string());
                }
            }
        }
    }

    fn current_nixie(&mut self, status: &PlayerStatus, now: Instant) -> NixieReadout {
        if let Some((readout, until)) = self.nixie_override {
            if now < until {
                return readout;
            }
            self.nixie_override = None;
        }
        if status.muted {
            NixieReadout::Muted
        } else {
            NixieReadout::Volume(status.volume)
        }
    }

    fn pulse_nixie(&mut self) {
        if self.config.animations {
            self.nixie_pulse_until = Some(Instant::now() + Duration::from_millis(220));
        }
    }

    fn nixie_pulse_strength(&self, now: Instant) -> f32 {
        match self.nixie_pulse_until {
            Some(until) if until > now => {
                let rem = until.saturating_duration_since(now).as_secs_f32();
                (rem / 0.22).clamp(0.0, 1.0)
            }
            _ => 0.0,
        }
    }

    fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now() + Duration::from_secs(4)));
    }

    fn flush_config_if_dirty(&mut self) {
        if self.config_dirty_since.take().is_some() {
            let _ = self.config.save(&self.config_path);
        }
    }
}

pub fn apply_cli_visualiser_override(
    config: &mut Config,
    visualiser: Option<VisualiserMode>,
    no_visualiser: bool,
) {
    if no_visualiser {
        config.visualiser = VisualiserMode::Off;
    } else if let Some(mode) = visualiser {
        config.visualiser = mode;
    }
}
