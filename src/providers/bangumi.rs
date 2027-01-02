use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, USER_AGENT};
use serde_json::Value;

use crate::bangumi::codetables::{decode_episode_type, decode_media_type, decode_platform_name};
use crate::bangumi::infobox::normalize_bangumi_date;
use crate::config::ProviderConfig;
use crate::db::parse_duration_to_seconds;
use crate::identity::{aks_episode_id_from_bgm, aks_subject_id_from_bgm};
use crate::models::{
    build_external_url, Episode, ExternalRef, ImageSet, LocalizedNames, MappingStatus, Subject,
    TagCount,
};
use crate::providers::guard::ProviderGuard;

pub struct BangumiLiveClient {
    http: reqwest::Client,
    api_base: String,
    next_api_base: String,
    guard: ProviderGuard,
}

impl BangumiLiveClient {
    pub fn new(config: &ProviderConfig) -> Self {
        let mut headers = HeaderMap::new();
        if let Ok(ua) = HeaderValue::from_str(&config.bgm_user_agent) {
            headers.insert(USER_AGENT, ua);
        }
        if let Some(tok) = &config.bgm_access_token {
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
            api_base: config.bgm_api_base.clone(),
            next_api_base: config.bgm_next_api_base.clone(),
            guard: ProviderGuard::new(
                "bangumi",
                5.0,
                config.failure_threshold,
                config.open_seconds,
            ),
        }
    }

    pub async fn get_subject(&self, bgm_id: i64) -> Option<Subject> {
        if !self.guard.acquire().await {
            return None;
        }
        let url = format!("{}/v0/subjects/{bgm_id}", self.api_base);
        let resp = match self.http.get(&url).send().await {
            Ok(r) if r.status().is_success() => r,
            Ok(r) if r.status() == reqwest::StatusCode::NOT_FOUND => {
                self.guard.record_success();
                return None;
            }
            Ok(r) => {
                tracing::warn!("Bangumi v0 subject {bgm_id} returned {}", r.status());
                self.guard.record_failure();
                return None;
            }
            Err(err) => {
                tracing::warn!("Bangumi v0 subject {bgm_id} error: {err}");
                self.guard.record_failure();
                return None;
            }
        };
        let data: Value = match resp.json().await {
            Ok(v) => v,
            Err(_) => {
                self.guard.record_failure();
                return None;
            }
        };
        self.guard.record_success();
        parse_v0_subject(&data, bgm_id)
    }

    /// Fetch image URLs from `next.bgm.tv/p1/subjects/{id}` fallback.
    pub async fn get_subject_images_fallback(&self, bgm_id: i64) -> Option<ImageSet> {
        if !self.guard.acquire().await {
            return None;
        }
        let url = format!("{}/subjects/{bgm_id}", self.next_api_base);
        let resp = match self.http.get(&url).send().await {
            Ok(r) if r.status().is_success() => r,
            _ => return None,
        };
        let data: Value = resp.json().await.ok()?;
        self.guard.record_success();
        parse_images(data.get("images"))
    }

