pub mod clipboard;
pub mod modals;
pub mod nixie;
pub mod tuner;

use std::time::Duration;

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use tachyonfx::{EffectManager, Interpolation, fx};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::audio::{MeterSnapshot, PlayerState, PlayerStatus};
use crate::keys::{footer_hints, help_lines, play_key_hint};
use crate::library::config::{KeymapKind, VisualiserMode};
use crate::library::stations::Station;
use crate::theme::Theme;
use crate::ui::modals::{
    ActiveModal, render_directory_modal, render_history_modal, render_theme_modal,
};
use crate::ui::nixie::NixieReadout;
use crate::ui::tuner::{ActiveVisualiser, FaceplateTier, TunerState, render_tuner_bezel};

pub struct RenderView<'a> {
    pub stations: &'a [&'a Station],
    pub selected: usize,
    pub playing_key: Option<&'a str>,
    pub playing_station: Option<&'a Station>,
    pub favourites_only: bool,
    pub total_station_count: usize,
    pub status: &'a PlayerStatus,
    pub meter: &'a MeterSnapshot,
    pub tuner: &'a TunerState,
    pub vis_mode: VisualiserMode,
    pub supports_waveform: bool,
    pub nixie: NixieReadout,
    pub nixie_pulse: f32,
    pub keymap: KeymapKind,
    pub theme: &'a Theme,
    pub notice: &'a str,
    pub toast: Option<&'a str>,
    pub rec_label: Option<&'a str>,
    pub sleep_label: Option<&'a str>,
    pub reconnecting: bool,
    pub animations: bool,
    pub modal: Option<&'a ActiveModal>,
}

/// Manages CRT power-on / power-off transitions via `tachyonfx`.
pub struct CrtEffects {
    manager: EffectManager<()>,
}

impl Default for CrtEffects {
    fn default() -> Self {
        Self {
            manager: EffectManager::default(),
        }
    }
}

impl CrtEffects {
    pub fn trigger_power_on(&mut self, theme: &Theme) {
        let effect = fx::coalesce((360, Interpolation::CubicOut));
        let fade = fx::fade_from(theme.bg, theme.bg, (280, Interpolation::SineOut));
        self.manager.add_effect(fx::parallel(&[effect, fade]));
    }

    pub fn trigger_power_off(&mut self, theme: &Theme) {
        let fade = fx::fade_to(theme.bg, theme.bg, (220, Interpolation::QuadIn));
        self.manager.add_effect(fade);
    }

    pub fn is_running(&self) -> bool {
        self.manager.is_running()
    }

    pub fn process(&mut self, elapsed: Duration, frame: &mut Frame) {
        let area = frame.area();
        self.manager
            .process_effects(elapsed.into(), frame.buffer_mut(), area);
    }
}

pub fn render(frame: &mut Frame, view: &RenderView<'_>) {
    let area = frame.area();
    if area.width < 10 || area.height < 5 {
        return;
    }

    // Paint true CRT black background across the whole screen.
    frame.render_widget(Block::default().style(view.theme.screen), area);

    let tier = FaceplateTier::from_area(area);
    let active_vis = ActiveVisualiser::resolve(view.vis_mode, tier, view.supports_waveform);

    let bezel_height = match tier {
        FaceplateTier::Large => 6,
        FaceplateTier::Medium => {
            if area.height >= 20 {
                5
            } else {
                4
            }
        }
        FaceplateTier::Tiny => 1,
    };
    let tiny_np_height = if tier == FaceplateTier::Tiny && area.height >= 8 {
        1
    } else {
        0
    };
    let footer_height = if area.height >= 10 { 2 } else { 1 };

    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(bezel_height),
            Constraint::Length(tiny_np_height),
            Constraint::Min(3),
            Constraint::Length(footer_height),
        ])
        .split(area);

    // 1. Top illuminated glass-tuner bezel (with embedded visualizer & Nixie module).
    render_tuner_bezel(
        vertical[0],
        frame.buffer_mut(),
        tier,
        view.status,
        view.meter,
        view.tuner,
        view.vis_mode,
        active_vis,
        view.nixie,
        view.nixie_pulse,
        view.total_station_count,
        view.rec_label,
        view.sleep_label,
        view.reconnecting,
        view.animations,
        view.theme,
    );

    // 2. Tiny tier inline Now Playing ticker when the right pane is hidden.
    if tiny_np_height > 0 {
        render_tiny_now_playing(frame, vertical[1], view);
    }

    // 3. Lower receiver chassis: station preset bank + Now Playing deck.
    match tier {
        FaceplateTier::Tiny => {
            render_station_list(frame, vertical[2], view);
        }
        FaceplateTier::Medium | FaceplateTier::Large => {
            let body = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([
                    Constraint::Percentage(44),
                    Constraint::Length(1),
                    Constraint::Percentage(56),
                ])
                .split(vertical[2]);

            render_station_list(frame, body[0], view);
            render_vertical_divider(frame, body[1], view.theme);
            render_now_playing(frame, body[2], view);
        }
    }

    // 4. Bottom transport strip.
    render_control_bar(frame, vertical[3], view);

    // 5. Optional modal overlay (Help, Directory, History, Theme Picker).
    if let Some(modal) = view.modal {
        match modal {
            ActiveModal::Help => render_help_modal(frame, area, view.keymap, view.theme),
            ActiveModal::Directory(dir) => render_directory_modal(frame, area, dir, view.theme),
            ActiveModal::History(hist) => render_history_modal(frame, area, hist, view.theme),
            ActiveModal::Themes(tm) => render_theme_modal(frame, area, tm, view.theme),
        }
    }
}

