use std::collections::HashSet;
use std::time::Duration;

use chrono::Utc;
use serde::Deserialize;
use thiserror::Error;

use crate::audio::icy::USER_AGENT;
use crate::library::stations::Station;

const MIRRORS: &[&str] = &[
    "https://de1.api.radio-browser.info",
    "https://fi1.api.radio-browser.info",
    "https://at1.api.radio-browser.info",
];

#[derive(Debug, Error)]
pub enum RadioBrowserError {
    #[error("could not reach radio-browser.info: {0}")]
    Network(String),
    #[error("radio-browser.info returned HTTP {0}")]
    Http(u16),
    #[error("radio-browser.info returned invalid JSON: {0}")]
    Decode(String),
}

#[derive(Debug, Clone)]
pub struct Country {
    pub name: String,
    pub code: String,
    pub station_count: u32,
}

#[derive(Debug, Clone)]
pub struct Tag {
    pub name: String,
    pub station_count: u32,
}

#[derive(Debug, Deserialize)]
struct ApiStation {
    #[serde(default)]
    name: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    url_resolved: String,
    #[serde(default)]
    stationuuid: String,
    #[serde(default)]
    codec: String,
    #[serde(default)]
    bitrate: u32,
    #[serde(default)]
    country: String,
    #[serde(default)]
    tags: String,
    #[serde(default)]
    homepage: String,
    #[serde(default)]
    favicon: String,
}

#[derive(Debug, Deserialize)]
struct ApiCountry {
    #[serde(default)]
    name: String,
    #[serde(default)]
    iso_3166_1: String,
    #[serde(default)]
    stationcount: u32,
}

#[derive(Debug, Deserialize)]
struct ApiTag {
    #[serde(default)]
    name: String,
    #[serde(default)]
    stationcount: u32,
}

#[derive(Clone)]
pub struct RadioBrowser {
    client: reqwest::Client,
}

impl RadioBrowser {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .timeout(Duration::from_secs(10))
            .build()
            .expect("reqwest client must build");
        Self { client }
    }

    async fn get_json<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        params: &[(&str, String)],
    ) -> Result<T, RadioBrowserError> {
        let mut last_err = RadioBrowserError::Network("no mirrors configured".into());

        for mirror in MIRRORS {
            let url = format!("{mirror}{path}");
            let resp = match self.client.get(&url).query(params).send().await {
                Ok(r) => r,
                Err(e) => {
                    last_err = RadioBrowserError::Network(e.to_string());
                    continue;
                }
            };

            let status = resp.status();
            if status.is_server_error() {
                last_err = RadioBrowserError::Http(status.as_u16());
                continue;
            }
            if !status.is_success() {
                return Err(RadioBrowserError::Http(status.as_u16()));
            }

            return resp
                .json::<T>()
                .await
                .map_err(|e| RadioBrowserError::Decode(e.to_string()));
        }

        Err(last_err)
    }

    async fn fetch_stations(
        &self,
        path: &str,
        params: &[(&str, String)],
    ) -> Result<Vec<Station>, RadioBrowserError> {
        let rows: Vec<ApiStation> = self.get_json(path, params).await?;
        Ok(convert_stations(rows))
    }

    pub async fn search_name_or_tag(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<(Vec<Station>, bool), RadioBrowserError> {
        let found = self
            .fetch_stations(
                "/json/stations/search",
                &[
                    ("name", query.to_string()),
                    ("limit", limit.to_string()),
                    ("order", "clickcount".into()),
                    ("reverse", "true".into()),
                    ("hidebroken", "true".into()),
                ],
            )
            .await?;
        if !found.is_empty() {
            return Ok((found, false));
        }

        let by_tag = self
            .fetch_stations(
                "/json/stations/search",
                &[
                    ("tag", query.to_string()),
                    ("limit", limit.to_string()),
                    ("order", "clickcount".into()),
                    ("reverse", "true".into()),
                    ("hidebroken", "true".into()),
                ],
            )
            .await?;
        Ok((by_tag, true))
    }

    pub async fn by_tag_exact(
        &self,
        tag: &str,
        limit: usize,
    ) -> Result<Vec<Station>, RadioBrowserError> {
        self.fetch_stations(
            "/json/stations/search",
            &[
                ("tag", tag.to_string()),
                ("tagExact", "true".into()),
                ("limit", limit.to_string()),
                ("order", "clickcount".into()),
                ("reverse", "true".into()),
                ("hidebroken", "true".into()),
            ],
        )
        .await
    }

    pub async fn by_country_code(
        &self,
        code: &str,
        limit: usize,
    ) -> Result<Vec<Station>, RadioBrowserError> {
        self.fetch_stations(
            "/json/stations/search",
            &[
                ("countrycode", code.to_ascii_uppercase()),
                ("limit", limit.to_string()),
                ("order", "clickcount".into()),
                ("reverse", "true".into()),
                ("hidebroken", "true".into()),
            ],
        )
        .await
    }

    pub async fn top_clicked(&self, limit: usize) -> Result<Vec<Station>, RadioBrowserError> {
        self.fetch_stations(
            &format!("/json/stations/topclick/{limit}"),
            &[("hidebroken", "true".into())],
        )
        .await
    }

    pub async fn top_voted(&self, limit: usize) -> Result<Vec<Station>, RadioBrowserError> {
        self.fetch_stations(
            &format!("/json/stations/topvote/{limit}"),
            &[("hidebroken", "true".into())],
        )
        .await
    }

    pub async fn tags(&self, limit: usize) -> Result<Vec<Tag>, RadioBrowserError> {
        let rows: Vec<ApiTag> = self
            .get_json(
                "/json/tags",
                &[
                    ("limit", limit.to_string()),
                    ("order", "stationcount".into()),
                    ("reverse", "true".into()),
                    ("hidebroken", "true".into()),
                ],
            )
            .await?;
        Ok(rows
            .into_iter()
            .filter(|r| !r.name.trim().is_empty() && r.stationcount > 0)
            .map(|r| Tag {
                name: r.name.trim().to_string(),
                station_count: r.stationcount,
            })
            .collect())
    }

    pub async fn countries(&self) -> Result<Vec<Country>, RadioBrowserError> {
        let rows: Vec<ApiCountry> = self
            .get_json(
                "/json/countries",
                &[
                    ("order", "stationcount".into()),
                    ("reverse", "true".into()),
                    ("hidebroken", "true".into()),
                ],
            )
            .await?;
        Ok(rows
            .into_iter()
            .filter(|r| !r.name.trim().is_empty() && !r.iso_3166_1.trim().is_empty() && r.stationcount > 0)
            .map(|r| Country {
                name: r.name.trim().to_string(),
                code: r.iso_3166_1.trim().to_ascii_uppercase(),
                station_count: r.stationcount,
            })
            .collect())
    }

    pub async fn by_uuid(&self, uuid: &str) -> Result<Option<Station>, RadioBrowserError> {
        if uuid.trim().is_empty() {
            return Ok(None);
        }
        let rows = self
            .fetch_stations("/json/stations/byuuid", &[("uuids", uuid.trim().to_string())])
            .await?;
        Ok(rows.into_iter().find(|s| s.stationuuid == uuid.trim()))
    }

    /// Reports a play back to radio-browser.info so community popularity stays useful.
    pub async fn register_click(&self, stationuuid: &str) {
        if stationuuid.trim().is_empty() {
            return;
        }
        let path = format!("/json/url/{}", stationuuid.trim());
        let _: Result<serde_json::Value, _> = self.get_json(&path, &[]).await;
    }
}