    pub async fn get_episodes(&self, bgm_subject_id: i64) -> Option<Vec<Episode>> {
        if !self.guard.acquire().await {
            return None;
        }
        let subject_aks_id = aks_subject_id_from_bgm(bgm_subject_id);
        let url = format!("{}/v0/episodes", self.api_base);
        let resp = match self
            .http
            .get(&url)
            .query(&[
                ("subject_id", bgm_subject_id.to_string()),
                ("limit", "100".to_string()),
                ("offset", "0".to_string()),
            ])
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => r,
            Ok(r) if r.status() == reqwest::StatusCode::NOT_FOUND => {
                self.guard.record_success();
                return Some(Vec::new());
            }
            _ => {
                self.guard.record_failure();
                return None;
            }
        };
        let data: Value = match resp.json().await {
            Ok(v) => v,
            Err(_) => {
                self.guard.record_failure();
                return None;
            }
        };
        self.guard.record_success();
        let arr = data.get("data").and_then(|v| v.as_array())?;
        let episodes = arr
            .iter()
            .filter_map(|ep| parse_v0_episode(ep, &subject_aks_id))
            .collect();
        Some(episodes)
    }

    pub async fn search_subjects(
        &self,
        query: &str,
        media_types: &[String],
        limit: usize,
    ) -> Vec<Subject> {
        if !self.guard.acquire().await {
            return Vec::new();
        }
        let type_codes: Vec<i64> = if media_types.is_empty() {
            vec![2]
        } else {
            media_types
                .iter()
                .filter_map(|m| match m.to_ascii_uppercase().as_str() {
                    "BOOK" => Some(1),
                    "ANIME" => Some(2),
                    "MUSIC" => Some(3),
                    "GAME" => Some(4),
                    "REAL" => Some(6),
                    _ => None,
                })
                .collect()
        };
        let url = format!("{}/v0/search/subjects", self.api_base);
        let body = serde_json::json!({
            "keyword": query,
            "filter": { "type": type_codes },
        });
        let resp = match self
            .http
            .post(&url)
            .query(&[("limit", limit.clamp(1, 20).to_string())])
            .json(&body)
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
                        let id = item.get("id")?.as_i64()?;
                        parse_v0_subject(item, id)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Fetch the daily airing anime calendar from `GET /calendar` (single HTTP call).
    pub async fn get_calendar(&self) -> Vec<(Subject, Option<u8>)> {
        if !self.guard.acquire().await {
            return Vec::new();
        }
        let url = format!("{}/calendar", self.api_base);
        let resp = match self.http.get(&url).send().await {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                tracing::warn!("Bangumi /calendar returned {}", r.status());
                self.guard.record_failure();
                return Vec::new();
            }
            Err(err) => {
                tracing::warn!("Bangumi /calendar error: {err}");
                self.guard.record_failure();
                return Vec::new();
            }
        };
        let arr: Vec<Value> = match resp.json().await {
            Ok(v) => v,
            Err(_) => {
                self.guard.record_failure();
                return Vec::new();
            }
        };
        self.guard.record_success();

        let mut out = Vec::new();
        for day_obj in arr {
            let weekday = day_obj
                .get("weekday")
                .and_then(|w| w.get("id"))
                .and_then(|id| id.as_u64())
                .filter(|&d| (1..=7).contains(&d))
                .map(|d| d as u8);
            if let Some(items) = day_obj.get("items").and_then(|v| v.as_array()) {
                for item in items {
                    let Some(id) = item.get("id").and_then(|v| v.as_i64()) else {
                        continue;
                    };
                    if let Some(mut subj) = parse_calendar_item(item, id) {
                        if subj.format == "OTHER" {
                            subj.format = "TV".to_string();
                        }
                        out.push((subj, weekday));
                    }
                }
            }
        }
        out
    }

    /// Fetch anime subjects whose air_date falls within `[start_date, end_date]` (inclusive),
    /// returning `(page_items, total_matching)` with Bangumi official `meta_tags`.
    pub async fn search_anime_by_air_date(
        &self,
        start_date: &str,
        end_date: &str,
        limit: usize,
        offset: usize,
    ) -> (Vec<Subject>, usize) {
        if !self.guard.acquire().await {
            return (Vec::new(), 0);
        }
        let url = format!("{}/v0/search/subjects", self.api_base);
        let body = serde_json::json!({
            "keyword": "",
            "sort": "match",
            "filter": {
                "type": [2],
                "air_date": [format!(">={start_date}"), format!("<={end_date}")]
            }
        });
        let resp = match self
            .http
            .post(&url)
            .query(&[
                ("limit", limit.clamp(1, 20).to_string()),
                ("offset", offset.to_string()),
            ])
            .json(&body)
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                tracing::warn!("Bangumi air_date search returned {}", r.status());
                self.guard.record_failure();
                return (Vec::new(), 0);
            }
            Err(err) => {
                tracing::warn!("Bangumi air_date search error: {err}");
                self.guard.record_failure();
                return (Vec::new(), 0);
            }
        };
        let data: Value = match resp.json().await {
            Ok(v) => v,
            Err(_) => {
                self.guard.record_failure();
                return (Vec::new(), 0);
            }
        };
        self.guard.record_success();
        let total = data.get("total").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        let items = data
            .get("data")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        let id = item.get("id")?.as_i64()?;
                        parse_v0_subject(item, id)
                    })
                    .collect()
            })
            .unwrap_or_default();
        (items, total)
    }
}

fn parse_calendar_item(v: &Value, bgm_id: i64) -> Option<Subject> {
    let mut subj = parse_v0_subject(v, bgm_id)?;
    if subj.air_date.is_none() {
        subj.air_date = v
            .get("air_date")
            .and_then(|x| x.as_str())
            .and_then(normalize_bangumi_date);
    }
    Some(subj)
}

