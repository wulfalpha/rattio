use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use thiserror::Error;

use crate::library::config::{config_dir, expand_tilde};

pub const STATIONS_ENV_VAR: &str = "RATTIO_STATIONS_FILE";

#[derive(Debug, Error)]
pub enum LibraryError {
    #[error("could not read stations file {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("could not parse stations file {path}: {message}")]
    Parse { path: PathBuf, message: String },
    #[error("{path} changed on disk and could not be read ({reason}); refusing to overwrite it")]
    Conflict { path: PathBuf, reason: String },
    #[error("could not write stations file {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Station {
    pub name: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stationuuid: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub codec: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitrate: Option<u32>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub country: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub homepage: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub favicon: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub added: String,
    #[serde(default)]
    pub favorite: bool,
}

impl Station {
    /// Identity used for de-duplication: UUID when present, else normalized URL.
    pub fn key(&self) -> String {
        if !self.stationuuid.trim().is_empty() {
            self.stationuuid.trim().to_string()
        } else {
            self.url.trim().trim_end_matches('/').to_string()
        }
    }

    pub fn normalized_codec(&self) -> String {
        let trimmed = self.codec.trim();
        if trimmed.eq_ignore_ascii_case("unknown") || trimmed.is_empty() {
            if self.url.to_ascii_lowercase().contains(".m3u8") {
                return "HLS".to_string();
            }
            return String::new();
        }
        trimmed.to_ascii_uppercase()
    }

    pub fn quality_label(&self) -> String {
        let codec = self.normalized_codec();
        match (codec.is_empty(), self.bitrate.filter(|&b| b > 0)) {
            (false, Some(br)) => format!("{codec} {br}k"),
            (false, None) => codec,
            (true, Some(br)) => format!("{br}k"),
            (true, None) => String::new(),
        }
    }

