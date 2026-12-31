pub mod parser;

use std::fs;
use std::path::{Path, PathBuf};

use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::BorderType;
use serde::Serialize;

use crate::library::config::{config_dir, expand_tilde};
use crate::theme::parser::{Declarations, Stylesheet, TcssError};

pub const THEMES_ENV_VAR: &str = "RATTIO_THEMES_DIR";

pub const RECEIVER_TCSS: &str = include_str!("builtin/receiver.tcss");
pub const SHORTWAVE_TCSS: &str = include_str!("builtin/shortwave.tcss");

#[derive(Debug, Clone, Serialize)]
pub struct ThemeInfo {
    pub name: String,
    pub group: String,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<PathBuf>,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct Theme {
    pub name: String,
    pub description: String,
    pub raw_tcss: String,

    pub bg: Color,
    pub surface: Color,
    pub panel: Color,
    pub fg: Color,
    pub muted: Color,
    pub primary: Color,
    pub secondary: Color,
    pub accent: Color,
    pub peak: Color,
    pub error: Color,

    pub bezel_border_type: BorderType,
    pub modal_border_type: BorderType,

    pub screen: Style,
    pub bezel_border: Style,
    pub modal_bg: Style,
    pub modal_border: Style,
    pub eyebrow: Style,
    pub divider: Style,
    pub wordmark: Style,
    pub lamp_off: Style,
    pub lamp_live: Style,
    pub lamp_tuning: Style,
    pub rec_badge: Style,
    pub sleep_badge: Style,

    pub dial_tick: Style,
    pub dial_major: Style,
    pub dial_needle: Style,
    pub dial_trail: Style,
    pub dial_wave: Style,
    pub dial_rms: Style,
    pub dial_peak: Style,
    pub dial_flat: Style,
    pub dial_static: Style,

    pub eye_lit: Style,
    pub eye_gap: Style,

    pub nixie_lit: Style,
    pub nixie_ghost: Style,

    pub row_normal: Style,
    pub row_cursor: Style,
    pub row_playing: Style,
    pub row_favorite: Style,

    pub np_title: Style,
    pub np_station: Style,
    pub np_detail: Style,
    pub np_tags: Style,
    pub np_error: Style,

    pub control_bar: Style,
    pub transport_idle: Style,
    pub transport_live: Style,
    pub transport_paused: Style,
    pub transport_error: Style,
    pub volume: Style,
}

impl Theme {
    pub fn from_tcss(
        name: impl Into<String>,
        description: impl Into<String>,
        source: &str,
    ) -> Result<Self, TcssError> {
        let sheet = Stylesheet::parse(source)?;

        let bg = sheet
            .resolve_var_color("background")
            .or_else(|| sheet.resolve_style(&["Screen"]).background)
            .unwrap_or(Color::Rgb(0, 0, 0));
        let surface = sheet
            .resolve_var_color("surface")
            .or_else(|| sheet.resolve_style(&["Modal"]).background)
            .unwrap_or(bg);
        let panel = sheet
            .resolve_var_color("panel")
            .unwrap_or(Color::Rgb(46, 22, 6));
        let fg = sheet
            .resolve_var_color("foreground")
            .or_else(|| sheet.resolve_style(&["Screen"]).color)
            .unwrap_or(Color::Rgb(255, 179, 71));
        let muted = sheet
            .resolve_var_color("muted")
            .or_else(|| sheet.resolve_var_color("text-muted"))
            .unwrap_or(Color::Rgb(110, 59, 20));
        let primary = sheet
            .resolve_var_color("primary")
            .unwrap_or(Color::Rgb(255, 122, 0));
        let secondary = sheet
            .resolve_var_color("secondary")
            .unwrap_or(Color::Rgb(158, 74, 8));
        let accent = sheet.resolve_var_color("accent").unwrap_or(primary);
        let peak = sheet.resolve_var_color("peak").unwrap_or(fg);
        let error = sheet
            .resolve_var_color("error")
            .unwrap_or(Color::Rgb(255, 42, 0));

        let style_of = |sels: &[&str], def_fg: Color, def_bg: Option<Color>, def_mod: Modifier| {
            let d = sheet.resolve_style(sels);
            decls_to_style(&d, def_fg, def_bg, def_mod)
        };

        let bezel_decls = sheet.resolve_style(&["TunerBezel"]);
        let modal_decls = sheet.resolve_style(&["Modal"]);

        Ok(Self {
            name: name.into(),
            description: description.into(),
            raw_tcss: source.to_string(),
            bg,
            surface,
            panel,
            fg,
            muted,
            primary,
            secondary,
            accent,
            peak,
            error,
            bezel_border_type: bezel_decls.border_type.unwrap_or(BorderType::Double),
            modal_border_type: modal_decls.border_type.unwrap_or(BorderType::Rounded),
            screen: style_of(&["Screen"], fg, Some(bg), Modifier::empty()),
            bezel_border: Style::default()
                .fg(bezel_decls.border_color.unwrap_or(primary))
                .bg(bezel_decls.background.unwrap_or(bg)),
            modal_bg: Style::default()
                .fg(modal_decls.color.unwrap_or(fg))
                .bg(modal_decls.background.unwrap_or(surface)),
            modal_border: Style::default()
                .fg(modal_decls.border_color.unwrap_or(primary))
                .bg(modal_decls.background.unwrap_or(surface)),
            eyebrow: style_of(&[".eyebrow"], secondary, Some(bg), Modifier::BOLD),
            divider: style_of(&[".divider"], panel, Some(bg), Modifier::empty()),
            wordmark: style_of(&["TopBar #wordmark"], primary, Some(bg), Modifier::BOLD),
            lamp_off: style_of(&["TopBar #lamp"], muted, Some(bg), Modifier::empty()),
            lamp_live: style_of(
                &["TopBar #lamp", "TopBar #lamp.live"],
                accent,
                Some(bg),
                Modifier::BOLD,
            ),
            lamp_tuning: style_of(
                &["TopBar #lamp", "TopBar #lamp.tuning"],
                primary,
                Some(bg),
                Modifier::BOLD,
            ),
            rec_badge: style_of(&["TopBar #rec"], error, Some(bg), Modifier::BOLD),
            sleep_badge: style_of(&["TopBar #sleep"], primary, Some(bg), Modifier::empty()),
            dial_tick: style_of(&["Dial > .dial--tick"], panel, Some(bg), Modifier::empty()),
            dial_major: style_of(
                &["Dial > .dial--major"],
                secondary,
                Some(bg),
                Modifier::empty(),
            ),
            dial_needle: style_of(&["Dial > .dial--needle"], accent, Some(bg), Modifier::BOLD),
            dial_trail: style_of(
                &["Dial > .dial--trail"],
                secondary,
                Some(bg),
                Modifier::empty(),
            ),
            dial_wave: style_of(&["Dial > .dial--wave"], primary, Some(bg), Modifier::empty()),
            dial_rms: style_of(&["Dial > .dial--rms"], primary, Some(bg), Modifier::empty()),
            dial_peak: style_of(&["Dial > .dial--peak"], peak, Some(bg), Modifier::BOLD),
            dial_flat: style_of(&["Dial > .dial--flat"], panel, Some(bg), Modifier::empty()),
            dial_static: style_of(
                &["Dial > .dial--static"],
                secondary,
                Some(bg),
                Modifier::empty(),
            ),
            eye_lit: style_of(&["MagicEye > .eye--lit"], accent, Some(bg), Modifier::BOLD),
            eye_gap: style_of(&["MagicEye > .eye--gap"], panel, Some(bg), Modifier::empty()),
            nixie_lit: style_of(&["Nixie > .nixie--lit"], accent, Some(bg), Modifier::BOLD),
            nixie_ghost: style_of(&["Nixie > .nixie--ghost"], panel, Some(bg), Modifier::empty()),
            row_normal: style_of(&["StationList > .row--normal"], fg, Some(bg), Modifier::empty()),
            row_cursor: style_of(
                &["StationList > .row--cursor"],
                bg,
                Some(primary),
                Modifier::BOLD,
            ),
            row_playing: style_of(
                &["StationList > .row--playing"],
                peak,
                Some(bg),
                Modifier::BOLD,
            ),
            row_favorite: style_of(
                &["StationList > .row--favorite"],
                accent,
                Some(bg),
                Modifier::empty(),
            ),
            np_title: style_of(&["NowPlaying #np-title"], peak, Some(bg), Modifier::BOLD),
            np_station: style_of(&["NowPlaying #np-station"], primary, Some(bg), Modifier::BOLD),
            np_detail: style_of(&["NowPlaying #np-detail"], muted, Some(bg), Modifier::empty()),
            np_tags: style_of(&["NowPlaying #np-tags"], secondary, Some(bg), Modifier::empty()),
            np_error: style_of(&["NowPlaying #np-error"], error, Some(bg), Modifier::BOLD),
            control_bar: style_of(&["ControlBar"], muted, Some(bg), Modifier::empty()),
            transport_idle: style_of(
                &["ControlBar #transport"],
                muted,
                Some(bg),
                Modifier::empty(),
            ),
            transport_live: style_of(
                &["ControlBar #transport", "ControlBar #transport.live"],
                accent,
                Some(bg),
                Modifier::BOLD,
            ),
            transport_paused: style_of(
                &["ControlBar #transport", "ControlBar #transport.paused"],
                primary,
                Some(bg),
                Modifier::empty(),
            ),
            transport_error: style_of(
                &["ControlBar #transport", "ControlBar #transport.error"],
                error,
                Some(bg),
                Modifier::BOLD,
            ),
            volume: style_of(&["ControlBar #volume"], primary, Some(bg), Modifier::empty()),
        })
    }

