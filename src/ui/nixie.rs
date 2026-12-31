use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};

use crate::theme::Theme;

/// High-contrast 3x3 half-block Nixie tube digits — crisp and unmistakable in
/// any monospace font (unlike box-drawing where `8` and `0` can blur together).
const DIGITS: [[&str; 3]; 10] = [
    ["█▀█", "█ █", "█▄█"], // 0
    [" ▀█", "  █", " ▄█"], // 1
    ["▀▀█", " ▄▀", "█▄▄"], // 2
    ["▀▀█", " ▀█", "▄▄█"], // 3
    ["█ █", "▀▀█", "  █"], // 4
    ["█▀▀", "▀▀█", "▄▄█"], // 5
    ["█▀▀", "█▀█", "█▄█"], // 6
    ["▀▀█", "  █", "  █"], // 7
    ["█▀█", "█▀█", "█▄█"], // 8
    ["█▀█", "▀▀█", "▄▄█"], // 9
];

const DASH: [&str; 3] = ["   ", "───", "   "];
const GHOST: [&str; 3] = ["· ·", " · ", "· ·"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NixieReadout {
    Volume(u8),
    Muted,
    Channel(usize),
    Sleep(u16),
}

impl NixieReadout {
    pub fn label(self) -> &'static str {
        match self {
            Self::Volume(_) => "VOL",
            Self::Muted => "MUTE",
            Self::Channel(_) => "CH",
            Self::Sleep(_) => "SLP",
        }
    }

    pub fn inline_text(self) -> String {
        match self {
            Self::Volume(v) => format!("VOL {:02}", v.min(99)),
            Self::Muted => "MUTE --".into(),
            Self::Channel(ch) => format!("CH {:02}", ch.clamp(1, 99)),
            Self::Sleep(m) => format!("SLP {:02}", m.min(99)),
        }
    }

    fn two_digits(self) -> (Option<usize>, Option<usize>) {
        match self {
            Self::Muted => (None, None),
            Self::Volume(v) => {
                let clamped = v.min(99) as usize;
                (Some(clamped / 10), Some(clamped % 10))
            }
            Self::Channel(ch) => {
                let clamped = ch.clamp(1, 99);
                (Some(clamped / 10), Some(clamped % 10))
            }
            Self::Sleep(m) => {
                let clamped = m.min(99) as usize;
                (Some(clamped / 10), Some(clamped % 10))
            }
        }
    }
}

/// Renders a 2-tube Nixie display (needs at least 7 cols x 3 rows) with subtle
/// unlit cathode dot ghosting and organic warm filament micro-flicker.
pub fn render_nixie(
    area: Rect,
    buf: &mut Buffer,
    readout: NixieReadout,
    pulse: f32,
    tick: u64,
    animations: bool,
    theme: &Theme,
) {
    if area.width < 7 || area.height < 3 {
        return;
    }

    let (d0, d1) = readout.two_digits();
    let g0 = d0.map(|d| DIGITS[d]).unwrap_or(DASH);
    let g1 = d1.map(|d| DIGITS[d]).unwrap_or(DASH);

    // Subtle organic Nixie tube filament hum/micro-flicker when animated.
    let (lit_0, lit_1) = if pulse > 0.35 {
        (theme.dial_peak, theme.dial_peak)
    } else if animations {
        (
            flicker_style(theme.nixie_lit, theme.primary, tick, 0),
            flicker_style(theme.nixie_lit, theme.primary, tick, 17),
        )
    } else {
        (theme.nixie_lit, theme.nixie_lit)
    };
    let ghost_style = theme.nixie_ghost;

    let start_x = area.x + area.width.saturating_sub(7) / 2;
    let start_y = area.y + area.height.saturating_sub(3) / 2;

    for row in 0..3u16 {
        let y = start_y + row;
        if y >= area.bottom() {
            break;
        }
        draw_tube_row(
            start_x,
            y,
            g0[row as usize],
            GHOST[row as usize],
            lit_0,
            ghost_style,
            buf,
        );
        draw_tube_row(
            start_x + 4,
            y,
            g1[row as usize],
            GHOST[row as usize],
            lit_1,
            ghost_style,
            buf,
        );
    }
}

fn flicker_style(base: Style, warm_alt: Color, tick: u64, phase: u64) -> Style {
    // Low-frequency pseudo-random micro-shimmer (~6% of frames slightly shift hue/intensity).
    let h = tick
        .wrapping_add(phase)
        .wrapping_mul(1103515245)
        .wrapping_add(12345);
    let bucket = (h >> 16) % 32;
    if bucket == 0 {
        base.fg(warm_alt)
    } else {
        base
    }
}

fn draw_tube_row(
    x: u16,
    y: u16,
    glyph: &str,
    ghost: &str,
    lit_style: Style,
    ghost_style: Style,
    buf: &mut Buffer,
) {
    for (col, (lit_ch, ghost_ch)) in glyph.chars().zip(ghost.chars()).enumerate() {
        let cx = x + col as u16;
        if cx >= buf.area.right() || y >= buf.area.bottom() {
            continue;
        }
        let cell = &mut buf[(cx, y)];
        if lit_ch == ' ' {
            cell.set_char(ghost_ch).set_style(ghost_style);
        } else {
            cell.set_char(lit_ch).set_style(lit_style);
        }
    }
}
