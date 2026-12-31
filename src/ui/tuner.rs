use std::collections::VecDeque;

use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Widget};

use crate::audio::{MeterSnapshot, PlayerState, PlayerStatus};
use crate::library::config::VisualiserMode;
use crate::theme::Theme;
use crate::ui::nixie::{NixieReadout, render_nixie};

const BLOCKS: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
const STATIC_CHARS: [char; 5] = [' ', '·', '░', '▒', '▓'];
const RMS_WINDOW: f32 = 0.12;
const RMS_SILENCE: f32 = 0.04;

/// Size-adaptive receiver bezel tier tailored for full terminals and tmux splits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaceplateTier {
    /// Large terminal (`width >= 90 && height >= 22`): Edge-Lit Glass Dial + 3-line Nixie.
    Large,
    /// Medium / tmux split (`64 <= width < 90` or `16 <= height < 22`): Compact Dial + Magic Eye.
    Medium,
    /// Tiny / vertical tmux side-pane (`width < 64` or `height < 16`): Pocket Micro-Dial.
    Tiny,
}

impl FaceplateTier {
    pub fn from_area(area: Rect) -> Self {
        if area.width < 64 || area.height < 16 {
            Self::Tiny
        } else if area.width < 90 || area.height < 22 {
            Self::Medium
        } else {
            Self::Large
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveVisualiser {
    GlassWave,
    GlassRms,
    MagicEye,
    Off,
}

impl ActiveVisualiser {
    pub fn resolve(
        mode: VisualiserMode,
        tier: FaceplateTier,
        supports_waveform: bool,
    ) -> Self {
        match mode {
            VisualiserMode::Auto => match tier {
                FaceplateTier::Large => {
                    if supports_waveform {
                        Self::GlassWave
                    } else {
                        Self::GlassRms
                    }
                }
                FaceplateTier::Medium | FaceplateTier::Tiny => Self::MagicEye,
            },
            VisualiserMode::GlassWave => {
                if supports_waveform {
                    Self::GlassWave
                } else {
                    Self::GlassRms
                }
            }
            VisualiserMode::GlassRms => Self::GlassRms,
            VisualiserMode::MagicEye => Self::MagicEye,
            VisualiserMode::Off => Self::Off,
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::GlassWave => "WAVE",
            Self::GlassRms => "RMS",
            Self::MagicEye => "EYE",
            Self::Off => "OFF",
        }
    }
}

/// Animated state for the gliding needle, RMS history, and CRT raster phase.
#[derive(Debug, Clone)]
pub struct TunerState {
    pub target_pos: Option<f32>,
    pub needle_pos: f32,
    pub needle_vel: f32,
    pub prev_pos: f32,
    pub rms_history: VecDeque<Option<f32>>,
    pub eye_level: f32,
    pub tick_count: u64,
}

impl Default for TunerState {
    fn default() -> Self {
        Self {
            target_pos: None,
            needle_pos: 0.5,
            needle_vel: 0.0,
            prev_pos: 0.5,
            rms_history: VecDeque::with_capacity(240),
            eye_level: 0.0,
            tick_count: 0,
        }
    }
}

impl TunerState {
    pub fn set_target(&mut self, pos: Option<f32>, animate: bool) {
        self.target_pos = pos;
        if let Some(p) = pos
            && !animate
        {
            self.needle_pos = p;
            self.prev_pos = p;
            self.needle_vel = 0.0;
        }
    }

    pub fn push_rms(&mut self, rms: Option<f32>) {
        if self.rms_history.len() >= 240 {
            self.rms_history.pop_front();
        }
        self.rms_history.push_back(rms);
        let target_eye = rms.unwrap_or(0.0);
        let alpha = if target_eye > self.eye_level { 0.45 } else { 0.16 };
        self.eye_level += (target_eye - self.eye_level) * alpha;
    }

    pub fn clear_signal(&mut self) {
        self.rms_history.clear();
        self.eye_level = 0.0;
    }

    pub fn step(&mut self, dt_secs: f32, animate: bool) {
        self.tick_count = self.tick_count.wrapping_add(1);
        self.prev_pos = self.needle_pos;

        let Some(target) = self.target_pos else {
            return;
        };
        if !animate {
            self.needle_pos = target;
            self.needle_vel = 0.0;
            return;
        }

        let stiffness = 90.0f32;
        let damping = 18.0f32;
        let dt = dt_secs.clamp(0.005, 0.05);
        let disp = target - self.needle_pos;
        let accel = stiffness * disp - damping * self.needle_vel;
        self.needle_vel += accel * dt;
        self.needle_pos = (self.needle_pos + self.needle_vel * dt).clamp(0.0, 1.0);
        if disp.abs() < 0.002 && self.needle_vel.abs() < 0.01 {
            self.needle_pos = target;
            self.needle_vel = 0.0;
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn render_tuner_bezel(
    area: Rect,
    buf: &mut Buffer,
    tier: FaceplateTier,
    status: &PlayerStatus,
    meter: &MeterSnapshot,
    tuner: &TunerState,
    vis_mode: VisualiserMode,
    active_vis: ActiveVisualiser,
    nixie: NixieReadout,
    nixie_pulse: f32,
    station_count: usize,
    rec_label: Option<&str>,
    sleep_label: Option<&str>,
    reconnecting: bool,
    animations: bool,
    theme: &Theme,
) {
    match tier {
        FaceplateTier::Large => render_large_bezel(
            area,
            buf,
            status,
            meter,
            tuner,
            vis_mode,
            active_vis,
            nixie,
            nixie_pulse,
            station_count,
            rec_label,
            sleep_label,
            reconnecting,
            animations,
            theme,
        ),
        FaceplateTier::Medium => render_medium_bezel(
            area,
            buf,
            status,
            meter,
            tuner,
            vis_mode,
            active_vis,
            nixie,
            station_count,
            rec_label,
            sleep_label,
            reconnecting,
            animations,
            theme,
        ),
        FaceplateTier::Tiny => render_tiny_bezel(
            area,
            buf,
            status,
            tuner,
            nixie,
            rec_label,
            reconnecting,
            animations,
            theme,
        ),
    }
}

/// Computes the active FM dial column span `(start, end)` strictly between the
/// left `FM` gutter and the right status lamp, so the needle never hides under badges.
fn dial_span(width: u16, right_reserved: u16) -> (u16, u16) {
    let start = if width >= 36 { 5 } else { 1 };
    let end = width.saturating_sub(right_reserved.max(1) + 2).max(start + 2);
    (start, end.min(width.saturating_sub(1)))
}

#[allow(clippy::too_many_arguments)]
fn render_large_bezel(
    area: Rect,
    buf: &mut Buffer,
    status: &PlayerStatus,
    meter: &MeterSnapshot,
    tuner: &TunerState,
    vis_mode: VisualiserMode,
    active_vis: ActiveVisualiser,
    nixie: NixieReadout,
    nixie_pulse: f32,
    station_count: usize,
    rec_label: Option<&str>,
    sleep_label: Option<&str>,
    reconnecting: bool,
    animations: bool,
    theme: &Theme,
) {
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(40), Constraint::Length(11)])
        .split(area);

    let dial_area = chunks[0];
    let nixie_area = chunks[1];

    let mut title_spans = vec![Span::styled(
        format!(" RATTIO · {station_count} STATIONS "),
        theme.wordmark,
    )];
    if let Some(rec) = rec_label {
        title_spans.push(Span::styled(format!("● {rec} "), theme.rec_badge));
    }
    if let Some(slp) = sleep_label {
        title_spans.push(Span::styled(format!("z {slp} "), theme.sleep_badge));
    }

    let dial_block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.bezel_border_type)
        .border_style(theme.bezel_border)
        .style(theme.screen)
        .title(Line::from(title_spans));
    let inner = dial_block.inner(dial_area);
    dial_block.render(dial_area, buf);

    if inner.height >= 3 && inner.width >= 20 {
        let (lamp_txt, _) = lamp_badge(status, reconnecting, theme);
        let lamp_w = lamp_txt.chars().count() as u16 + 2;
        let span = dial_span(inner.width, lamp_w);
        let needle_col = needle_column_in_span(span, tuner);
        let trail_cols = needle_trail_in_span(span, tuner, animations);

        // Row 0: FM frequency ruler + live on-air lamp.
        render_frequency_ruler(
            Rect::new(inner.x, inner.y, inner.width, 1),
            buf,
            span,
            needle_col,
            status,
            reconnecting,
            tuner.tick_count,
            animations,
            theme,
        );

        // Middle rows: glass trough with embedded signal visualiser BEHIND the gliding needle.
        let trough_h = inner.height.saturating_sub(2).max(1);
        let trough = Rect::new(inner.x, inner.y + 1, inner.width, trough_h);
        render_glass_interior(
            trough,
            buf,
            status,
            meter,
            tuner,
            active_vis,
            needle_col,
            &trail_cols,
            reconnecting,
            animations,
            theme,
        );

        // Bottom row inside glass: scale ticks + backend & mode chrome.
        let footer_y = inner.y + inner.height - 1;
        render_glass_chrome_row(
            Rect::new(inner.x, footer_y, inner.width, 1),
            buf,
            span,
            needle_col,
            status,
            vis_mode,
            active_vis,
            theme,
        );

        if animations {
            apply_crt_raster(inner, buf, tuner.tick_count, theme);
        }
    }

    // Right bezel module: 3-line Nixie tube readout.
    let nixie_title = format!(" {} ", nixie.label());
    let nixie_block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.bezel_border_type)
        .border_style(theme.bezel_border)
        .style(theme.screen)
        .title(Span::styled(nixie_title, theme.eyebrow));
    let nixie_inner = nixie_block.inner(nixie_area);
    nixie_block.render(nixie_area, buf);
    render_nixie(
        nixie_inner,
        buf,
        nixie,
        nixie_pulse,
        tuner.tick_count,
        animations,
        theme,
    );
}

#[allow(clippy::too_many_arguments)]
fn render_medium_bezel(
    area: Rect,
    buf: &mut Buffer,
    status: &PlayerStatus,
    meter: &MeterSnapshot,
    tuner: &TunerState,
    vis_mode: VisualiserMode,
    active_vis: ActiveVisualiser,
    nixie: NixieReadout,
    station_count: usize,
    rec_label: Option<&str>,
    sleep_label: Option<&str>,
    reconnecting: bool,
    animations: bool,
    theme: &Theme,
) {
    let eye_width = if area.width >= 74 { 20 } else { 16 };
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(30), Constraint::Length(eye_width)])
        .split(area);

