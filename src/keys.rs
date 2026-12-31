use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::library::config::KeymapKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    CursorUp,
    CursorDown,
    Play,
    Stop,
    TogglePause,
    Preset(usize),
    MoveUp,
    MoveDown,
    ToggleFavorite,
    FilterFavorites,
    Remove,
    UndoRemove,
    EditLibrary,
    ToggleMute,
    VolumeUp,
    VolumeDown,
    History,
    CopyTitle,
    RecordStream,
    RecordTrack,
    SleepTimer,
    CycleVisualiser,
    OpenThemes,
    ToggleAnimations,
    Search,
    ToggleHelp,
    Quit,
}

pub fn map_key(key: KeyEvent, keymap: KeymapKind) -> Option<Action> {
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        return Some(Action::Quit);
    }

    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    match key.code {
        KeyCode::Up if shift => Some(Action::MoveUp),
        KeyCode::Down if shift => Some(Action::MoveDown),
        KeyCode::Up => Some(Action::CursorUp),
        KeyCode::Down => Some(Action::CursorDown),
        KeyCode::Right | KeyCode::Enter => Some(Action::Play),
        KeyCode::Left => Some(Action::Stop),
        KeyCode::Char(' ') => Some(Action::TogglePause),
        KeyCode::Char('p') => Some(Action::Play),
        KeyCode::Char('s') => Some(Action::Stop),
        KeyCode::Char('k') if keymap == KeymapKind::Vim => Some(Action::CursorUp),
        KeyCode::Char('j') if keymap == KeymapKind::Vim => Some(Action::CursorDown),
        KeyCode::Char('l') if keymap == KeymapKind::Vim => Some(Action::Play),
        KeyCode::Char('h') if keymap == KeymapKind::Vim => Some(Action::Stop),
        KeyCode::Char('K') if keymap == KeymapKind::Vim => Some(Action::MoveUp),
        KeyCode::Char('J') if keymap == KeymapKind::Vim => Some(Action::MoveDown),
        KeyCode::Char(c @ '1'..='9') => Some(Action::Preset((c as u8 - b'1') as usize)),
        KeyCode::Char('f') => Some(Action::ToggleFavorite),
        KeyCode::Char('F') => Some(Action::FilterFavorites),
        KeyCode::Char('d') => Some(Action::Remove),
        KeyCode::Char('u') => Some(Action::UndoRemove),
        KeyCode::Char('e') => Some(Action::EditLibrary),
        KeyCode::Char('m') => Some(Action::ToggleMute),
        KeyCode::Char('+') | KeyCode::Char('=') => Some(Action::VolumeUp),
        KeyCode::Char('-') | KeyCode::Char('_') => Some(Action::VolumeDown),
        KeyCode::Char('t') => Some(Action::History),
        KeyCode::Char('c') => Some(Action::CopyTitle),
        KeyCode::Char('r') => Some(Action::RecordStream),
        KeyCode::Char('R') => Some(Action::RecordTrack),
        KeyCode::Char('z') => Some(Action::SleepTimer),
        KeyCode::Char('v') => Some(Action::CycleVisualiser),
        KeyCode::Char('T') => Some(Action::OpenThemes),
        KeyCode::Char('a') => Some(Action::ToggleAnimations),
        KeyCode::Char('/') => Some(Action::Search),
        KeyCode::Char('?') => Some(Action::ToggleHelp),
        KeyCode::Char('q') => Some(Action::Quit),
        _ => None,
    }
}

pub fn footer_hints(keymap: KeymapKind) -> &'static str {
    match keymap {
        KeymapKind::Standard => "→ play · space pause · / search · t history · T theme · ? help",
        KeymapKind::Vim => "l play · space pause · / search · t history · T theme · ? help",
    }
}

pub fn play_key_hint(keymap: KeymapKind) -> &'static str {
    match keymap {
        KeymapKind::Standard => "→ / p",
        KeymapKind::Vim => "l / p",
    }
}

pub fn help_lines(keymap: KeymapKind) -> Vec<(&'static str, &'static str)> {
    let vim = keymap == KeymapKind::Vim;
    vec![
        (if vim { "↑ / ↓ / k / j" } else { "↑ / ↓" }, "Select previous / next station"),
        (if vim { "→ / Enter / p / l" } else { "→ / Enter / p" }, "Tune & play selected station"),
        ("1 – 9", "Instant preset quick-tune"),
        ("Space", "Pause / resume (or retry failed stream)"),
        (if vim { "← / s / h" } else { "← / s" }, "Stop playback"),
        (if vim { "Shift+↑/↓ / K/J" } else { "Shift+↑ / Shift+↓" }, "Reorder station in library"),
        ("f / F", "Toggle favourite / filter favourites only"),
        ("d / u", "Remove station / undo last removal"),
        ("e", "Edit stations.toml in $VISUAL / $EDITOR"),
        ("/", "Search & browse radio-browser.info (Space auditions)"),
        ("t / c", "Track history / copy current track title"),
        ("r / R", "Record stream (+ .cue) / record this track (native only)"),
        ("z", "Sleep timer (15/30/45/60/90m with 30s fade-out)"),
        ("+ / - / m", "Volume up / down / mute"),
        ("v", "Cycle tuner visualiser (Auto / Wave / RMS / Eye / Off)"),
        ("T", "Open live-preview .tcss theme picker"),
        ("a", "Toggle CRT & dial animations"),
        ("? / Esc", "Open / close this help overlay"),
        ("q / Ctrl+C", "Power off receiver and quit"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_standard_and_vim_keys() {
        let j = KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE);
        assert_eq!(map_key(j, KeymapKind::Standard), None);
        assert_eq!(map_key(j, KeymapKind::Vim), Some(Action::CursorDown));

        let slash = KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE);
        assert_eq!(map_key(slash, KeymapKind::Standard), Some(Action::Search));

        let preset4 = KeyEvent::new(KeyCode::Char('4'), KeyModifiers::NONE);
        assert_eq!(map_key(preset4, KeymapKind::Standard), Some(Action::Preset(3)));
    }
}