fn render_vertical_divider(frame: &mut Frame, area: Rect, theme: &Theme) {
    let buf = frame.buffer_mut();
    for y in area.y..area.bottom() {
        buf[(area.x, y)].set_char('│').set_style(theme.divider);
    }
}

fn render_station_list(frame: &mut Frame, area: Rect, view: &RenderView<'_>) {
    if area.width < 8 || area.height < 2 {
        return;
    }

    let inner = Rect::new(
        area.x + 1,
        area.y,
        area.width.saturating_sub(2),
        area.height,
    );
    let header_title = if view.favourites_only {
        "FAVOURITES"
    } else {
        "PRESETS / STATIONS"
    };
    let header = Line::from(vec![
        Span::styled(header_title, view.theme.eyebrow),
        Span::styled(
            format!("  [{}]", view.theme.name),
            view.theme.np_detail,
        ),
    ]);
    frame.render_widget(
        Paragraph::new(header).style(view.theme.screen),
        Rect::new(inner.x, inner.y, inner.width, 1),
    );

    let list_area = Rect::new(
        inner.x,
        inner.y + 1,
        inner.width,
        inner.height.saturating_sub(1),
    );
    if list_area.height == 0 {
        return;
    }

    if view.stations.is_empty() {
        let msg = if view.favourites_only {
            "No favourites yet.\nPress F to show all stations."
        } else {
            "No stations in library.\nImport with --import-csv or --import-json."
        };
        frame.render_widget(
            Paragraph::new(msg)
                .style(view.theme.np_detail)
                .wrap(Wrap { trim: true }),
            list_area,
        );
        return;
    }

    let visible_rows = list_area.height as usize;
    let selected = view.selected.min(view.stations.len().saturating_sub(1));
    let scroll = if selected >= visible_rows {
        selected + 1 - visible_rows
    } else {
        0
    };

    let width = list_area.width as usize;
    let mut lines = Vec::with_capacity(visible_rows);

    for (idx, station) in view
        .stations
        .iter()
        .enumerate()
        .skip(scroll)
        .take(visible_rows)
    {
        let is_selected = idx == selected;
        let is_playing = view
            .playing_key
            .is_some_and(|pk| pk == station.key());

        let row_text = format_station_row(idx + 1, station, is_playing, width);
        if is_selected {
            lines.push(Line::from(Span::styled(row_text, view.theme.row_cursor)));
        } else {
            let base_style = if is_playing {
                view.theme.row_playing
            } else {
                view.theme.row_normal
            };
            if station.favorite
                && let Some(heart_idx) = row_text.find('♥')
            {
                let before = &row_text[..heart_idx];
                let after = &row_text[heart_idx + '♥'.len_utf8()..];
                lines.push(Line::from(vec![
                    Span::styled(before.to_string(), base_style),
                    Span::styled("♥", view.theme.row_favorite),
                    Span::styled(after.to_string(), base_style),
                ]));
            } else {
                lines.push(Line::from(Span::styled(row_text, base_style)));
            }
        }
    }

    frame.render_widget(Paragraph::new(lines).style(view.theme.screen), list_area);
}

fn format_station_row(number: usize, station: &Station, is_playing: bool, width: usize) -> String {
    let play_mark = if is_playing { '▶' } else { ' ' };
    let fav_mark = if station.favorite { "♥  " } else { "   " };
    let prefix = format!("{play_mark}{number:02} {fav_mark}");
    let quality = station.quality_label();

    let prefix_w = UnicodeWidthStr::width(prefix.as_str());
    let quality_w = UnicodeWidthStr::width(quality.as_str());
    let show_quality = !quality.is_empty() && width > prefix_w + quality_w + 6;
    let right_reserved = if show_quality { quality_w + 1 } else { 0 };
    let name_room = width.saturating_sub(prefix_w + right_reserved);

    let name = truncate_cells(&station.name, name_room);
    let name_w = UnicodeWidthStr::width(name.as_str());
    let gap = width.saturating_sub(prefix_w + name_w + if show_quality { quality_w } else { 0 });

    if show_quality {
        format!("{prefix}{name}{}{quality}", " ".repeat(gap))
    } else {
        format!("{prefix}{name}{}", " ".repeat(gap))
    }
}