fn parse_images(val: Option<&Value>) -> Option<ImageSet> {
    let obj = val?.as_object()?;
    let small = obj
        .get("small")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(String::from);
    let medium = obj
        .get("common")
        .or_else(|| obj.get("medium"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(String::from);
    let large = obj
        .get("large")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(String::from);
    if small.is_none() && medium.is_none() && large.is_none() {
        None
    } else {
        Some(ImageSet {
            small,
            medium,
            large,
        })
    }
}

fn parse_v0_subject(v: &Value, bgm_id: i64) -> Option<Subject> {
    let name = v
        .get("name")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let name_cn = v
        .get("name_cn")
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    if name.is_empty() && name_cn.is_none() {
        return None;
    }
    let media_code = v.get("type").and_then(|x| x.as_i64()).unwrap_or(2);
    let media_type = decode_media_type(media_code);
    let format = v
        .get("platform")
        .and_then(|x| x.as_str())
        .map(decode_platform_name)
        .unwrap_or_else(|| "OTHER".to_string());
    let air_date = v
        .get("date")
        .and_then(|x| x.as_str())
        .and_then(normalize_bangumi_date);
    let total_episodes = v
        .get("total_episodes")
        .or_else(|| v.get("eps"))
        .and_then(|x| x.as_i64())
        .filter(|&n| n > 0);
    let score = v
        .get("rating")
        .and_then(|r| r.get("score"))
        .and_then(|s| s.as_f64())
        .filter(|&s| s > 0.0);
    let rank = v
        .get("rating")
        .and_then(|r| r.get("rank"))
        .and_then(|s| s.as_i64())
        .filter(|&r| r > 0);
    let nsfw = v.get("nsfw").and_then(|x| x.as_bool()).unwrap_or(false);
    let summary = v
        .get("summary")
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let mut tags: Vec<TagCount> = v
        .get("tags")
        .and_then(|x| x.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    Some(TagCount {
                        name: t.get("name")?.as_str()?.to_string(),
                        count: t.get("count").and_then(|c| c.as_i64()).unwrap_or(0),
                    })
                })
                .take(20)
                .collect()
        })
        .unwrap_or_default();

    // Preserve Bangumi official `meta_tags` (e.g. "日本", "中国", "欧美", "韩国")
    // which drive Bangumi's authoritative region filters.
    if let Some(meta_arr) = v.get("meta_tags").and_then(|x| x.as_array()) {
        for raw in meta_arr {
            let Some(mt) = raw.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            if !tags.iter().any(|t| t.name.eq_ignore_ascii_case(mt)) {
                tags.push(TagCount {
                    name: mt.to_string(),
                    count: 0,
                });
            }
        }
    }

    Some(Subject {
        id: aks_subject_id_from_bgm(bgm_id),
        work_id: None,
        media_type,
        format,
        names: LocalizedNames {
            original: name,
            zh: name_cn,
            en: None,
            aliases: Vec::new(),
        },
        air_date,
        total_episodes,
        main_episode_count: None,
        aired_episode_count: None,
        duration: None,
        score,
        rank,
        nsfw,
        summary,
        tags,
        images: parse_images(v.get("images")),
        official_website: None,
        external_refs: vec![ExternalRef {
            provider: "bangumi".to_string(),
            entity_type: "subject".to_string(),
            external_id: bgm_id.to_string(),
            url: build_external_url("bangumi", "subject", &bgm_id.to_string()),
            mapping_status: MappingStatus::AutoVerified,
            confidence: 1.0,
            season_number: None,
            episode_offset: None,
            meta: None,
            source: Some("LIVE_PROXY".to_string()),
        }],
        episodes: None,
        relations: None,
        staff: None,
        characters: None,
        work: None,
        work_members: None,
        broadcast: None,
    })
}

fn parse_v0_episode(v: &Value, subject_aks_id: &str) -> Option<Episode> {
    let ep_id = v.get("id")?.as_i64()?;
    let type_code = v.get("type").and_then(|x| x.as_i64()).unwrap_or(0);
    let sort = v.get("sort").and_then(|x| x.as_f64()).unwrap_or(0.0);
    let ep_number = v.get("ep").and_then(|x| x.as_i64()).filter(|&n| n > 0);
    let name = v
        .get("name")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let name_cn = v
        .get("name_cn")
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let air_date = v
        .get("airdate")
        .and_then(|x| x.as_str())
        .and_then(normalize_bangumi_date);
    let duration_sec = v
        .get("duration_seconds")
        .and_then(|x| x.as_i64())
        .filter(|&d| d > 0)
        .or_else(|| {
            v.get("duration")
                .and_then(|x| x.as_str())
                .and_then(parse_duration_to_seconds)
        });
    let description = v
        .get("desc")
        .or_else(|| v.get("description"))
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);

    Some(Episode {
        id: aks_episode_id_from_bgm(ep_id),
        subject_id: subject_aks_id.to_string(),
        episode_type: decode_episode_type(type_code),
        sort,
        ep_number,
        names: LocalizedNames {
            original: name,
            zh: name_cn,
            en: None,
            aliases: Vec::new(),
        },
        air_date,
        duration_sec,
        description,
        external_refs: vec![ExternalRef {
            provider: "bangumi".to_string(),
            entity_type: "episode".to_string(),
            external_id: ep_id.to_string(),
            url: build_external_url("bangumi", "episode", &ep_id.to_string()),
            mapping_status: MappingStatus::AutoVerified,
            confidence: 1.0,
            season_number: None,
            episode_offset: None,
            meta: None,
            source: Some("LIVE_PROXY".to_string()),
        }],
    })
}
