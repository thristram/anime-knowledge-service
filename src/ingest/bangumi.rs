use std::collections::HashSet;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection};
use serde::Deserialize;
use serde_json::Value;

use crate::bangumi::codetables::{
    decode_episode_type, decode_media_type, decode_person_type, decode_platform,
};
use crate::bangumi::infobox::{normalize_bangumi_date, parse_infobox};
use crate::db::archive::{ArchiveCounts, ArchiveDb, ARCHIVE_SCHEMA_SQL, ARCHIVE_SCHEMA_VERSION};
use crate::db::normalize_search_text;
use crate::identity::{
    aks_character_id_from_bgm, aks_episode_id_from_bgm, aks_person_id_from_bgm,
    aks_subject_id_from_bgm,
};
use crate::models::TagCount;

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

fn parse_top_tags(val: Option<&Value>) -> Vec<TagCount> {
    let Some(arr) = val.and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut tags: Vec<TagCount> = arr
        .iter()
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
        .collect();
    tags.sort_by_key(|a| std::cmp::Reverse(a.count));
    tags.truncate(MAX_TAGS);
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
            let tags = parse_top_tags(rec.get("tags"));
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
                    norm_parts.push(n);
                }
            }
            for alias in &aliases {
                let n = normalize_search_text(alias);
                if !n.is_empty() && seen.insert(n.clone()) {
                    insert_lookup.execute(params![n, aks_id, 0.65])?;
                    norm_parts.push(n);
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
                    norm_parts.push(n);
                }
            }
            for alias in &aliases {
                let n = normalize_search_text(alias);
                if !n.is_empty() && seen.insert(n.clone()) {
                    insert_lookup.execute(params![n, aks_id, 0.6])?;
                    norm_parts.push(n);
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

    // 6. Optional Fribb anime-lists community mapping file
    if let Some(map_path) = mappings_json_path {
        if map_path.is_file() {
            #[derive(Deserialize)]
            struct FribbEntry {
                bangumi_id: Option<i64>,
                mal_id: Option<i64>,
                anilist_id: Option<i64>,
                anidb_id: Option<i64>,
                themoviedb_id: Option<i64>,
                #[serde(rename = "type")]
                kind: Option<String>,
            }
            let content = std::fs::read_to_string(map_path)?;
            let entries: Vec<FribbEntry> = serde_json::from_str(&content).with_context(|| {
                format!("Invalid Fribb mappings JSON at {}", map_path.display())
            })?;
            let tx = conn.transaction()?;
            let mut stmt = tx.prepare(
                "INSERT OR REPLACE INTO community_mappings (bgm_id, mal_id, anilist_id, anidb_id, tmdb_id, tmdb_type)
                 VALUES (?1,?2,?3,?4,?5,?6)",
            )?;
            for e in entries {
                let Some(bgm_id) = e.bangumi_id.filter(|&id| id > 0) else {
                    continue;
                };
                let tmdb_type = e.kind.as_deref().map(|k| {
                    if k.eq_ignore_ascii_case("MOVIE") {
                        "movie"
                    } else {
                        "tv"
                    }
                });
                stmt.execute(params![
                    bgm_id,
                    e.mal_id,
                    e.anilist_id,
                    e.anidb_id,
                    e.themoviedb_id,
                    tmdb_type
                ])?;
            }
            drop(stmt);
            tx.commit()?;
        }
    }

    // Metadata
    conn.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES ('schema_version', ?1)",
        params![ARCHIVE_SCHEMA_VERSION],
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
    let version = release
        .get("tag_name")
        .and_then(|v| v.as_str())
        .map(|s| s.trim_start_matches('v').replace(['/', ' '], "-"))
        .unwrap_or_else(|| Utc::now().format("%Y-%m-%d").to_string());
    tracing::info!(version = %version, "Resolved latest bangumi/Archive release");

    let asset_url = release
        .get("assets")
        .and_then(|v| v.as_array())
        .and_then(|assets| {
            assets.iter().find_map(|a| {
                let name = a.get("name")?.as_str()?;
                if name.ends_with(".zip") {
                    a.get("browser_download_url")?.as_str().map(String::from)
                } else {
                    None
                }
            })
        })
        .context("No .zip asset found in latest bangumi/Archive release")?;

    let zip_path = download_dir.join(format!("bangumi-{version}.zip"));
    let resp = client.get(&asset_url).send().await?.error_for_status()?;
    let mut file = File::create(&zip_path)?;
    use futures_util::StreamExt;
    use std::io::Write;
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let bytes = chunk?;
        file.write_all(&bytes)?;
    }
    drop(file);

    let extract_dir = download_dir.join(format!("extract-{version}"));
    if extract_dir.exists() {
        std::fs::remove_dir_all(&extract_dir)?;
    }
    std::fs::create_dir_all(&extract_dir)?;
    let zip_file = File::open(&zip_path)?;
    let mut archive = zip::ZipArchive::new(zip_file)?;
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
    }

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
