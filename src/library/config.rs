use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use thiserror::Error;

pub const CONFIG_ENV_VAR: &str = "RATTIO_CONFIG_FILE";
pub const DEFAULT_THEME: &str = "receiver";

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("could not read config file {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid config in {path}: {message}")]
    Invalid { path: PathBuf, message: String },
    #[error("could not save config file {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum KeymapKind {
    #[default]
    Standard,
    Vim,
}

impl KeymapKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Vim => "vim",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum BackendKind {
    #[default]
    Native,
    Mpv,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum VisualiserMode {
    #[default]
    Auto,
    GlassWave,
    GlassRms,
    MagicEye,
    Off,
}

impl<'de> Deserialize<'de> for VisualiserMode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct Visitor;

        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = VisualiserMode;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a visualiser mode string ('auto', 'glass-wave', 'glass-rms', 'magic-eye', 'off') or a boolean")
            }

            fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
                Ok(if value {
                    VisualiserMode::Auto
                } else {
                    VisualiserMode::Off
                })
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                match value.trim().to_ascii_lowercase().as_str() {
                    "auto" | "true" | "on" => Ok(VisualiserMode::Auto),
                    "glass-wave" | "wave" => Ok(VisualiserMode::GlassWave),
                    "glass-rms" | "rms" => Ok(VisualiserMode::GlassRms),
                    "magic-eye" | "eye" => Ok(VisualiserMode::MagicEye),
                    "off" | "false" | "none" => Ok(VisualiserMode::Off),
                    other => Err(E::unknown_variant(
                        other,
                        &["auto", "glass-wave", "glass-rms", "magic-eye", "off"],
                    )),
                }
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

impl VisualiserMode {
    pub fn cycle(self, supports_waveform: bool) -> Self {
        match self {
            Self::Auto => {
                if supports_waveform {
                    Self::GlassWave
                } else {
                    Self::GlassRms
                }
            }
            Self::GlassWave => Self::GlassRms,
            Self::GlassRms => Self::MagicEye,
            Self::MagicEye => Self::Off,
            Self::Off => Self::Auto,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "AUTO",
            Self::GlassWave => "WAVE",
            Self::GlassRms => "RMS",
            Self::MagicEye => "EYE",
            Self::Off => "OFF",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub theme: String,
    pub keymap: KeymapKind,
    pub backend: BackendKind,
    pub volume: u8,
    pub visualiser: VisualiserMode,
    pub animations: bool,
    pub history: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            theme: DEFAULT_THEME.to_string(),
            keymap: KeymapKind::Standard,
            backend: BackendKind::Native,
            volume: 80,
            visualiser: VisualiserMode::Auto,
            animations: true,
            history: true,
        }
    }
}

impl Config {
    pub fn default_path() -> PathBuf {
        if let Ok(override_path) = std::env::var(CONFIG_ENV_VAR)
            && !override_path.trim().is_empty()
        {
            return expand_tilde(&override_path);
        }
        config_dir().join("config.toml")
    }

    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let raw = match fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => {
                return Err(ConfigError::Read {
                    path: path.to_path_buf(),
                    source: e,
                });
            }
        };

        let cfg: Config = toml::from_str(&raw).map_err(|e| ConfigError::Invalid {
            path: path.to_path_buf(),
            message: e.to_string(),
        })?;

        if cfg.volume > 100 {
            return Err(ConfigError::Invalid {
                path: path.to_path_buf(),
                message: "volume must be between 0 and 100".to_string(),
            });
        }
        if cfg.theme.trim().is_empty() {
            return Err(ConfigError::Invalid {
                path: path.to_path_buf(),
                message: "theme cannot be empty".to_string(),
            });
        }
        Ok(cfg)
    }

    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent).map_err(|e| ConfigError::Write {
            path: path.to_path_buf(),
            source: e,
        })?;

        let serialized = toml::to_string_pretty(self).map_err(|e| ConfigError::Invalid {
            path: path.to_path_buf(),
            message: e.to_string(),
        })?;

        let mut tmp = NamedTempFile::new_in(parent).map_err(|e| ConfigError::Write {
            path: path.to_path_buf(),
            source: e,
        })?;
        tmp.write_all(serialized.as_bytes())
            .and_then(|()| tmp.flush())
            .and_then(|()| tmp.as_file().sync_all())
            .map_err(|e| ConfigError::Write {
                path: path.to_path_buf(),
                source: e,
            })?;
        tmp.persist(path).map_err(|e| ConfigError::Write {
            path: path.to_path_buf(),
            source: e.error,
        })?;
        Ok(())
    }
}

pub fn config_dir() -> PathBuf {
    if let Some(dirs) = ProjectDirs::from("", "", "rattio") {
        dirs.config_dir().to_path_buf()
    } else if let Ok(home) = std::env::var("HOME") {
        PathBuf::from(home).join(".config").join("rattio")
    } else {
        PathBuf::from(".rattio")
    }
}

pub fn expand_tilde(input: &str) -> PathBuf {
    if let Some(rest) = input.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_config_returns_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg, Config::default());
        assert_eq!(cfg.theme, "receiver");
        assert_eq!(cfg.backend, BackendKind::Native);
        assert_eq!(cfg.visualiser, VisualiserMode::Auto);
    }

    #[test]
    fn config_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let cfg = Config {
            theme: "shortwave".into(),
            keymap: KeymapKind::Vim,
            backend: BackendKind::Mpv,
            volume: 65,
            visualiser: VisualiserMode::MagicEye,
            animations: false,
            history: false,
        };
        cfg.save(&path).unwrap();
        let loaded = Config::load(&path).unwrap();
        assert_eq!(loaded, cfg);
    }

    #[test]
    fn invalid_volume_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "volume = 150\n").unwrap();
        assert!(Config::load(&path).is_err());
    }

    #[test]
    fn loads_pyode_boolean_visualiser_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(
            &path,
            "keymap = \"vim\"\nvolume = 80\nvisualiser = true\nhistory = true\ntheme = \"shortwave\"\n",
        )
        .unwrap();
        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.keymap, KeymapKind::Vim);
        assert_eq!(cfg.theme, "shortwave");
        assert_eq!(cfg.visualiser, VisualiserMode::Auto);
        assert_eq!(cfg.backend, BackendKind::Native);
    }
}
