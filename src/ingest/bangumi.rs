use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection};
use serde_json::Value;

use crate::bangumi::codetables::{
    decode_episode_type, decode_media_type, decode_person_type, decode_platform,
    decode_subject_relation, is_strong_work_relation,
};
use crate::bangumi::infobox::{normalize_bangumi_date, parse_infobox};
use crate::db::archive::{ArchiveCounts, ArchiveDb, ARCHIVE_SCHEMA_SQL, ARCHIVE_SCHEMA_VERSION};
use crate::db::{fold_romaji_long_vowels, is_latin_text, normalize_search_text};
use crate::identity::{
    aks_character_id_from_bgm, aks_episode_id_from_bgm, aks_person_id_from_bgm,
    aks_subject_id_from_bgm, aks_work_id,
};
use crate::models::TagCount;
use crate::schedule::{
    compute_broadcast_info, is_serial_broadcast_format, BroadcastComputeInput,
    DEFAULT_SEASON_CUTOFF_DAY,
};

struct ScheduleInfoboxHint {
    weekday: Option<u8>,
    time: Option<String>,
    station: Option<String>,
    country: Option<String>,
}

const MAX_SUMMARY_CHARS: usize = 2000;
const MAX_TAGS: usize = 20;

fn find_archive_file(dir: &Path, candidates: &[&str]) -> Option<PathBuf> {
    candidates.iter().map(|c| dir.join(c)).find(|p| p.is_file())
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    s.chars().take(max_chars).collect()
}