    pub fn receiver() -> Self {
        Self::from_tcss(
            "receiver",
            "True CRT black with glowing amber/Nixie orange phosphor",
            RECEIVER_TCSS,
        )
        .expect("built-in receiver.tcss must parse")
    }

    pub fn shortwave() -> Self {
        Self::from_tcss(
            "shortwave",
            "True CRT black with classic P31 phosphor green shortwave dial",
            SHORTWAVE_TCSS,
        )
        .expect("built-in shortwave.tcss must parse")
    }
}

fn decls_to_style(
    d: &Declarations,
    default_fg: Color,
    default_bg: Option<Color>,
    default_mod: Modifier,
) -> Style {
    let mut style = Style::default().fg(d.color.unwrap_or(default_fg));
    if let Some(bg) = d.background.or(default_bg) {
        style = style.bg(bg);
    }
    let mods = d.modifiers.unwrap_or(default_mod);
    if !mods.is_empty() {
        style = style.add_modifier(mods);
    }
    style
}

pub fn default_themes_dir() -> PathBuf {
    if let Ok(override_dir) = std::env::var(THEMES_ENV_VAR)
        && !override_dir.trim().is_empty()
    {
        return expand_tilde(&override_dir);
    }
    config_dir().join("themes")
}

#[derive(Debug, Clone)]
pub struct ThemeEntry {
    pub info: ThemeInfo,
    pub theme: Theme,
}

#[derive(Debug, Clone)]
pub struct ThemeRegistry {
    entries: Vec<ThemeEntry>,
    warnings: Vec<String>,
}

impl ThemeRegistry {
    pub fn load(dir: Option<&Path>) -> Self {
        let dir = dir
            .map(Path::to_path_buf)
            .unwrap_or_else(default_themes_dir);
        let mut entries: Vec<ThemeEntry> = Vec::new();
        let mut warnings: Vec<String> = Vec::new();

        // 1. Custom user themes from ~/.config/rattio/themes/*.tcss
        if dir.is_dir() {
            match fs::read_dir(&dir) {
                Ok(rd) => {
                    let mut paths: Vec<PathBuf> = rd
                        .filter_map(|e| e.ok().map(|de| de.path()))
                        .filter(|p| {
                            p.is_file()
                                && p.extension()
                                    .and_then(|e| e.to_str())
                                    .is_some_and(|e| e.eq_ignore_ascii_case("tcss"))
                        })
                        .collect();
                    paths.sort_by_key(|p| {
                        p.file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("")
                            .to_ascii_lowercase()
                    });

                    for path in paths {
                        let name = path
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        if name.is_empty() {
                            continue;
                        }
                        match fs::read_to_string(&path)
                            .map_err(|e| e.to_string())
                            .and_then(|raw| {
                                Theme::from_tcss(&name, "Custom TCSS theme", &raw)
                                    .map_err(|e| e.to_string())
                            }) {
                            Ok(theme) => entries.push(ThemeEntry {
                                info: ThemeInfo {
                                    name: name.clone(),
                                    group: "custom".into(),
                                    description: "Custom TCSS theme".into(),
                                    source: Some(path),
                                },
                                theme,
                            }),
                            Err(err) => warnings.push(format!("{}: {err}", path.display())),
                        }
                    }
                }
                Err(err) => warnings.push(format!("could not read {}: {err}", dir.display())),
            }
        }

        // 2. Shipped first-class radio themes (unless shadowed by custom file)
        for built_in in [Theme::receiver(), Theme::shortwave()] {
            if !entries
                .iter()
                .any(|e| e.info.name.eq_ignore_ascii_case(&built_in.name))
            {
                entries.push(ThemeEntry {
                    info: ThemeInfo {
                        name: built_in.name.clone(),
                        group: "builtin".into(),
                        description: built_in.description.clone(),
                        source: None,
                    },
                    theme: built_in,
                });
            }
        }

        Self { entries, warnings }
    }

