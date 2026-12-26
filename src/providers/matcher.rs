use std::collections::HashSet;

use chrono::NaiveDate;

use crate::db::archive::ArchiveDb;
use crate::db::normalize_search_text;
use crate::models::{build_external_url, ExternalRef, ExternalRefMeta, MappingStatus, Subject};
use crate::providers::mal::JikanLiveClient;
use crate::providers::tmdb::{TmdbCandidate, TmdbLiveClient};

/// Compute (season_number, episode_offset) by walking Bangumi PREQUEL edges within the same media type.
pub fn infer_season_and_offset(archive: &ArchiveDb, bgm_id: i64) -> (i64, i64) {
    let mut visited = HashSet::new();
    let mut cur = bgm_id;
    let mut season = 1i64;
    let mut offset = 0i64;

    for _ in 0..8 {
        if !visited.insert(cur) {
            break;
        }
        let Ok(relations) = archive.get_subject_relations(cur, 20) else {
            break;
        };
        let prequel = relations.into_iter().find(|r| {
            r.relation_code == "PREQUEL"
                && r.subject.media_type == "ANIME"
                && r.subject.format == "TV"
        });
        let Some(prev) = prequel else {
            break;
        };
        let Some(prev_bgm_id) = prev
            .subject
            .external_refs
            .iter()
            .find(|r| r.provider == "bangumi" && r.entity_type == "subject")
            .and_then(|r| r.external_id.parse::<i64>().ok())
        else {
            break;
        };
        season += 1;
        if let Some(eps) = prev.subject.total_episodes {
            offset += eps;
        }
        cur = prev_bgm_id;
    }

    (season, offset)
}