fn merge_aliases(primary: Vec<String>, secondary: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in primary.into_iter().chain(secondary) {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = trimmed.to_lowercase();
        if seen.insert(key) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn parse_top_tags(val: Option<&Value>, meta_tags_val: Option<&Value>) -> Vec<TagCount> {
    let mut tags: Vec<TagCount> = val
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    let name = t.get("name")?.as_str()?.trim();
                    if name.is_empty() {
                        return None;
                    }
                    let count = t.get("count").and_then(|c| c.as_i64()).unwrap_or(0);
                    Some(TagCount {
                        name: name.to_string(),
                        count,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    tags.sort_by_key(|a| std::cmp::Reverse(a.count));
    tags.truncate(MAX_TAGS);

    // Guarantee Bangumi official `meta_tags` (e.g. "日本", "中国", "欧美", "韩国", "TV")
    // are always preserved alongside top user tags.
    if let Some(meta_arr) = meta_tags_val.and_then(|v| v.as_array()) {
        for raw in meta_arr {
            let Some(name) = raw.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            if !tags.iter().any(|t| t.name.eq_ignore_ascii_case(name)) {
                tags.push(TagCount {
                    name: name.to_string(),
                    count: 0,
                });
            }
        }
    }
    tags
}

fn extract_infobox_str(v: &Value) -> String {
    match v.get("infobox") {
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    }
}

/// Build an immutable, indexed, smoke-tested `archive.db` from a local Bangumi Archive directory
/// and optional Fribb `anime-list-full.json` community mapping file.
pub fn build_archive_db(
    archive_dir: &Path,
    output_db_path: &Path,
    version: &str,
    mappings_json_path: Option<&Path>,
) -> Result<ArchiveCounts> {
    build_archive_db_with_cutoff(
        archive_dir,
        output_db_path,
        version,
        mappings_json_path,
        DEFAULT_SEASON_CUTOFF_DAY,
    )
}

pub fn build_archive_db_with_cutoff(
    archive_dir: &Path,
    output_db_path: &Path,
    version: &str,
    mappings_json_path: Option<&Path>,
    season_cutoff_day: u32,
) -> Result<ArchiveCounts> {
    let subject_file = find_archive_file(
        archive_dir,
        &[
            "subject.jsonlines",
            "subjects.jsonlines",
            "subject.jsonl",
            "subjects.jsonl",
        ],
    )
    .with_context(|| format!("No subject.jsonlines found in {}", archive_dir.display()))?;

    if let Some(parent) = output_db_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if output_db_path.exists() {
        std::fs::remove_file(output_db_path)?;
    }

    let mut conn = Connection::open(output_db_path)?;
    conn.execute_batch(
        "PRAGMA journal_mode = OFF;
         PRAGMA synchronous = OFF;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -131072;",
    )?;
    conn.execute_batch(ARCHIVE_SCHEMA_SQL)?;

    // Track ANIME (type=2) and REAL (type=6) subject IDs so we skip MUSIC (type=3) CD tracks during episode ingest.
    let mut keep_episode_subjects: HashSet<i64> = HashSet::new();
    let mut anime_schedule_hints: HashMap<i64, ScheduleInfoboxHint> = HashMap::new();

    // 1. Subjects (100% of all 5 media types, dropping raw infobox & score_details)
    {
        let tx = conn.transaction()?;
        let mut insert_subject = tx.prepare(
            "INSERT OR REPLACE INTO subjects (
                aks_id, bgm_id, media_type_code, media_type, platform_code, format,
                name, name_cn, name_en, aliases_json, air_date, total_episodes, duration,
                score, rank, nsfw, summary, tags_json, official_website
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19)",
        )?;
        let mut insert_lookup = tx.prepare(
            "INSERT INTO name_lookup (norm_text, entity_type, aks_id, media_type, weight) VALUES (?1,'SUBJECT',?2,?3,?4)",
        )?;
        let mut insert_fts = tx.prepare(
            "INSERT INTO subjects_fts (aks_id, media_type, norm_text) VALUES (?1,?2,?3)",
        )?;

        let reader = BufReader::with_capacity(256 * 1024, File::open(&subject_file)?);
        for (line_no, line_res) in reader.lines().enumerate() {
            let line = line_res?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let rec: Value = serde_json::from_str(trimmed)
                .with_context(|| format!("Invalid JSON in subject file line {}", line_no + 1))?;
            let bgm_id = rec.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
            if bgm_id <= 0 {
                bail!("Invalid subject id at line {}", line_no + 1);
            }
            let media_type_code = rec.get("type").and_then(|v| v.as_i64()).unwrap_or(0);
            let platform_code = rec.get("platform").and_then(|v| v.as_i64()).unwrap_or(0);
            let media_type = decode_media_type(media_type_code);
            let format = decode_platform(media_type_code, platform_code);

            if matches!(media_type_code, 2 | 6) {
                keep_episode_subjects.insert(bgm_id);
            }

            let name = rec
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let raw_name_cn = rec
                .get("name_cn")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);

            let infobox = parse_infobox(&extract_infobox_str(&rec));
            if media_type_code == 2 {
                anime_schedule_hints.insert(
                    bgm_id,
                    ScheduleInfoboxHint {
                        weekday: infobox.broadcast_weekday,
                        time: infobox.broadcast_time.clone(),
                        station: infobox.tv_station.clone(),
                        country: infobox.origin_country_hint.clone(),
                    },
                );
            }
            let name_cn = raw_name_cn.or(infobox.zh_name);
            let name_en = infobox.en_name;
            let aliases = merge_aliases(infobox.aliases, Vec::new());

            let air_date = rec
                .get("date")
                .and_then(|v| v.as_str())
                .and_then(normalize_bangumi_date)
                .or(infobox.air_date);
            let total_episodes = rec
                .get("eps")
                .and_then(|v| v.as_i64())
                .filter(|&n| n > 0)
                .or(infobox.total_episodes);
            let score = rec
                .get("score")
                .and_then(|v| v.as_f64())
                .filter(|&s| s > 0.0);
            let rank = rec.get("rank").and_then(|v| v.as_i64()).filter(|&r| r > 0);
            let nsfw = rec.get("nsfw").and_then(|v| v.as_bool()).unwrap_or(false);
            let summary = rec
                .get("summary")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| truncate_chars(s, MAX_SUMMARY_CHARS));
            let tags = parse_top_tags(rec.get("tags"), rec.get("meta_tags"));
            let aks_id = aks_subject_id_from_bgm(bgm_id);

            insert_subject.execute(params![
                aks_id,
                bgm_id,
                media_type_code,
                media_type,
                platform_code,
                format,
                name,
                name_cn,
                name_en,
                serde_json::to_string(&aliases)?,
                air_date,
                total_episodes,
                infobox.duration,
                score,
                rank,
                i64::from(nsfw),
                summary,
                serde_json::to_string(&tags)?,
                infobox.official_website
            ])?;

            let mut norm_parts = Vec::new();
            let mut seen_norm = HashSet::new();
            for (text, weight) in [
                (
                    Some(name.as_str()),
                    if media_type_code == 2 { 1.0 } else { 0.8 },
                ),
                (
                    name_cn.as_deref(),
                    if media_type_code == 2 { 1.0 } else { 0.8 },
                ),
                (
                    name_en.as_deref(),
                    if media_type_code == 2 { 0.95 } else { 0.75 },
                ),
            ] {
                if let Some(t) = text {
                    let n = normalize_search_text(t);
                    if !n.is_empty() && seen_norm.insert(n.clone()) {
                        insert_lookup.execute(params![n, aks_id, media_type, weight])?;
                        norm_parts.push(n);
                    }
                }
            }
            for alias in &aliases {
                let n = normalize_search_text(alias);
                if !n.is_empty() && seen_norm.insert(n.clone()) {
                    insert_lookup.execute(params![n, aks_id, media_type, 0.7])?;
                    norm_parts.push(n);
                }
            }
            if !norm_parts.is_empty() {
                insert_fts.execute(params![aks_id, media_type, norm_parts.join(" ")])?;
            }
        }
        drop(insert_subject);
        drop(insert_lookup);
        drop(insert_fts);
        tx.commit()?;
    }

    // 2. Episodes (100% of ANIME & REAL subjects; skip MUSIC tracks / book chapters)
    if let Some(ep_file) = find_archive_file(
        archive_dir,
        &[
            "episode.jsonlines",
            "episodes.jsonlines",
            "episode.jsonl",
            "episodes.jsonl",
        ],
    ) {
        let tx = conn.transaction()?;
        let mut insert_ep = tx.prepare(
            "INSERT OR REPLACE INTO episodes (
                aks_id, bgm_id, subject_aks_id, subject_bgm_id, ep_type_code, episode_type,
                sort, ep_number, name, name_cn, air_date, duration, description
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
        )?;
        let reader = BufReader::with_capacity(256 * 1024, File::open(&ep_file)?);
        for (line_no, line_res) in reader.lines().enumerate() {
            let line = line_res?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let rec: Value = serde_json::from_str(trimmed)
                .with_context(|| format!("Invalid JSON in episode file line {}", line_no + 1))?;
            let subject_bgm_id = rec.get("subject_id").and_then(|v| v.as_i64()).unwrap_or(0);
            if !keep_episode_subjects.contains(&subject_bgm_id) {
                continue;
            }
            let bgm_id = rec.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
            if bgm_id <= 0 {
                continue;
            }
            let ep_type_code = rec.get("type").and_then(|v| v.as_i64()).unwrap_or(0);
            let sort = rec.get("sort").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let ep_number = rec.get("ep").and_then(|v| v.as_i64()).filter(|&n| n > 0);
            let name = rec
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let name_cn = rec
                .get("name_cn")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let air_date = rec
                .get("airdate")
                .and_then(|v| v.as_str())
                .and_then(normalize_bangumi_date);
            let duration = rec
                .get("duration")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let description = rec
                .get("description")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| truncate_chars(s, 800));

            insert_ep.execute(params![
                aks_episode_id_from_bgm(bgm_id),
                bgm_id,
                aks_subject_id_from_bgm(subject_bgm_id),
                subject_bgm_id,
                ep_type_code,
                decode_episode_type(ep_type_code),
                sort,
                ep_number,
                name,
                name_cn,
                air_date,
                duration,
                description
            ])?;
        }
        drop(insert_ep);
        tx.commit()?;
    }

    // 3. Persons (individuals, companies, groups)
    if let Some(person_file) = find_archive_file(
        archive_dir,
        &[
            "person.jsonlines",
            "persons.jsonlines",
            "person.jsonl",
            "persons.jsonl",
        ],
    ) {
        let tx = conn.transaction()?;
        let mut insert_person = tx.prepare(
            "INSERT OR REPLACE INTO persons (
                aks_id, bgm_id, person_type_code, kind, name, name_cn, aliases_json, careers_json, summary
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        )?;
        let mut insert_lookup = tx.prepare(
            "INSERT INTO name_lookup (norm_text, entity_type, aks_id, media_type, weight) VALUES (?1,'PERSON',?2,'',?3)",
        )?;
        let mut insert_fts =
            tx.prepare("INSERT INTO persons_fts (aks_id, norm_text) VALUES (?1,?2)")?;

        let reader = BufReader::with_capacity(256 * 1024, File::open(&person_file)?);
        for (line_no, line_res) in reader.lines().enumerate() {
            let line = line_res?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let rec: Value = serde_json::from_str(trimmed)
                .with_context(|| format!("Invalid JSON in person file line {}", line_no + 1))?;
            let bgm_id = rec.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
            if bgm_id <= 0 {
                continue;
            }
            let person_type_code = rec.get("type").and_then(|v| v.as_i64()).unwrap_or(1);
            let kind = decode_person_type(person_type_code);
            let name = rec
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let infobox = parse_infobox(&extract_infobox_str(&rec));
            let name_cn = infobox.zh_name;
            let aliases = infobox.aliases;
            let careers: Vec<String> = rec
                .get("career")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|c| c.as_str().map(|s| s.to_ascii_uppercase()))
                        .collect()
                })
                .unwrap_or_default();
            let summary = rec
                .get("summary")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| truncate_chars(s, 1200));
            let aks_id = aks_person_id_from_bgm(bgm_id);

            insert_person.execute(params![
                aks_id,
                bgm_id,
                person_type_code,
                kind,
                name,
                name_cn,
                serde_json::to_string(&aliases)?,
                serde_json::to_string(&careers)?,
                summary
            ])?;

            let mut norm_parts = Vec::new();
            let mut seen = HashSet::new();
            for text in [Some(name.as_str()), name_cn.as_deref()]
                .into_iter()
                .flatten()
            {
                let n = normalize_search_text(text);
                if !n.is_empty() && seen.insert(n.clone()) {
                    insert_lookup.execute(params![n, aks_id, 0.9])?;
                    norm_parts.push(n.clone());
                }
                if is_latin_text(text) {
                    let folded = fold_romaji_long_vowels(&n);
                    if !folded.is_empty() && folded != n && seen.insert(folded.clone()) {
                        insert_lookup.execute(params![folded, aks_id, 0.78])?;
                        norm_parts.push(folded);
                    }
                }
            }
            for alias in &aliases {
                let n = normalize_search_text(alias);
                if !n.is_empty() && seen.insert(n.clone()) {
                    insert_lookup.execute(params![n, aks_id, 0.65])?;
                    norm_parts.push(n.clone());
                }
                if is_latin_text(alias) {
                    let folded = fold_romaji_long_vowels(&n);
                    if !folded.is_empty() && folded != n && seen.insert(folded.clone()) {
                        insert_lookup.execute(params![folded, aks_id, 0.60])?;
                        norm_parts.push(folded);
                    }
                }
            }
            if !norm_parts.is_empty() {
                insert_fts.execute(params![aks_id, norm_parts.join(" ")])?;
            }
        }
        drop(insert_person);
        drop(insert_lookup);
        drop(insert_fts);
        tx.commit()?;
    }

    // 4. Characters
    if let Some(char_file) = find_archive_file(
        archive_dir,
        &[
            "character.jsonlines",
            "characters.jsonlines",
            "character.jsonl",
            "characters.jsonl",
        ],
    ) {
        let tx = conn.transaction()?;
        let mut insert_char = tx.prepare(
            "INSERT OR REPLACE INTO characters (
                aks_id, bgm_id, role_code, name, name_cn, aliases_json, gender, summary
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        )?;
        let mut insert_lookup = tx.prepare(
            "INSERT INTO name_lookup (norm_text, entity_type, aks_id, media_type, weight) VALUES (?1,'CHARACTER',?2,'',?3)",
        )?;
        let mut insert_fts =
            tx.prepare("INSERT INTO characters_fts (aks_id, norm_text) VALUES (?1,?2)")?;

        let reader = BufReader::with_capacity(256 * 1024, File::open(&char_file)?);
        for (line_no, line_res) in reader.lines().enumerate() {
            let line = line_res?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let rec: Value = serde_json::from_str(trimmed)
                .with_context(|| format!("Invalid JSON in character file line {}", line_no + 1))?;
            let bgm_id = rec.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
            if bgm_id <= 0 {
                continue;
            }
            let role_code = rec.get("role").and_then(|v| v.as_i64()).unwrap_or(1);
            let name = rec
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let infobox = parse_infobox(&extract_infobox_str(&rec));
            let name_cn = infobox.zh_name;
            let aliases = infobox.aliases;
            let summary = rec
                .get("summary")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| truncate_chars(s, 1200));
            let aks_id = aks_character_id_from_bgm(bgm_id);

            insert_char.execute(params![
                aks_id,
                bgm_id,
                role_code,
                name,
                name_cn,
                serde_json::to_string(&aliases)?,
                Option::<String>::None,
                summary
            ])?;

            let mut norm_parts = Vec::new();
            let mut seen = HashSet::new();
            for text in [Some(name.as_str()), name_cn.as_deref()]
                .into_iter()
                .flatten()
            {
                let n = normalize_search_text(text);
                if !n.is_empty() && seen.insert(n.clone()) {
                    insert_lookup.execute(params![n, aks_id, 0.85])?;
                    norm_parts.push(n.clone());
                }
                if is_latin_text(text) {
                    let folded = fold_romaji_long_vowels(&n);
                    if !folded.is_empty() && folded != n && seen.insert(folded.clone()) {
                        insert_lookup.execute(params![folded, aks_id, 0.78])?;
                        norm_parts.push(folded);
                    }
                }
            }
            for alias in &aliases {
                let n = normalize_search_text(alias);
                if !n.is_empty() && seen.insert(n.clone()) {
                    insert_lookup.execute(params![n, aks_id, 0.6])?;
                    norm_parts.push(n.clone());
                }
                if is_latin_text(alias) {
                    let folded = fold_romaji_long_vowels(&n);
                    if !folded.is_empty() && folded != n && seen.insert(folded.clone()) {
                        insert_lookup.execute(params![folded, aks_id, 0.56])?;
                        norm_parts.push(folded);
                    }
                }
            }
            if !norm_parts.is_empty() {
                insert_fts.execute(params![aks_id, norm_parts.join(" ")])?;
            }
        }
        drop(insert_char);
        drop(insert_lookup);
        drop(insert_fts);
        tx.commit()?;
    }

    // 5. Relation edge tables
    if let Some(f) = find_archive_file(
        archive_dir,
        &[
            "subject-relations.jsonlines",
            "subject_relation.jsonlines",
            "subject-relations.jsonl",
            "subject_relation.jsonl",
        ],
    ) {
        let tx = conn.transaction()?;
        let mut stmt = tx.prepare(
            "INSERT OR IGNORE INTO subject_relations (subject_bgm_id, related_subject_bgm_id, relation_type_code) VALUES (?1,?2,?3)",
        )?;
        let reader = BufReader::with_capacity(256 * 1024, File::open(f)?);
        for line_res in reader.lines() {
            let line = line_res?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let rec: Value = serde_json::from_str(trimmed)?;
            let s = rec.get("subject_id").and_then(|v| v.as_i64()).unwrap_or(0);
            let rs = rec
                .get("related_subject_id")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let rt = rec
                .get("relation_type")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            if s > 0 && rs > 0 {
                stmt.execute(params![s, rs, rt])?;
            }
        }
        drop(stmt);
        tx.commit()?;
    }

    if let Some(f) = find_archive_file(
        archive_dir,
        &[
            "subject-persons.jsonlines",
            "subject_person.jsonlines",
            "subject-persons.jsonl",
            "subject_person.jsonl",
        ],
    ) {
        let tx = conn.transaction()?;
        let mut stmt = tx.prepare(
            "INSERT OR IGNORE INTO subject_persons (subject_bgm_id, person_bgm_id, position_code) VALUES (?1,?2,?3)",
        )?;
        let reader = BufReader::with_capacity(256 * 1024, File::open(f)?);
        for line_res in reader.lines() {
            let line = line_res?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let rec: Value = serde_json::from_str(trimmed)?;
            let s = rec.get("subject_id").and_then(|v| v.as_i64()).unwrap_or(0);
            let p = rec.get("person_id").and_then(|v| v.as_i64()).unwrap_or(0);
            let pos = rec.get("position").and_then(|v| v.as_i64()).unwrap_or(0);
            if s > 0 && p > 0 {
                stmt.execute(params![s, p, pos])?;
            }
        }
        drop(stmt);
        tx.commit()?;
    }

    if let Some(f) = find_archive_file(
        archive_dir,
        &[
            "subject-characters.jsonlines",
            "subject_character.jsonlines",
            "subject-characters.jsonl",
            "subject_character.jsonl",
        ],
    ) {
        let tx = conn.transaction()?;
        let mut stmt = tx.prepare(
            "INSERT OR IGNORE INTO subject_characters (subject_bgm_id, character_bgm_id, role_type_code) VALUES (?1,?2,?3)",
        )?;
        let reader = BufReader::with_capacity(256 * 1024, File::open(f)?);
        for line_res in reader.lines() {
            let line = line_res?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let rec: Value = serde_json::from_str(trimmed)?;
            let s = rec.get("subject_id").and_then(|v| v.as_i64()).unwrap_or(0);
            let c = rec
                .get("character_id")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let role = rec
                .get("type")
                .or_else(|| rec.get("role_type"))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            if s > 0 && c > 0 {
                stmt.execute(params![s, c, role])?;
            }
        }
        drop(stmt);
        tx.commit()?;
    }

    let mut person_chars_present = false;
    if let Some(f) = find_archive_file(
        archive_dir,
        &[
            "person-characters.jsonlines",
            "person_character.jsonlines",
            "person-characters.jsonl",
            "person_character.jsonl",
        ],
    ) {
        person_chars_present = true;
        let tx = conn.transaction()?;
        let mut stmt = tx.prepare(
            "INSERT OR IGNORE INTO person_characters (person_bgm_id, subject_bgm_id, character_bgm_id, summary) VALUES (?1,?2,?3,?4)",
        )?;
        let reader = BufReader::with_capacity(256 * 1024, File::open(f)?);
        for line_res in reader.lines() {
            let line = line_res?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let rec: Value = serde_json::from_str(trimmed)?;
            let p = rec.get("person_id").and_then(|v| v.as_i64()).unwrap_or(0);
            let s = rec.get("subject_id").and_then(|v| v.as_i64()).unwrap_or(0);
            let c = rec
                .get("character_id")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let sum = rec
                .get("summary")
                .and_then(|v| v.as_str())
                .map(|v| truncate_chars(v, 200));
            if p > 0 && s > 0 && c > 0 {
                stmt.execute(params![p, s, c, sum])?;
            }
        }
        drop(stmt);
        tx.commit()?;
    }

    // 6. Optional community mapping file (supports Rhilip/BangumiExtLinker and legacy Fribb format)
    if let Some(map_path) = mappings_json_path {
        if map_path.is_file() {
            let content = std::fs::read_to_string(map_path)?;
            let entries: Vec<Value> = serde_json::from_str(&content).with_context(|| {
                format!("Invalid community mappings JSON at {}", map_path.display())
            })?;
            let tx = conn.transaction()?;
            let mut stmt = tx.prepare(
                "INSERT OR REPLACE INTO community_mappings (
                    bgm_id, mal_id, anilist_id, anidb_id, tmdb_id, tmdb_type, tmdb_season, tmdb_episode_offset
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            )?;
            let mut inserted = 0usize;
            for entry in &entries {
                let Some(obj) = entry.as_object() else {
                    continue;
                };
                let Some(bgm_id) = extract_optional_i64(obj.get("bgm_id"))
                    .or_else(|| extract_optional_i64(obj.get("bangumi_id")))
                else {
                    continue;
                };
                let mal_id = extract_optional_i64(obj.get("mal_id"));
                let anilist_id = extract_optional_i64(obj.get("anilist_id"));
                let anidb_id = extract_optional_i64(obj.get("anidb_id"));
                let (tmdb_id, tmdb_type, tmdb_season, tmdb_episode_offset) =
                    extract_community_tmdb(entry);
                stmt.execute(params![
                    bgm_id,
                    mal_id,
                    anilist_id,
                    anidb_id,
                    tmdb_id,
                    tmdb_type,
                    tmdb_season,
                    tmdb_episode_offset
                ])?;
                inserted += 1;
            }
            drop(stmt);
            tx.commit()?;
            tracing::info!(
                total_entries = entries.len(),
                mapped_bangumi = inserted,
                "Processed community mappings"
            );
        }
    }

    // 7. Offline precomputation (BL-2): materialize default Anime Works, cross-work relations, and Character->Work prominence.
    materialize_works_and_character_attributions(&mut conn)?;

    // 7b. Offline precomputation (Schedule / Schema v3): materialize anime_schedule_meta for fast timetable queries.
    materialize_anime_schedule_meta(&mut conn, &anime_schedule_hints, season_cutoff_day)?;

    // Metadata
    conn.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES ('schema_version', ?1)",
        params![ARCHIVE_SCHEMA_VERSION],
    )?;
    conn.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES ('season_cutoff_day', ?1)",
        params![season_cutoff_day.clamp(1, 25).to_string()],
    )?;
    conn.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES ('version', ?1)",
        params![version],
    )?;
    conn.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES ('built_at', ?1)",
        params![Utc::now().to_rfc3339()],
    )?;
    conn.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES ('person_characters_available', ?1)",
        params![if person_chars_present {
            "true"
        } else {
            "false"
        }],
    )?;

    conn.execute_batch("PRAGMA optimize; VACUUM;")?;
    drop(conn);

    ArchiveDb::smoke_test(output_db_path)
}