fn truncate_cells(text: &str, max_cells: usize) -> String {
    if max_cells == 0 {
        return String::new();
    }
    if UnicodeWidthStr::width(text) <= max_cells {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0usize;
    let limit = max_cells.saturating_sub(1);
    for ch in text.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w > limit {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('…');
    out
}

fn render_now_playing(frame: &mut Frame, area: Rect, view: &RenderView<'_>) {
    if area.width < 12 || area.height < 3 {
        return;
    }
    let inner = Rect::new(
        area.x + 2,
        area.y,
        area.width.saturating_sub(3),
        area.height,
    );

    let now = &view.status.now_playing;
    let mut lines: Vec<Line> = Vec::new();
    lines.push(Line::from(Span::styled("NOW PLAYING", view.theme.eyebrow)));
    lines.push(Line::from(Span::styled(
        now.display().to_string(),
        view.theme.np_title,
    )));

    let station_name = view
        .playing_station
        .map(|s| s.name.as_str())
        .unwrap_or(now.station.as_str());
    if !station_name.is_empty() && station_name != now.display() {
        lines.push(Line::from(Span::styled(
            station_name.to_string(),
            view.theme.np_station,
        )));
    }

    let mut details: Vec<String> = Vec::new();
    if let Some(st) = view.playing_station
        && !st.country.is_empty()
    {
        details.push(st.country.clone());
    }
    if !now.codec.is_empty() {
        details.push(now.codec.to_ascii_uppercase());
    }
    if let Some(br) = now.bitrate {
        details.push(format!("{br} kbps"));
    }
    if view.status.cache_seconds >= 1.0 {
        details.push(format!("buffer {:.0}s", view.status.cache_seconds));
    }
    if !details.is_empty() {
        lines.push(Line::from(Span::styled(
            details.join(" · "),
            view.theme.np_detail,
        )));
    }

    if let Some(st) = view.playing_station
        && !st.tags.is_empty()
    {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled("TAGS", view.theme.eyebrow)));
        let joined: String = st.tags.iter().take(8).cloned().collect::<Vec<_>>().join("  ");
        lines.push(Line::from(Span::styled(joined, view.theme.np_tags)));
    }

    if !view.notice.is_empty() {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            view.notice.to_string(),
            view.theme.lamp_tuning,
        )));
    } else if !view.status.error.is_empty() {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            format!(
                "{}. Press {} to try again.",
                view.status.error,
                play_key_hint(view.keymap)
            ),
            view.theme.np_error,
        )));
    }

    if let Some(toast) = view.toast {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            format!("› {toast}"),
            view.theme.np_station,
        )));
    }

    frame.render_widget(
        Paragraph::new(lines)
            .style(view.theme.screen)
            .wrap(Wrap { trim: true }),
        inner,
    );
}

fn render_tiny_now_playing(frame: &mut Frame, area: Rect, view: &RenderView<'_>) {
    let text = if !view.notice.is_empty() {
        view.notice.to_string()
    } else if !view.status.error.is_empty() {
        view.status.error.clone()
    } else {
        view.status.now_playing.display().to_string()
    };
    let style = if !view.status.error.is_empty() {
        view.theme.np_error
    } else {
        view.theme.np_title
    };
    let trimmed = truncate_cells(&text, area.width.saturating_sub(2) as usize);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(format!(" {trimmed}"), style)))
            .style(view.theme.screen),
        area,
    );
}

