use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::models::{
    build_external_url, BroadcastInfo, Episode, ExternalRef, ExternalRefMeta, IngestRecord,
    MappingStatus, Subject, SubjectSummary, Work,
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
    updated_by TEXT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (aks_id, provider, entity_type)
);
CREATE INDEX IF NOT EXISTS idx_ext_ref_lookup ON external_refs(provider, external_id);

CREATE TABLE IF NOT EXISTS entity_redirects (
    old_aks_id TEXT PRIMARY KEY,
    new_aks_id TEXT NOT NULL,
    reason TEXT,
    updated_by TEXT,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS works (
    aks_work_id TEXT PRIMARY KEY,
    payload_json TEXT NOT NULL,
    updated_by TEXT,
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
    updated_by TEXT,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS live_schedule_overlay (
    aks_id TEXT PRIMARY KEY,
    payload_json TEXT NOT NULL,
    source TEXT NOT NULL,
    synced_at TEXT NOT NULL,
    expires_at TEXT NOT NULL
);
"#;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleOverlayEntry {
    pub subject: SubjectSummary,
    pub broadcast: BroadcastInfo,
    pub nsfw: bool,
    pub source: String,
    pub synced_at: String,
    pub expires_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportedExternalRef {
    pub aks_id: String,
    pub provider: String,
    pub entity_type: String,
    pub external_id: String,
    pub mapping_status: String,
    pub confidence: f64,
    #[serde(default)]
    pub season_number: Option<i64>,
    #[serde(default)]
    pub episode_offset: Option<i64>,
    #[serde(default)]
    pub meta: Option<ExternalRefMeta>,
    pub source: String,
    #[serde(default)]
    pub updated_by: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportedRedirect {
    pub old_aks_id: String,
    pub new_aks_id: String,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub updated_by: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportedCharacterWorkPin {
    pub character_aks_id: String,
    pub work_aks_id: String,
    pub status: String,
    #[serde(default)]
    pub updated_by: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RegistryExport {
    pub exported_at: String,
    #[serde(default)]
    pub external_refs: Vec<ExportedExternalRef>,
    #[serde(default)]
    pub entity_redirects: Vec<ExportedRedirect>,
    #[serde(default)]
    pub works: Vec<Work>,
    #[serde(default)]
    pub character_work_pins: Vec<ExportedCharacterWorkPin>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ImportSummary {
    pub external_refs_imported: usize,
    pub external_refs_skipped: usize,
    pub redirects_imported: usize,
    pub works_imported: usize,
    pub character_pins_imported: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MirrorSyncStats {
    pub external_refs: usize,
    pub redirects: usize,
    pub works: usize,
    pub character_pins: usize,
    pub schedule_overlay: usize,
    pub live_subjects: usize,
    pub live_episodes: usize,
    pub ingest_history: usize,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone)]
pub struct LiveSubjectMirrorRow {
    pub aks_id: String,
    pub payload_json: String,
    pub has_images: i64,
    pub fetched_at: String,
    pub expires_at: String,
}

#[derive(Debug, Clone)]
pub struct LiveEpisodeMirrorRow {
    pub aks_subject_id: String,
    pub payload_json: String,
    pub fetched_at: String,
    pub expires_at: String,
}

#[derive(Debug, Clone, Default)]
pub struct RegistryMirrorSnapshot {
    pub curated: RegistryExport,
    pub schedule_overlay: Vec<ScheduleOverlayEntry>,
    pub live_subjects: Vec<LiveSubjectMirrorRow>,
    pub live_episodes: Vec<LiveEpisodeMirrorRow>,
    pub ingest_history: Vec<IngestRecord>,
}

/// Dispatch between local SQLite (`sqlite://` or unset) and shared Postgres (`postgres://` / `postgresql://`).
pub async fn open_registry_store(
    url: Option<&str>,
    fallback_sqlite_path: &Path,
) -> Result<Arc<dyn RegistryStore>> {
    open_registry_store_with_mirror(url, fallback_sqlite_path, None).await
}

/// Open a `RegistryStore`, optionally wrapping a remote Postgres primary with a local SQLite mirror
/// (`mirror_sqlite_path`) so reads stay sub-millisecond and immune to remote Postgres RTT / cold starts.
pub async fn open_registry_store_with_mirror(
    url: Option<&str>,
    fallback_sqlite_path: &Path,
    mirror_sqlite_path: Option<&Path>,
) -> Result<Arc<dyn RegistryStore>> {
    let trimmed = url.map(str::trim).filter(|s| !s.is_empty());
    match trimmed {
        Some(raw) if raw.starts_with("postgres://") || raw.starts_with("postgresql://") => {
            let pg =
                Arc::new(crate::db::postgres_registry::PostgresRegistryStore::connect(raw).await?);
            if let Some(mirror_path) = mirror_sqlite_path {
                let local = Arc::new(SqliteRegistryStore::open(mirror_path)?);
                let mirrored = Arc::new(crate::db::mirrored_registry::MirroredRegistryStore::new(
                    pg, local,
                ));
                if let Err(err) = mirrored.sync_from_primary().await {
                    tracing::warn!(
                        "Initial Neon -> SQLite mirror sync failed (serving existing local mirror): {err}"
                    );
                }
                Ok(mirrored)
            } else {
                Ok(pg)
            }
        }
        Some(raw) if raw.starts_with("sqlite://") => {
            let path_part = raw.trim_start_matches("sqlite://");
            if path_part == ":memory:" {
                Ok(Arc::new(SqliteRegistryStore::open_in_memory()?))
            } else {
                Ok(Arc::new(SqliteRegistryStore::open(Path::new(path_part))?))
            }
        }
        Some(other) => {
            anyhow::bail!(
                "Unsupported REGISTRY_DB_URL scheme in '{other}': expected postgres://, postgresql://, or sqlite://"
            )
        }
        None => Ok(Arc::new(SqliteRegistryStore::open(fallback_sqlite_path)?)),
    }
}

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
    fn backend_name(&self) -> &'static str;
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
    async fn upsert_external_ref_as(
        &self,
        aks_id: &str,
        r: &ExternalRef,
        force: bool,
        updated_by: Option<&str>,
    ) -> Result<bool> {
        let _ = updated_by;
        self.upsert_external_ref(aks_id, r, force).await
    }

    async fn get_work(&self, work_id: &str) -> Result<Option<Work>>;
    async fn get_work_id_for_subject(&self, subject_id: &str) -> Result<Option<String>>;
    async fn save_work(&self, work: &Work) -> Result<()>;
    async fn save_work_as(&self, work: &Work, updated_by: Option<&str>) -> Result<()> {
        let _ = updated_by;
        self.save_work(work).await
    }

    async fn get_character_work_pin(&self, character_id: &str) -> Result<Option<(String, String)>>;
    async fn upsert_character_work_pin(
        &self,
        character_id: &str,
        work_id: &str,
        status: &str,
    ) -> Result<()>;
    async fn upsert_character_work_pin_as(
        &self,
        character_id: &str,
        work_id: &str,
        status: &str,
        updated_by: Option<&str>,
    ) -> Result<()> {
        let _ = updated_by;
        self.upsert_character_work_pin(character_id, work_id, status)
            .await
    }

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

    async fn export_curated(&self) -> Result<RegistryExport>;
    async fn import_curated(&self, bundle: &RegistryExport, force: bool) -> Result<ImportSummary>;

    async fn resolve_redirects_batch(&self, aks_ids: &[String]) -> Result<HashMap<String, String>> {
        let mut out = HashMap::new();
        for id in aks_ids {
            if let Some(target) = self.resolve_redirect(id).await? {
                out.insert(id.clone(), target);
            }
        }
        Ok(out)
    }

    async fn get_external_refs_batch(
        &self,
        aks_ids: &[String],
    ) -> Result<HashMap<String, Vec<ExternalRef>>> {
        let mut out = HashMap::new();
        for id in aks_ids {
            let refs = self.get_external_refs(id).await?;
            if !refs.is_empty() {
                out.insert(id.clone(), refs);
            }
        }
        Ok(out)
    }

    async fn get_work_ids_for_subjects_batch(
        &self,
        subject_ids: &[String],
    ) -> Result<HashMap<String, String>> {
        let mut out = HashMap::new();
        for id in subject_ids {
            if let Some(wid) = self.get_work_id_for_subject(id).await? {
                out.insert(id.clone(), wid);
            }
        }
        Ok(out)
    }

    async fn get_works_batch(&self, work_ids: &[String]) -> Result<HashMap<String, Work>> {
        let mut out = HashMap::new();
        for id in work_ids {
            if let Some(w) = self.get_work(id).await? {
                out.insert(id.clone(), w);
            }
        }
        Ok(out)
    }

    async fn get_live_subjects_batch(
        &self,
        aks_ids: &[String],
    ) -> Result<HashMap<String, CachedEntry<Subject>>> {
        let mut out = HashMap::new();
        for id in aks_ids {
            if let Some(entry) = self.get_live_subject(id).await? {
                out.insert(id.clone(), entry);
            }
        }
        Ok(out)
    }

    async fn get_live_episodes_batch(
        &self,
        subject_ids: &[String],
    ) -> Result<HashMap<String, CachedEntry<Vec<Episode>>>> {
        let mut out = HashMap::new();
        for id in subject_ids {
            if let Some(entry) = self.get_live_episodes(id).await? {
                out.insert(id.clone(), entry);
            }
        }
        Ok(out)
    }

    async fn upsert_schedule_overlay_batch(
        &self,
        entries: &[ScheduleOverlayEntry],
    ) -> Result<usize>;
    async fn list_schedule_overlay(&self) -> Result<(Vec<ScheduleOverlayEntry>, Option<String>)>;
    async fn get_schedule_overlay(&self, aks_id: &str) -> Result<Option<ScheduleOverlayEntry>>;
    async fn get_schedule_overlay_batch(
        &self,
        aks_ids: &[String],
    ) -> Result<HashMap<String, ScheduleOverlayEntry>> {
        let mut out = HashMap::new();
        for id in aks_ids {
            if let Some(entry) = self.get_schedule_overlay(id).await? {
                out.insert(id.clone(), entry);
            }
        }
        Ok(out)
    }
    async fn get_schedule_overlay_last_sync(&self) -> Result<Option<String>>;

    /// Export full registry snapshot (curated + non-expired caches + schedule overlay) for local SQLite mirroring.
    async fn export_full_mirror(&self) -> Result<RegistryMirrorSnapshot> {
        let curated = self.export_curated().await?;
        let (schedule_overlay, _) = self.list_schedule_overlay().await?;
        let ingest_history = self.list_ingest_history(50).await?;
        Ok(RegistryMirrorSnapshot {
            curated,
            schedule_overlay,
            live_subjects: Vec::new(),
            live_episodes: Vec::new(),
            ingest_history,
        })
    }

    /// Trigger a full sync from remote primary into local SQLite mirror (no-op for non-mirrored stores).
    async fn sync_mirror(&self) -> Result<Option<MirrorSyncStats>> {
        Ok(None)
    }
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
        ensure_sqlite_updated_by_columns(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(REGISTRY_SCHEMA_SQL)?;
        ensure_sqlite_updated_by_columns(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }
}

fn ensure_sqlite_updated_by_columns(conn: &Connection) -> Result<()> {
    for table in [
        "external_refs",
        "entity_redirects",
        "works",
        "character_work_pins",
    ] {
        let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
        let cols: Vec<String> = stmt
            .query_map([], |row| row.get(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if !cols.iter().any(|c| c == "updated_by") {
            conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN updated_by TEXT;"))?;
        }
    }
    Ok(())
}

#[async_trait]
impl RegistryStore for SqliteRegistryStore {
    fn backend_name(&self) -> &'static str {
        "sqlite"
    }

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
        self.upsert_external_ref_as(aks_id, r, force, None).await
    }

    async fn upsert_external_ref_as(
        &self,
        aks_id: &str,
        r: &ExternalRef,
        force: bool,
        updated_by: Option<&str>,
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
                season_number, episode_offset, meta_json, source, updated_by, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT(aks_id, provider, entity_type) DO UPDATE SET
                external_id = excluded.external_id,
                mapping_status = excluded.mapping_status,
                confidence = excluded.confidence,
                season_number = COALESCE(excluded.season_number, external_refs.season_number),
                episode_offset = COALESCE(excluded.episode_offset, external_refs.episode_offset),
                meta_json = COALESCE(excluded.meta_json, external_refs.meta_json),
                source = excluded.source,
                updated_by = COALESCE(excluded.updated_by, external_refs.updated_by),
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
                updated_by,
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
        self.save_work_as(work, None).await
    }

    async fn save_work_as(&self, work: &Work, updated_by: Option<&str>) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        let payload = serde_json::to_string(work)?;
        conn.execute(
            "INSERT INTO works (aks_work_id, payload_json, updated_by, updated_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(aks_work_id) DO UPDATE SET
                payload_json = excluded.payload_json,
                updated_by = COALESCE(excluded.updated_by, works.updated_by),
                updated_at = excluded.updated_at",
            params![work.id, payload, updated_by, now],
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
        self.upsert_character_work_pin_as(character_id, work_id, status, None)
            .await
    }

    async fn upsert_character_work_pin_as(
        &self,
        character_id: &str,
        work_id: &str,
        status: &str,
        updated_by: Option<&str>,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO character_work_pins (character_aks_id, work_aks_id, status, updated_by, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(character_aks_id) DO UPDATE SET
                work_aks_id = excluded.work_aks_id,
                status = excluded.status,
                updated_by = COALESCE(excluded.updated_by, character_work_pins.updated_by),
                updated_at = excluded.updated_at",
            params![character_id, work_id, status, updated_by, now],
        )?;
        Ok(())
    }

    async fn export_curated(&self) -> Result<RegistryExport> {
        let conn = self.conn.lock().unwrap();
        let mut external_refs = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT aks_id, provider, entity_type, external_id, mapping_status, confidence,
                        season_number, episode_offset, meta_json, source, updated_by, updated_at
                 FROM external_refs
                 ORDER BY aks_id ASC, provider ASC, entity_type ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                let meta_json: Option<String> = r.get(8)?;
                Ok(ExportedExternalRef {
                    aks_id: r.get(0)?,
                    provider: r.get(1)?,
                    entity_type: r.get(2)?,
                    external_id: r.get(3)?,
                    mapping_status: r.get(4)?,
                    confidence: r.get(5)?,
                    season_number: r.get(6)?,
                    episode_offset: r.get(7)?,
                    meta: meta_json.and_then(|s| serde_json::from_str(&s).ok()),
                    source: r.get(9)?,
                    updated_by: r.get(10)?,
                    updated_at: r.get(11)?,
                })
            })?;
            for row in rows {
                external_refs.push(row?);
            }
        }

        let mut entity_redirects = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT old_aks_id, new_aks_id, reason, updated_by, created_at
                 FROM entity_redirects ORDER BY old_aks_id ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(ExportedRedirect {
                    old_aks_id: r.get(0)?,
                    new_aks_id: r.get(1)?,
                    reason: r.get(2)?,
                    updated_by: r.get(3)?,
                    created_at: r.get(4)?,
                })
            })?;
            for row in rows {
                entity_redirects.push(row?);
            }
        }

        let mut works = Vec::new();
        {
            let mut stmt =
                conn.prepare("SELECT payload_json FROM works ORDER BY aks_work_id ASC")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            for row in rows {
                let json = row?;
                if let Ok(w) = serde_json::from_str::<Work>(&json) {
                    works.push(w);
                }
            }
        }

        let mut character_work_pins = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT character_aks_id, work_aks_id, status, updated_by, updated_at
                 FROM character_work_pins ORDER BY character_aks_id ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(ExportedCharacterWorkPin {
                    character_aks_id: r.get(0)?,
                    work_aks_id: r.get(1)?,
                    status: r.get(2)?,
                    updated_by: r.get(3)?,
                    updated_at: r.get(4)?,
                })
            })?;
            for row in rows {
                character_work_pins.push(row?);
            }
        }

        Ok(RegistryExport {
            exported_at: Utc::now().to_rfc3339(),
            external_refs,
            entity_redirects,
            works,
            character_work_pins,
        })
    }

    async fn import_curated(&self, bundle: &RegistryExport, force: bool) -> Result<ImportSummary> {
        let mut summary = ImportSummary::default();
        for item in &bundle.external_refs {
            let ext = ExternalRef {
                provider: item.provider.clone(),
                entity_type: item.entity_type.clone(),
                external_id: item.external_id.clone(),
                url: build_external_url(&item.provider, &item.entity_type, &item.external_id),
                mapping_status: MappingStatus::parse_lossy(&item.mapping_status),
                confidence: item.confidence,
                season_number: item.season_number,
                episode_offset: item.episode_offset,
                meta: item.meta.clone(),
                source: Some(item.source.clone()),
            };
            if self.upsert_external_ref(&item.aks_id, &ext, force).await? {
                summary.external_refs_imported += 1;
            } else {
                summary.external_refs_skipped += 1;
            }
        }
        for r in &bundle.entity_redirects {
            self.add_redirect(
                &r.old_aks_id,
                &r.new_aks_id,
                r.reason.as_deref().unwrap_or(""),
            )
            .await?;
            summary.redirects_imported += 1;
        }
        for w in &bundle.works {
            self.save_work(w).await?;
            summary.works_imported += 1;
        }
        for p in &bundle.character_work_pins {
            self.upsert_character_work_pin(&p.character_aks_id, &p.work_aks_id, &p.status)
                .await?;
            summary.character_pins_imported += 1;
        }
        Ok(summary)
    }

    async fn upsert_schedule_overlay_batch(
        &self,
        entries: &[ScheduleOverlayEntry],
    ) -> Result<usize> {
        if entries.is_empty() {
            return Ok(0);
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        // Atomically replace the overlay table so prior-season ghost CALENDAR rows are pruned immediately.
        tx.execute("DELETE FROM live_schedule_overlay", [])?;
        let mut stmt = tx.prepare(
            "INSERT INTO live_schedule_overlay (aks_id, payload_json, source, synced_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(aks_id) DO UPDATE SET
                payload_json = excluded.payload_json,
                source = excluded.source,
                synced_at = excluded.synced_at,
                expires_at = excluded.expires_at",
        )?;
        for entry in entries {
            let payload = serde_json::to_string(entry)?;
            stmt.execute(params![
                entry.subject.id,
                payload,
                entry.source,
                entry.synced_at,
                entry.expires_at
            ])?;
        }
        drop(stmt);
        tx.commit()?;
        Ok(entries.len())
    }

    async fn list_schedule_overlay(&self) -> Result<(Vec<ScheduleOverlayEntry>, Option<String>)> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        let mut stmt = conn.prepare(
            "SELECT payload_json, synced_at FROM live_schedule_overlay WHERE expires_at > ?1",
        )?;
        let rows = stmt.query_map(params![now], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        let mut latest_sync: Option<String> = None;
        for row in rows {
            let (json, synced_at) = row?;
            if let Ok(entry) = serde_json::from_str::<ScheduleOverlayEntry>(&json) {
                if latest_sync
                    .as_deref()
                    .map(|l| synced_at.as_str() > l)
                    .unwrap_or(true)
                {
                    latest_sync = Some(synced_at);
                }
                out.push(entry);
            }
        }
        Ok((out, latest_sync))
    }

    async fn get_schedule_overlay(&self, aks_id: &str) -> Result<Option<ScheduleOverlayEntry>> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        let json_opt: Option<String> = conn
            .query_row(
                "SELECT payload_json FROM live_schedule_overlay WHERE aks_id = ?1 AND expires_at > ?2",
                params![aks_id, now],
                |r| r.get(0),
            )
            .optional()?;
        Ok(json_opt.and_then(|j| serde_json::from_str::<ScheduleOverlayEntry>(&j).ok()))
    }

    async fn get_schedule_overlay_last_sync(&self) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                "SELECT MAX(synced_at) FROM live_schedule_overlay",
                [],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }
}