fn extract_optional_i64(val: Option<&Value>) -> Option<i64> {
    match val? {
        Value::Number(n) => n.as_i64().filter(|&id| id > 0),
        Value::String(s) => s.trim().parse::<i64>().ok().filter(|&id| id > 0),
        Value::Array(arr) => arr.iter().find_map(|item| extract_optional_i64(Some(item))),
        _ => None,
    }
}

/// Parse a `BangumiExtLinker` TMDB path such as:
/// - `"tv/95479/season/1"` -> `(Some(95479), Some("tv"), Some(1), None)`
/// - `"tv/203737/season/1/episode/12"` -> `(Some(203737), Some("tv"), Some(1), Some(11))`
/// - `"movie/533514"` -> `(Some(533514), Some("movie"), None, None)`
fn parse_ext_linker_tmdb_path(
    raw: &str,
) -> (Option<i64>, Option<&'static str>, Option<i64>, Option<i64>) {
    let trimmed = raw.trim().trim_start_matches('/');
    let parts: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() < 2 {
        return (None, None, None, None);
    }
    let kind = match parts[0].to_ascii_lowercase().as_str() {
        "tv" => "tv",
        "movie" => "movie",
        _ => return (None, None, None, None),
    };
    let Ok(id) = parts[1].parse::<i64>() else {
        return (None, None, None, None);
    };
    if id <= 0 {
        return (None, None, None, None);
    }
    let mut season: Option<i64> = None;
    let mut episode_offset: Option<i64> = None;
    let mut i = 2;
    while i + 1 < parts.len() {
        match parts[i].to_ascii_lowercase().as_str() {
            "season" => {
                if let Ok(s) = parts[i + 1].parse::<i64>() {
                    if s >= 0 {
                        season = Some(s);
                    }
                }
            }
            "episode" => {
                if let Ok(ep) = parts[i + 1].parse::<i64>() {
                    if ep > 1 {
                        episode_offset = Some(ep - 1);
                    }
                }
            }
            _ => {}
        }
        i += 2;
    }
    (Some(id), Some(kind), season, episode_offset)
}

