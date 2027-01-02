use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};

use crate::bangumi::codetables::{
    decode_character_role, decode_episode_type, decode_media_type, decode_person_type,
    decode_platform, decode_staff_position, decode_subject_relation,
};
use crate::db::{
    normalize_search_text, parse_duration_to_seconds, prefix_upper_bound,
    romaji_name_query_variants,
};
use crate::models::{
    build_external_url, BroadcastInfo, CharacterAppearanceEdge, CharacterSummary,
    CharacterWorkAppearance, CreditEdge, Episode, ExternalRef, LocalizedNames, MappingStatus,
    PersonSummary, PersonWorkCredit, RelationEdge, StaffEdge, SubjectCharacterEdge, SubjectSummary,
    TagCount, VoicedCharacterEdge, Work, WorkMember, WorkRelationSummary, WorkSummary,
};
use crate::schedule::{
    compute_broadcast_info, matches_schedule_query, reconcile_broadcast_and_episodes,
    BroadcastComputeInput, NormalizedScheduleQuery, ScheduleMatchMeta, DEFAULT_SEASON_CUTOFF_DAY,
};

pub const ARCHIVE_SCHEMA_VERSION: &str = "3";

pub const ARCHIVE_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS subjects (
    aks_id TEXT PRIMARY KEY,
    bgm_id INTEGER NOT NULL UNIQUE,
    media_type_code INTEGER NOT NULL,
    media_type TEXT NOT NULL,
    platform_code INTEGER NOT NULL,
    format TEXT NOT NULL,
    name TEXT NOT NULL,
    name_cn TEXT,
    name_en TEXT,
    aliases_json TEXT NOT NULL,
    air_date TEXT,
    total_episodes INTEGER,
    duration TEXT,
    score REAL,
    rank INTEGER,
    nsfw INTEGER NOT NULL DEFAULT 0,
    summary TEXT,
    tags_json TEXT NOT NULL,
    official_website TEXT
);
CREATE INDEX IF NOT EXISTS idx_subjects_media_type ON subjects(media_type);
CREATE INDEX IF NOT EXISTS idx_subjects_bgm_id ON subjects(bgm_id);

CREATE TABLE IF NOT EXISTS episodes (
    aks_id TEXT PRIMARY KEY,
    bgm_id INTEGER NOT NULL UNIQUE,
    subject_aks_id TEXT NOT NULL,
    subject_bgm_id INTEGER NOT NULL,
    ep_type_code INTEGER NOT NULL,
    episode_type TEXT NOT NULL,
    sort REAL NOT NULL,
    ep_number INTEGER,
    name TEXT NOT NULL,
    name_cn TEXT,
    air_date TEXT,
    duration TEXT,
    description TEXT
);
CREATE INDEX IF NOT EXISTS idx_episodes_subject ON episodes(subject_aks_id, sort);
CREATE INDEX IF NOT EXISTS idx_episodes_bgm_subject ON episodes(subject_bgm_id);

CREATE TABLE IF NOT EXISTS persons (
    aks_id TEXT PRIMARY KEY,
    bgm_id INTEGER NOT NULL UNIQUE,
    person_type_code INTEGER NOT NULL,
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    name_cn TEXT,
    aliases_json TEXT NOT NULL,
    careers_json TEXT NOT NULL,
    summary TEXT
);
CREATE INDEX IF NOT EXISTS idx_persons_bgm_id ON persons(bgm_id);

CREATE TABLE IF NOT EXISTS characters (
    aks_id TEXT PRIMARY KEY,
    bgm_id INTEGER NOT NULL UNIQUE,
    role_code INTEGER NOT NULL,
    name TEXT NOT NULL,
    name_cn TEXT,
    aliases_json TEXT NOT NULL,
    gender TEXT,
    summary TEXT
);
CREATE INDEX IF NOT EXISTS idx_characters_bgm_id ON characters(bgm_id);

CREATE TABLE IF NOT EXISTS subject_relations (
    subject_bgm_id INTEGER NOT NULL,
    related_subject_bgm_id INTEGER NOT NULL,
    relation_type_code INTEGER NOT NULL,
    PRIMARY KEY (subject_bgm_id, related_subject_bgm_id, relation_type_code)
);
CREATE INDEX IF NOT EXISTS idx_subj_rel_reverse ON subject_relations(related_subject_bgm_id);

CREATE TABLE IF NOT EXISTS subject_persons (
    subject_bgm_id INTEGER NOT NULL,
    person_bgm_id INTEGER NOT NULL,
    position_code INTEGER NOT NULL,
    PRIMARY KEY (subject_bgm_id, person_bgm_id, position_code)
);
CREATE INDEX IF NOT EXISTS idx_subj_pers_reverse ON subject_persons(person_bgm_id);

CREATE TABLE IF NOT EXISTS subject_characters (
    subject_bgm_id INTEGER NOT NULL,
    character_bgm_id INTEGER NOT NULL,
    role_type_code INTEGER NOT NULL,
    PRIMARY KEY (subject_bgm_id, character_bgm_id, role_type_code)
);
CREATE INDEX IF NOT EXISTS idx_subj_char_reverse ON subject_characters(character_bgm_id);

CREATE TABLE IF NOT EXISTS person_characters (
    person_bgm_id INTEGER NOT NULL,
    subject_bgm_id INTEGER NOT NULL,
    character_bgm_id INTEGER NOT NULL,
    summary TEXT,
    PRIMARY KEY (person_bgm_id, subject_bgm_id, character_bgm_id)
);
CREATE INDEX IF NOT EXISTS idx_pers_char_subject_char ON person_characters(subject_bgm_id, character_bgm_id);
CREATE INDEX IF NOT EXISTS idx_pers_char_character ON person_characters(character_bgm_id);

CREATE TABLE IF NOT EXISTS community_mappings (
    bgm_id INTEGER PRIMARY KEY,
    mal_id INTEGER,
    anilist_id INTEGER,
    anidb_id INTEGER,
    tmdb_id INTEGER,
    tmdb_type TEXT,
    tmdb_season INTEGER,
    tmdb_episode_offset INTEGER
);
CREATE INDEX IF NOT EXISTS idx_comm_mal ON community_mappings(mal_id) WHERE mal_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_comm_anilist ON community_mappings(anilist_id) WHERE anilist_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_comm_tmdb ON community_mappings(tmdb_id) WHERE tmdb_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS name_lookup (
    norm_text TEXT NOT NULL,
    entity_type TEXT NOT NULL,
    aks_id TEXT NOT NULL,
    media_type TEXT NOT NULL DEFAULT '',
    weight REAL NOT NULL DEFAULT 1.0
);
CREATE INDEX IF NOT EXISTS idx_name_lookup_norm ON name_lookup(norm_text, entity_type);