impl SqliteRegistryStore {
    /// Atomically replace all mirrored registry tables inside a single SQLite transaction (<5ms).
    pub fn replace_mirror_snapshot(
        &self,
        snap: &RegistryMirrorSnapshot,
    ) -> Result<MirrorSyncStats> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;

        tx.execute_batch(
            "DELETE FROM external_refs;
             DELETE FROM entity_redirects;
             DELETE FROM work_members;
             DELETE FROM works;
             DELETE FROM character_work_pins;
             DELETE FROM live_schedule_overlay;
             DELETE FROM live_subjects;
             DELETE FROM live_episodes;
             DELETE FROM ingest_history;",
        )?;

        {
            let mut stmt = tx.prepare(
                "INSERT INTO external_refs (
                     aks_id, provider, entity_type, external_id, mapping_status, confidence,
                     season_number, episode_offset, meta_json, source, updated_by, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            )?;
            for item in &snap.curated.external_refs {
                let meta_json = item
                    .meta
                    .as_ref()
                    .and_then(|m| serde_json::to_string(m).ok());
                stmt.execute(params![
                    item.aks_id,
                    item.provider,
                    item.entity_type,
                    item.external_id,
                    item.mapping_status.as_str(),
                    item.confidence,
                    item.season_number,
                    item.episode_offset,
                    meta_json,
                    item.source,
                    item.updated_by,
                    item.updated_at,
                ])?;
            }
        }