fn extract_community_tmdb(
    row: &Value,
) -> (Option<i64>, Option<&'static str>, Option<i64>, Option<i64>) {
    if let Some(Value::String(path)) = row.get("tmdb_id") {
        let parsed = parse_ext_linker_tmdb_path(path);
        if parsed.0.is_some() {
            return parsed;
        }
    }
    let (id, kind) = extract_fribb_tmdb(row);
    (id, kind, None, None)
}

fn extract_fribb_tmdb(row: &Value) -> (Option<i64>, Option<&'static str>) {
    let Some(val) = row.get("themoviedb_id") else {
        return (None, None);
    };
    match val {
        Value::Object(map) => {
            if let Some(id) = extract_optional_i64(map.get("tv")) {
                (Some(id), Some("tv"))
            } else if let Some(id) = extract_optional_i64(map.get("movie")) {
                (Some(id), Some("movie"))
            } else {
                (None, None)
            }
        }
        other => {
            let Some(id) = extract_optional_i64(Some(other)) else {
                return (None, None);
            };
            let is_movie = row
                .get("type")
                .and_then(|v| v.as_str())
                .map(|k| k.eq_ignore_ascii_case("MOVIE"))
                .unwrap_or(false);
            (Some(id), Some(if is_movie { "movie" } else { "tv" }))
        }
    }
}