CREATE TABLE IF NOT EXISTS anime_schedule_meta (
    aks_id TEXT PRIMARY KEY,
    bgm_id INTEGER NOT NULL,
    format TEXT NOT NULL,
    nsfw INTEGER NOT NULL DEFAULT 0,
    origin_country TEXT NOT NULL,
    air_date TEXT,
    air_year INTEGER,
    premiere_month TEXT,
    debut_season TEXT,
    end_date TEXT,
    end_season TEXT,
    cour_count INTEGER,
    run_type TEXT NOT NULL,
    is_ongoing INTEGER NOT NULL DEFAULT 0,
    broadcast_weekday INTEGER,
    broadcast_time TEXT,
    airing_seasons_json TEXT NOT NULL,
    airing_seasons_truncated INTEGER NOT NULL DEFAULT 0,
    schedule_tags_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_sched_debut ON anime_schedule_meta(origin_country, format, debut_season);
CREATE INDEX IF NOT EXISTS idx_sched_year ON anime_schedule_meta(origin_country, format, air_year);
CREATE INDEX IF NOT EXISTS idx_sched_month ON anime_schedule_meta(origin_country, format, premiere_month);
CREATE INDEX IF NOT EXISTS idx_sched_ongoing ON anime_schedule_meta(origin_country, format, is_ongoing);

CREATE VIRTUAL TABLE IF NOT EXISTS subjects_fts USING fts5(
    aks_id UNINDEXED,
    media_type UNINDEXED,
    norm_text,
    tokenize='trigram'
);

CREATE VIRTUAL TABLE IF NOT EXISTS persons_fts USING fts5(
    aks_id UNINDEXED,
    norm_text,
    tokenize='trigram'
);

CREATE VIRTUAL TABLE IF NOT EXISTS characters_fts USING fts5(
    aks_id UNINDEXED,
    norm_text,
    tokenize='trigram'
);

CREATE TABLE IF NOT EXISTS archive_works (
    aks_work_id TEXT PRIMARY KEY,
    root_bgm_id INTEGER NOT NULL UNIQUE,
    name TEXT NOT NULL,
    name_cn TEXT,
    name_en TEXT,
    aliases_json TEXT NOT NULL,
    summary TEXT,
    first_air_year INTEGER,
    member_count INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS archive_work_members (
    subject_aks_id TEXT PRIMARY KEY,
    subject_bgm_id INTEGER NOT NULL UNIQUE,
    work_aks_id TEXT NOT NULL,
    relation_to_work TEXT NOT NULL,
    air_date TEXT
);
CREATE INDEX IF NOT EXISTS idx_archive_work_members_work ON archive_work_members(work_aks_id);

CREATE TABLE IF NOT EXISTS archive_work_relations (
    work_aks_id TEXT NOT NULL,
    related_work_aks_id TEXT NOT NULL,
    relation_code TEXT NOT NULL,
    PRIMARY KEY (work_aks_id, related_work_aks_id, relation_code)
);

CREATE TABLE IF NOT EXISTS archive_character_works (
    character_aks_id TEXT NOT NULL,
    character_bgm_id INTEGER NOT NULL,
    work_aks_id TEXT NOT NULL,
    highest_role_code INTEGER NOT NULL,
    highest_role TEXT NOT NULL,
    media_types_json TEXT NOT NULL,
    anime_member_count INTEGER NOT NULL,
    matched_subject_ids_json TEXT NOT NULL,
    prominence_score REAL NOT NULL,
    is_default_primary INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (character_aks_id, work_aks_id)
);
CREATE INDEX IF NOT EXISTS idx_archive_char_works_score ON archive_character_works(character_aks_id, prominence_score DESC);

CREATE VIRTUAL TABLE IF NOT EXISTS works_fts USING fts5(
    aks_id UNINDEXED,
    norm_text,
    tokenize='trigram'
);
"#;

#[derive(Debug, Clone)]
pub struct ArchiveCounts {
    pub works: i64,
    pub subjects: i64,
    pub episodes: i64,
    pub persons: i64,
    pub characters: i64,
    pub subject_relations: i64,
    pub subject_persons: i64,
    pub subject_characters: i64,
    pub person_characters: i64,
    pub community_mappings: i64,
}

#[derive(Debug, Clone)]
pub struct RawSubjectFull {
    pub aks_id: String,
    pub bgm_id: i64,
    pub media_type: String,
    pub format: String,
    pub names: LocalizedNames,
    pub air_date: Option<String>,
    pub total_episodes: Option<i64>,
    pub duration: Option<String>,
    pub score: Option<f64>,
    pub rank: Option<i64>,
    pub nsfw: bool,
    pub summary: Option<String>,
    pub tags: Vec<TagCount>,
    pub official_website: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RawSearchMatch {
    pub entity_type: String,
    pub aks_id: String,
    pub score: f64,
}

#[derive(Debug, Clone)]
pub struct CommunityMappingRow {
    pub bgm_id: i64,
    pub mal_id: Option<i64>,
    pub anilist_id: Option<i64>,
    pub anidb_id: Option<i64>,
    pub tmdb_id: Option<i64>,
    pub tmdb_type: Option<String>,
    pub tmdb_season: Option<i64>,
    pub tmdb_episode_offset: Option<i64>,
}

pub struct ArchiveDb {
    pub path: PathBuf,
    pub version: String,
    pub counts: ArchiveCounts,
    pub person_characters_available: bool,
    pub has_schedule_meta: bool,
    pub has_community_tmdb_season: bool,
    pub season_cutoff_day: u32,
    conn: Mutex<Connection>,
}

impl ArchiveDb {
    pub fn open_readonly(path: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| format!("Failed to open archive DB at {}", path.display()))?;
        let _ = conn.execute_batch(
            "PRAGMA query_only = ON; PRAGMA mmap_size = 268435456; PRAGMA cache_size = -65536;",
        );

        let version: String = conn
            .query_row("SELECT value FROM meta WHERE key = 'version'", [], |r| {
                r.get(0)
            })
            .unwrap_or_else(|_| "unknown".to_string());

        let counts = ArchiveCounts {
            works: count_table(&conn, "archive_works"),
            subjects: count_table(&conn, "subjects"),
            episodes: count_table(&conn, "episodes"),
            persons: count_table(&conn, "persons"),
            characters: count_table(&conn, "characters"),
            subject_relations: count_table(&conn, "subject_relations"),
            subject_persons: count_table(&conn, "subject_persons"),
            subject_characters: count_table(&conn, "subject_characters"),
            person_characters: count_table(&conn, "person_characters"),
            community_mappings: count_table(&conn, "community_mappings"),
        };

        let person_characters_flag: Option<String> = conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'person_characters_available'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let person_characters_available =
            person_characters_flag.as_deref() == Some("true") || counts.person_characters > 0;

        let has_schedule_meta: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='anime_schedule_meta')",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            == 1;
        let season_cutoff_day: u32 = conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'season_cutoff_day'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .and_then(|s| s.parse::<u32>().ok())
            .map(|d| d.clamp(1, 25))
            .unwrap_or(DEFAULT_SEASON_CUTOFF_DAY);

        let has_community_tmdb_season: bool = conn
            .prepare("PRAGMA table_info(community_mappings)")
            .and_then(|mut stmt| {
                let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
                let mut found = false;
                for col in rows {
                    if col? == "tmdb_season" {
                        found = true;
                    }
                }
                Ok(found)
            })
            .unwrap_or(false);

        Ok(Self {
            path: path.to_path_buf(),
            version,
            counts,
            person_characters_available,
            has_schedule_meta,
            has_community_tmdb_season,
            season_cutoff_day,
            conn: Mutex::new(conn),
        })
    }

    /// Run integrity and query smoke tests on a newly built archive DB.
    pub fn smoke_test(path: &Path) -> Result<ArchiveCounts> {
        let db = Self::open_readonly(path)?;
        if db.counts.subjects <= 0 {
            anyhow::bail!("Smoke test failed: archive DB has 0 subjects");
        }
        let conn = db.conn.lock().unwrap();
        let integrity: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
        if integrity != "ok" {
            anyhow::bail!("Smoke test failed: PRAGMA quick_check returned '{integrity}'");
        }
        let _: i64 = conn.query_row("SELECT COUNT(*) FROM subjects_fts", [], |r| r.get(0))?;
        let _: i64 = conn.query_row("SELECT COUNT(*) FROM works_fts", [], |r| r.get(0))?;
        Ok(db.counts)
    }

    pub fn search(
        &self,
        query: &str,
        entity_types: &[String],
        media_types: &[String],
        limit: usize,
    ) -> Result<Vec<RawSearchMatch>> {
        let norm = normalize_search_text(query);
        if norm.is_empty() {
            return Ok(Vec::new());
        }
        let char_len = norm.chars().count();
        let want_type = |t: &str| {
            entity_types.is_empty() || entity_types.iter().any(|e| e.eq_ignore_ascii_case(t))
        };
        let conn = self.conn.lock().unwrap();
        let mut results: Vec<RawSearchMatch> = Vec::new();
        let mut seen: HashSet<(String, String)> = HashSet::new();

        let fetch_limit = (limit * 6).max(30) as i64;
        let media_matches = |mt: &str| {
            media_types.is_empty() || media_types.iter().any(|m| m.eq_ignore_ascii_case(mt))
        };

        // 1A. Exact lookup via B-tree index (O(log N), handles 1–2 char CJK/short queries & exact boosts).
        {
            let mut stmt = conn.prepare(
                "SELECT entity_type, aks_id, media_type, weight
                 FROM name_lookup
                 WHERE norm_text = ?1
                 ORDER BY weight DESC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![norm, fetch_limit], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, f64>(3)?,
                ))
            })?;
            for row in rows {
                let (et, aks_id, mt, weight) = row?;
                if !want_type(&et) || (et == "SUBJECT" && !media_matches(&mt)) {
                    continue;
                }
                if seen.insert((et.clone(), aks_id.clone())) {
                    results.push(RawSearchMatch {
                        entity_type: et,
                        aks_id,
                        score: (1.0 * 0.9 + weight * 0.1).min(1.0),
                    });
                }
            }
        }

        // 1B. Romaji 2-word reversal & long-vowel variants for PERSON/CHARACTER exact B-tree lookups.
        let romaji_variants = if want_type("PERSON") || want_type("CHARACTER") {
            romaji_name_query_variants(query)
        } else {
            Vec::new()
        };
        if !romaji_variants.is_empty() {
            let mut stmt = conn.prepare(
                "SELECT entity_type, aks_id, weight
                 FROM name_lookup
                 WHERE norm_text = ?1 AND entity_type IN ('PERSON', 'CHARACTER')
                 ORDER BY weight DESC
                 LIMIT ?2",
            )?;
            for (variant, mult) in &romaji_variants {
                let rows = stmt.query_map(params![variant, fetch_limit], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, f64>(2)?,
                    ))
                })?;
                for row in rows {
                    let (et, aks_id, weight) = row?;
                    if !want_type(&et) {
                        continue;
                    }
                    if seen.insert((et.clone(), aks_id.clone())) {
                        results.push(RawSearchMatch {
                            entity_type: et,
                            aks_id,
                            score: (*mult * 0.9 + weight * 0.1).min(0.98),
                        });
                    }
                }
            }
        }

        // 1C. Prefix lookup via B-tree range scan (O(log N); replaces full-table LIKE scan).
        if results.len() < limit {
            if let Some(upper) = prefix_upper_bound(&norm) {
                let mut stmt = conn.prepare(
                    "SELECT entity_type, aks_id, media_type, weight
                     FROM name_lookup
                     WHERE norm_text > ?1 AND norm_text < ?2
                     ORDER BY weight DESC
                     LIMIT ?3",
                )?;
                let rows = stmt.query_map(params![norm, upper, fetch_limit], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, f64>(3)?,
                    ))
                })?;
                for row in rows {
                    let (et, aks_id, mt, weight) = row?;
                    if !want_type(&et) || (et == "SUBJECT" && !media_matches(&mt)) {
                        continue;
                    }
                    if seen.insert((et.clone(), aks_id.clone())) {
                        results.push(RawSearchMatch {
                            entity_type: et,
                            aks_id,
                            score: (0.85 * 0.9 + weight * 0.1).min(0.95),
                        });
                    }
                }
            }
        }

        // 2. For queries >= 3 chars, supplement with FTS5 trigram substring search (short-circuited when satisfied).
        let need_subject = want_type("SUBJECT")
            && (results.len() < limit || !results.iter().any(|r| r.entity_type == "SUBJECT"));
        let need_person = want_type("PERSON")
            && (results.len() < limit || !results.iter().any(|r| r.entity_type == "PERSON"));
        let need_char = want_type("CHARACTER")
            && (results.len() < limit || !results.iter().any(|r| r.entity_type == "CHARACTER"));
        let need_work = want_type("WORK")
            && (results.len() < limit || !results.iter().any(|r| r.entity_type == "WORK"));
        if char_len >= 3 {
            let fts_query = format!("\"{}\"", norm.replace('"', "\"\""));
            let fts_limit = (limit * 4).max(20) as i64;

            if need_subject {
                let mut stmt = conn.prepare(
                    "SELECT aks_id, media_type, bm25(subjects_fts) AS rank
                     FROM subjects_fts
                     WHERE subjects_fts MATCH ?1
                     ORDER BY rank
                     LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![fts_query, fts_limit], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, f64>(2)?,
                    ))
                })?;
                for row in rows {
                    let (aks_id, mt, _rank) = row?;
                    if !media_matches(&mt) {
                        continue;
                    }
                    if seen.insert(("SUBJECT".to_string(), aks_id.clone())) {
                        results.push(RawSearchMatch {
                            entity_type: "SUBJECT".to_string(),
                            aks_id,
                            score: 0.72,
                        });
                    }
                }
            }

            if need_person {
                let mut stmt = conn.prepare(
                    "SELECT aks_id FROM persons_fts WHERE persons_fts MATCH ?1 LIMIT ?2",
                )?;
                let rows =
                    stmt.query_map(params![fts_query, fts_limit], |r| r.get::<_, String>(0))?;
                for row in rows {
                    let aks_id = row?;
                    if seen.insert(("PERSON".to_string(), aks_id.clone())) {
                        results.push(RawSearchMatch {
                            entity_type: "PERSON".to_string(),
                            aks_id,
                            score: 0.70,
                        });
                    }
                }
                if !results.iter().any(|r| r.entity_type == "PERSON") {
                    if let Some((rev, _)) = romaji_variants.first() {
                        let rev_fts = format!("\"{}\"", rev.replace('"', "\"\""));
                        let rows =
                            stmt.query_map(params![rev_fts, fts_limit], |r| r.get::<_, String>(0))?;
                        for row in rows {
                            let aks_id = row?;
                            if seen.insert(("PERSON".to_string(), aks_id.clone())) {
                                results.push(RawSearchMatch {
                                    entity_type: "PERSON".to_string(),
                                    aks_id,
                                    score: 0.69,
                                });
                            }
                        }
                    }
                }
            }

            if need_char {
                let mut stmt = conn.prepare(
                    "SELECT aks_id FROM characters_fts WHERE characters_fts MATCH ?1 LIMIT ?2",
                )?;
                let rows =
                    stmt.query_map(params![fts_query, fts_limit], |r| r.get::<_, String>(0))?;
                for row in rows {
                    let aks_id = row?;
                    if seen.insert(("CHARACTER".to_string(), aks_id.clone())) {
                        results.push(RawSearchMatch {
                            entity_type: "CHARACTER".to_string(),
                            aks_id,
                            score: 0.70,
                        });
                    }
                }
                if !results.iter().any(|r| r.entity_type == "CHARACTER") {
                    if let Some((rev, _)) = romaji_variants.first() {
                        let rev_fts = format!("\"{}\"", rev.replace('"', "\"\""));
                        let rows =
                            stmt.query_map(params![rev_fts, fts_limit], |r| r.get::<_, String>(0))?;
                        for row in rows {
                            let aks_id = row?;
                            if seen.insert(("CHARACTER".to_string(), aks_id.clone())) {
                                results.push(RawSearchMatch {
                                    entity_type: "CHARACTER".to_string(),
                                    aks_id,
                                    score: 0.69,
                                });
                            }
                        }
                    }
                }
            }

            if need_work {
                let mut stmt =
                    conn.prepare("SELECT aks_id FROM works_fts WHERE works_fts MATCH ?1 LIMIT ?2")?;
                let rows =
                    stmt.query_map(params![fts_query, fts_limit], |r| r.get::<_, String>(0))?;
                for row in rows {
                    let aks_id = row?;
                    if seen.insert(("WORK".to_string(), aks_id.clone())) {
                        results.push(RawSearchMatch {
                            entity_type: "WORK".to_string(),
                            aks_id,
                            score: 0.74,
                        });
                    }
                }
            }
        }

        results.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        results.truncate(limit);
        Ok(results)
    }

    pub fn get_subject_by_aks_id(&self, aks_id: &str) -> Result<Option<RawSubjectFull>> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT aks_id, bgm_id, media_type, format, name, name_cn, name_en, aliases_json,
                        air_date, total_episodes, duration, score, rank, nsfw, summary, tags_json, official_website
                 FROM subjects WHERE aks_id = ?1",
                params![aks_id],
                row_to_raw_subject,
            )
            .optional()?;
        Ok(row)
    }

    pub fn get_subject_by_bgm_id(&self, bgm_id: i64) -> Result<Option<RawSubjectFull>> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT aks_id, bgm_id, media_type, format, name, name_cn, name_en, aliases_json,
                        air_date, total_episodes, duration, score, rank, nsfw, summary, tags_json, official_website
                 FROM subjects WHERE bgm_id = ?1",
                params![bgm_id],
                row_to_raw_subject,
            )
            .optional()?;
        Ok(row)
    }

    pub fn get_subject_summary_by_aks_id(&self, aks_id: &str) -> Result<Option<SubjectSummary>> {
        Ok(self
            .get_subject_by_aks_id(aks_id)?
            .map(|raw| self.raw_to_summary(&raw)))
    }

    pub fn get_subject_bgm_id(&self, aks_id: &str) -> Result<Option<i64>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                "SELECT bgm_id FROM subjects WHERE aks_id = ?1",
                params![aks_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn get_community_mapping(&self, bgm_id: i64) -> Result<Option<CommunityMappingRow>> {
        let conn = self.conn.lock().unwrap();
        if self.has_community_tmdb_season {
            Ok(conn
                .query_row(
                    "SELECT bgm_id, mal_id, anilist_id, anidb_id, tmdb_id, tmdb_type, tmdb_season, tmdb_episode_offset
                     FROM community_mappings WHERE bgm_id = ?1",
                    params![bgm_id],
                    |r| {
                        Ok(CommunityMappingRow {
                            bgm_id: r.get(0)?,
                            mal_id: r.get(1)?,
                            anilist_id: r.get(2)?,
                            anidb_id: r.get(3)?,
                            tmdb_id: r.get(4)?,
                            tmdb_type: r.get(5)?,
                            tmdb_season: r.get(6)?,
                            tmdb_episode_offset: r.get(7)?,
                        })
                    },
                )
                .optional()?)
        } else {
            Ok(conn
                .query_row(
                    "SELECT bgm_id, mal_id, anilist_id, anidb_id, tmdb_id, tmdb_type
                     FROM community_mappings WHERE bgm_id = ?1",
                    params![bgm_id],
                    |r| {
                        Ok(CommunityMappingRow {
                            bgm_id: r.get(0)?,
                            mal_id: r.get(1)?,
                            anilist_id: r.get(2)?,
                            anidb_id: r.get(3)?,
                            tmdb_id: r.get(4)?,
                            tmdb_type: r.get(5)?,
                            tmdb_season: None,
                            tmdb_episode_offset: None,
                        })
                    },
                )
                .optional()?)
        }
    }

    pub fn find_bgm_id_by_community_ref(
        &self,
        provider: &str,
        ext_id: &str,
    ) -> Result<Option<i64>> {
        let Ok(numeric) = ext_id.parse::<i64>() else {
            return Ok(None);
        };
        let sql = match provider {
            "mal" => "SELECT bgm_id FROM community_mappings WHERE mal_id = ?1 LIMIT 1",
            "anilist" => "SELECT bgm_id FROM community_mappings WHERE anilist_id = ?1 LIMIT 1",
            "anidb" => "SELECT bgm_id FROM community_mappings WHERE anidb_id = ?1 LIMIT 1",
            "tmdb" => "SELECT bgm_id FROM community_mappings WHERE tmdb_id = ?1 LIMIT 1",
            _ => return Ok(None),
        };
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(sql, params![numeric], |r| r.get(0))
            .optional()?)
    }

    pub fn get_episodes_for_subject(
        &self,
        subject_aks_id: &str,
        types: &[String],
    ) -> Result<Vec<Episode>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT aks_id, bgm_id, subject_aks_id, episode_type, sort, ep_number,
                    name, name_cn, air_date, duration, description
             FROM episodes WHERE subject_aks_id = ?1 ORDER BY ep_type_code ASC, sort ASC",
        )?;
        let rows = stmt.query_map(params![subject_aks_id], |r| {
            let bgm_id: i64 = r.get(1)?;
            let name: String = r.get(6)?;
            let name_cn: Option<String> = r.get(7)?;
            let duration: Option<String> = r.get(9)?;
            Ok(Episode {
                id: r.get(0)?,
                subject_id: r.get(2)?,
                episode_type: r.get(3)?,
                sort: r.get(4)?,
                ep_number: r.get(5)?,
                names: LocalizedNames {
                    original: name,
                    zh: name_cn.filter(|s| !s.is_empty()),
                    en: None,
                    aliases: Vec::new(),
                },
                air_date: r.get(8)?,
                duration_sec: duration.as_deref().and_then(parse_duration_to_seconds),
                description: r.get(10)?,
                external_refs: vec![ExternalRef {
                    provider: "bangumi".to_string(),
                    entity_type: "episode".to_string(),
                    external_id: bgm_id.to_string(),
                    url: build_external_url("bangumi", "episode", &bgm_id.to_string()),
                    mapping_status: MappingStatus::AutoVerified,
                    confidence: 1.0,
                    season_number: None,
                    episode_offset: None,
                    meta: None,
                    source: Some("ARCHIVE_SNAPSHOT".to_string()),
                }],
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            let ep = row?;
            if types.is_empty()
                || types
                    .iter()
                    .any(|t| t.eq_ignore_ascii_case(&ep.episode_type))
            {
                out.push(ep);
            }
        }
        Ok(out)
    }

    pub fn get_episode_by_aks_id(&self, aks_id: &str) -> Result<Option<Episode>> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT aks_id, bgm_id, subject_aks_id, episode_type, sort, ep_number,
                        name, name_cn, air_date, duration, description
                 FROM episodes WHERE aks_id = ?1",
                params![aks_id],
                |r| {
                    let bgm_id: i64 = r.get(1)?;
                    let duration: Option<String> = r.get(9)?;
                    Ok(Episode {
                        id: r.get(0)?,
                        subject_id: r.get(2)?,
                        episode_type: r.get(3)?,
                        sort: r.get(4)?,
                        ep_number: r.get(5)?,
                        names: LocalizedNames {
                            original: r.get(6)?,
                            zh: r.get::<_, Option<String>>(7)?.filter(|s| !s.is_empty()),
                            en: None,
                            aliases: Vec::new(),
                        },
                        air_date: r.get(8)?,
                        duration_sec: duration.as_deref().and_then(parse_duration_to_seconds),
                        description: r.get(10)?,
                        external_refs: vec![ExternalRef {
                            provider: "bangumi".to_string(),
                            entity_type: "episode".to_string(),
                            external_id: bgm_id.to_string(),
                            url: build_external_url("bangumi", "episode", &bgm_id.to_string()),
                            mapping_status: MappingStatus::AutoVerified,
                            confidence: 1.0,
                            season_number: None,
                            episode_offset: None,
                            meta: None,
                            source: Some("ARCHIVE_SNAPSHOT".to_string()),
                        }],
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn get_episode_by_bgm_id(&self, bgm_id: i64) -> Result<Option<Episode>> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT aks_id FROM episodes WHERE bgm_id = ?1",
                params![bgm_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        drop(conn);
        match row {
            Some(aks_id) => self.get_episode_by_aks_id(&aks_id),
            None => Ok(None),
        }
    }

    pub fn get_subject_relations(
        &self,
        subject_bgm_id: i64,
        limit: usize,
    ) -> Result<Vec<RelationEdge>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT r.relation_type_code, s.aks_id, s.bgm_id, s.media_type, s.format,
                    s.name, s.name_cn, s.name_en, s.aliases_json, s.air_date, s.total_episodes, s.score
             FROM subject_relations r
             JOIN subjects s ON s.bgm_id = r.related_subject_bgm_id
             WHERE r.subject_bgm_id = ?1
             ORDER BY r.relation_type_code ASC, s.bgm_id ASC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![subject_bgm_id, limit as i64], |r| {
            let rel_code: i64 = r.get(0)?;
            let bgm_id: i64 = r.get(2)?;
            let aliases_json: String = r.get(8)?;
            Ok(RelationEdge {
                relation_code: decode_subject_relation(rel_code),
                subject: SubjectSummary {
                    id: r.get(1)?,
                    work_id: None,
                    media_type: r.get(3)?,
                    format: r.get(4)?,
                    names: LocalizedNames {
                        original: r.get(5)?,
                        zh: r.get(6)?,
                        en: r.get(7)?,
                        aliases: serde_json::from_str(&aliases_json).unwrap_or_default(),
                    },
                    air_date: r.get(9)?,
                    total_episodes: r.get(10)?,
                    score: r.get(11)?,
                    rank: None,
                    images: None,
                    external_refs: vec![bgm_ref("subject", bgm_id, "ARCHIVE_SNAPSHOT")],
                    broadcast: None,
                },
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn get_subject_staff(&self, subject_bgm_id: i64, limit: usize) -> Result<Vec<StaffEdge>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT sp.position_code, p.aks_id, p.bgm_id, p.kind, p.name, p.name_cn, p.aliases_json, p.careers_json
             FROM subject_persons sp
             JOIN persons p ON p.bgm_id = sp.person_bgm_id
             WHERE sp.subject_bgm_id = ?1
             ORDER BY sp.position_code ASC, p.bgm_id ASC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![subject_bgm_id, limit as i64], |r| {
            let pos: i64 = r.get(0)?;
            let (role_code, role_label) = decode_staff_position(pos);
            let bgm_id: i64 = r.get(2)?;
            let aliases_json: String = r.get(6)?;
            let careers_json: String = r.get(7)?;
            Ok(StaffEdge {
                role_code,
                role_label,
                person: PersonSummary {
                    id: r.get(1)?,
                    kind: r.get(3)?,
                    names: LocalizedNames {
                        original: r.get(4)?,
                        zh: r.get(5)?,
                        en: None,
                        aliases: serde_json::from_str(&aliases_json).unwrap_or_default(),
                    },
                    careers: serde_json::from_str(&careers_json).unwrap_or_default(),
                    images: None,
                    external_refs: vec![bgm_ref("person", bgm_id, "ARCHIVE_SNAPSHOT")],
                },
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn get_subject_characters(
        &self,
        subject_bgm_id: i64,
        limit: usize,
    ) -> Result<Vec<SubjectCharacterEdge>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT sc.role_type_code, c.aks_id, c.bgm_id, c.name, c.name_cn, c.aliases_json, c.gender
             FROM subject_characters sc
             JOIN characters c ON c.bgm_id = sc.character_bgm_id
             WHERE sc.subject_bgm_id = ?1
             ORDER BY sc.role_type_code ASC, c.bgm_id ASC
             LIMIT ?2",
        )?;
        let base_rows: Vec<(SubjectCharacterEdge, i64)> = stmt
            .query_map(params![subject_bgm_id, limit as i64], |r| {
                let role_code: i64 = r.get(0)?;
                let char_bgm_id: i64 = r.get(2)?;
                let aliases_json: String = r.get(5)?;
                Ok((
                    SubjectCharacterEdge {
                        role_type: decode_character_role(role_code),
                        character: CharacterSummary {
                            id: r.get(1)?,
                            names: LocalizedNames {
                                original: r.get(3)?,
                                zh: r.get(4)?,
                                en: None,
                                aliases: serde_json::from_str(&aliases_json).unwrap_or_default(),
                            },
                            gender: r.get(6)?,
                            images: None,
                            external_refs: vec![bgm_ref(
                                "character",
                                char_bgm_id,
                                "ARCHIVE_SNAPSHOT",
                            )],
                        },
                        voice_actors: Vec::new(),
                    },
                    char_bgm_id,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut edges = Vec::with_capacity(base_rows.len());
        if self.person_characters_available {
            let mut va_stmt = conn.prepare(
                "SELECT p.aks_id, p.bgm_id, p.kind, p.name, p.name_cn, p.aliases_json, p.careers_json
                 FROM person_characters pc
                 JOIN persons p ON p.bgm_id = pc.person_bgm_id
                 WHERE pc.subject_bgm_id = ?1 AND pc.character_bgm_id = ?2",
            )?;
            for (mut edge, char_bgm_id) in base_rows {
                let vas = va_stmt
                    .query_map(params![subject_bgm_id, char_bgm_id], |r| {
                        let bgm_id: i64 = r.get(1)?;
                        let aliases_json: String = r.get(5)?;
                        let careers_json: String = r.get(6)?;
                        Ok(PersonSummary {
                            id: r.get(0)?,
                            kind: r.get(2)?,
                            names: LocalizedNames {
                                original: r.get(3)?,
                                zh: r.get(4)?,
                                en: None,
                                aliases: serde_json::from_str(&aliases_json).unwrap_or_default(),
                            },
                            careers: serde_json::from_str(&careers_json).unwrap_or_default(),
                            images: None,
                            external_refs: vec![bgm_ref("person", bgm_id, "ARCHIVE_SNAPSHOT")],
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                edge.voice_actors = vas;
                edges.push(edge);
            }
        } else {
            for (edge, _) in base_rows {
                edges.push(edge);
            }
        }
        Ok(edges)
    }

    pub fn get_person_by_aks_id(
        &self,
        aks_id: &str,
    ) -> Result<Option<(PersonSummary, Option<String>, i64)>> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT aks_id, bgm_id, kind, name, name_cn, aliases_json, careers_json, summary
                 FROM persons WHERE aks_id = ?1",
                params![aks_id],
                |r| {
                    let bgm_id: i64 = r.get(1)?;
                    let aliases_json: String = r.get(5)?;
                    let careers_json: String = r.get(6)?;
                    Ok((
                        PersonSummary {
                            id: r.get(0)?,
                            kind: r.get(2)?,
                            names: LocalizedNames {
                                original: r.get(3)?,
                                zh: r.get(4)?,
                                en: None,
                                aliases: serde_json::from_str(&aliases_json).unwrap_or_default(),
                            },
                            careers: serde_json::from_str(&careers_json).unwrap_or_default(),
                            images: None,
                            external_refs: vec![bgm_ref("person", bgm_id, "ARCHIVE_SNAPSHOT")],
                        },
                        r.get(7)?,
                        bgm_id,
                    ))
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn get_person_by_bgm_id(&self, bgm_id: i64) -> Result<Option<PersonSummary>> {
        let conn = self.conn.lock().unwrap();
        let aks_id: Option<String> = conn
            .query_row(
                "SELECT aks_id FROM persons WHERE bgm_id = ?1",
                params![bgm_id],
                |r| r.get(0),
            )
            .optional()?;
        drop(conn);
        match aks_id {
            Some(id) => Ok(self.get_person_by_aks_id(&id)?.map(|(p, _, _)| p)),
            None => Ok(None),
        }
    }

    pub fn get_person_credits(
        &self,
        person_bgm_id: i64,
        media_types: &[String],
        roles: &[String],
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<CreditEdge>, i64)> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT sp.position_code, s.aks_id, s.bgm_id, s.media_type, s.format,
                    s.name, s.name_cn, s.name_en, s.aliases_json, s.air_date, s.total_episodes, s.score
             FROM subject_persons sp
             JOIN subjects s ON s.bgm_id = sp.subject_bgm_id
             WHERE sp.person_bgm_id = ?1
             ORDER BY s.air_date DESC NULLS LAST, s.bgm_id ASC",
        )?;
        let all = stmt
            .query_map(params![person_bgm_id], |r| {
                let pos: i64 = r.get(0)?;
                let (role_code, role_label) = decode_staff_position(pos);
                let bgm_id: i64 = r.get(2)?;
                let aliases_json: String = r.get(8)?;
                Ok(CreditEdge {
                    role_code,
                    role_label,
                    subject: SubjectSummary {
                        id: r.get(1)?,
                        work_id: None,
                        media_type: r.get(3)?,
                        format: r.get(4)?,
                        names: LocalizedNames {
                            original: r.get(5)?,
                            zh: r.get(6)?,
                            en: r.get(7)?,
                            aliases: serde_json::from_str(&aliases_json).unwrap_or_default(),
                        },
                        air_date: r.get(9)?,
                        total_episodes: r.get(10)?,
                        score: r.get(11)?,
                        rank: None,
                        images: None,
                        external_refs: vec![bgm_ref("subject", bgm_id, "ARCHIVE_SNAPSHOT")],
                        broadcast: None,
                    },
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let filtered: Vec<CreditEdge> = all
            .into_iter()
            .filter(|c| {
                (media_types.is_empty()
                    || media_types
                        .iter()
                        .any(|m| m.eq_ignore_ascii_case(&c.subject.media_type)))
                    && (roles.is_empty()
                        || roles.iter().any(|r| r.eq_ignore_ascii_case(&c.role_code)))
            })
            .collect();
        let total = filtered.len() as i64;
        let items = filtered.into_iter().skip(offset).take(limit).collect();
        Ok((items, total))
    }

    pub fn get_person_voiced_characters(
        &self,
        person_bgm_id: i64,
        media_types: &[String],
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<VoicedCharacterEdge>, i64)> {
        if !self.person_characters_available {
            return Ok((Vec::new(), 0));
        }
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT c.aks_id, c.bgm_id, c.name, c.name_cn, c.aliases_json, c.gender,
                    s.aks_id, s.bgm_id, s.media_type, s.format, s.name, s.name_cn, s.name_en,
                    s.aliases_json, s.air_date, s.total_episodes, s.score
             FROM person_characters pc
             JOIN characters c ON c.bgm_id = pc.character_bgm_id
             JOIN subjects s ON s.bgm_id = pc.subject_bgm_id
             WHERE pc.person_bgm_id = ?1
             ORDER BY s.air_date DESC NULLS LAST, s.bgm_id ASC",
        )?;
        let all = stmt
            .query_map(params![person_bgm_id], |r| {
                let c_bgm: i64 = r.get(1)?;
                let c_aliases: String = r.get(4)?;
                let s_bgm: i64 = r.get(7)?;
                let s_aliases: String = r.get(13)?;
                Ok(VoicedCharacterEdge {
                    character: CharacterSummary {
                        id: r.get(0)?,
                        names: LocalizedNames {
                            original: r.get(2)?,
                            zh: r.get(3)?,
                            en: None,
                            aliases: serde_json::from_str(&c_aliases).unwrap_or_default(),
                        },
                        gender: r.get(5)?,
                        images: None,
                        external_refs: vec![bgm_ref("character", c_bgm, "ARCHIVE_SNAPSHOT")],
                    },
                    subject: SubjectSummary {
                        id: r.get(6)?,
                        work_id: None,
                        media_type: r.get(8)?,
                        format: r.get(9)?,
                        names: LocalizedNames {
                            original: r.get(10)?,
                            zh: r.get(11)?,
                            en: r.get(12)?,
                            aliases: serde_json::from_str(&s_aliases).unwrap_or_default(),
                        },
                        air_date: r.get(14)?,
                        total_episodes: r.get(15)?,
                        score: r.get(16)?,
                        rank: None,
                        images: None,
                        external_refs: vec![bgm_ref("subject", s_bgm, "ARCHIVE_SNAPSHOT")],
                        broadcast: None,
                    },
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let filtered: Vec<VoicedCharacterEdge> = all
            .into_iter()
            .filter(|e| {
                media_types.is_empty()
                    || media_types
                        .iter()
                        .any(|m| m.eq_ignore_ascii_case(&e.subject.media_type))
            })
            .collect();
        let total = filtered.len() as i64;
        let items = filtered.into_iter().skip(offset).take(limit).collect();
        Ok((items, total))
    }

    pub fn get_character_by_aks_id(
        &self,
        aks_id: &str,
    ) -> Result<Option<(CharacterSummary, Option<String>, i64)>> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT aks_id, bgm_id, name, name_cn, aliases_json, gender, summary
                 FROM characters WHERE aks_id = ?1",
                params![aks_id],
                |r| {
                    let bgm_id: i64 = r.get(1)?;
                    let aliases_json: String = r.get(4)?;
                    Ok((
                        CharacterSummary {
                            id: r.get(0)?,
                            names: LocalizedNames {
                                original: r.get(2)?,
                                zh: r.get(3)?,
                                en: None,
                                aliases: serde_json::from_str(&aliases_json).unwrap_or_default(),
                            },
                            gender: r.get(5)?,
                            images: None,
                            external_refs: vec![bgm_ref("character", bgm_id, "ARCHIVE_SNAPSHOT")],
                        },
                        r.get(6)?,
                        bgm_id,
                    ))
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn get_character_by_bgm_id(&self, bgm_id: i64) -> Result<Option<CharacterSummary>> {
        let conn = self.conn.lock().unwrap();
        let aks_id: Option<String> = conn
            .query_row(
                "SELECT aks_id FROM characters WHERE bgm_id = ?1",
                params![bgm_id],
                |r| r.get(0),
            )
            .optional()?;
        drop(conn);
        match aks_id {
            Some(id) => Ok(self.get_character_by_aks_id(&id)?.map(|(c, _, _)| c)),
            None => Ok(None),
        }
    }

    pub fn get_character_appearances(
        &self,
        char_bgm_id: i64,
        media_types: &[String],
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<CharacterAppearanceEdge>, i64)> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT sc.role_type_code, s.aks_id, s.bgm_id, s.media_type, s.format,
                    s.name, s.name_cn, s.name_en, s.aliases_json, s.air_date, s.total_episodes, s.score
             FROM subject_characters sc
             JOIN subjects s ON s.bgm_id = sc.subject_bgm_id
             WHERE sc.character_bgm_id = ?1
             ORDER BY s.air_date DESC NULLS LAST, s.bgm_id ASC",
        )?;
        let rows = stmt
            .query_map(params![char_bgm_id], |r| {
                let role_code: i64 = r.get(0)?;
                let s_bgm: i64 = r.get(2)?;
                let s_aliases: String = r.get(8)?;
                Ok((
                    CharacterAppearanceEdge {
                        role_type: decode_character_role(role_code),
                        subject: SubjectSummary {
                            id: r.get(1)?,
                            work_id: None,
                            media_type: r.get(3)?,
                            format: r.get(4)?,
                            names: LocalizedNames {
                                original: r.get(5)?,
                                zh: r.get(6)?,
                                en: r.get(7)?,
                                aliases: serde_json::from_str(&s_aliases).unwrap_or_default(),
                            },
                            air_date: r.get(9)?,
                            total_episodes: r.get(10)?,
                            score: r.get(11)?,
                            rank: None,
                            images: None,
                            external_refs: vec![bgm_ref("subject", s_bgm, "ARCHIVE_SNAPSHOT")],
                            broadcast: None,
                        },
                        voice_actors: Vec::new(),
                    },
                    s_bgm,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let filtered: Vec<_> = rows
            .into_iter()
            .filter(|(e, _)| {
                media_types.is_empty()
                    || media_types
                        .iter()
                        .any(|m| m.eq_ignore_ascii_case(&e.subject.media_type))
            })
            .collect();
        let total = filtered.len() as i64;
        let page: Vec<_> = filtered.into_iter().skip(offset).take(limit).collect();

        let mut items = Vec::with_capacity(page.len());
        if self.person_characters_available {
            let mut va_stmt = conn.prepare(
                "SELECT p.aks_id, p.bgm_id, p.kind, p.name, p.name_cn, p.aliases_json, p.careers_json
                 FROM person_characters pc
                 JOIN persons p ON p.bgm_id = pc.person_bgm_id
                 WHERE pc.subject_bgm_id = ?1 AND pc.character_bgm_id = ?2",
            )?;
            for (mut edge, s_bgm) in page {
                let vas = va_stmt
                    .query_map(params![s_bgm, char_bgm_id], |r| {
                        let p_bgm: i64 = r.get(1)?;
                        let p_aliases: String = r.get(5)?;
                        let p_careers: String = r.get(6)?;
                        Ok(PersonSummary {
                            id: r.get(0)?,
                            kind: r.get(2)?,
                            names: LocalizedNames {
                                original: r.get(3)?,
                                zh: r.get(4)?,
                                en: None,
                                aliases: serde_json::from_str(&p_aliases).unwrap_or_default(),
                            },
                            careers: serde_json::from_str(&p_careers).unwrap_or_default(),
                            images: None,
                            external_refs: vec![bgm_ref("person", p_bgm, "ARCHIVE_SNAPSHOT")],
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                edge.voice_actors = vas;
                items.push(edge);
            }
        } else {
            for (edge, _) in page {
                items.push(edge);
            }
        }
        Ok((items, total))
    }

    pub fn get_work_id_for_subject(&self, subject_aks_id: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                "SELECT work_aks_id FROM archive_work_members WHERE subject_aks_id = ?1",
                params![subject_aks_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn get_work_summary_by_aks_id(&self, work_id: &str) -> Result<Option<WorkSummary>> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT aks_work_id, name, name_cn, name_en, aliases_json, first_air_year
                 FROM archive_works WHERE aks_work_id = ?1",
                params![work_id],
                |r| {
                    let aliases_json: String = r.get(4)?;
                    Ok(WorkSummary {
                        id: r.get(0)?,
                        names: LocalizedNames {
                            original: r.get(1)?,
                            zh: r.get(2)?,
                            en: r.get(3)?,
                            aliases: serde_json::from_str(&aliases_json).unwrap_or_default(),
                        },
                        first_air_year: r.get(5)?,
                        images: None,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn get_work_by_aks_id(&self, work_id: &str) -> Result<Option<Work>> {
        struct WorkHeader {
            id: String,
            name: String,
            name_cn: Option<String>,
            name_en: Option<String>,
            aliases_json: String,
            summary: Option<String>,
            first_air_year: Option<i64>,
        }
        let conn = self.conn.lock().unwrap();
        let header: Option<WorkHeader> = conn
            .query_row(
                "SELECT aks_work_id, name, name_cn, name_en, aliases_json, summary, first_air_year
                 FROM archive_works WHERE aks_work_id = ?1",
                params![work_id],
                |r| {
                    Ok(WorkHeader {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        name_cn: r.get(2)?,
                        name_en: r.get(3)?,
                        aliases_json: r.get(4)?,
                        summary: r.get(5)?,
                        first_air_year: r.get(6)?,
                    })
                },
            )
            .optional()?;
        let Some(WorkHeader {
            id,
            name,
            name_cn,
            name_en,
            aliases_json,
            summary,
            first_air_year,
        }) = header
        else {
            return Ok(None);
        };

        let mut stmt = conn.prepare(
            "SELECT s.aks_id, s.bgm_id, s.media_type, s.format, s.name, s.name_cn, s.name_en,
                    s.aliases_json, wm.air_date, wm.relation_to_work
             FROM archive_work_members wm
             JOIN subjects s ON s.aks_id = wm.subject_aks_id
             WHERE wm.work_aks_id = ?1
             ORDER BY CASE WHEN wm.relation_to_work = 'MAIN' THEN 0 ELSE 1 END,
                      wm.air_date ASC NULLS LAST,
                      s.bgm_id ASC",
        )?;
        let members = stmt
            .query_map(params![id], |r| {
                let bgm_id: i64 = r.get(1)?;
                let m_aliases: String = r.get(7)?;
                Ok(WorkMember {
                    subject_id: r.get(0)?,
                    media_type: r.get(2)?,
                    format: r.get(3)?,
                    names: LocalizedNames {
                        original: r.get(4)?,
                        zh: r.get(5)?,
                        en: r.get(6)?,
                        aliases: serde_json::from_str(&m_aliases).unwrap_or_default(),
                    },
                    air_date: r.get(8)?,
                    relation_to_work: r.get(9)?,
                    external_refs: vec![bgm_ref("subject", bgm_id, "ARCHIVE_SNAPSHOT")],
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        Ok(Some(Work {
            id,
            names: LocalizedNames {
                original: name,
                zh: name_cn,
                en: name_en,
                aliases: serde_json::from_str(&aliases_json).unwrap_or_default(),
            },
            summary,
            first_air_year,
            images: None,
            members,
        }))
    }

    pub fn get_work_relations(&self, work_id: &str) -> Result<Vec<WorkRelationSummary>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT relation_code, related_work_aks_id
             FROM archive_work_relations
             WHERE work_aks_id = ?1
             ORDER BY relation_code ASC, related_work_aks_id ASC
             LIMIT 20",
        )?;
        let rows = stmt.query_map(params![work_id], |r| {
            Ok(WorkRelationSummary {
                relation_code: r.get(0)?,
                work_id: r.get(1)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn get_character_default_primary_work(
        &self,
        char_aks_id: &str,
    ) -> Result<Option<WorkSummary>> {
        let conn = self.conn.lock().unwrap();
        let work_id: Option<String> = conn
            .query_row(
                "SELECT work_aks_id FROM archive_character_works
                 WHERE character_aks_id = ?1
                 ORDER BY is_default_primary DESC, prominence_score DESC, work_aks_id ASC
                 LIMIT 1",
                params![char_aks_id],
                |r| r.get(0),
            )
            .optional()?;
        drop(conn);
        match work_id {
            Some(wid) => self.get_work_summary_by_aks_id(&wid),
            None => Ok(None),
        }
    }

    pub fn get_character_work_appearances(
        &self,
        char_aks_id: &str,
        char_bgm_id: i64,
        media_types: &[String],
        roles: &[String],
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<CharacterWorkAppearance>, i64)> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT cw.work_aks_id, w.name, w.name_cn, w.name_en, w.aliases_json, w.first_air_year,
                    cw.highest_role, cw.media_types_json, cw.anime_member_count,
                    cw.matched_subject_ids_json, cw.prominence_score, cw.is_default_primary
             FROM archive_character_works cw
             JOIN archive_works w ON w.aks_work_id = cw.work_aks_id
             WHERE cw.character_aks_id = ?1
             ORDER BY cw.prominence_score DESC, cw.highest_role_code ASC, cw.anime_member_count DESC, w.first_air_year ASC NULLS LAST, cw.work_aks_id ASC",
        )?;
        let rows = stmt
            .query_map(params![char_aks_id], |r| {
                let w_aliases: String = r.get(4)?;
                let mt_json: String = r.get(7)?;
                let m_ids_json: String = r.get(9)?;
                let is_def: i64 = r.get(11)?;
                Ok(CharacterWorkAppearance {
                    work: WorkSummary {
                        id: r.get(0)?,
                        names: LocalizedNames {
                            original: r.get(1)?,
                            zh: r.get(2)?,
                            en: r.get(3)?,
                            aliases: serde_json::from_str(&w_aliases).unwrap_or_default(),
                        },
                        first_air_year: r.get(5)?,
                        images: None,
                    },
                    highest_role: r.get(6)?,
                    media_types: serde_json::from_str(&mt_json).unwrap_or_default(),
                    anime_member_count: r.get(8)?,
                    matched_subject_ids: serde_json::from_str(&m_ids_json).unwrap_or_default(),
                    voice_actors: Vec::new(),
                    prominence_score: r.get(10)?,
                    is_primary_work: is_def != 0,
                    related_works: Vec::new(),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let filtered: Vec<_> = rows
            .into_iter()
            .filter(|item| {
                let mt_ok = media_types.is_empty()
                    || item
                        .media_types
                        .iter()
                        .any(|mt| media_types.iter().any(|req| req.eq_ignore_ascii_case(mt)));
                let role_ok = roles.is_empty()
                    || roles
                        .iter()
                        .any(|req| req.eq_ignore_ascii_case(&item.highest_role));
                mt_ok && role_ok
            })
            .collect();
        let total = filtered.len() as i64;
        let mut page: Vec<_> = filtered.into_iter().skip(offset).take(limit).collect();

        let mut rel_stmt = conn.prepare(
            "SELECT relation_code, related_work_aks_id
             FROM archive_work_relations
             WHERE work_aks_id = ?1
             ORDER BY relation_code ASC, related_work_aks_id ASC
             LIMIT 10",
        )?;
        let mut va_stmt = if self.person_characters_available {
            Some(conn.prepare(
                "SELECT DISTINCT p.aks_id, p.bgm_id, p.kind, p.name, p.name_cn, p.aliases_json, p.careers_json
                 FROM person_characters pc
                 JOIN archive_work_members wm ON wm.subject_bgm_id = pc.subject_bgm_id
                 JOIN persons p ON p.bgm_id = pc.person_bgm_id
                 WHERE pc.character_bgm_id = ?1 AND wm.work_aks_id = ?2
                 LIMIT 5",
            )?)
        } else {
            None
        };

        for item in &mut page {
            item.related_works = rel_stmt
                .query_map(params![item.work.id], |r| {
                    Ok(WorkRelationSummary {
                        relation_code: r.get(0)?,
                        work_id: r.get(1)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;

            if let Some(stmt) = va_stmt.as_mut() {
                item.voice_actors = stmt
                    .query_map(params![char_bgm_id, item.work.id], |r| {
                        let p_bgm: i64 = r.get(1)?;
                        let p_aliases: String = r.get(5)?;
                        let p_careers: String = r.get(6)?;
                        Ok(PersonSummary {
                            id: r.get(0)?,
                            kind: r.get(2)?,
                            names: LocalizedNames {
                                original: r.get(3)?,
                                zh: r.get(4)?,
                                en: None,
                                aliases: serde_json::from_str(&p_aliases).unwrap_or_default(),
                            },
                            careers: serde_json::from_str(&p_careers).unwrap_or_default(),
                            images: None,
                            external_refs: vec![bgm_ref("person", p_bgm, "ARCHIVE_SNAPSHOT")],
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
            }
        }

        Ok((page, total))
    }

    pub fn get_person_work_credits(
        &self,
        person_bgm_id: i64,
        roles: &[String],
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<PersonWorkCredit>, i64)> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT wm.work_aks_id, w.name, w.name_cn, w.name_en, w.aliases_json, w.first_air_year,
                    sp.position_code, s.aks_id
             FROM subject_persons sp
             JOIN archive_work_members wm ON wm.subject_bgm_id = sp.subject_bgm_id
             JOIN archive_works w ON w.aks_work_id = wm.work_aks_id
             JOIN subjects s ON s.bgm_id = sp.subject_bgm_id
             WHERE sp.person_bgm_id = ?1
             ORDER BY w.first_air_year DESC NULLS LAST, wm.work_aks_id ASC, sp.position_code ASC",
        )?;

        let mut grouped: Vec<PersonWorkCredit> = Vec::new();
        let mut index_by_work: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        let mut rows = stmt.query(params![person_bgm_id])?;
        while let Some(r) = rows.next()? {
            let work_id: String = r.get(0)?;
            let pos_code: i64 = r.get(6)?;
            let (role_code, role_label) = decode_staff_position(pos_code);
            if !roles.is_empty() && !roles.iter().any(|req| req.eq_ignore_ascii_case(&role_code)) {
                continue;
            }
            let subj_id: String = r.get(7)?;
            if let Some(&idx) = index_by_work.get(&work_id) {
                let entry = &mut grouped[idx];
                if !entry.role_codes.contains(&role_code) {
                    entry.role_codes.push(role_code);
                    entry.role_labels.push(role_label);
                }
                if !entry.matched_subject_ids.contains(&subj_id) {
                    entry.matched_subject_ids.push(subj_id);
                }
            } else {
                let aliases_json: String = r.get(4)?;
                let idx = grouped.len();
                index_by_work.insert(work_id.clone(), idx);
                grouped.push(PersonWorkCredit {
                    work: WorkSummary {
                        id: work_id,
                        names: LocalizedNames {
                            original: r.get(1)?,
                            zh: r.get(2)?,
                            en: r.get(3)?,
                            aliases: serde_json::from_str(&aliases_json).unwrap_or_default(),
                        },
                        first_air_year: r.get(5)?,
                        images: None,
                    },
                    role_codes: vec![role_code],
                    role_labels: vec![role_label],
                    matched_subject_ids: vec![subj_id],
                });
            }
        }
        let total = grouped.len() as i64;
        let items = grouped.into_iter().skip(offset).take(limit).collect();
        Ok((items, total))
    }

    pub fn raw_to_summary(&self, raw: &RawSubjectFull) -> SubjectSummary {
        let mut broadcast = if raw.media_type == "ANIME" {
            self.get_subject_broadcast(&raw.aks_id)
                .ok()
                .flatten()
                .or_else(|| {
                    Some(compute_broadcast_info(
                        &BroadcastComputeInput {
                            name: &raw.names.original,
                            name_cn: raw.names.zh.as_deref(),
                            tags: &raw.tags,
                            air_date: raw.air_date.as_deref(),
                            max_episode_air_date: None,
                            total_episodes: raw.total_episodes,
                            broadcast_weekday_hint: None,
                            broadcast_time_hint: None,
                            tv_station_hint: None,
                            country_hint: None,
                        },
                        self.season_cutoff_day,
                    ))
                })
        } else {
            None
        };
        if let Some(ref mut b) = broadcast {
            reconcile_broadcast_and_episodes(
                Some(b),
                &raw.format,
                raw.air_date.as_deref(),
                raw.total_episodes,
                None,
                chrono::Utc::now().date_naive(),
            );
        }
        SubjectSummary {
            id: raw.aks_id.clone(),
            work_id: None,
            media_type: raw.media_type.clone(),
            format: raw.format.clone(),
            names: raw.names.clone(),
            air_date: raw.air_date.clone(),
            total_episodes: raw.total_episodes,
            score: raw.score,
            rank: raw.rank,
            images: None,
            external_refs: self.external_refs_for_bgm(raw.bgm_id),
            broadcast,
        }
    }

    pub fn get_subject_broadcast(&self, aks_id: &str) -> Result<Option<BroadcastInfo>> {
        if !self.has_schedule_meta {
            return Ok(None);
        }
        let conn = self.conn.lock().unwrap();
        let cutoff = self.season_cutoff_day;
        let row = conn
            .query_row(
                "SELECT origin_country, air_year, premiere_month, debut_season, end_date,
                        end_season, airing_seasons_json, airing_seasons_truncated, cour_count,
                        run_type, is_ongoing, broadcast_weekday, broadcast_time, schedule_tags_json
                 FROM anime_schedule_meta WHERE aks_id = ?1",
                params![aks_id],
                |r| {
                    let airing_json: String = r.get(6)?;
                    let tags_json: String = r.get(13)?;
                    Ok(BroadcastInfo {
                        origin_country: r.get(0)?,
                        air_year: r.get(1)?,
                        premiere_month: r.get(2)?,
                        debut_season: r.get(3)?,
                        end_date: r.get(4)?,
                        end_season: r.get(5)?,
                        airing_seasons: serde_json::from_str(&airing_json).unwrap_or_default(),
                        airing_seasons_truncated: r.get::<_, i64>(7)? != 0,
                        cour_count: r.get(8)?,
                        run_type: r.get(9)?,
                        is_ongoing: r.get::<_, i64>(10)? != 0,
                        air_status: None,
                        broadcast_weekday: r.get::<_, Option<i64>>(11)?.map(|v| v as u8),
                        broadcast_time: r.get(12)?,
                        season_cutoff_day: cutoff,
                        schedule_tags: serde_json::from_str(&tags_json).unwrap_or_default(),
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn get_subject_broadcasts_batch(
        &self,
        aks_ids: &[String],
    ) -> Result<HashMap<String, BroadcastInfo>> {
        if !self.has_schedule_meta || aks_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let conn = self.conn.lock().unwrap();
        let cutoff = self.season_cutoff_day;
        let mut out = HashMap::new();
        let mut stmt = conn.prepare(
            "SELECT origin_country, air_year, premiere_month, debut_season, end_date,
                    end_season, airing_seasons_json, airing_seasons_truncated, cour_count,
                    run_type, is_ongoing, broadcast_weekday, broadcast_time, schedule_tags_json
             FROM anime_schedule_meta WHERE aks_id = ?1",
        )?;
        for id in aks_ids {
            let row = stmt
                .query_row(params![id], |r| {
                    let airing_json: String = r.get(6)?;
                    let tags_json: String = r.get(13)?;
                    Ok(BroadcastInfo {
                        origin_country: r.get(0)?,
                        air_year: r.get(1)?,
                        premiere_month: r.get(2)?,
                        debut_season: r.get(3)?,
                        end_date: r.get(4)?,
                        end_season: r.get(5)?,
                        airing_seasons: serde_json::from_str(&airing_json).unwrap_or_default(),
                        airing_seasons_truncated: r.get::<_, i64>(7)? != 0,
                        cour_count: r.get(8)?,
                        run_type: r.get(9)?,
                        is_ongoing: r.get::<_, i64>(10)? != 0,
                        air_status: None,
                        broadcast_weekday: r.get::<_, Option<i64>>(11)?.map(|v| v as u8),
                        broadcast_time: r.get(12)?,
                        season_cutoff_day: cutoff,
                        schedule_tags: serde_json::from_str(&tags_json).unwrap_or_default(),
                    })
                })
                .optional()?;
            if let Some(info) = row {
                out.insert(id.clone(), info);
            }
        }
        Ok(out)
    }

    pub fn get_subject_tags_and_origin_batch(
        &self,
        aks_ids: &[String],
    ) -> Result<std::collections::HashMap<String, (Vec<TagCount>, String)>> {
        let mut out = std::collections::HashMap::new();
        if aks_ids.is_empty() {
            return Ok(out);
        }
        let conn = self.conn.lock().unwrap();
        let sql = if self.has_schedule_meta {
            "SELECT s.name, s.name_cn, s.tags_json, COALESCE(m.origin_country, 'UNKNOWN')
             FROM subjects s
             LEFT JOIN anime_schedule_meta m ON m.aks_id = s.aks_id
             WHERE s.aks_id = ?1"
        } else {
            "SELECT s.name, s.name_cn, s.tags_json, 'UNKNOWN'
             FROM subjects s
             WHERE s.aks_id = ?1"
        };
        let mut stmt = conn.prepare(sql)?;
        for id in aks_ids {
            let row = stmt
                .query_row(params![id], |r| {
                    let orig_name: String = r.get(0)?;
                    let zh_name: Option<String> = r.get(1)?;
                    let tags_json: String = r.get(2)?;
                    let mut origin: String = r.get(3)?;
                    let tags: Vec<TagCount> = serde_json::from_str(&tags_json).unwrap_or_default();
                    let inferred = crate::schedule::infer_origin_country(
                        &orig_name,
                        zh_name.as_deref(),
                        &tags,
                        None,
                        None,
                        false,
                    );
                    if matches!(inferred.as_str(), "CN" | "KR" | "US")
                        || (origin == "UNKNOWN" && inferred != "UNKNOWN")
                    {
                        origin = inferred;
                    }
                    Ok((tags, origin))
                })
                .optional()?;
            if let Some(pair) = row {
                out.insert(id.clone(), pair);
            }
        }
        Ok(out)
    }

    pub fn query_anime_schedule(
        &self,
        q: &NormalizedScheduleQuery,
        cutoff_day: u32,
    ) -> Result<Vec<(SubjectSummary, BroadcastInfo, ScheduleMatchMeta)>> {
        let conn = self.conn.lock().unwrap();
        let mut results = Vec::new();

        if self.has_schedule_meta {
            let effective_cutoff = self.season_cutoff_day;
            let mut stmt = conn.prepare(
                "SELECT s.aks_id, s.bgm_id, s.media_type, s.format, s.name, s.name_cn, s.name_en,
                        s.aliases_json, s.air_date, s.total_episodes, s.score, s.nsfw,
                        m.origin_country, m.air_year, m.premiere_month, m.debut_season,
                        m.end_date, m.end_season, m.airing_seasons_json,
                        m.airing_seasons_truncated, m.cour_count, m.run_type, m.is_ongoing,
                        m.broadcast_weekday, m.broadcast_time, m.schedule_tags_json,
                        wm.work_aks_id, s.rank, s.tags_json
                 FROM anime_schedule_meta m
                 JOIN subjects s ON s.aks_id = m.aks_id
                 LEFT JOIN archive_work_members wm ON wm.subject_aks_id = s.aks_id
                 WHERE s.media_type = 'ANIME'",
            )?;
            let rows = stmt.query_map([], |r| {
                let bgm_id: i64 = r.get(1)?;
                let format: String = r.get(3)?;
                let aliases_json: String = r.get(7)?;
                let nsfw = r.get::<_, i64>(11)? != 0;
                let airing_json: String = r.get(18)?;
                let tags_json: String = r.get(25)?;
                let mut info = BroadcastInfo {
                    origin_country: r.get(12)?,
                    air_year: r.get(13)?,
                    premiere_month: r.get(14)?,
                    debut_season: r.get(15)?,
                    end_date: r.get(16)?,
                    end_season: r.get(17)?,
                    airing_seasons: serde_json::from_str(&airing_json).unwrap_or_default(),
                    airing_seasons_truncated: r.get::<_, i64>(19)? != 0,
                    cour_count: r.get(20)?,
                    run_type: r.get(21)?,
                    is_ongoing: r.get::<_, i64>(22)? != 0,
                    air_status: None,
                    broadcast_weekday: r.get::<_, Option<i64>>(23)?.map(|v| v as u8),
                    broadcast_time: r.get(24)?,
                    season_cutoff_day: effective_cutoff,
                    schedule_tags: serde_json::from_str(&tags_json).unwrap_or_default(),
                };
                let air_date: Option<String> = r.get(8)?;
                let total_episodes: Option<i64> = r.get(9)?;
                let orig_name: String = r.get(4)?;
                let zh_name: Option<String> = r.get(5)?;
                let subj_tags_json: String = r.get(28)?;
                let subj_tags: Vec<TagCount> =
                    serde_json::from_str(&subj_tags_json).unwrap_or_default();
                let inferred_country = crate::schedule::infer_origin_country(
                    &orig_name,
                    zh_name.as_deref(),
                    &subj_tags,
                    None,
                    None,
                    false,
                );
                if matches!(inferred_country.as_str(), "CN" | "KR" | "US")
                    || (info.origin_country == "UNKNOWN" && inferred_country != "UNKNOWN")
                {
                    info.origin_country = inferred_country;
                }
                reconcile_broadcast_and_episodes(
                    Some(&mut info),
                    &format,
                    air_date.as_deref(),
                    total_episodes,
                    None,
                    chrono::Utc::now().date_naive(),
                );
                let summary = SubjectSummary {
                    id: r.get(0)?,
                    work_id: r.get(26)?,
                    media_type: r.get(2)?,
                    format: format.clone(),
                    names: LocalizedNames {
                        original: orig_name,
                        zh: zh_name,
                        en: r.get(6)?,
                        aliases: serde_json::from_str(&aliases_json).unwrap_or_default(),
                    },
                    air_date,
                    total_episodes,
                    score: r.get(10)?,
                    rank: r.get(27)?,
                    images: None,
                    external_refs: vec![bgm_ref("subject", bgm_id, "ARCHIVE_SNAPSHOT")],
                    broadcast: Some(info.clone()),
                };
                Ok((summary, info, format, nsfw))
            })?;
            for row in rows {
                let (summary, info, format, nsfw) = row?;
                if let Some(meta) = matches_schedule_query(&info, &format, nsfw, q) {
                    results.push((summary, info, meta));
                }
            }
        } else {
            // Backwards-compatible fallback for older Schema v2 snapshots without anime_schedule_meta.
            let mut stmt = conn.prepare(
                "SELECT s.aks_id, s.bgm_id, s.media_type, s.format, s.name, s.name_cn, s.name_en,
                        s.aliases_json, s.air_date, s.total_episodes, s.score, s.nsfw, s.tags_json,
                        wm.work_aks_id, s.rank
                 FROM subjects s
                 LEFT JOIN archive_work_members wm ON wm.subject_aks_id = s.aks_id
                 WHERE s.media_type = 'ANIME' AND s.air_date IS NOT NULL",
            )?;
            let rows = stmt.query_map([], |r| {
                let bgm_id: i64 = r.get(1)?;
                let format: String = r.get(3)?;
                let name: String = r.get(4)?;
                let name_cn: Option<String> = r.get(5)?;
                let name_en: Option<String> = r.get(6)?;
                let aliases_json: String = r.get(7)?;
                let air_date: Option<String> = r.get(8)?;
                let total_episodes: Option<i64> = r.get(9)?;
                let score: Option<f64> = r.get(10)?;
                let nsfw = r.get::<_, i64>(11)? != 0;
                let tags_json: String = r.get(12)?;
                let tags: Vec<TagCount> = serde_json::from_str(&tags_json).unwrap_or_default();
                let info = compute_broadcast_info(
                    &BroadcastComputeInput {
                        name: &name,
                        name_cn: name_cn.as_deref(),
                        tags: &tags,
                        air_date: air_date.as_deref(),
                        max_episode_air_date: None,
                        total_episodes,
                        broadcast_weekday_hint: None,
                        broadcast_time_hint: None,
                        tv_station_hint: None,
                        country_hint: None,
                    },
                    cutoff_day,
                );
                let summary = SubjectSummary {
                    id: r.get(0)?,
                    work_id: r.get(13)?,
                    media_type: r.get(2)?,
                    format: format.clone(),
                    names: LocalizedNames {
                        original: name,
                        zh: name_cn,
                        en: name_en,
                        aliases: serde_json::from_str(&aliases_json).unwrap_or_default(),
                    },
                    air_date,
                    total_episodes,
                    score,
                    rank: r.get(14)?,
                    images: None,
                    external_refs: vec![bgm_ref("subject", bgm_id, "ARCHIVE_SNAPSHOT")],
                    broadcast: Some(info.clone()),
                };
                Ok((summary, info, format, nsfw))
            })?;
            for row in rows {
                let (summary, info, format, nsfw) = row?;
                if let Some(meta) = matches_schedule_query(&info, &format, nsfw, q) {
                    results.push((summary, info, meta));
                }
            }
        }

        Ok(results)
    }

    pub fn external_refs_for_bgm(&self, bgm_id: i64) -> Vec<ExternalRef> {
        let mut refs = vec![bgm_ref("subject", bgm_id, "ARCHIVE_SNAPSHOT")];
        if let Ok(Some(cm)) = self.get_community_mapping(bgm_id) {
            if let Some(mal) = cm.mal_id {
                refs.push(ExternalRef {
                    provider: "mal".to_string(),
                    entity_type: "subject".to_string(),
                    external_id: mal.to_string(),
                    url: build_external_url("mal", "subject", &mal.to_string()),
                    mapping_status: MappingStatus::AutoVerified,
                    confidence: 0.95,
                    season_number: None,
                    episode_offset: None,
                    meta: None,
                    source: Some("COMMUNITY_MAPPING".to_string()),
                });
            }
            if let Some(anilist) = cm.anilist_id {
                refs.push(ExternalRef {
                    provider: "anilist".to_string(),
                    entity_type: "subject".to_string(),
                    external_id: anilist.to_string(),
                    url: build_external_url("anilist", "subject", &anilist.to_string()),
                    mapping_status: MappingStatus::AutoVerified,
                    confidence: 0.95,
                    season_number: None,
                    episode_offset: None,
                    meta: None,
                    source: Some("COMMUNITY_MAPPING".to_string()),
                });
            }
            if let Some(anidb) = cm.anidb_id {
                refs.push(ExternalRef {
                    provider: "anidb".to_string(),
                    entity_type: "subject".to_string(),
                    external_id: anidb.to_string(),
                    url: build_external_url("anidb", "subject", &anidb.to_string()),
                    mapping_status: MappingStatus::AutoVerified,
                    confidence: 0.95,
                    season_number: None,
                    episode_offset: None,
                    meta: None,
                    source: Some("COMMUNITY_MAPPING".to_string()),
                });
            }
            if let Some(tmdb) = cm.tmdb_id {
                let et = cm.tmdb_type.as_deref().unwrap_or("tv").to_string();
                refs.push(ExternalRef {
                    provider: "tmdb".to_string(),
                    entity_type: et.clone(),
                    external_id: tmdb.to_string(),
                    url: build_external_url("tmdb", &et, &tmdb.to_string()),
                    mapping_status: MappingStatus::AutoVerified,
                    confidence: 0.9,
                    season_number: cm.tmdb_season,
                    episode_offset: cm.tmdb_episode_offset,
                    meta: None,
                    source: Some("COMMUNITY_MAPPING".to_string()),
                });
            }
        }
        refs
    }
}

pub fn bgm_ref(entity_type: &str, bgm_id: i64, source: &str) -> ExternalRef {
    ExternalRef {
        provider: "bangumi".to_string(),
        entity_type: entity_type.to_string(),
        external_id: bgm_id.to_string(),
        url: build_external_url("bangumi", entity_type, &bgm_id.to_string()),
        mapping_status: MappingStatus::AutoVerified,
        confidence: 1.0,
        season_number: None,
        episode_offset: None,
        meta: None,
        source: Some(source.to_string()),
    }
}

fn row_to_raw_subject(r: &rusqlite::Row<'_>) -> rusqlite::Result<RawSubjectFull> {
    let aliases_json: String = r.get(7)?;
    let tags_json: String = r.get(15)?;
    let nsfw_int: i64 = r.get(13)?;
    Ok(RawSubjectFull {
        aks_id: r.get(0)?,
        bgm_id: r.get(1)?,
        media_type: r.get(2)?,
        format: r.get(3)?,
        names: LocalizedNames {
            original: r.get(4)?,
            zh: r.get(5)?,
            en: r.get(6)?,
            aliases: serde_json::from_str(&aliases_json).unwrap_or_default(),
        },
        air_date: r.get(8)?,
        total_episodes: r.get(9)?,
        duration: r.get(10)?,
        score: r.get(11)?,
        rank: r.get(12)?,
        nsfw: nsfw_int != 0,
        summary: r.get(14)?,
        tags: serde_json::from_str(&tags_json).unwrap_or_default(),
        official_website: r.get(16)?,
    })
}

fn count_table(conn: &Connection, table: &str) -> i64 {
    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        .unwrap_or(0)
}

pub fn decode_subject_types(media_type_code: i64, platform_code: i64) -> (String, String) {
    (
        decode_media_type(media_type_code),
        decode_platform(media_type_code, platform_code),
    )
}

pub fn decode_person_kind(person_type_code: i64) -> String {
    decode_person_type(person_type_code)
}

pub fn decode_ep_type(ep_type_code: i64) -> String {
    decode_episode_type(ep_type_code)
}