    fn clean(mut self) -> Option<Self> {
        self.name = self.name.trim().to_string();
        self.url = self.url.trim().to_string();
        if self.name.is_empty() || self.url.is_empty() {
            return None;
        }
        self.stationuuid = self.stationuuid.trim().to_string();
        self.codec = self.normalized_codec();
        if self.bitrate == Some(0) {
            self.bitrate = None;
        }
        self.country = self.country.trim().to_string();
        self.tags = self
            .tags
            .into_iter()
            .flat_map(|t| {
                t.split(',')
                    .map(|part| part.trim().to_string())
                    .collect::<Vec<_>>()
            })
            .filter(|t| !t.is_empty())
            .collect();
        self.homepage = self.homepage.trim().to_string();
        self.favicon = self.favicon.trim().to_string();
        self.added = self.added.trim().to_string();
        Some(self)
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct StationsFile {
    #[serde(default, rename = "station")]
    stations: Vec<Station>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DiskStamp {
    modified: SystemTime,
    len: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ImportReport {
    pub added: usize,
    pub duplicates: usize,
    pub skipped: usize,
}

/// Curated starting stations verified against live decoders. Seeded only when
/// the stations file has never existed.
pub fn seed_stations() -> Vec<Station> {
    let today = utc_today();
    vec![
        Station {
            name: "BBC World Service".into(),
            url: "http://stream.live.vc.bbcmedia.co.uk/bbc_world_service".into(),
            stationuuid: "98adecf7-2683-4408-9be7-02d3f9098eb8".into(),
            codec: "MP3".into(),
            bitrate: Some(56),
            country: "United Kingdom".into(),
            tags: vec!["news".into(), "talk".into()],
            homepage: "https://www.bbc.co.uk/programmes/w172xzjgf6lxp7y".into(),
            favicon: String::new(),
            added: today.clone(),
            favorite: false,
        },
        Station {
            name: "Jazz Radio Blues".into(),
            url: "http://jazzblues.ice.infomaniak.ch/jazzblues-high.mp3".into(),
            stationuuid: "96102c22-0601-11e8-ae97-52543be04c81".into(),
            codec: "MP3".into(),
            bitrate: Some(128),
            country: "France".into(),
            tags: vec!["blues".into(), "jazz".into()],
            homepage: "http://www.jazzradio.fr/radio/webradio/3/blues".into(),
            favicon: String::new(),
            added: today.clone(),
            favorite: true,
        },
        Station {
            name: "Classic Vinyl HD".into(),
            url: "https://icecast.walmradio.com:8443/classic".into(),
            stationuuid: "d1a54d2e-623e-4970-ab11-35f7b56c5ec3".into(),
            codec: "MP3".into(),
            bitrate: Some(320),
            country: "United States".into(),
            tags: vec![
                "big band".into(),
                "classic hits".into(),
                "crooners".into(),
                "oldies".into(),
                "swing".into(),
            ],
            homepage: "https://walmradio.com/classic".into(),
            favicon: String::new(),
            added: today.clone(),
            favorite: false,
        },
        Station {
            name: "SomaFM Groove Salad".into(),
            url: "https://ice2.somafm.com/groovesalad-128-mp3".into(),
            stationuuid: "960cf833-0601-11e8-ae97-52543be04c81".into(),
            codec: "MP3".into(),
            bitrate: Some(128),
            country: "United States".into(),
            tags: vec![
                "ambient".into(),
                "chillout".into(),
                "downtempo".into(),
                "groove".into(),
                "lounge".into(),
            ],
            homepage: "https://somafm.com/groovesalad/".into(),
            favicon: String::new(),
            added: today.clone(),
            favorite: true,
        },
        Station {
            name: "Ambient Sleeping Pill".into(),
            url: "http://radio.stereoscenic.com/asp-h".into(),
            stationuuid: "961fa288-0601-11e8-ae97-52543be04c81".into(),
            codec: "MP3".into(),
            bitrate: Some(256),
            country: "United States".into(),
            tags: vec!["ambient".into(), "meditation".into(), "sleep".into()],
            homepage: "http://ambientsleepingpill.com/".into(),
            favicon: String::new(),
            added: today.clone(),
            favorite: false,
        },
        Station {
            name: "Dance Wave!".into(),
            url: "https://dancewave.online/dance.mp3".into(),
            stationuuid: "962cc6df-0601-11e8-ae97-52543be04c81".into(),
            codec: "MP3".into(),
            bitrate: None,
            country: "Hungary".into(),
            tags: vec![
                "club".into(),
                "dance".into(),
                "electronic".into(),
                "house".into(),
                "trance".into(),
            ],
            homepage: "https://dancewave.online/".into(),
            favicon: String::new(),
            added: today,
            favorite: false,
        },
    ]
}

fn utc_today() -> String {
    Utc::now().format("%Y-%m-%d").to_string()
}

#[derive(Debug, Clone)]
pub struct StationLibrary {
    path: PathBuf,
    stations: Vec<Station>,
    keys: HashSet<String>,
    stamp: Option<DiskStamp>,
}

impl StationLibrary {
    pub fn default_path() -> PathBuf {
        if let Ok(override_path) = std::env::var(STATIONS_ENV_VAR)
            && !override_path.trim().is_empty()
        {
            return expand_tilde(&override_path);
        }
        config_dir().join("stations.toml")
    }

    pub fn new(path: PathBuf) -> Self {
        let stamp = disk_stamp(&path);
        Self {
            path,
            stations: Vec::new(),
            keys: HashSet::new(),
            stamp,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(path: PathBuf) -> Result<Self, LibraryError> {
        let mut lib = Self::new(path.clone());
        if !path.exists() {
            return Ok(lib);
        }
        let raw = fs::read_to_string(&path).map_err(|e| LibraryError::Read {
            path: path.clone(),
            source: e,
        })?;
        let trimmed = raw.trim_start_matches('\u{feff}');
        let parsed: StationsFile = toml::from_str(trimmed).map_err(|e| LibraryError::Parse {
            path: path.clone(),
            message: e.to_string(),
        })?;
        for station in parsed.stations {
            if let Some(clean) = station.clean() {
                lib.add(clean);
            }
        }
        lib.stamp = disk_stamp(&path);
        Ok(lib)
    }

    /// Loads the library; if the file has never existed, seeds it with starter stations.
    pub fn load_or_seed(path: PathBuf) -> Result<Self, LibraryError> {
        let first_run = !path.exists();
        let mut lib = Self::load(path)?;
        if first_run {
            for station in seed_stations() {
                lib.add(station);
            }
            lib.save()?;
        }
        Ok(lib)
    }

    pub fn save(&mut self) -> Result<(), LibraryError> {
        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent).map_err(|e| LibraryError::Write {
            path: self.path.clone(),
            source: e,
        })?;

        let file_doc = StationsFile {
            stations: self.stations.clone(),
        };
        let serialized = toml::to_string_pretty(&file_doc).map_err(|e| LibraryError::Parse {
            path: self.path.clone(),
            message: e.to_string(),
        })?;

        let mut tmp = NamedTempFile::new_in(parent).map_err(|e| LibraryError::Write {
            path: self.path.clone(),
            source: e,
        })?;
        tmp.write_all(serialized.as_bytes())
            .and_then(|()| tmp.flush())
            .and_then(|()| tmp.as_file().sync_all())
            .map_err(|e| LibraryError::Write {
                path: self.path.clone(),
                source: e,
            })?;
        tmp.persist(&self.path).map_err(|e| LibraryError::Write {
            path: self.path.clone(),
            source: e.error,
        })?;
        self.stamp = disk_stamp(&self.path);
        Ok(())
    }

    pub fn changed_on_disk(&self) -> bool {
        let current = disk_stamp(&self.path);
        current.is_some() && current != self.stamp
    }

    pub fn reload_if_changed(&mut self) -> Result<bool, LibraryError> {
        if !self.changed_on_disk() {
            return Ok(false);
        }
        let fresh = Self::load(self.path.clone()).map_err(|e| LibraryError::Conflict {
            path: self.path.clone(),
            reason: e.to_string(),
        })?;
        self.stations = fresh.stations;
        self.keys = fresh.keys;
        self.stamp = fresh.stamp;
        Ok(true)
    }

    /// Runs a mutation on top of the latest on-disk state and saves atomically.
    pub fn edit_and_save<F, R>(&mut self, f: F) -> Result<R, LibraryError>
    where
        F: FnOnce(&mut Self) -> R,
    {
        self.reload_if_changed()?;
        let prev_stations = self.stations.clone();
        let prev_keys = self.keys.clone();
        let result = f(self);
        if let Err(err) = self.save() {
            self.stations = prev_stations;
            self.keys = prev_keys;
            return Err(err);
        }
        Ok(result)
    }

    pub fn stations(&self) -> &[Station] {
        &self.stations
    }

    pub fn len(&self) -> usize {
        self.stations.len()
    }

    pub fn is_empty(&self) -> bool {
        self.stations.is_empty()
    }

    pub fn add(&mut self, mut station: Station) -> bool {
        let key = station.key();
        if self.keys.contains(&key) {
            return false;
        }
        if station.added.is_empty() {
            station.added = utc_today();
        }
        self.keys.insert(key);
        self.stations.push(station);
        true
    }

    pub fn insert_at(&mut self, index: usize, mut station: Station) -> bool {
        let key = station.key();
        if self.keys.contains(&key) {
            return false;
        }
        if station.added.is_empty() {
            station.added = utc_today();
        }
        let clamped = index.min(self.stations.len());
        self.keys.insert(key);
        self.stations.insert(clamped, station);
        true
    }

    pub fn remove_by_key(&mut self, key: &str) -> Option<(Station, usize)> {
        let idx = self.stations.iter().position(|s| s.key() == key)?;
        let removed = self.stations.remove(idx);
        self.keys.remove(key);
        Some((removed, idx))
    }

    pub fn move_index(&mut self, from: usize, to: usize) -> bool {
        if from >= self.stations.len() || to >= self.stations.len() || from == to {
            return false;
        }
        let item = self.stations.remove(from);
        self.stations.insert(to, item);
        true
    }

    pub fn toggle_favorite(&mut self, key: &str) -> Option<bool> {
        let station = self.stations.iter_mut().find(|s| s.key() == key)?;
        station.favorite = !station.favorite;
        Some(station.favorite)
    }

    pub fn update_stream_details(
        &mut self,
        key: &str,
        url: String,
        codec: Option<String>,
        bitrate: Option<u32>,
    ) -> Option<Station> {
        let station = self.stations.iter_mut().find(|s| s.key() == key)?;
        station.url = url;
        if let Some(c) = codec
            && !c.is_empty()
        {
            station.codec = c;
        }
        if bitrate.is_some() {
            station.bitrate = bitrate;
        }
        Some(station.clone())
    }

    pub fn find_by_key(&self, key: &str) -> Option<&Station> {
        self.stations.iter().find(|s| s.key() == key)
    }

    pub fn index_of_key(&self, key: &str) -> Option<usize> {
        self.stations.iter().position(|s| s.key() == key)
    }

    pub fn favorites(&self) -> Vec<&Station> {
        self.stations.iter().filter(|s| s.favorite).collect()
    }

    pub fn match_station(&self, query: &str) -> Option<&Station> {
        let wanted = query.trim().to_ascii_lowercase();
        if wanted.is_empty() {
            return None;
        }
        if let Some(exact) = self
            .stations
            .iter()
            .find(|s| s.name.to_ascii_lowercase() == wanted)
        {
            return Some(exact);
        }
        self.stations.iter().find(|s| {
            s.name.to_ascii_lowercase().contains(&wanted)
                || s.country.to_ascii_lowercase().contains(&wanted)
                || s.tags
                    .iter()
                    .any(|t| t.to_ascii_lowercase().contains(&wanted))
        })
    }

    pub fn import_json(&mut self, import_path: &Path) -> Result<ImportReport, LibraryError> {
        let raw = fs::read_to_string(import_path).map_err(|e| LibraryError::Read {
            path: import_path.to_path_buf(),
            source: e,
        })?;
        let trimmed = raw.trim_start_matches('\u{feff}');
        let value: serde_json::Value =
            serde_json::from_str(trimmed).map_err(|e| LibraryError::Parse {
                path: import_path.to_path_buf(),
                message: e.to_string(),
            })?;

        let items = if let Some(arr) = value.as_array() {
            arr
        } else if let Some(arr) = value.get("stations").and_then(|v| v.as_array()) {
            arr
        } else if let Some(arr) = value.get("station").and_then(|v| v.as_array()) {
            arr
        } else {
            return Err(LibraryError::Parse {
                path: import_path.to_path_buf(),
                message: "expected a JSON array or an object with a 'stations' array".into(),
            });
        };

        let mut report = ImportReport::default();
        for item in items {
            match station_from_json(item) {
                Some(station) => {
                    if self.add(station) {
                        report.added += 1;
                    } else {
                        report.duplicates += 1;
                    }
                }
                None => report.skipped += 1,
            }
        }
        Ok(report)
    }

    pub fn import_csv(&mut self, import_path: &Path) -> Result<ImportReport, LibraryError> {
        let raw = fs::read_to_string(import_path).map_err(|e| LibraryError::Read {
            path: import_path.to_path_buf(),
            source: e,
        })?;
        let trimmed = raw.trim_start_matches('\u{feff}');
        let mut reader = csv::ReaderBuilder::new()
            .flexible(true)
            .from_reader(trimmed.as_bytes());

        let headers: Vec<String> = reader
            .headers()
            .map_err(|e| LibraryError::Parse {
                path: import_path.to_path_buf(),
                message: e.to_string(),
            })?
            .iter()
            .map(|h| h.trim().to_ascii_lowercase())
            .collect();

        let mut report = ImportReport::default();
        for record in reader.records() {
            let Ok(rec) = record else {
                report.skipped += 1;
                continue;
            };
            let field = |name: &str| -> String {
                headers
                    .iter()
                    .position(|h| h == name)
                    .and_then(|i| rec.get(i))
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default()
            };

            let name = field("name");
            let url = field("url");
            if name.is_empty() || url.is_empty() {
                report.skipped += 1;
                continue;
            }
            let bitrate = field("bitrate").parse::<u32>().ok().filter(|&b| b > 0);
            let tags: Vec<String> = field("tags")
                .split(',')
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .collect();
            let station = Station {
                name,
                url,
                stationuuid: field("stationuuid"),
                codec: field("codec"),
                bitrate,
                country: field("country"),
                tags,
                homepage: field("homepage"),
                favicon: field("favicon"),
                added: field("added"),
                favorite: is_truthy(&field("favorite")),
            };

            match station.clean() {
                Some(clean) => {
                    if self.add(clean) {
                        report.added += 1;
                    } else {
                        report.duplicates += 1;
                    }
                }
                None => report.skipped += 1,
            }
        }
        Ok(report)
    }
}

fn station_from_json(value: &serde_json::Value) -> Option<Station> {
    let obj = value.as_object()?;
    let str_field = |k: &str| -> String {
        obj.get(k)
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    };

    let name = str_field("name");
    let url = {
        let resolved = str_field("url_resolved");
        if resolved.is_empty() {
            str_field("url")
        } else {
            resolved
        }
    };
    if name.is_empty() || url.is_empty() {
        return None;
    }

    let bitrate = obj.get("bitrate").and_then(|v| {
        v.as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u32>().ok()))
    });

    let tags = match obj.get("tags") {
        Some(serde_json::Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
            .filter(|s| !s.is_empty())
            .collect(),
        Some(serde_json::Value::String(s)) => s
            .split(',')
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect(),
        _ => Vec::new(),
    };

    let favorite = match obj.get("favorite") {
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::String(s)) => is_truthy(s),
        Some(serde_json::Value::Number(n)) => n.as_u64().unwrap_or(0) != 0,
        _ => false,
    };

    Station {
        name,
        url,
        stationuuid: str_field("stationuuid"),
        codec: str_field("codec"),
        bitrate,
        country: str_field("country"),
        tags,
        homepage: str_field("homepage"),
        favicon: str_field("favicon"),
        added: str_field("added"),
        favorite,
    }
    .clean()
}

fn is_truthy(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "y" | "t" | "x" | "*"
    )
}

fn disk_stamp(path: &Path) -> Option<DiskStamp> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    Some(DiskStamp {
        modified,
        len: meta.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeds_only_on_first_run() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stations.toml");
        let mut lib = StationLibrary::load_or_seed(path.clone()).unwrap();
        assert_eq!(lib.len(), 6);

        // Removing all stations stays empty on reload.
        let keys: Vec<String> = lib.stations().iter().map(Station::key).collect();
        for key in keys {
            lib.remove_by_key(&key);
        }
        lib.save().unwrap();

        let reloaded = StationLibrary::load_or_seed(path).unwrap();
        assert!(reloaded.is_empty());
    }

    #[test]
    fn import_json_deduplicates_and_parses_flexible_tags() {
        let dir = tempfile::tempdir().unwrap();
        let stations_path = dir.path().join("stations.toml");
        let json_path = dir.path().join("in.json");
        fs::write(
            &json_path,
            r#"{
              "stations": [
                {"name": "Station A", "url": "https://example.com/a.mp3", "tags": "ambient, chill", "favorite": "yes", "bitrate": 128},
                {"name": "Station A Dup", "url": "https://example.com/a.mp3/", "tags": ["ambient"]},
                {"name": "Bad Row", "url": ""},
                {"name": "Station B", "url_resolved": "https://example.com/b.aac", "codec": "AAC", "tags": ["jazz", "blues"], "favorite": true}
              ]
            }"#,
        )
        .unwrap();

        let mut lib = StationLibrary::new(stations_path);
        let report = lib.import_json(&json_path).unwrap();
        assert_eq!(
            report,
            ImportReport {
                added: 2,
                duplicates: 1,
                skipped: 1
            }
        );
        assert_eq!(lib.stations()[0].tags, vec!["ambient", "chill"]);
        assert!(lib.stations()[0].favorite);
        assert_eq!(lib.stations()[1].url, "https://example.com/b.aac");
    }

    #[test]
    fn import_csv_handles_pyode_format_and_bom() {
        let dir = tempfile::tempdir().unwrap();
        let stations_path = dir.path().join("stations.toml");
        let csv_path = dir.path().join("stations.csv");
        fs::write(
            &csv_path,
            "\u{feff}name,url,stationuuid,codec,bitrate,country,tags,favorite,extra\n\
             SomaFM Groove Salad,https://ice2.somafm.com/groovesalad-128-mp3,uuid-1,MP3,128,USA,\"ambient,lounge\",x,ignored\n\
             Broken Row,,uuid-2,MP3,128,USA,,false,ignored\n",
        )
        .unwrap();

        let mut lib = StationLibrary::new(stations_path);
        let report = lib.import_csv(&csv_path).unwrap();
        assert_eq!(
            report,
            ImportReport {
                added: 1,
                duplicates: 0,
                skipped: 1
            }
        );
        assert!(lib.stations()[0].favorite);
        assert_eq!(lib.stations()[0].tags, vec!["ambient", "lounge"]);
    }

    #[test]
    fn conflict_refuses_to_overwrite_broken_external_edit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stations.toml");
        let mut lib = StationLibrary::load_or_seed(path.clone()).unwrap();

        // Simulate a corrupted external edit with a different length.
        fs::write(&path, "[[station]\nthis is broken toml!!!").unwrap();

        let err = lib.edit_and_save(|l| l.toggle_favorite(&l.stations()[0].key()));
        assert!(matches!(err, Err(LibraryError::Conflict { .. })));
    }
}