const MIN_FULL_DUMP_BYTES: u64 = 50_000_000;

fn derive_bangumi_version(asset_name: &str, release: &Value) -> String {
    if let Some(v) = asset_name
        .strip_prefix("dump-")
        .and_then(|s| s.strip_suffix(".zip"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return v.to_string();
    }
    if let Some(tag) = release
        .get("tag_name")
        .and_then(|v| v.as_str())
        .map(|s| s.trim_start_matches('v').replace(['/', ' '], "-"))
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("archive"))
    {
        return tag;
    }
    Utc::now().format("%Y-%m-%d").to_string()
}

/// Select the latest valid Bangumi Archive zip asset and derive a snapshot version string.
/// Supports both GitHub release JSON (rolling `archive` tag with oldest-to-newest assets)
/// and direct asset JSON (such as `bangumi/Archive/master/aux/latest.json`).
pub(crate) fn select_latest_bangumi_asset(release: &Value) -> Result<(String, String)> {
    if let (Some(name), Some(url)) = (
        release
            .get("name")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty()),
        release
            .get("browser_download_url")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty()),
    ) {
        let version = derive_bangumi_version(name, release);
        return Ok((version, url.to_string()));
    }

    let assets = release
        .get("assets")
        .and_then(|v| v.as_array())
        .context("No assets found in latest bangumi/Archive release")?;

    let zip_candidates: Vec<(&str, &str, u64, &str)> = assets
        .iter()
        .filter_map(|a| {
            let name = a.get("name")?.as_str()?.trim();
            let url = a.get("browser_download_url")?.as_str()?.trim();
            if !name.ends_with(".zip") || url.is_empty() {
                return None;
            }
            let size = a.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
            let updated_at = a.get("updated_at").and_then(|v| v.as_str()).unwrap_or("");
            Some((name, url, size, updated_at))
        })
        .collect();

    let full_dumps: Vec<_> = zip_candidates
        .iter()
        .copied()
        .filter(|(name, _, size, _)| name.starts_with("dump-") && *size >= MIN_FULL_DUMP_BYTES)
        .collect();

    let pool = if full_dumps.is_empty() {
        &zip_candidates
    } else {
        &full_dumps
    };

    let (chosen_name, chosen_url, _, _) = pool
        .iter()
        .copied()
        .max_by(|a, b| (a.0, a.3).cmp(&(b.0, b.3)))
        .context("No .zip asset found in latest bangumi/Archive release")?;

    let version = derive_bangumi_version(chosen_name, release);
    Ok((version, chosen_url.to_string()))
}

/// Download latest bangumi/Archive GitHub release zip + Fribb anime-lists JSON and extract into `extract_dir`.
pub async fn download_latest_bangumi_archive(
    release_api_url: &str,
    fribb_url: &str,
    download_dir: &Path,
) -> Result<(String, PathBuf, Option<PathBuf>)> {
    std::fs::create_dir_all(download_dir)?;
    let client = reqwest::Client::builder()
        .user_agent("anime-knowledge-service/0.1")
        .build()?;

    let mut req = client.get(release_api_url);
    if let Ok(token) = std::env::var("GITHUB_TOKEN") {
        let trimmed = token.trim();
        if !trimmed.is_empty() {
            req = req.bearer_auth(trimmed);
        }
    }
    let release: Value = req.send().await?.error_for_status()?.json().await?;
    let (version, asset_url) = select_latest_bangumi_asset(&release)?;
    tracing::info!(version = %version, asset_url = %asset_url, "Resolved latest bangumi/Archive release asset");

    let zip_path = download_dir.join(format!("bangumi-{version}.zip"));
    let resp = client.get(&asset_url).send().await?.error_for_status()?;
    let mut file = File::create(&zip_path)?;
    use futures_util::StreamExt;
    use std::io::Write;
    let mut downloaded_bytes = 0u64;
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let bytes = chunk?;
        downloaded_bytes += bytes.len() as u64;
        file.write_all(&bytes)?;
    }
    drop(file);
    tracing::info!(version = %version, bytes = downloaded_bytes, "Downloaded Bangumi Archive zip");

    let extract_dir = download_dir.join(format!("extract-{version}"));
    if extract_dir.exists() {
        std::fs::remove_dir_all(&extract_dir)?;
    }
    std::fs::create_dir_all(&extract_dir)?;
    let zip_file = File::open(&zip_path)?;
    let mut archive = zip::ZipArchive::new(zip_file)?;
    let mut extracted_files = 0usize;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        if entry.is_dir() {
            continue;
        }
        let name = match entry.enclosed_name() {
            Some(p) => p.file_name().map(PathBuf::from),
            None => continue,
        };
        let Some(filename) = name else { continue };
        let out_path = extract_dir.join(filename);
        let mut out = File::create(&out_path)?;
        std::io::copy(&mut entry, &mut out)?;
        extracted_files += 1;
    }
    tracing::info!(version = %version, files = extracted_files, "Extracted Bangumi Archive zip");

    let mappings_path = download_dir.join("anime-list-full.json");
    let mappings_opt = match client.get(fribb_url).send().await {
        Ok(r) if r.status().is_success() => {
            let bytes = r.bytes().await?;
            std::fs::write(&mappings_path, &bytes)?;
            Some(mappings_path)
        }
        Ok(r) => {
            tracing::warn!(
                "Fribb anime-lists fetch returned HTTP {}, skipping",
                r.status()
            );
            None
        }
        Err(err) => {
            tracing::warn!("Fribb anime-lists fetch failed: {err}, skipping");
            None
        }
    };

    Ok((version, extract_dir, mappings_opt))
}