    let mut title_spans = vec![Span::styled(
        format!(" RATTIO · {station_count} "),
        theme.wordmark,
    )];
    if let Some(rec) = rec_label {
        title_spans.push(Span::styled(format!("● {rec} "), theme.rec_badge));
    }
    if let Some(slp) = sleep_label {
        title_spans.push(Span::styled(format!("z {slp} "), theme.sleep_badge));
    }

    let dial_block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.bezel_border_type)
        .border_style(theme.bezel_border)
        .style(theme.screen)
        .title(Line::from(title_spans));
    let dial_inner = dial_block.inner(chunks[0]);
    dial_block.render(chunks[0], buf);

    if dial_inner.height >= 1 && dial_inner.width >= 12 {
        let (lamp_txt, _) = lamp_badge(status, reconnecting, theme);
        let lamp_w = lamp_txt.chars().count() as u16 + 2;
        let span = dial_span(dial_inner.width, lamp_w);
        let needle_col = needle_column_in_span(span, tuner);

        render_frequency_ruler(
            Rect::new(dial_inner.x, dial_inner.y, dial_inner.width, 1),
            buf,
            span,
            needle_col,
            status,
            reconnecting,
            tuner.tick_count,
            animations,
            theme,
        );
        if dial_inner.height >= 2 {
            let trail_cols = needle_trail_in_span(span, tuner, animations);
            let rail_vis = if active_vis == ActiveVisualiser::MagicEye {
                ActiveVisualiser::Off
            } else {
                active_vis
            };
            render_glass_interior(
                Rect::new(dial_inner.x, dial_inner.y + 1, dial_inner.width, 1),
                buf,
                status,
                meter,
                tuner,
                rail_vis,
                needle_col,
                &trail_cols,
                reconnecting,
                animations,
                theme,
            );
        }
        if dial_inner.height >= 3 {
            render_glass_chrome_row(
                Rect::new(
                    dial_inner.x,
                    dial_inner.y + dial_inner.height - 1,
                    dial_inner.width,
                    1,
                ),
                buf,
                span,
                needle_col,
                status,
                vis_mode,
                active_vis,
                theme,
            );
        }
        if animations {
            apply_crt_raster(dial_inner, buf, tuner.tick_count, theme);
        }
    }

    let eye_block = Block::default()
        .borders(Borders::ALL)
        .border_type(theme.bezel_border_type)
        .border_style(theme.bezel_border)
        .style(theme.screen)
        .title(Span::styled(" TUNING EYE ", theme.eyebrow));
    let eye_inner = eye_block.inner(chunks[1]);
    eye_block.render(chunks[1], buf);

    if eye_inner.height >= 1 && eye_inner.width >= 6 {
        render_magic_eye(
            Rect::new(eye_inner.x, eye_inner.y, eye_inner.width, 1),
            buf,
            status,
            tuner,
            active_vis != ActiveVisualiser::Off,
            reconnecting,
            animations,
            theme,
        );
        if eye_inner.height >= 2 {
            let readout = nixie.inline_text();
            let line = Line::from(Span::styled(readout, theme.nixie_lit));
            Paragraph::new(line)
                .alignment(ratatui::layout::Alignment::Center)
                .render(Rect::new(eye_inner.x, eye_inner.y + 1, eye_inner.width, 1), buf);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_tiny_bezel(
    area: Rect,
    buf: &mut Buffer,
    status: &PlayerStatus,
    tuner: &TunerState,
    nixie: NixieReadout,
    rec_label: Option<&str>,
    reconnecting: bool,
    animations: bool,
    theme: &Theme,
) {
    if area.height == 0 || area.width < 16 {
        return;
    }
    for x in area.x..area.right() {
        buf[(x, area.y)].set_char(' ').set_style(theme.screen);
    }

    let (lamp_txt, lamp_style) = if rec_label.is_some() {
        ("● REC", theme.rec_badge)
    } else {
        lamp_badge(status, reconnecting, theme)
    };
    let vol_txt = nixie.inline_text();
    let right_len = lamp_txt.chars().count() + vol_txt.chars().count() + 3;
    let eye_w = if area.width > right_len as u16 + 22 { 10 } else { 0 };
    let dial_w = area
        .width
        .saturating_sub(right_len as u16 + eye_w + 1);

    if dial_w >= 8 {
        let needle_col = needle_column_in_span((1, dial_w.saturating_sub(2)), tuner);
        for c in 0..dial_w {
            let x = area.x + c;
            let (ch, style) = if Some(c) == needle_col {
                ('▼', theme.dial_needle)
            } else if c % 4 == 0 {
                ('┼', theme.dial_major)
            } else {
                ('─', theme.dial_tick)
            };
            buf[(x, area.y)].set_char(ch).set_style(style);
        }
    }

    if eye_w > 0 {
        render_magic_eye(
            Rect::new(area.x + dial_w + 1, area.y, eye_w, 1),
            buf,
            status,
            tuner,
            true,
            reconnecting,
            animations,
            theme,
        );
    }

    let right_x = area.right().saturating_sub(right_len as u16);
    let line = Line::from(vec![
        Span::styled(lamp_txt, lamp_style),
        Span::styled("  ", theme.screen),
        Span::styled(vol_txt, theme.nixie_lit),
    ]);
    Paragraph::new(line).render(Rect::new(right_x, area.y, right_len as u16, 1), buf);
}

#[allow(clippy::too_many_arguments)]
fn render_frequency_ruler(
    area: Rect,
    buf: &mut Buffer,
    span: (u16, u16),
    needle_col: Option<u16>,
    status: &PlayerStatus,
    reconnecting: bool,
    tick: u64,
    animations: bool,
    theme: &Theme,
) {
    let (lamp_txt, mut lamp_style) = lamp_badge(status, reconnecting, theme);
    if animations && status.state == PlayerState::Playing && (tick % 47 == 0) {
        lamp_style = theme.dial_peak;
    }
    let lamp_w = lamp_txt.chars().count() as u16 + 2;

    // Clear row first
    for x in area.x..area.right() {
        buf[(x, area.y)].set_char(' ').set_style(theme.screen);
    }

    // Left FM band badge in clean gutter
    if span.0 >= 4 {
        stamp_text(area.x + 1, area.y, "FM", theme.eyebrow, buf, area.right());
    }

    // Draw clean ticks strictly inside the active frequency span
    let span_len = span.1.saturating_sub(span.0);
    for c in span.0..=span.1 {
        let rel = c - span.0;
        let x = area.x + c;
        let (ch, style) = if Some(c) == needle_col {
            ('▼', theme.dial_needle)
        } else if rel % 6 == 0 {
            ('┴', theme.dial_major)
        } else if rel % 2 == 0 {
            ('·', theme.dial_tick)
        } else {
            (' ', theme.screen)
        };
        buf[(x, area.y)].set_char(ch).set_style(style);
    }

    // Stamp frequency numbers with 1-cell breathing room so ticks never crowd digits.
    let marks = ["88", "92", "96", "100", "104", "108"];
    if span_len >= 28 {
        let usable = span_len.saturating_sub(3);
        for (idx, label) in marks.iter().enumerate() {
            let pos = span.0 + (idx as u16 * usable) / 5;
            let padded = format!(" {label} ");
            for (k, ch) in padded.chars().enumerate() {
                let cx = pos.saturating_sub(1) + k as u16;
                if cx >= span.0 && cx <= span.1 && Some(cx) != needle_col {
                    let style = if ch == ' ' {
                        theme.screen
                    } else {
                        theme.dial_major
                    };
                    buf[(area.x + cx, area.y)].set_char(ch).set_style(style);
                }
            }
        }
    }

    let lx = area.right().saturating_sub(lamp_w);
    Paragraph::new(Line::from(Span::styled(lamp_txt, lamp_style)))
        .alignment(ratatui::layout::Alignment::Right)
        .render(Rect::new(lx, area.y, lamp_w, 1), buf);
}

#[allow(clippy::too_many_arguments)]
fn render_glass_interior(
    area: Rect,
    buf: &mut Buffer,
    status: &PlayerStatus,
    meter: &MeterSnapshot,
    tuner: &TunerState,
    active_vis: ActiveVisualiser,
    needle_col: Option<u16>,
    trail_cols: &[u16],
    reconnecting: bool,
    animations: bool,
    theme: &Theme,
) {
    let is_tuning = status.state == PlayerState::Buffering || reconnecting;

    if is_tuning && animations {
        render_crt_static(area, buf, tuner.tick_count, theme);
    } else if status.state == PlayerState::Playing || status.state == PlayerState::Paused {
        match active_vis {
            ActiveVisualiser::GlassWave => {
                render_glass_waveform(area, buf, &meter.waveform, needle_col, theme);
            }
            ActiveVisualiser::GlassRms => {
                render_glass_rms(area, buf, &tuner.rms_history, theme);
            }
            ActiveVisualiser::MagicEye => {
                // Fill all trough rows for a luminous full-height EM84 glass tube!
                for r in 0..area.height {
                    render_magic_eye(
                        Rect::new(area.x, area.y + r, area.width, 1),
                        buf,
                        status,
                        tuner,
                        true,
                        reconnecting,
                        animations,
                        theme,
                    );
                }
            }
            ActiveVisualiser::Off => {
                render_quiet_rail(area, buf, theme);
            }
        }
    } else {
        render_quiet_rail(area, buf, theme);
    }

    for &tc in trail_cols {
        if tc < area.width {
            for r in 0..area.height {
                buf[(area.x + tc, area.y + r)]
                    .set_char('│')
                    .set_style(theme.dial_trail);
            }
        }
    }

    if let Some(nc) = needle_col
        && nc < area.width
    {
        for r in 0..area.height {
            buf[(area.x + nc, area.y + r)]
                .set_char('┃')
                .set_style(theme.dial_needle);
        }
    }
}

/// Applies a subtle CRT raster scanline texture and slow-drifting refresh hum
/// bar across the tuner glass without ever degrading text legibility.
fn apply_crt_raster(area: Rect, buf: &mut Buffer, tick: u64, theme: &Theme) {
    let scan_bg = tint_raster_bg(theme.bg, theme.primary, 0.045);
    let sweep_bg = tint_raster_bg(theme.bg, theme.primary, 0.11);
    let sweep_row = if area.height > 0 {
        ((tick / 5) % (area.height as u64 + 8)) as u16
    } else {
        u16::MAX
    };

    for r in 0..area.height {
        let y = area.y + r;
        let is_sweep = r == sweep_row;
        let is_scanline = r % 2 == 1;
        if !is_sweep && !is_scanline {
            continue;
        }
        let target_bg = if is_sweep { sweep_bg } else { scan_bg };
        for c in 0..area.width {
            let cell = &mut buf[(area.x + c, y)];
            if cell.bg == theme.bg {
                cell.set_bg(target_bg);
            }
        }
    }
}

fn tint_raster_bg(base: Color, phosphor: Color, amount: f32) -> Color {
    match (base, phosphor) {
        (Color::Rgb(br, bg, bb), Color::Rgb(pr, pg, pb)) => {
            let mix = |a: u8, b: u8| -> u8 {
                (a as f32 + (b as f32 - a as f32) * amount)
                    .round()
                    .clamp(0.0, 255.0) as u8
            };
            Color::Rgb(mix(br, pr), mix(bg, pg), mix(bb, pb))
        }
        _ => base,
    }
}

fn render_quiet_rail(area: Rect, buf: &mut Buffer, theme: &Theme) {
    let mid_y = area.y + area.height / 2;
    for r in 0..area.height {
        let y = area.y + r;
        for c in 0..area.width {
            let x = area.x + c;
            if y == mid_y {
                let ch = if c % 6 == 0 { '┼' } else { '─' };
                let style = if c % 6 == 0 {
                    theme.dial_major
                } else {
                    theme.dial_tick
                };
                buf[(x, y)].set_char(ch).set_style(style);
            } else {
                buf[(x, y)].set_char(' ').set_style(theme.screen);
            }
        }
    }
}

fn render_crt_static(area: Rect, buf: &mut Buffer, tick: u64, theme: &Theme) {
    for r in 0..area.height {
        let y = area.y + r;
        for c in 0..area.width {
            let hash = (c as u64)
                .wrapping_mul(2654435761)
                .wrapping_add((r as u64).wrapping_mul(40503))
                .wrapping_add(tick.wrapping_mul(1103515245));
            let idx = ((hash >> 16) as usize) % STATIC_CHARS.len();
            let style = if idx >= 3 {
                theme.dial_static
            } else {
                theme.dial_tick
            };
            buf[(area.x + c, y)]
                .set_char(STATIC_CHARS[idx])
                .set_style(style);
        }
    }
}

fn render_glass_waveform(
    area: Rect,
    buf: &mut Buffer,
    waveform: &[f32],
    needle_col: Option<u16>,
    theme: &Theme,
) {
    let width = area.width as usize;
    let height = area.height as usize;
    if width == 0 || height == 0 {
        return;
    }

    let max_amp = waveform
        .iter()
        .map(|s| s.abs())
        .fold(0.0f32, f32::max);
    let is_flat = max_amp < 0.004;
    let gain = if is_flat {
        1.0
    } else {
        (0.92 / max_amp.max(0.08)).min(4.0)
    };

    let levels = height * 8;
    for c in 0..width {
        let sample = if waveform.is_empty() {
            0.0
        } else {
            let idx = (c * waveform.len()) / width;
            (waveform[idx] * gain).clamp(-1.0, 1.0)
        };
        let near_needle = needle_col
            .map(|nc| (c as i32 - nc as i32).abs() <= 6)
            .unwrap_or(false);

        if is_flat {
            for r in 0..height {
                let y = area.y + r as u16;
                let ch = if r == height - 1 { '─' } else { ' ' };
                let style = if r == height - 1 {
                    theme.dial_flat
                } else {
                    theme.screen
                };
                buf[(area.x + c as u16, y)].set_char(ch).set_style(style);
            }
            continue;
        }

        let norm = sample.abs().clamp(0.0, 1.0);
        let filled = norm * levels as f32;
        for r in 0..height {
            let y = area.y + r as u16;
            let row_from_bottom = height - 1 - r;
            let rem = filled - (row_from_bottom * 8) as f32;
            let idx = rem.round().clamp(0.0, 8.0) as usize;
            let is_peak = rem > 0.0 && rem <= 8.0 && norm > 0.72;
            let style = if idx == 0 {
                theme.screen
            } else if is_peak {
                theme.dial_peak
            } else if near_needle {
                theme.dial_needle
            } else {
                theme.dial_wave
            };
            buf[(area.x + c as u16, y)]
                .set_char(BLOCKS[idx])
                .set_style(style);
        }
    }
}

fn render_glass_rms(
    area: Rect,
    buf: &mut Buffer,
    history: &VecDeque<Option<f32>>,
    theme: &Theme,
) {
    let width = area.width as usize;
    let height = area.height as usize;
    if width == 0 || height == 0 {
        return;
    }

    let mut slice: Vec<Option<f32>> = vec![None; width];
    let take = history.len().min(width);
    let start_in_history = history.len().saturating_sub(take);
    let start_in_slice = width.saturating_sub(take);
    for i in 0..take {
        slice[start_in_slice + i] = history[start_in_history + i];
    }

    let mut min_v = f32::MAX;
    let mut max_v = 0.0f32;
    let mut any_live = false;
    for v in slice.iter().flatten() {
        if *v > 0.0 {
            any_live = true;
            min_v = min_v.min(*v);
            max_v = max_v.max(*v);
        }
    }

    for (c, raw) in slice.into_iter().enumerate() {
        let scaled = match raw {
            None => None,
            Some(_) if !any_live || max_v < RMS_SILENCE => Some(0.0),
            Some(v) if v <= 0.0 => Some(0.0),
            Some(v) => {
                let span = (max_v - min_v).max(RMS_WINDOW);
                let base = max_v - span;
                Some(((v - base) / span).clamp(0.0, 1.0))
            }
        };

        for r in 0..height {
            let y = area.y + r as u16;
            let cell = &mut buf[(area.x + c as u16, y)];
            match scaled {
                None => {
                    cell.set_char(' ').set_style(theme.screen);
                }
                Some(v) if v <= 0.0 => {
                    if r == height - 1 {
                        cell.set_char('─').set_style(theme.dial_flat);
                    } else {
                        cell.set_char(' ').set_style(theme.screen);
                    }
                }
                Some(v) => {
                    let filled = v * (height * 8) as f32;
                    let rem = filled - ((height - 1 - r) * 8) as f32;
                    let idx = rem.round().clamp(0.0, 8.0) as usize;
                    let style = if idx == 0 {
                        theme.screen
                    } else if rem > 0.0 && rem <= 8.0 {
                        theme.dial_peak
                    } else {
                        theme.dial_rms
                    };
                    cell.set_char(BLOCKS[idx]).set_style(style);
                }
            }
        }
    }
}

/// Classic EM84 Magic Eye tuning tube: two glowing phosphor ribbons closing
/// toward the center as signal strength rises.
#[allow(clippy::too_many_arguments)]
pub fn render_magic_eye(
    area: Rect,
    buf: &mut Buffer,
    status: &PlayerStatus,
    tuner: &TunerState,
    enabled: bool,
    reconnecting: bool,
    animations: bool,
    theme: &Theme,
) {
    if area.width < 4 || area.height == 0 {
        return;
    }

    let y = area.y;
    buf[(area.x, y)].set_char('▐').set_style(theme.dial_major);
    buf[(area.right() - 1, y)]
        .set_char('▌')
        .set_style(theme.dial_major);

    let inner_w = area.width.saturating_sub(2) as usize;
    if inner_w == 0 {
        return;
    }

    let is_tuning = status.state == PlayerState::Buffering || reconnecting;
    if is_tuning && animations {
        render_crt_static(
            Rect::new(area.x + 1, y, inner_w as u16, 1),
            buf,
            tuner.tick_count,
            theme,
        );
        return;
    }

    let level = if !enabled || !status.is_active() {
        0.0
    } else {
        tuner.eye_level.clamp(0.0, 1.0)
    };

    let half = inner_w as f32 / 2.0;
    let lit_each = (level * half).round() as usize;

    for i in 0..inner_w {
        let dist_from_edge = i.min(inner_w - 1 - i);
        let x = area.x + 1 + i as u16;
        if dist_from_edge < lit_each {
            let is_tip = dist_from_edge + 1 == lit_each && level > 0.65;
            let style = if is_tip {
                theme.dial_peak
            } else {
                theme.eye_lit
            };
            buf[(x, y)].set_char('▓').set_style(style);
        } else {
            buf[(x, y)].set_char('░').set_style(theme.eye_gap);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_glass_chrome_row(
    area: Rect,
    buf: &mut Buffer,
    span: (u16, u16),
    needle_col: Option<u16>,
    status: &PlayerStatus,
    vis_mode: VisualiserMode,
    active_vis: ActiveVisualiser,
    theme: &Theme,
) {
    for c in 0..area.width {
        let x = area.x + c;
        let in_span = c >= span.0 && c <= span.1;
        let (ch, style) = if Some(c) == needle_col {
            ('▲', theme.dial_needle)
        } else if in_span && (c - span.0) % 6 == 0 {
            ('┬', theme.dial_major)
        } else {
            ('─', theme.dial_tick)
        };
        buf[(x, area.y)].set_char(ch).set_style(style);
    }

    let mut left_parts = vec![status.backend_label.clone()];
    if !status.now_playing.codec.is_empty() {
        left_parts.push(status.now_playing.codec.to_ascii_uppercase());
    }
    if let Some(br) = status.now_playing.bitrate {
        left_parts.push(format!("{br}k"));
    }
    let left_badge = format!(" {} ", left_parts.join(" · "));
    stamp_text(area.x + 1, area.y, &left_badge, theme.eyebrow, buf, area.right());

    let mode_badge = if vis_mode == VisualiserMode::Auto {
        format!(" AUTO:{} ", active_vis.badge())
    } else {
        format!(" {} ", active_vis.badge())
    };
    let rx = area
        .right()
        .saturating_sub(mode_badge.chars().count() as u16 + 1);
    stamp_text(rx, area.y, &mode_badge, theme.eyebrow, buf, area.right());
}

fn stamp_text(x: u16, y: u16, text: &str, style: Style, buf: &mut Buffer, max_right: u16) {
    for (i, ch) in text.chars().enumerate() {
        let cx = x + i as u16;
        if cx < max_right && y < buf.area.bottom() {
            buf[(cx, y)].set_char(ch).set_style(style);
        }
    }
}

fn needle_column_in_span(span: (u16, u16), tuner: &TunerState) -> Option<u16> {
    if span.1 <= span.0 || tuner.target_pos.is_none() {
        return None;
    }
    let pos = tuner.needle_pos.clamp(0.0, 1.0);
    let col = (span.0 as f32 + pos * (span.1 - span.0) as f32).round() as u16;
    Some(col.clamp(span.0, span.1))
}

fn needle_trail_in_span(span: (u16, u16), tuner: &TunerState, animations: bool) -> Vec<u16> {
    if !animations || span.1 <= span.0 + 2 || tuner.target_pos.is_none() {
        return Vec::new();
    }
    let vel = tuner.needle_vel;
    if vel.abs() < 0.08 {
        return Vec::new();
    }
    let Some(cur) = needle_column_in_span(span, tuner) else {
        return Vec::new();
    };
    let dir: i32 = if vel > 0.0 { -1 } else { 1 };
    let len = if vel.abs() > 0.8 { 3 } else { 2 };
    let mut out = Vec::new();
    for step in 1..=len {
        let c = cur as i32 + dir * step;
        if c >= span.0 as i32 && c <= span.1 as i32 {
            out.push(c as u16);
        }
    }
    out
}

fn lamp_badge(status: &PlayerStatus, reconnecting: bool, theme: &Theme) -> (&'static str, Style) {
    if reconnecting || status.state == PlayerState::Buffering {
        ("◌ TUNING", theme.lamp_tuning)
    } else if status.state == PlayerState::Playing {
        ("◉ ON AIR", theme.lamp_live)
    } else if status.state == PlayerState::Paused {
        ("‖ PAUSED", theme.lamp_tuning)
    } else if status.state == PlayerState::Error {
        ("△ FAULT", theme.np_error)
    } else {
        ("○ OFF AIR", theme.lamp_off)
    }
}