        {
            let mut stmt = tx.prepare(
                "INSERT INTO entity_redirects (old_aks_id, new_aks_id, reason, updated_by, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for red in &snap.curated.entity_redirects {
                stmt.execute(params![
                    red.old_aks_id,
                    red.new_aks_id,
                    red.reason,
                    red.updated_by,
                    red.created_at,
                ])?;
            }
        }

        {
            let now = Utc::now().to_rfc3339();
            let mut w_stmt = tx.prepare(
                "INSERT INTO works (aks_work_id, payload_json, updated_by, updated_at)
                 VALUES (?1, ?2, NULL, ?3)",
            )?;
            let mut m_stmt = tx.prepare(
                "INSERT OR REPLACE INTO work_members (aks_subject_id, aks_work_id, relation_to_work, updated_at)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for w in &snap.curated.works {
                let json = serde_json::to_string(w)?;
                w_stmt.execute(params![w.id, json, now])?;
                for m in &w.members {
                    m_stmt.execute(params![m.subject_id, w.id, m.relation_to_work, now])?;
                }
            }
        }

        {
            let mut stmt = tx.prepare(
                "INSERT INTO character_work_pins (character_aks_id, work_aks_id, status, updated_by, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for pin in &snap.curated.character_work_pins {
                stmt.execute(params![
                    pin.character_aks_id,
                    pin.work_aks_id,
                    pin.status,
                    pin.updated_by,
                    pin.updated_at,
                ])?;
            }
        }