    pub fn entries(&self) -> &[ThemeEntry] {
        &self.entries
    }

    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    pub fn get(&self, name: &str) -> Option<&ThemeEntry> {
        let wanted = name.trim();
        self.entries
            .iter()
            .find(|e| e.info.name.eq_ignore_ascii_case(wanted))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_themes_parse_with_crt_black_backgrounds() {
        let receiver = Theme::receiver();
        assert_eq!(receiver.bg, Color::Rgb(0, 0, 0));
        assert_eq!(receiver.primary, Color::Rgb(255, 122, 0));
        assert_eq!(receiver.bezel_border_type, BorderType::Double);

        let shortwave = Theme::shortwave();
        assert_eq!(shortwave.bg, Color::Rgb(0, 0, 0));
        assert_eq!(shortwave.primary, Color::Rgb(57, 230, 107));
    }

    #[test]
    fn custom_tcss_overrides_builtin_name() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("receiver.tcss"),
            "$background: #010203;\n$primary: #112233;\nScreen { background: $background; }\n",
        )
        .unwrap();

        let reg = ThemeRegistry::load(Some(dir.path()));
        let entry = reg.get("receiver").unwrap();
        assert_eq!(entry.info.group, "custom");
        assert_eq!(entry.theme.bg, Color::Rgb(1, 2, 3));
        assert!(reg.get("shortwave").is_some());
    }
}
