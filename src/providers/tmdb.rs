use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION};
use serde_json::Value;

use crate::config::ProviderConfig;
use crate::providers::guard::ProviderGuard;

#[derive(Debug, Clone)]
pub struct TmdbCandidate {
    pub tmdb_id: i64,
    pub entity_type: String, // "tv" | "movie"
    pub original_name: String,
    pub name: String,
    pub first_air_date: Option<String>,
    pub start_year: Option<i64>,
    pub overview: Option<String>,
}

pub struct TmdbLiveClient {
    http: reqwest::Client,
    api_base: String,
    enabled: bool,
    guard: ProviderGuard,
}

impl TmdbLiveClient {
    pub fn new(config: &ProviderConfig) -> Self {
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let enabled = config.tmdb_access_token.is_some();
        if let Some(tok) = &config.tmdb_access_token {
            if let Ok(hv) = HeaderValue::from_str(&format!("Bearer {tok}")) {
                headers.insert(AUTHORIZATION, hv);
            }
        }
        let http = reqwest::Client::builder()
            .default_headers(headers)
            .timeout(Duration::from_millis(config.timeout_ms))
            .build()
            .unwrap_or_default();
        Self {
            http,
            api_base: config.tmdb_api_base.clone(),
            enabled,
            guard: ProviderGuard::new("tmdb", 4.0, config.failure_threshold, config.open_seconds),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub async fn search_tv(&self, query: &str) -> Vec<TmdbCandidate> {
        self.search_kind("tv", query).await
    }

    pub async fn search_movie(&self, query: &str) -> Vec<TmdbCandidate> {
        self.search_kind("movie", query).await
    }

    async fn search_kind(&self, kind: &str, query: &str) -> Vec<TmdbCandidate> {
        if !self.enabled || query.trim().is_empty() || !self.guard.acquire().await {
            return Vec::new();
        }
        let url = format!("{}/search/{kind}", self.api_base);
        let resp = match self
            .http
            .get(&url)
            .query(&[
                ("query", query.trim()),
                ("include_adult", "false"),
                ("language", "en-US"),
            ])
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => r,
            _ => {
                self.guard.record_failure();
                return Vec::new();
            }
        };
        let data: Value = match resp.json().await {
            Ok(v) => v,
            Err(_) => {
                self.guard.record_failure();
                return Vec::new();
            }
        };
        self.guard.record_success();
        data.get("results")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        let id = item.get("id")?.as_i64()?;
                        let first_air_date = item
                            .get(if kind == "movie" {
                                "release_date"
                            } else {
                                "first_air_date"
                            })
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                            .map(String::from);
                        let start_year = first_air_date
                            .as_deref()
                            .and_then(|d| d.get(0..4))
                            .and_then(|y| y.parse::<i64>().ok());
                        let original_name = item
                            .get(if kind == "movie" {
                                "original_title"
                            } else {
                                "original_name"
                            })
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let name = item
                            .get(if kind == "movie" { "title" } else { "name" })
                            .and_then(|v| v.as_str())
                            .unwrap_or(&original_name)
                            .to_string();
                        Some(TmdbCandidate {
                            tmdb_id: id,
                            entity_type: kind.to_string(),
                            original_name,
                            name,
                            first_air_date,
                            start_year,
                            overview: item
                                .get("overview")
                                .and_then(|v| v.as_str())
                                .map(String::from),
                        })
                    })
                    .take(10)
                    .collect()
            })
            .unwrap_or_default()
    }

    pub async fn get_tv_details(&self, tmdb_id: i64) -> Option<TmdbCandidate> {
        if !self.enabled || !self.guard.acquire().await {
            return None;
        }
        let url = format!("{}/tv/{tmdb_id}", self.api_base);
        let resp = match self
            .http
            .get(&url)
            .query(&[("language", "en-US")])
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => r,
            _ => {
                self.guard.record_failure();
                return None;
            }
        };
        let item: Value = resp.json().await.ok()?;
        self.guard.record_success();
        let first_air_date = item
            .get("first_air_date")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from);
        let start_year = first_air_date
            .as_deref()
            .and_then(|d| d.get(0..4))
            .and_then(|y| y.parse::<i64>().ok());
        let original_name = item
            .get("original_name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let name = item
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or(&original_name)
            .to_string();
        Some(TmdbCandidate {
            tmdb_id,
            entity_type: "tv".to_string(),
            original_name,
            name,
            first_air_date,
            start_year,
            overview: item
                .get("overview")
                .and_then(|v| v.as_str())
                .map(String::from),
        })
    }

    pub async fn get_movie_details(&self, tmdb_id: i64) -> Option<TmdbCandidate> {
        if !self.enabled || !self.guard.acquire().await {
            return None;
        }
        let url = format!("{}/movie/{tmdb_id}", self.api_base);
        let resp = match self
            .http
            .get(&url)
            .query(&[("language", "en-US")])
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => r,
            _ => {
                self.guard.record_failure();
                return None;
            }
        };
        let item: Value = resp.json().await.ok()?;
        self.guard.record_success();
        let first_air_date = item
            .get("release_date")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from);
        let start_year = first_air_date
            .as_deref()
            .and_then(|d| d.get(0..4))
            .and_then(|y| y.parse::<i64>().ok());
        let original_name = item
            .get("original_title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let name = item
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or(&original_name)
            .to_string();
        Some(TmdbCandidate {
            tmdb_id,
            entity_type: "movie".to_string(),
            original_name,
            name,
            first_air_date,
            start_year,
            overview: item
                .get("overview")
                .and_then(|v| v.as_str())
                .map(String::from),
        })
    }
}