        {
            let mut stmt = tx.prepare(
                "INSERT INTO live_schedule_overlay (aks_id, payload_json, source, synced_at, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for entry in &snap.schedule_overlay {
                let json = serde_json::to_string(entry)?;
                stmt.execute(params![
                    entry.subject.id,
                    json,
                    entry.source,
                    entry.synced_at,
                    entry.expires_at,
                ])?;
            }
        }

        {
            let mut stmt = tx.prepare(
                "INSERT INTO live_subjects (aks_id, payload_json, has_images, fetched_at, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for row in &snap.live_subjects {
                stmt.execute(params![
                    row.aks_id,
                    row.payload_json,
                    row.has_images,
                    row.fetched_at,
                    row.expires_at,
                ])?;
            }
        }

        {
            let mut stmt = tx.prepare(
                "INSERT INTO live_episodes (aks_subject_id, payload_json, fetched_at, expires_at)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for row in &snap.live_episodes {
                stmt.execute(params![
                    row.aks_subject_id,
                    row.payload_json,
                    row.fetched_at,
                    row.expires_at,
                ])?;
            }
        }

        {
            let mut stmt = tx.prepare(
                "INSERT INTO ingest_history (version, source, status, started_at, completed_at, counts_json, error)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?;
            for rec in snap.ingest_history.iter().rev() {
                let counts_json = rec
                    .counts
                    .as_ref()
                    .and_then(|v| serde_json::to_string(v).ok());
                stmt.execute(params![
                    rec.version,
                    rec.source,
                    rec.status,
                    rec.started_at,
                    rec.completed_at,
                    counts_json,
                    rec.error,
                ])?;
            }
        }

        tx.commit()?;

        Ok(MirrorSyncStats {
            external_refs: snap.curated.external_refs.len(),
            redirects: snap.curated.entity_redirects.len(),
            works: snap.curated.works.len(),
            character_pins: snap.curated.character_work_pins.len(),
            schedule_overlay: snap.schedule_overlay.len(),
            live_subjects: snap.live_subjects.len(),
            live_episodes: snap.live_episodes.len(),
            ingest_history: snap.ingest_history.len(),
            elapsed_ms: 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_sqlite_export_import_roundtrip_and_url_dispatch() {
        let src = SqliteRegistryStore::open_in_memory().unwrap();
        let ext = ExternalRef {
            provider: "tmdb".to_string(),
            entity_type: "tv".to_string(),
            external_id: "95479".to_string(),
            url: build_external_url("tmdb", "tv", "95479"),
            mapping_status: MappingStatus::ManualPinned,
            confidence: 1.0,
            season_number: Some(2),
            episode_offset: Some(24),
            meta: Some(ExternalRefMeta {
                original_name: Some("JUJUTSU KAISEN".to_string()),
                start_year: Some(2020),
            }),
            source: Some("MANUAL_PINNED".to_string()),
        };
        assert!(src
            .upsert_external_ref("aks_subj_1", &ext, false)
            .await
            .unwrap());
        src.add_redirect("aks_subj_old", "aks_subj_1", "merged")
            .await
            .unwrap();
        src.upsert_character_work_pin("aks_char_1", "aks_work_1", "MANUAL_PINNED")
            .await
            .unwrap();

        let bundle = src.export_curated().await.unwrap();
        assert_eq!(bundle.external_refs.len(), 1);
        assert_eq!(bundle.entity_redirects.len(), 1);
        assert_eq!(bundle.character_work_pins.len(), 1);

        let tmp = tempfile::tempdir().unwrap();
        let dispatched = open_registry_store(Some("sqlite://:memory:"), &tmp.path().join("r.db"))
            .await
            .unwrap();
        assert_eq!(dispatched.backend_name(), "sqlite");
        let summary = dispatched.import_curated(&bundle, false).await.unwrap();
        assert_eq!(summary.external_refs_imported, 1);
        assert_eq!(summary.redirects_imported, 1);
        assert_eq!(summary.character_pins_imported, 1);

        let refs = dispatched.get_external_refs("aks_subj_1").await.unwrap();
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].season_number, Some(2));
        assert_eq!(refs[0].episode_offset, Some(24));
        assert_eq!(
            dispatched.resolve_redirect("aks_subj_old").await.unwrap(),
            Some("aks_subj_1".to_string())
        );

        let batch_refs = dispatched
            .get_external_refs_batch(&["aks_subj_1".to_string(), "aks_subj_missing".to_string()])
            .await
            .unwrap();
        assert_eq!(batch_refs.get("aks_subj_1").unwrap().len(), 1);
        assert!(!batch_refs.contains_key("aks_subj_missing"));
        let batch_redir = dispatched
            .resolve_redirects_batch(&["aks_subj_old".to_string(), "aks_subj_1".to_string()])
            .await
            .unwrap();
        assert_eq!(
            batch_redir.get("aks_subj_old").map(String::as_str),
            Some("aks_subj_1")
        );
        assert!(!batch_redir.contains_key("aks_subj_1"));

        let bad = open_registry_store(Some("mysql://invalid"), &tmp.path().join("r.db")).await;
        assert!(bad.is_err());
    }

    #[tokio::test]
    async fn test_schedule_overlay_batch_replaces_stale_rows_and_preserves_on_empty() {
        let store = SqliteRegistryStore::open_in_memory().unwrap();
        let now_str = Utc::now().to_rfc3339();
        let expires_str = (Utc::now() + chrono::Duration::days(7)).to_rfc3339();
        let make_entry = |id: &str, source: &str| ScheduleOverlayEntry {
            subject: SubjectSummary {
                id: id.to_string(),
                work_id: None,
                media_type: "ANIME".to_string(),
                format: "TV".to_string(),
                names: crate::models::LocalizedNames {
                    original: id.to_string(),
                    zh: None,
                    en: None,
                    aliases: Vec::new(),
                },
                air_date: Some("2027-01-01".to_string()),
                total_episodes: Some(12),
                score: None,
                rank: None,
                images: None,
                external_refs: Vec::new(),
                broadcast: None,
            },
            broadcast: BroadcastInfo::default(),
            nsfw: false,
            source: source.to_string(),
            synced_at: now_str.clone(),
            expires_at: expires_str.clone(),
        };

        let stale = make_entry("aks_subj_stale", "CALENDAR");
        let keep = make_entry("aks_subj_keep", "SEARCH_WINDOW");
        assert_eq!(
            store
                .upsert_schedule_overlay_batch(&[stale, keep.clone()])
                .await
                .unwrap(),
            2
        );
        let (rows, _) = store.list_schedule_overlay().await.unwrap();
        assert_eq!(rows.len(), 2);

        // Replacing with only `keep` must prune `aks_subj_stale`.
        assert_eq!(
            store.upsert_schedule_overlay_batch(&[keep]).await.unwrap(),
            1
        );
        let (rows, _) = store.list_schedule_overlay().await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].subject.id, "aks_subj_keep");

        // An empty batch must not wipe existing overlay rows.
        assert_eq!(store.upsert_schedule_overlay_batch(&[]).await.unwrap(), 0);
        let (rows, _) = store.list_schedule_overlay().await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].subject.id, "aks_subj_keep");
    }
}