fn render_control_bar(frame: &mut Frame, area: Rect, view: &RenderView<'_>) {
    let (bar_y, draw_rule) = if area.height >= 2 {
        (area.y + 1, true)
    } else {
        (area.y, false)
    };

    if draw_rule {
        let buf = frame.buffer_mut();
        for x in area.x..area.right() {
            buf[(x, area.y)].set_char('─').set_style(view.theme.divider);
        }
    }

    let (glyph, label, t_style) = if view.reconnecting {
        ("◌", "Reconnecting", view.theme.transport_paused)
    } else {
        match view.status.state {
            PlayerState::Idle => ("□", "Off air", view.theme.transport_idle),
            PlayerState::Buffering => ("◌", "Tuning", view.theme.transport_paused),
            PlayerState::Playing => ("▶", "On air", view.theme.transport_live),
            PlayerState::Paused => ("‖", "Paused", view.theme.transport_paused),
            PlayerState::Error => ("△", "Fault", view.theme.transport_error),
        }
    };

    let vol_text = if view.status.muted {
        "muted".to_string()
    } else {
        let filled = ((view.status.volume as f32 / 100.0) * 8.0).round() as usize;
        format!(
            "{}{} {:>3}",
            "█".repeat(filled),
            "░".repeat(8 - filled),
            view.status.volume
        )
    };

    let hints = if area.width >= 82 {
        footer_hints(view.keymap)
    } else if area.width >= 56 {
        "space pause · v scope · T theme · ? help"
    } else {
        "? help · q quit"
    };

    let active_name = if view.status.is_active() || view.reconnecting {
        view.playing_station
            .map(|s| s.name.as_str())
            .unwrap_or(view.status.now_playing.station.as_str())
    } else {
        ""
    };

    let bar_area = Rect::new(area.x + 1, bar_y, area.width.saturating_sub(2), 1);
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(14),
            Constraint::Min(6),
            Constraint::Length(13),
            Constraint::Length(hints.chars().count() as u16 + 2),
        ])
        .split(bar_area);

    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(format!("{glyph} {label}"), t_style)))
            .style(view.theme.screen),
        chunks[0],
    );
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            truncate_cells(active_name, chunks[1].width as usize),
            view.theme.row_normal,
        )))
        .style(view.theme.screen),
        chunks[1],
    );
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(vol_text, view.theme.volume)))
            .alignment(Alignment::Right)
            .style(view.theme.screen),
        chunks[2],
    );
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(hints, view.theme.control_bar)))
            .alignment(Alignment::Right)
            .style(view.theme.screen),
        chunks[3],
    );
}

fn render_help_modal(frame: &mut Frame, area: Rect, keymap: KeymapKind, theme: &Theme) {
    let w = area.width.min(78).max(36);
    let h = area.height.min(26).max(12);
    let rect = Rect::new(
        area.x + area.width.saturating_sub(w) / 2,
        area.y + area.height.saturating_sub(h) / 2,
        w,
        h,
    );

    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.modal_border_type)
        .border_style(theme.modal_border)
        .style(theme.modal_bg)
        .title(Span::styled(
            format!(" CONTROLS — {} ", keymap.as_str().to_uppercase()),
            theme.wordmark,
        ));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);

    let mut lines: Vec<Line> = help_lines(keymap)
        .into_iter()
        .map(|(k, desc)| {
            Line::from(vec![
                Span::styled(format!(" {k:<20} "), theme.np_station),
                Span::styled(desc, theme.modal_bg),
            ])
        })
        .collect();
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        " Press ? or Esc to close.",
        theme.np_detail,
    )));

    frame.render_widget(Paragraph::new(lines).style(theme.modal_bg), inner);
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::library::stations::seed_stations;

    fn render_at(width: u16, height: u16, theme: &Theme) -> String {
        let stations = seed_stations();
        let refs: Vec<&Station> = stations.iter().collect();
        let mut status = PlayerStatus::default();
        status.state = PlayerState::Playing;
        status.now_playing.station = stations[3].name.clone();
        status.now_playing.title = "D. Batistatos - This Road".into();
        status.now_playing.codec = "MP3".into();
        status.now_playing.bitrate = Some(128);

        let meter = MeterSnapshot {
            rms: Some(0.65),
            waveform: (0..128)
                .map(|i| ((i as f32) * 0.25).sin() * 0.6)
                .collect(),
        };
        let mut tuner = TunerState::default();
        tuner.set_target(Some(0.6), false);
        for _ in 0..40 {
            tuner.push_rms(Some(0.6));
        }

        let view = RenderView {
            stations: &refs,
            selected: 3,
            playing_key: Some(&stations[3].key()),
            playing_station: Some(&stations[3]),
            favourites_only: false,
            total_station_count: stations.len(),
            status: &status,
            meter: &meter,
            tuner: &tuner,
            vis_mode: VisualiserMode::Auto,
            supports_waveform: true,
            nixie: NixieReadout::Volume(80),
            nixie_pulse: 0.0,
            keymap: KeymapKind::Standard,
            theme,
            notice: "",
            toast: None,
            rec_label: None,
            sleep_label: None,
            reconnecting: false,
            animations: true,
            modal: None,
        };

        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| render(f, &view)).unwrap();
        format!("{}", terminal.backend())
    }

    #[test]
    fn renders_large_medium_and_tiny_viewports_cleanly() {
        let receiver = Theme::receiver();
        let large = render_at(110, 30, &receiver);
        assert!(large.contains("RATTIO"));
        assert!(large.contains("VOL"));
        assert!(large.contains("SomaFM Groove Salad"));
        assert!(large.contains("AUTO:WAVE"));

        let shortwave = Theme::shortwave();
        let medium = render_at(76, 20, &shortwave);
        assert!(medium.contains("TUNING EYE"));
        assert!(medium.contains("SomaFM Groove Salad"));

        let tiny = render_at(48, 14, &receiver);
        assert!(tiny.contains("SomaFM Groove Salad"));
    }
}