fn convert_stations(rows: Vec<ApiStation>) -> Vec<Station> {
    let today = Utc::now().format("%Y-%m-%d").to_string();
    let mut out = Vec::with_capacity(rows.len());
    let mut seen = HashSet::new();

    for row in rows {
        let url = {
            let resolved = row.url_resolved.trim();
            if resolved.is_empty() {
                row.url.trim().to_string()
            } else {
                resolved.to_string()
            }
        };
        if url.is_empty() {
            continue;
        }

        let name = {
            let n = row.name.trim();
            if n.is_empty() {
                "(unnamed)".to_string()
            } else {
                n.to_string()
            }
        };

        let tags: Vec<String> = row
            .tags
            .split(',')
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect();

        let mut st = Station {
            name,
            url,
            stationuuid: row.stationuuid.trim().to_string(),
            codec: row.codec.trim().to_string(),
            bitrate: if row.bitrate > 0 { Some(row.bitrate) } else { None },
            country: row.country.trim().to_string(),
            tags,
            homepage: row.homepage.trim().to_string(),
            favicon: row.favicon.trim().to_string(),
            added: today.clone(),
            favorite: false,
        };
        st.codec = st.normalized_codec();

        let key = st.key();
        if seen.insert(key) {
            out.push(st);
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_and_deduplicates_api_rows() {
        let rows = vec![
            ApiStation {
                name: "SomaFM Groove Salad".into(),
                url: "https://somafm.com/groovesalad.pls".into(),
                url_resolved: "https://ice2.somafm.com/groovesalad-128-mp3".into(),
                stationuuid: "uuid-1".into(),
                codec: "MP3".into(),
                bitrate: 128,
                country: "United States".into(),
                tags: "ambient, chillout".into(),
                homepage: String::new(),
                favicon: String::new(),
            },
            ApiStation {
                name: "Duplicate".into(),
                url: "https://other.example/x".into(),
                url_resolved: "https://other.example/x".into(),
                stationuuid: "uuid-1".into(),
                codec: "UNKNOWN".into(),
                bitrate: 0,
                country: String::new(),
                tags: String::new(),
                homepage: String::new(),
                favicon: String::new(),
            },
            ApiStation {
                name: "HLS Station".into(),
                url: "https://example.com/live/stream.m3u8".into(),
                url_resolved: String::new(),
                stationuuid: "uuid-2".into(),
                codec: "UNKNOWN".into(),
                bitrate: 0,
                country: "UK".into(),
                tags: "news".into(),
                homepage: String::new(),
                favicon: String::new(),
            },
        ];

        let converted = convert_stations(rows);
        assert_eq!(converted.len(), 2);
        assert_eq!(converted[0].url, "https://ice2.somafm.com/groovesalad-128-mp3");
        assert_eq!(converted[0].tags, vec!["ambient", "chillout"]);
        assert_eq!(converted[1].codec, "HLS");
    }
}