fn materialize_works_and_character_attributions(conn: &mut Connection) -> Result<()> {
    use std::collections::{BTreeSet, HashMap, VecDeque};

    #[derive(Clone)]
    struct AnimeNode {
        bgm_id: i64,
        aks_id: String,
        format: String,
        name: String,
        name_cn: Option<String>,
        name_en: Option<String>,
        aliases: Vec<String>,
        summary: Option<String>,
        air_date: Option<String>,
    }

    let mut nodes: HashMap<i64, AnimeNode> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT bgm_id, aks_id, format, name, name_cn, name_en, aliases_json, summary, air_date
             FROM subjects WHERE media_type_code = 2",
        )?;
        let rows = stmt.query_map([], |r| {
            let aliases_json: String = r.get(6)?;
            Ok(AnimeNode {
                bgm_id: r.get(0)?,
                aks_id: r.get(1)?,
                format: r.get(2)?,
                name: r.get(3)?,
                name_cn: r.get(4)?,
                name_en: r.get(5)?,
                aliases: serde_json::from_str(&aliases_json).unwrap_or_default(),
                summary: r.get(7)?,
                air_date: r.get(8)?,
            })
        })?;
        for row in rows {
            let node = row?;
            nodes.insert(node.bgm_id, node);
        }
    }

    let mut strong_adj: HashMap<i64, Vec<i64>> = HashMap::new();
    let mut is_summary_node: HashSet<i64> = HashSet::new();
    let mut is_side_story_node: HashSet<i64> = HashSet::new();
    let mut all_anime_edges: Vec<(i64, i64, String)> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT subject_bgm_id, related_subject_bgm_id, relation_type_code FROM subject_relations",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for row in rows {
            let (s, rs, code) = row?;
            if !nodes.contains_key(&s) || !nodes.contains_key(&rs) {
                continue;
            }
            let rel_code = decode_subject_relation(code);
            all_anime_edges.push((s, rs, rel_code.clone()));
            if is_strong_work_relation(&rel_code) {
                strong_adj.entry(s).or_default().push(rs);
                strong_adj.entry(rs).or_default().push(s);
                match rel_code.as_str() {
                    "SUMMARY" => {
                        is_summary_node.insert(rs);
                    }
                    "FULL_STORY" => {
                        is_summary_node.insert(s);
                    }
                    "SIDE_STORY" => {
                        is_side_story_node.insert(rs);
                    }
                    "MAIN_STORY" => {
                        is_side_story_node.insert(s);
                    }
                    _ => {}
                }
            }
        }
    }

    // Only count a prequel as disqualifying if it is itself a main entry (not summary/side story)
    // and aired on or before the sequel (prevents future prequel movies from demoting TV S1).
    let mut has_earlier_prequel: HashSet<i64> = HashSet::new();
    for (s, rs, rel_code) in &all_anime_edges {
        let (prequel_id, sequel_id) = match rel_code.as_str() {
            "PREQUEL" => (*rs, *s),
            "SEQUEL" => (*s, *rs),
            _ => continue,
        };
        if is_summary_node.contains(&prequel_id) || is_side_story_node.contains(&prequel_id) {
            continue;
        }
        let pre_date = nodes[&prequel_id].air_date.as_deref();
        let seq_date = nodes[&sequel_id].air_date.as_deref();
        let is_earlier = match (pre_date, seq_date) {
            (Some(pd), Some(sd)) => pd <= sd,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => prequel_id < sequel_id,
        };
        if is_earlier {
            has_earlier_prequel.insert(sequel_id);
        }
    }

    let mut sorted_ids: Vec<i64> = nodes.keys().copied().collect();
    sorted_ids.sort();
    let mut visited: HashSet<i64> = HashSet::new();
    let mut work_id_by_bgm: HashMap<i64, String> = HashMap::new();
    let mut root_bgm_by_work: HashMap<String, i64> = HashMap::new();
    let mut first_year_by_work: HashMap<String, Option<i64>> = HashMap::new();

    {
        let tx = conn.transaction()?;
        let mut ins_work = tx.prepare(
            "INSERT OR REPLACE INTO archive_works (
                aks_work_id, root_bgm_id, name, name_cn, name_en, aliases_json, summary, first_air_year, member_count
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        )?;
        let mut ins_member = tx.prepare(
            "INSERT OR REPLACE INTO archive_work_members (
                subject_aks_id, subject_bgm_id, work_aks_id, relation_to_work, air_date
             ) VALUES (?1,?2,?3,?4,?5)",
        )?;
        let mut ins_lookup = tx.prepare(
            "INSERT INTO name_lookup (norm_text, entity_type, aks_id, media_type, weight) VALUES (?1,'WORK',?2,'ANIME',?3)",
        )?;
        let mut ins_fts = tx.prepare("INSERT INTO works_fts (aks_id, norm_text) VALUES (?1,?2)")?;

        for seed in sorted_ids {
            if !visited.insert(seed) {
                continue;
            }
            let mut comp: Vec<i64> = Vec::new();
            let mut queue = VecDeque::new();
            queue.push_back(seed);
            while let Some(cur) = queue.pop_front() {
                comp.push(cur);
                if comp.len() >= 50 {
                    break;
                }
                if let Some(neighbors) = strong_adj.get(&cur) {
                    let mut sorted_n = neighbors.clone();
                    sorted_n.sort();
                    for n in sorted_n {
                        if comp.len() + queue.len() >= 50 {
                            break;
                        }
                        if visited.insert(n) {
                            queue.push_back(n);
                        }
                    }
                }
            }

            let root_bgm = *comp
                .iter()
                .min_by_key(|&&id| {
                    let n = &nodes[&id];
                    (
                        u8::from(is_summary_node.contains(&id)),
                        u8::from(is_side_story_node.contains(&id)),
                        u8::from(n.format != "TV"),
                        u8::from(has_earlier_prequel.contains(&id)),
                        n.air_date.as_deref().unwrap_or("9999-99-99"),
                        id,
                    )
                })
                .unwrap();
            let root = &nodes[&root_bgm];
            let work_id = aks_work_id(&format!("bgm:{root_bgm}"));
            let first_air_year = comp
                .iter()
                .filter_map(|id| {
                    nodes[id]
                        .air_date
                        .as_deref()
                        .and_then(|d| d.get(0..4))
                        .and_then(|y| y.parse::<i64>().ok())
                })
                .min();

            let mut all_aliases: Vec<String> = root.aliases.clone();
            let mut norm_parts = Vec::new();
            let mut seen_norm = HashSet::new();
            for &id in &comp {
                let n = &nodes[&id];
                let rel_to_work = if id == root_bgm {
                    "MAIN"
                } else if n.format == "MOVIE" {
                    "MOVIE"
                } else if n.format == "OVA" {
                    "OVA"
                } else {
                    "SEQUEL"
                };
                ins_member.execute(params![
                    n.aks_id,
                    n.bgm_id,
                    work_id,
                    rel_to_work,
                    n.air_date
                ])?;
                work_id_by_bgm.insert(id, work_id.clone());

                let weight = if id == root_bgm { 1.0 } else { 0.85 };
                for candidate in [
                    Some(n.name.as_str()),
                    n.name_cn.as_deref(),
                    n.name_en.as_deref(),
                ]
                .into_iter()
                .flatten()
                {
                    let norm = normalize_search_text(candidate);
                    if !norm.is_empty() && seen_norm.insert(norm.clone()) {
                        ins_lookup.execute(params![norm, work_id, weight])?;
                        norm_parts.push(norm);
                    }
                    if id != root_bgm
                        && all_aliases.len() < 30
                        && !all_aliases.contains(&candidate.to_string())
                    {
                        all_aliases.push(candidate.to_string());
                    }
                }
                for alias in &n.aliases {
                    let norm = normalize_search_text(alias);
                    if !norm.is_empty() && seen_norm.insert(norm.clone()) {
                        ins_lookup.execute(params![norm, work_id, 0.7])?;
                        norm_parts.push(norm);
                    }
                }
            }

            ins_work.execute(params![
                work_id,
                root_bgm,
                root.name,
                root.name_cn,
                root.name_en,
                serde_json::to_string(&all_aliases)?,
                root.summary,
                first_air_year,
                comp.len() as i64
            ])?;
            if !norm_parts.is_empty() {
                ins_fts.execute(params![work_id, norm_parts.join(" ")])?;
            }
            root_bgm_by_work.insert(work_id.clone(), root_bgm);
            first_year_by_work.insert(work_id, first_air_year);
        }

        drop(ins_work);
        drop(ins_member);
        drop(ins_lookup);
        drop(ins_fts);
        tx.commit()?;
    }

    {
        let tx = conn.transaction()?;
        let mut ins_wrel = tx.prepare(
            "INSERT OR IGNORE INTO archive_work_relations (work_aks_id, related_work_aks_id, relation_code) VALUES (?1,?2,?3)",
        )?;
        for (s, rs, rel_code) in all_anime_edges {
            if let (Some(wa), Some(wb)) = (work_id_by_bgm.get(&s), work_id_by_bgm.get(&rs)) {
                if wa != wb {
                    ins_wrel.execute(params![wa, wb, rel_code])?;
                }
            }
        }
        drop(ins_wrel);
        tx.commit()?;
    }

    struct CharWorkAgg {
        character_aks_id: String,
        character_bgm_id: i64,
        work_aks_id: String,
        highest_role_code: i64,
        subject_ids: BTreeSet<String>,
        in_root: bool,
    }
    let mut aggs: HashMap<(String, String), CharWorkAgg> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT c.aks_id, sc.character_bgm_id, wm.work_aks_id, sc.role_type_code, s.aks_id, sc.subject_bgm_id
             FROM subject_characters sc
             JOIN characters c ON c.bgm_id = sc.character_bgm_id
             JOIN archive_work_members wm ON wm.subject_bgm_id = sc.subject_bgm_id
             JOIN subjects s ON s.bgm_id = sc.subject_bgm_id",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let char_aks: String = r.get(0)?;
            let char_bgm: i64 = r.get(1)?;
            let work_aks: String = r.get(2)?;
            let raw_role: i64 = r.get(3)?;
            let role_code = if (1..=3).contains(&raw_role) {
                raw_role
            } else {
                4
            };
            let subj_aks: String = r.get(4)?;
            let subj_bgm: i64 = r.get(5)?;
            let in_root = root_bgm_by_work.get(&work_aks) == Some(&subj_bgm);

            let entry = aggs
                .entry((char_aks.clone(), work_aks.clone()))
                .or_insert_with(|| CharWorkAgg {
                    character_aks_id: char_aks,
                    character_bgm_id: char_bgm,
                    work_aks_id: work_aks,
                    highest_role_code: role_code,
                    subject_ids: BTreeSet::new(),
                    in_root: false,
                });
            entry.highest_role_code = entry.highest_role_code.min(role_code);
            entry.subject_ids.insert(subj_aks);
            entry.in_root |= in_root;
        }
    }

    let mut by_char: HashMap<String, Vec<CharWorkAgg>> = HashMap::new();
    for agg in aggs.into_values() {
        by_char
            .entry(agg.character_aks_id.clone())
            .or_default()
            .push(agg);
    }

    let tx = conn.transaction()?;
    let mut ins_cw = tx.prepare(
        "INSERT OR REPLACE INTO archive_character_works (
            character_aks_id, character_bgm_id, work_aks_id, highest_role_code, highest_role,
            media_types_json, anime_member_count, matched_subject_ids_json, prominence_score, is_default_primary
         ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
    )?;
    let media_types_json = r#"["ANIME"]"#;
    for (_, mut list) in by_char {
        let scored: Vec<(f64, CharWorkAgg)> = list
            .drain(..)
            .map(|agg| {
                let role_base = match agg.highest_role_code {
                    1 => 0.55,
                    2 => 0.30,
                    3 => 0.10,
                    _ => 0.05,
                };
                let count_bonus = (agg.subject_ids.len().min(5) as f64) * 0.06;
                let root_bonus = if agg.in_root { 0.10 } else { 0.0 };
                let score =
                    ((role_base + count_bonus + root_bonus).min(0.99) * 100.0).round() / 100.0;
                (score, agg)
            })
            .collect();

        let primary_idx = scored
            .iter()
            .enumerate()
            .min_by(|(_, (sa, aa)), (_, (sb, ab))| {
                sb.partial_cmp(sa)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(aa.highest_role_code.cmp(&ab.highest_role_code))
                    .then(ab.subject_ids.len().cmp(&aa.subject_ids.len()))
                    .then(
                        first_year_by_work
                            .get(&aa.work_aks_id)
                            .and_then(|y| *y)
                            .unwrap_or(9999)
                            .cmp(
                                &first_year_by_work
                                    .get(&ab.work_aks_id)
                                    .and_then(|y| *y)
                                    .unwrap_or(9999),
                            ),
                    )
                    .then(aa.work_aks_id.cmp(&ab.work_aks_id))
            })
            .map(|(i, _)| i);

        for (idx, (score, agg)) in scored.into_iter().enumerate() {
            let role_str = match agg.highest_role_code {
                1 => "MAIN",
                2 => "SUPPORTING",
                3 => "CAMEO",
                _ => "OTHER",
            };
            let subj_vec: Vec<String> = agg.subject_ids.into_iter().collect();
            ins_cw.execute(params![
                agg.character_aks_id,
                agg.character_bgm_id,
                agg.work_aks_id,
                agg.highest_role_code,
                role_str,
                media_types_json,
                subj_vec.len() as i64,
                serde_json::to_string(&subj_vec)?,
                score,
                i64::from(Some(idx) == primary_idx)
            ])?;
        }
    }
    drop(ins_cw);
    tx.commit()?;
    Ok(())
}

