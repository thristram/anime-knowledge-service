use std::path::Path;
use std::sync::Mutex;

use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};

use crate::models::{
    build_external_url, Episode, ExternalRef, ExternalRefMeta, IngestRecord, MappingStatus,
    Subject, Work,
};

const REGISTRY_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS external_refs (
    aks_id TEXT NOT NULL,
    provider TEXT NOT NULL,
    entity_type TEXT NOT NULL,
    external_id TEXT NOT NULL,
    mapping_status TEXT NOT NULL,
    confidence REAL NOT NULL DEFAULT 1.0,
    season_number INTEGER,
    episode_offset INTEGER,
    meta_json TEXT,
    source TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (aks_id, provider, entity_type)
);
CREATE INDEX IF NOT EXISTS idx_ext_ref_lookup ON external_refs(provider, external_id);

CREATE TABLE IF NOT EXISTS entity_redirects (
    old_aks_id TEXT PRIMARY KEY,
    new_aks_id TEXT NOT NULL,
    reason TEXT,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS works (
    aks_work_id TEXT PRIMARY KEY,
    payload_json TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS work_members (
    aks_subject_id TEXT PRIMARY KEY,
    aks_work_id TEXT NOT NULL,
    relation_to_work TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_work_members_work ON work_members(aks_work_id);

CREATE TABLE IF NOT EXISTS live_subjects (
    aks_id TEXT PRIMARY KEY,
    payload_json TEXT NOT NULL,
    has_images INTEGER NOT NULL DEFAULT 0,
    fetched_at TEXT NOT NULL,
    expires_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS live_episodes (
    aks_subject_id TEXT PRIMARY KEY,
    payload_json TEXT NOT NULL,
    fetched_at TEXT NOT NULL,
    expires_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS negative_cache (
    cache_key TEXT PRIMARY KEY,
    reason TEXT,
    expires_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS ingest_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    version TEXT NOT NULL,
    source TEXT NOT NULL,
    status TEXT NOT NULL,
    started_at TEXT NOT NULL,
    completed_at TEXT,
    counts_json TEXT,
    error TEXT
);

CREATE TABLE IF NOT EXISTS character_work_pins (
    character_aks_id TEXT PRIMARY KEY,
    work_aks_id TEXT NOT NULL,
    status TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
"#;

#[derive(Debug, Clone)]
pub struct CachedEntry<T> {
    pub value: T,
    pub fetched_at: String,
    pub expires_at: String,
}

impl<T> CachedEntry<T> {
    pub fn is_expired(&self) -> bool {
        chrono::DateTime::parse_from_rfc3339(&self.expires_at)
            .map(|dt| dt.with_timezone(&Utc) <= Utc::now())
            .unwrap_or(true)
    }
}

/// Abstract registry persistence layer so production can swap SQLite WAL for Postgres with zero domain changes.
#[async_trait]
pub trait RegistryStore: Send + Sync {
    async fn health_check(&self) -> Result<bool>;
    async fn count_external_refs(&self) -> Result<i64>;
    async fn resolve_redirect(&self, aks_id: &str) -> Result<Option<String>>;
    async fn add_redirect(&self, old_aks_id: &str, new_aks_id: &str, reason: &str) -> Result<()>;

    async fn get_external_refs(&self, aks_id: &str) -> Result<Vec<ExternalRef>>;
    async fn find_aks_id_by_external(
        &self,
        provider: &str,
        external_id: &str,
    ) -> Result<Option<String>>;
    async fn upsert_external_ref(&self, aks_id: &str, r: &ExternalRef, force: bool)
        -> Result<bool>;

    async fn get_work(&self, work_id: &str) -> Result<Option<Work>>;
    async fn get_work_id_for_subject(&self, subject_id: &str) -> Result<Option<String>>;
    async fn save_work(&self, work: &Work) -> Result<()>;

    async fn get_character_work_pin(&self, character_id: &str) -> Result<Option<(String, String)>>;
    async fn upsert_character_work_pin(
        &self,
        character_id: &str,
        work_id: &str,
        status: &str,
    ) -> Result<()>;

    async fn get_live_subject(&self, aks_id: &str) -> Result<Option<CachedEntry<Subject>>>;
    async fn put_live_subject(&self, subject: &Subject, ttl_secs: i64) -> Result<()>;

    async fn get_live_episodes(
        &self,
        subject_id: &str,
    ) -> Result<Option<CachedEntry<Vec<Episode>>>>;
    async fn put_live_episodes(
        &self,
        subject_id: &str,
        episodes: &[Episode],
        ttl_secs: i64,
    ) -> Result<()>;

    async fn is_negatively_cached(&self, key: &str) -> Result<bool>;
    async fn set_negative_cache(&self, key: &str, reason: &str, ttl_secs: i64) -> Result<()>;

    async fn record_ingest(&self, record: &IngestRecord) -> Result<()>;
    async fn list_ingest_history(&self, limit: usize) -> Result<Vec<IngestRecord>>;
}

pub struct SqliteRegistryStore {
    conn: Mutex<Connection>,
}

impl SqliteRegistryStore {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("Failed to open registry DB at {}", path.display()))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;
             PRAGMA foreign_keys = ON;",
        )?;
        conn.execute_batch(REGISTRY_SCHEMA_SQL)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(REGISTRY_SCHEMA_SQL)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }
}

#[async_trait]
impl RegistryStore for SqliteRegistryStore {
    async fn health_check(&self) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let val: i64 = conn.query_row("SELECT 1", [], |r| r.get(0))?;
        Ok(val == 1)
    }

    async fn count_external_refs(&self) -> Result<i64> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row("SELECT COUNT(*) FROM external_refs", [], |r| r.get(0))?)
    }

    async fn resolve_redirect(&self, aks_id: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        let mut current = aks_id.to_string();
        let mut changed = false;
        for _ in 0..8 {
            let next: Option<String> = conn
                .query_row(
                    "SELECT new_aks_id FROM entity_redirects WHERE old_aks_id = ?1",
                    params![current],
                    |r| r.get(0),
                )
                .optional()?;
            match next {
                Some(n) if n != current => {
                    current = n;
                    changed = true;
                }
                _ => break,
            }
        }
        Ok(if changed { Some(current) } else { None })
    }

    async fn add_redirect(&self, old_aks_id: &str, new_aks_id: &str, reason: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO entity_redirects (old_aks_id, new_aks_id, reason, created_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(old_aks_id) DO UPDATE SET new_aks_id = excluded.new_aks_id, reason = excluded.reason",
            params![old_aks_id, new_aks_id, reason, now],
        )?;
        Ok(())
    }

    async fn get_external_refs(&self, aks_id: &str) -> Result<Vec<ExternalRef>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT provider, entity_type, external_id, mapping_status, confidence,
                    season_number, episode_offset, meta_json, source
             FROM external_refs WHERE aks_id = ?1 ORDER BY provider ASC, entity_type ASC",
        )?;
        let rows = stmt.query_map(params![aks_id], |r| {
            let provider: String = r.get(0)?;
            let entity_type: String = r.get(1)?;
            let external_id: String = r.get(2)?;
            let status_str: String = r.get(3)?;
            let meta_json: Option<String> = r.get(7)?;
            let meta: Option<ExternalRefMeta> =
                meta_json.and_then(|s| serde_json::from_str(&s).ok());
            Ok(ExternalRef {
                url: build_external_url(&provider, &entity_type, &external_id),
                provider,
                entity_type,
                external_id,
                mapping_status: MappingStatus::parse_lossy(&status_str),
                confidence: r.get(4)?,
                season_number: r.get(5)?,
                episode_offset: r.get(6)?,
                meta,
                source: Some(r.get(8)?),
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    async fn find_aks_id_by_external(
        &self,
        provider: &str,
        external_id: &str,
    ) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT aks_id FROM external_refs
                 WHERE provider = ?1 AND external_id = ?2 AND mapping_status != 'REJECTED'
                 ORDER BY CASE mapping_status WHEN 'MANUAL_PINNED' THEN 0 WHEN 'AUTO_VERIFIED' THEN 1 ELSE 2 END
                 LIMIT 1",
                params![provider, external_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(row)
    }

    async fn upsert_external_ref(
        &self,
        aks_id: &str,
        r: &ExternalRef,
        force: bool,
    ) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let existing: Option<(String, String)> = conn
            .query_row(
                "SELECT mapping_status, external_id FROM external_refs
                 WHERE aks_id = ?1 AND provider = ?2 AND entity_type = ?3",
                params![aks_id, r.provider, r.entity_type],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;

        if !force {
            if let Some((existing_status, existing_ext)) = existing {
                let cur = MappingStatus::parse_lossy(&existing_status);
                // MANUAL_PINNED is never overwritten by non-manual updates.
                if cur == MappingStatus::ManualPinned
                    && r.mapping_status != MappingStatus::ManualPinned
                {
                    return Ok(false);
                }
                // REJECTED suppresses auto-match for the same external ID.
                if cur == MappingStatus::Rejected
                    && existing_ext == r.external_id
                    && r.mapping_status != MappingStatus::ManualPinned
                {
                    return Ok(false);
                }
                if cur.precedence() > r.mapping_status.precedence() {
                    return Ok(false);
                }
            }
        }

        let meta_json = r.meta.as_ref().and_then(|m| serde_json::to_string(m).ok());
        let source = r.source.as_deref().unwrap_or(r.mapping_status.as_str());
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO external_refs (
                aks_id, provider, entity_type, external_id, mapping_status, confidence,
                season_number, episode_offset, meta_json, source, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(aks_id, provider, entity_type) DO UPDATE SET
                external_id = excluded.external_id,
                mapping_status = excluded.mapping_status,
                confidence = excluded.confidence,
                season_number = COALESCE(excluded.season_number, external_refs.season_number),
                episode_offset = COALESCE(excluded.episode_offset, external_refs.episode_offset),
                meta_json = COALESCE(excluded.meta_json, external_refs.meta_json),
                source = excluded.source,
                updated_at = excluded.updated_at",
            params![
                aks_id,
                r.provider,
                r.entity_type,
                r.external_id,
                r.mapping_status.as_str(),
                r.confidence,
                r.season_number,
                r.episode_offset,
                meta_json,
                source,
                now
            ],
        )?;
        Ok(true)
    }

    async fn get_work(&self, work_id: &str) -> Result<Option<Work>> {
        let conn = self.conn.lock().unwrap();
        let json: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM works WHERE aks_work_id = ?1",
                params![work_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(json.and_then(|s| serde_json::from_str(&s).ok()))
    }

    async fn get_work_id_for_subject(&self, subject_id: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                "SELECT aks_work_id FROM work_members WHERE aks_subject_id = ?1",
                params![subject_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    async fn save_work(&self, work: &Work) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        let payload = serde_json::to_string(work)?;
        conn.execute(
            "INSERT INTO works (aks_work_id, payload_json, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(aks_work_id) DO UPDATE SET payload_json = excluded.payload_json, updated_at = excluded.updated_at",
            params![work.id, payload, now],
        )?;
        conn.execute(
            "DELETE FROM work_members WHERE aks_work_id = ?1",
            params![work.id],
        )?;
        for m in &work.members {
            conn.execute(
                "INSERT INTO work_members (aks_subject_id, aks_work_id, relation_to_work, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(aks_subject_id) DO UPDATE SET aks_work_id = excluded.aks_work_id, relation_to_work = excluded.relation_to_work, updated_at = excluded.updated_at",
                params![m.subject_id, work.id, m.relation_to_work, now],
            )?;
        }
        Ok(())
    }

    async fn get_live_subject(&self, aks_id: &str) -> Result<Option<CachedEntry<Subject>>> {
        let conn = self.conn.lock().unwrap();
        let row: Option<(String, String, String)> = conn
            .query_row(
                "SELECT payload_json, fetched_at, expires_at FROM live_subjects WHERE aks_id = ?1",
                params![aks_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        Ok(row.and_then(|(json, fetched_at, expires_at)| {
            serde_json::from_str::<Subject>(&json)
                .ok()
                .map(|value| CachedEntry {
                    value,
                    fetched_at,
                    expires_at,
                })
        }))
    }

    async fn put_live_subject(&self, subject: &Subject, ttl_secs: i64) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now();
        let expires = now + chrono::Duration::seconds(ttl_secs);
        let payload = serde_json::to_string(subject)?;
        let has_images = i64::from(
            subject
                .images
                .as_ref()
                .and_then(|i| i.large.as_ref().or(i.medium.as_ref()))
                .is_some(),
        );
        conn.execute(
            "INSERT INTO live_subjects (aks_id, payload_json, has_images, fetched_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(aks_id) DO UPDATE SET
                payload_json = excluded.payload_json,
                has_images = excluded.has_images,
                fetched_at = excluded.fetched_at,
                expires_at = excluded.expires_at",
            params![
                subject.id,
                payload,
                has_images,
                now.to_rfc3339(),
                expires.to_rfc3339()
            ],
        )?;
        Ok(())
    }

    async fn get_live_episodes(
        &self,
        subject_id: &str,
    ) -> Result<Option<CachedEntry<Vec<Episode>>>> {
        let conn = self.conn.lock().unwrap();
        let row: Option<(String, String, String)> = conn
            .query_row(
                "SELECT payload_json, fetched_at, expires_at FROM live_episodes WHERE aks_subject_id = ?1",
                params![subject_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        Ok(row.and_then(|(json, fetched_at, expires_at)| {
            serde_json::from_str::<Vec<Episode>>(&json)
                .ok()
                .map(|value| CachedEntry {
                    value,
                    fetched_at,
                    expires_at,
                })
        }))
    }

    async fn put_live_episodes(
        &self,
        subject_id: &str,
        episodes: &[Episode],
        ttl_secs: i64,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now();
        let expires = now + chrono::Duration::seconds(ttl_secs);
        let payload = serde_json::to_string(episodes)?;
        conn.execute(
            "INSERT INTO live_episodes (aks_subject_id, payload_json, fetched_at, expires_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(aks_subject_id) DO UPDATE SET
                payload_json = excluded.payload_json,
                fetched_at = excluded.fetched_at,
                expires_at = excluded.expires_at",
            params![subject_id, payload, now.to_rfc3339(), expires.to_rfc3339()],
        )?;
        Ok(())
    }

    async fn is_negatively_cached(&self, key: &str) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let expires: Option<String> = conn
            .query_row(
                "SELECT expires_at FROM negative_cache WHERE cache_key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?;
        let Some(exp) = expires else {
            return Ok(false);
        };
        let active = chrono::DateTime::parse_from_rfc3339(&exp)
            .map(|dt| dt.with_timezone(&Utc) > Utc::now())
            .unwrap_or(false);
        Ok(active)
    }

    async fn set_negative_cache(&self, key: &str, reason: &str, ttl_secs: i64) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let expires = (Utc::now() + chrono::Duration::seconds(ttl_secs)).to_rfc3339();
        conn.execute(
            "INSERT INTO negative_cache (cache_key, reason, expires_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(cache_key) DO UPDATE SET reason = excluded.reason, expires_at = excluded.expires_at",
            params![key, reason, expires],
        )?;
        Ok(())
    }

    async fn record_ingest(&self, record: &IngestRecord) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let counts_json = record
            .counts
            .as_ref()
            .and_then(|v| serde_json::to_string(v).ok());
        conn.execute(
            "INSERT INTO ingest_history (version, source, status, started_at, completed_at, counts_json, error)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                record.version,
                record.source,
                record.status,
                record.started_at,
                record.completed_at,
                counts_json,
                record.error
            ],
        )?;
        Ok(())
    }

    async fn list_ingest_history(&self, limit: usize) -> Result<Vec<IngestRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT version, source, status, started_at, completed_at, counts_json, error
             FROM ingest_history ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            let counts_json: Option<String> = r.get(5)?;
            Ok(IngestRecord {
                version: r.get(0)?,
                source: r.get(1)?,
                status: r.get(2)?,
                started_at: r.get(3)?,
                completed_at: r.get(4)?,
                counts: counts_json.and_then(|s| serde_json::from_str(&s).ok()),
                error: r.get(6)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    async fn get_character_work_pin(&self, character_id: &str) -> Result<Option<(String, String)>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                "SELECT work_aks_id, status FROM character_work_pins WHERE character_aks_id = ?1",
                params![character_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    async fn upsert_character_work_pin(
        &self,
        character_id: &str,
        work_id: &str,
        status: &str,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO character_work_pins (character_aks_id, work_aks_id, status, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(character_aks_id) DO UPDATE SET
                work_aks_id = excluded.work_aks_id,
                status = excluded.status,
                updated_at = excluded.updated_at",
            params![character_id, work_id, status, now],
        )?;
        Ok(())
    }
}