pub fn score_tmdb_candidate(subject: &Subject, cand: &TmdbCandidate) -> f64 {
    let mut name_score = 0.0f64;
    let subject_names: Vec<String> = [
        Some(subject.names.original.as_str()),
        subject.names.zh.as_deref(),
        subject.names.en.as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(normalize_search_text)
    .filter(|s| !s.is_empty())
    .collect();

    let cand_names: Vec<String> = [cand.original_name.as_str(), cand.name.as_str()]
        .into_iter()
        .map(normalize_search_text)
        .filter(|s| !s.is_empty())
        .collect();

    for sn in &subject_names {
        for cn in &cand_names {
            if sn == cn {
                name_score = name_score.max(1.0);
            } else if sn.contains(cn) || cn.contains(sn) {
                let ratio = (sn.chars().count().min(cn.chars().count()) as f64)
                    / (sn.chars().count().max(cn.chars().count()) as f64).max(1.0);
                name_score = name_score.max(ratio * 0.85);
            }
        }
    }

    let date_score = match (subject.air_date.as_deref(), cand.first_air_date.as_deref()) {
        (Some(a), Some(b)) => {
            if let (Ok(da), Ok(db)) = (
                NaiveDate::parse_from_str(a, "%Y-%m-%d"),
                NaiveDate::parse_from_str(b, "%Y-%m-%d"),
            ) {
                let diff = (da - db).num_days().abs();
                if diff <= 7 {
                    1.0
                } else if diff <= 365 {
                    0.5
                } else {
                    0.0
                }
            } else {
                0.0
            }
        }
        _ => 0.3,
    };

    let format_match = if (subject.format == "MOVIE" && cand.entity_type == "movie")
        || (subject.format != "MOVIE" && cand.entity_type == "tv")
    {
        1.0
    } else {
        0.0
    };

    (name_score * 0.6 + date_score * 0.25 + format_match * 0.15).min(1.0)
}

pub async fn match_tmdb_for_subject(
    subject: &Subject,
    archive: Option<&ArchiveDb>,
    tmdb: &TmdbLiveClient,
) -> Option<ExternalRef> {
    if !tmdb.is_enabled() || subject.media_type != "ANIME" {
        return None;
    }
    let is_movie = subject.format == "MOVIE";
    let queries: Vec<&str> = [
        subject.names.en.as_deref(),
        Some(subject.names.original.as_str()),
        subject.names.zh.as_deref(),
    ]
    .into_iter()
    .flatten()
    .filter(|s| !s.trim().is_empty())
    .collect();

    let mut best: Option<(f64, TmdbCandidate)> = None;
    for q in queries {
        let cands = if is_movie {
            tmdb.search_movie(q).await
        } else {
            tmdb.search_tv(q).await
        };
        for c in cands {
            let s = score_tmdb_candidate(subject, &c);
            if best.as_ref().map(|(bs, _)| s > *bs).unwrap_or(true) {
                best = Some((s, c));
            }
        }
        if best.as_ref().map(|(bs, _)| *bs >= 0.90).unwrap_or(false) {
            break;
        }
    }

    let (score, cand) = best?;
    if score < 0.55 {
        return None;
    }

    let bgm_id = subject
        .external_refs
        .iter()
        .find(|r| r.provider == "bangumi" && r.entity_type == "subject")
        .and_then(|r| r.external_id.parse::<i64>().ok());
    let (season_number, episode_offset) = if !is_movie {
        match (archive, bgm_id) {
            (Some(arc), Some(id)) => {
                let (s, o) = infer_season_and_offset(arc, id);
                (Some(s), Some(o))
            }
            _ => (Some(1), Some(0)),
        }
    } else {
        (None, None)
    };

    let status = if score >= 0.85 {
        MappingStatus::AutoVerified
    } else {
        MappingStatus::Candidate
    };

    Some(ExternalRef {
        provider: "tmdb".to_string(),
        entity_type: cand.entity_type.clone(),
        external_id: cand.tmdb_id.to_string(),
        url: build_external_url("tmdb", &cand.entity_type, &cand.tmdb_id.to_string()),
        mapping_status: status,
        confidence: (score * 100.0).round() / 100.0,
        season_number,
        episode_offset,
        meta: Some(ExternalRefMeta {
            original_name: Some(cand.original_name),
            start_year: cand.start_year,
        }),
        source: Some("LIVE_PROXY".to_string()),
    })
}

pub async fn match_mal_for_subject(
    subject: &Subject,
    jikan: &JikanLiveClient,
) -> Option<ExternalRef> {
    if subject.media_type != "ANIME" {
        return None;
    }
    let query = subject
        .names
        .en
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(&subject.names.original);
    let cands = jikan.search_anime(query).await;
    let target_orig = normalize_search_text(&subject.names.original);
    let best = cands.into_iter().max_by(|a, b| {
        let sa = mal_score(&target_orig, a, subject.air_date.as_deref());
        let sb = mal_score(&target_orig, b, subject.air_date.as_deref());
        sa.partial_cmp(&sb).unwrap_or(std::cmp::Ordering::Equal)
    })?;
    let score = mal_score(&target_orig, &best, subject.air_date.as_deref());
    if score < 0.6 {
        return None;
    }
    Some(ExternalRef {
        provider: "mal".to_string(),
        entity_type: "subject".to_string(),
        external_id: best.mal_id.to_string(),
        url: build_external_url("mal", "subject", &best.mal_id.to_string()),
        mapping_status: if score >= 0.85 {
            MappingStatus::AutoVerified
        } else {
            MappingStatus::Candidate
        },
        confidence: (score * 100.0).round() / 100.0,
        season_number: None,
        episode_offset: None,
        meta: None,
        source: Some("LIVE_PROXY".to_string()),
    })
}

fn mal_score(
    target_orig: &str,
    cand: &crate::providers::mal::MalCandidate,
    air_date: Option<&str>,
) -> f64 {
    let mut name_score = 0.0f64;
    for candidate_name in [
        Some(cand.title.as_str()),
        cand.title_japanese.as_deref(),
        cand.title_english.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        let cn = normalize_search_text(candidate_name);
        if cn == target_orig && !cn.is_empty() {
            name_score = 1.0;
        } else if !cn.is_empty() && (cn.contains(target_orig) || target_orig.contains(&cn)) {
            name_score = name_score.max(0.75);
        }
    }
    let date_score = match (air_date, cand.aired_from.as_deref()) {
        (Some(a), Some(b)) if a.get(0..4) == b.get(0..4) => 0.9,
        _ => 0.2,
    };
    name_score * 0.75 + date_score * 0.25
}