fn materialize_anime_schedule_meta(
    conn: &mut Connection,
    hints: &HashMap<i64, ScheduleInfoboxHint>,
    season_cutoff_day: u32,
) -> Result<()> {
    // Gather max MAIN episode air_date per anime subject to detect actual endDate / multi-cour spans.
    let mut max_ep_dates: HashMap<i64, String> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT subject_bgm_id, MAX(air_date)
             FROM episodes
             WHERE episode_type = 'MAIN' AND air_date IS NOT NULL AND air_date != ''
             GROUP BY subject_bgm_id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
        })?;
        for row in rows {
            let (bgm_id, dt) = row?;
            if let Some(d) = dt {
                max_ep_dates.insert(bgm_id, d);
            }
        }
    }

    type SubjectScheduleRow = (
        String,
        i64,
        String,
        i64,
        String,
        Option<String>,
        Option<String>,
        Option<i64>,
        String,
    );
    let subjects: Vec<SubjectScheduleRow> = {
        let mut stmt = conn.prepare(
            "SELECT aks_id, bgm_id, format, nsfw, name, name_cn, air_date, total_episodes, tags_json
             FROM subjects
             WHERE media_type = 'ANIME'",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };

    let tx = conn.transaction()?;
    let mut insert = tx.prepare(
        "INSERT OR REPLACE INTO anime_schedule_meta (
            aks_id, bgm_id, format, nsfw, origin_country, air_date, air_year, premiere_month,
            debut_season, end_date, end_season, cour_count, run_type, is_ongoing,
            broadcast_weekday, broadcast_time, airing_seasons_json, airing_seasons_truncated,
            schedule_tags_json
         ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19)",
    )?;
    for (aks_id, bgm_id, format, nsfw, name, name_cn, air_date, total_episodes, tags_json) in
        subjects
    {
        let tags: Vec<TagCount> = serde_json::from_str(&tags_json).unwrap_or_default();
        let hint = hints.get(&bgm_id);
        let mut info = compute_broadcast_info(
            &BroadcastComputeInput {
                name: &name,
                name_cn: name_cn.as_deref(),
                tags: &tags,
                air_date: air_date.as_deref(),
                max_episode_air_date: max_ep_dates.get(&bgm_id).map(String::as_str),
                total_episodes,
                broadcast_weekday_hint: hint.and_then(|h| h.weekday),
                broadcast_time_hint: hint.and_then(|h| h.time.as_deref()),
                tv_station_hint: hint.and_then(|h| h.station.as_deref()),
                country_hint: hint.and_then(|h| h.country.as_deref()),
            },
            season_cutoff_day,
        );
        if !is_serial_broadcast_format(&format) && info.is_ongoing {
            info.is_ongoing = false;
            info.schedule_tags.retain(|t| t != "ONGOING");
        }
        insert.execute(params![
            aks_id,
            bgm_id,
            format,
            nsfw,
            info.origin_country,
            air_date,
            info.air_year,
            info.premiere_month,
            info.debut_season,
            info.end_date,
            info.end_season,
            info.cour_count,
            info.run_type,
            i64::from(info.is_ongoing),
            info.broadcast_weekday.map(i64::from),
            info.broadcast_time,
            serde_json::to_string(&info.airing_seasons)?,
            i64::from(info.airing_seasons_truncated),
            serde_json::to_string(&info.schedule_tags)?,
        ])?;
    }
    drop(insert);
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        extract_community_tmdb, extract_fribb_tmdb, extract_optional_i64,
        select_latest_bangumi_asset,
    };
    use serde_json::json;

    #[test]
    fn test_select_latest_bangumi_asset_picks_newest_non_partial_dump() {
        let release = json!({
            "tag_name": "archive",
            "assets": [
                {
                    "name": "dump-2025-06-03.210251Z.7z",
                    "size": 193031957u64,
                    "updated_at": "2025-06-15T04:04:29Z",
                    "browser_download_url": "https://example.com/old.7z"
                },
                {
                    "name": "dump-2025-06-03.210251Z.zip",
                    "size": 340421632u64,
                    "updated_at": "2025-06-03T21:03:07Z",
                    "browser_download_url": "https://example.com/old.zip"
                },
                {
                    "name": "dump-2026-12-22.210341Z.zip",
                    "size": 475217490u64,
                    "updated_at": "2026-12-22T21:04:10Z",
                    "browser_download_url": "https://example.com/latest.zip"
                },
                {
                    "name": "dump-2026-12-23.000000Z.zip",
                    "size": 10399744u64,
                    "updated_at": "2026-12-23T00:00:00Z",
                    "browser_download_url": "https://example.com/partial.zip"
                }
            ]
        });
        let (version, url) = select_latest_bangumi_asset(&release).unwrap();
        assert_eq!(version, "2026-12-22.210341Z");
        assert_eq!(url, "https://example.com/latest.zip");
    }

    #[test]
    fn test_select_latest_bangumi_asset_supports_aux_latest_json() {
        let asset = json!({
            "name": "dump-2026-12-22.210341Z.zip",
            "size": 475217490u64,
            "browser_download_url": "https://github.com/bangumi/Archive/releases/download/archive/dump-2026-12-22.210341Z.zip"
        });
        let (version, url) = select_latest_bangumi_asset(&asset).unwrap();
        assert_eq!(version, "2026-12-22.210341Z");
        assert!(url.ends_with("dump-2026-12-22.210341Z.zip"));
    }

    #[test]
    fn test_extract_fribb_handles_object_and_scalar_tmdb() {
        let tv = json!({
            "type": "TV",
            "themoviedb_id": { "tv": 26209 }
        });
        assert_eq!(extract_fribb_tmdb(&tv), (Some(26209), Some("tv")));
        assert_eq!(extract_optional_i64(tv.get("bangumi_id")), None);

        let movie_arr = json!({
            "type": "MOVIE",
            "themoviedb_id": { "movie": [12345, 67890] }
        });
        assert_eq!(extract_fribb_tmdb(&movie_arr), (Some(12345), Some("movie")));

        let scalar_movie = json!({
            "bangumi_id": "294993",
            "type": "MOVIE",
            "themoviedb_id": 999
        });
        assert_eq!(
            extract_fribb_tmdb(&scalar_movie),
            (Some(999), Some("movie"))
        );
        assert_eq!(
            extract_optional_i64(scalar_movie.get("bangumi_id")),
            Some(294993)
        );
    }

    #[test]
    fn test_extract_community_tmdb_parses_bangumi_ext_linker_paths() {
        let jjk_s1 = json!({ "bgm_id": "294993", "tmdb_id": "tv/95479/season/1" });
        assert_eq!(
            extract_community_tmdb(&jjk_s1),
            (Some(95479), Some("tv"), Some(1), None)
        );

        let oshi_s1 = json!({ "bgm_id": "386809", "tmdb_id": "tv/203737/season/1" });
        assert_eq!(
            extract_community_tmdb(&oshi_s1),
            (Some(203737), Some("tv"), Some(1), None)
        );

        let oshi_s2 = json!({ "bgm_id": "443428", "tmdb_id": "tv/203737/season/1/episode/12" });
        assert_eq!(
            extract_community_tmdb(&oshi_s2),
            (Some(203737), Some("tv"), Some(1), Some(11))
        );

        let movie = json!({ "bgm_id": "331752", "tmdb_id": "movie/810693" });
        assert_eq!(
            extract_community_tmdb(&movie),
            (Some(810693), Some("movie"), None, None)
        );
    }
}
