use std::time::Duration;

use serde_json::Value;

use crate::config::ProviderConfig;
use crate::providers::guard::ProviderGuard;

#[derive(Debug, Clone)]
pub struct MalCandidate {
    pub mal_id: i64,
    pub title: String,
    pub title_japanese: Option<String>,
    pub title_english: Option<String>,
    pub aired_from: Option<String>,
}

/// Jikan v4 client (strictly rate-limited <= 2 req/s).
pub struct JikanLiveClient {
    http: reqwest::Client,
    api_base: String,
    guard: ProviderGuard,
}

impl JikanLiveClient {
    pub fn new(config: &ProviderConfig) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_millis(config.timeout_ms))
            .build()
            .unwrap_or_default();
        Self {
            http,
            api_base: config.jikan_api_base.clone(),
            guard: ProviderGuard::new("jikan", 2.0, config.failure_threshold, config.open_seconds),
        }
    }

    pub async fn search_anime(&self, query: &str) -> Vec<MalCandidate> {
        if query.trim().is_empty() || !self.guard.acquire().await {
            return Vec::new();
        }
        let url = format!("{}/anime", self.api_base);
        let resp = match self
            .http
            .get(&url)
            .query(&[("q", query.trim()), ("limit", "5")])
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
        data.get("data")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        let mal_id = item.get("mal_id")?.as_i64()?;
                        let title = item.get("title")?.as_str()?.to_string();
                        Some(MalCandidate {
                            mal_id,
                            title,
                            title_japanese: item
                                .get("title_japanese")
                                .and_then(|v| v.as_str())
                                .map(String::from),
                            title_english: item
                                .get("title_english")
                                .and_then(|v| v.as_str())
                                .map(String::from),
                            aired_from: item
                                .get("aired")
                                .and_then(|a| a.get("from"))
                                .and_then(|f| f.as_str())
                                .and_then(|s| s.get(0..10))
                                .map(String::from),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}
