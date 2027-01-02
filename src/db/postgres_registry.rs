use std::collections::HashMap;
use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::Utc;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{PgPool, Row};

use crate::db::registry::{
    CachedEntry, ExportedCharacterWorkPin, ExportedExternalRef, ExportedRedirect, ImportSummary,
    LiveEpisodeMirrorRow, LiveSubjectMirrorRow, RegistryExport, RegistryMirrorSnapshot,
    RegistryStore, ScheduleOverlayEntry,
};
use crate::models::{
    build_external_url, Episode, ExternalRef, ExternalRefMeta, IngestRecord, MappingStatus,
    Subject, Work,
};

const POSTGRES_SCHEMA_STATEMENTS: &[&str] = &[
    r#"CREATE TABLE IF NOT EXISTS external_refs (
        aks_id TEXT NOT NULL,
        provider TEXT NOT NULL,
        entity_type TEXT NOT NULL,
        external_id TEXT NOT NULL,
        mapping_status TEXT NOT NULL,
        confidence DOUBLE PRECISION NOT NULL DEFAULT 1.0,
        season_number INTEGER,
        episode_offset INTEGER,
        meta_json TEXT,
        source TEXT NOT NULL,
        updated_by TEXT,
        updated_at TEXT NOT NULL,
        PRIMARY KEY (aks_id, provider, entity_type)
    )"#,
    r#"CREATE INDEX IF NOT EXISTS idx_ext_ref_lookup ON external_refs(provider, external_id)"#,
    r#"CREATE TABLE IF NOT EXISTS entity_redirects (
        old_aks_id TEXT PRIMARY KEY,
        new_aks_id TEXT NOT NULL,
        reason TEXT,
        updated_by TEXT,
        created_at TEXT NOT NULL
    )"#,
    r#"CREATE TABLE IF NOT EXISTS works (
        aks_work_id TEXT PRIMARY KEY,
        payload_json TEXT NOT NULL,
        updated_by TEXT,
        updated_at TEXT NOT NULL
    )"#,
    r#"CREATE TABLE IF NOT EXISTS work_members (
        aks_subject_id TEXT PRIMARY KEY,
        aks_work_id TEXT NOT NULL,
        relation_to_work TEXT NOT NULL,
        updated_at TEXT NOT NULL
    )"#,
    r#"CREATE INDEX IF NOT EXISTS idx_work_members_work ON work_members(aks_work_id)"#,
    r#"CREATE TABLE IF NOT EXISTS live_subjects (
        aks_id TEXT PRIMARY KEY,
        payload_json TEXT NOT NULL,
        has_images INTEGER NOT NULL DEFAULT 0,
        fetched_at TEXT NOT NULL,
        expires_at TEXT NOT NULL
    )"#,
    r#"CREATE TABLE IF NOT EXISTS live_episodes (
        aks_subject_id TEXT PRIMARY KEY,
        payload_json TEXT NOT NULL,
        fetched_at TEXT NOT NULL,
        expires_at TEXT NOT NULL
    )"#,
    r#"CREATE TABLE IF NOT EXISTS negative_cache (
        cache_key TEXT PRIMARY KEY,
        reason TEXT,
        expires_at TEXT NOT NULL
    )"#,
    r#"CREATE TABLE IF NOT EXISTS ingest_history (
        id BIGSERIAL PRIMARY KEY,
        version TEXT NOT NULL,
        source TEXT NOT NULL,
        status TEXT NOT NULL,
        started_at TEXT NOT NULL,
        completed_at TEXT,
        counts_json TEXT,
        error TEXT
    )"#,
    r#"CREATE TABLE IF NOT EXISTS character_work_pins (
        character_aks_id TEXT PRIMARY KEY,
        work_aks_id TEXT NOT NULL,
        status TEXT NOT NULL,
        updated_by TEXT,
        updated_at TEXT NOT NULL
    )"#,
    r#"CREATE TABLE IF NOT EXISTS live_schedule_overlay (
        aks_id TEXT PRIMARY KEY,
        payload_json TEXT NOT NULL,
        source TEXT NOT NULL,
        synced_at TEXT NOT NULL,
        expires_at TEXT NOT NULL
    )"#,
];

pub struct PostgresRegistryStore {
    pool: PgPool,
}

impl PostgresRegistryStore {
    pub async fn connect(database_url: &str) -> Result<Self> {
        let options = PgConnectOptions::from_str(database_url)
            .context("Invalid REGISTRY_DB_URL Postgres connection string")?
            // Required for Neon / PgBouncer transaction-mode connection pooling.
            .statement_cache_capacity(0);

        let pool = PgPoolOptions::new()
            .max_connections(10)
            .acquire_timeout(Duration::from_secs(10))
            .connect_with(options)
            .await
            .context("Failed to connect to Postgres registry database")?;

        let store = Self { pool };
        store.init_schema().await?;
        Ok(store)
    }

    async fn init_schema(&self) -> Result<()> {
        for stmt in POSTGRES_SCHEMA_STATEMENTS {
            sqlx::query(stmt)
                .execute(&self.pool)
                .await
                .with_context(|| format!("Failed to execute Postgres schema statement: {stmt}"))?;
        }
        Ok(())
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }
}

#[async_trait]
impl RegistryStore for PostgresRegistryStore {
    fn backend_name(&self) -> &'static str {
        "postgres"
    }

    async fn health_check(&self) -> Result<bool> {
        let row: (i32,) = sqlx::query_as("SELECT 1").fetch_one(&self.pool).await?;
        Ok(row.0 == 1)
    }

    async fn count_external_refs(&self) -> Result<i64> {
        let row: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM external_refs")
            .fetch_one(&self.pool)
            .await?;
        Ok(row.0)
    }

    async fn resolve_redirect(&self, aks_id: &str) -> Result<Option<String>> {
        let mut current = aks_id.to_string();
        let mut changed = false;
        for _ in 0..8 {
            let next: Option<String> =
                sqlx::query_scalar("SELECT new_aks_id FROM entity_redirects WHERE old_aks_id = $1")
                    .bind(&current)
                    .fetch_optional(&self.pool)
                    .await?;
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
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO entity_redirects (old_aks_id, new_aks_id, reason, created_at)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (old_aks_id) DO UPDATE SET
                new_aks_id = EXCLUDED.new_aks_id,
                reason = EXCLUDED.reason",
        )
        .bind(old_aks_id)
        .bind(new_aks_id)
        .bind(reason)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn get_external_refs(&self, aks_id: &str) -> Result<Vec<ExternalRef>> {
        let rows = sqlx::query(
            "SELECT provider, entity_type, external_id, mapping_status, confidence,
                    season_number, episode_offset, meta_json, source
             FROM external_refs WHERE aks_id = $1 ORDER BY provider ASC, entity_type ASC",
        )
        .bind(aks_id)
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let provider: String = r.get(0);
            let entity_type: String = r.get(1);
            let external_id: String = r.get(2);
            let status_str: String = r.get(3);
            let confidence: f64 = r.get(4);
            let season_number: Option<i32> = r.get(5);
            let episode_offset: Option<i32> = r.get(6);
            let meta_json: Option<String> = r.get(7);
            let source: String = r.get(8);
            let meta: Option<ExternalRefMeta> =
                meta_json.and_then(|s| serde_json::from_str(&s).ok());
            out.push(ExternalRef {
                url: build_external_url(&provider, &entity_type, &external_id),
                provider,
                entity_type,
                external_id,
                mapping_status: MappingStatus::parse_lossy(&status_str),
                confidence,
                season_number: season_number.map(i64::from),
                episode_offset: episode_offset.map(i64::from),
                meta,
                source: Some(source),
            });
        }
        Ok(out)
    }

    async fn find_aks_id_by_external(
        &self,
        provider: &str,
        external_id: &str,
    ) -> Result<Option<String>> {
        let row: Option<String> = sqlx::query_scalar(
            "SELECT aks_id FROM external_refs
             WHERE provider = $1 AND external_id = $2 AND mapping_status != 'REJECTED'
             ORDER BY CASE mapping_status WHEN 'MANUAL_PINNED' THEN 0 WHEN 'AUTO_VERIFIED' THEN 1 ELSE 2 END
             LIMIT 1",
        )
        .bind(provider)
        .bind(external_id)
        .fetch_optional(&self.pool)
        .await?;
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
        let existing: Option<(String, String)> = sqlx::query_as(
            "SELECT mapping_status, external_id FROM external_refs
             WHERE aks_id = $1 AND provider = $2 AND entity_type = $3",
        )
        .bind(aks_id)
        .bind(&r.provider)
        .bind(&r.entity_type)
        .fetch_optional(&self.pool)
        .await?;

        if !force {
            if let Some((existing_status, existing_ext)) = existing {
                let cur = MappingStatus::parse_lossy(&existing_status);
                if cur == MappingStatus::ManualPinned
                    && r.mapping_status != MappingStatus::ManualPinned
                {
                    return Ok(false);
                }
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
        let season_i32 = r.season_number.and_then(|v| i32::try_from(v).ok());
        let offset_i32 = r.episode_offset.and_then(|v| i32::try_from(v).ok());

        sqlx::query(
            "INSERT INTO external_refs (
                aks_id, provider, entity_type, external_id, mapping_status, confidence,
                season_number, episode_offset, meta_json, source, updated_by, updated_at
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
             ON CONFLICT (aks_id, provider, entity_type) DO UPDATE SET
                external_id = EXCLUDED.external_id,
                mapping_status = EXCLUDED.mapping_status,
                confidence = EXCLUDED.confidence,
                season_number = COALESCE(EXCLUDED.season_number, external_refs.season_number),
                episode_offset = COALESCE(EXCLUDED.episode_offset, external_refs.episode_offset),
                meta_json = COALESCE(EXCLUDED.meta_json, external_refs.meta_json),
                source = EXCLUDED.source,
                updated_by = COALESCE(EXCLUDED.updated_by, external_refs.updated_by),
                updated_at = EXCLUDED.updated_at",
        )
        .bind(aks_id)
        .bind(&r.provider)
        .bind(&r.entity_type)
        .bind(&r.external_id)
        .bind(r.mapping_status.as_str())
        .bind(r.confidence)
        .bind(season_i32)
        .bind(offset_i32)
        .bind(meta_json)
        .bind(source)
        .bind(updated_by)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(true)
    }

    async fn get_work(&self, work_id: &str) -> Result<Option<Work>> {
        let json: Option<String> =
            sqlx::query_scalar("SELECT payload_json FROM works WHERE aks_work_id = $1")
                .bind(work_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(json.and_then(|s| serde_json::from_str(&s).ok()))
    }

    async fn get_work_id_for_subject(&self, subject_id: &str) -> Result<Option<String>> {
        let row: Option<String> =
            sqlx::query_scalar("SELECT aks_work_id FROM work_members WHERE aks_subject_id = $1")
                .bind(subject_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row)
    }

    async fn save_work(&self, work: &Work) -> Result<()> {
        self.save_work_as(work, None).await
    }

    async fn save_work_as(&self, work: &Work, updated_by: Option<&str>) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let payload = serde_json::to_string(work)?;
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO works (aks_work_id, payload_json, updated_by, updated_at) VALUES ($1, $2, $3, $4)
             ON CONFLICT (aks_work_id) DO UPDATE SET
                payload_json = EXCLUDED.payload_json,
                updated_by = COALESCE(EXCLUDED.updated_by, works.updated_by),
                updated_at = EXCLUDED.updated_at",
        )
        .bind(&work.id)
        .bind(payload)
        .bind(updated_by)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM work_members WHERE aks_work_id = $1")
            .bind(&work.id)
            .execute(&mut *tx)
            .await?;
        for m in &work.members {
            sqlx::query(
                "INSERT INTO work_members (aks_subject_id, aks_work_id, relation_to_work, updated_at)
                 VALUES ($1, $2, $3, $4)
                 ON CONFLICT (aks_subject_id) DO UPDATE SET
                    aks_work_id = EXCLUDED.aks_work_id,
                    relation_to_work = EXCLUDED.relation_to_work,
                    updated_at = EXCLUDED.updated_at",
            )
            .bind(&m.subject_id)
            .bind(&work.id)
            .bind(&m.relation_to_work)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn get_character_work_pin(&self, character_id: &str) -> Result<Option<(String, String)>> {
        let row: Option<(String, String)> = sqlx::query_as(
            "SELECT work_aks_id, status FROM character_work_pins WHERE character_aks_id = $1",
        )
        .bind(character_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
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
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO character_work_pins (character_aks_id, work_aks_id, status, updated_by, updated_at)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (character_aks_id) DO UPDATE SET
                work_aks_id = EXCLUDED.work_aks_id,
                status = EXCLUDED.status,
                updated_by = COALESCE(EXCLUDED.updated_by, character_work_pins.updated_by),
                updated_at = EXCLUDED.updated_at",
        )
        .bind(character_id)
        .bind(work_id)
        .bind(status)
        .bind(updated_by)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn get_live_subject(&self, aks_id: &str) -> Result<Option<CachedEntry<Subject>>> {
        let row: Option<(String, String, String)> = sqlx::query_as(
            "SELECT payload_json, fetched_at, expires_at FROM live_subjects WHERE aks_id = $1",
        )
        .bind(aks_id)
        .fetch_optional(&self.pool)
        .await?;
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
        let now = Utc::now();
        let expires = now + chrono::Duration::seconds(ttl_secs);
        let payload = serde_json::to_string(subject)?;
        let has_images = i32::from(
            subject
                .images
                .as_ref()
                .and_then(|i| i.large.as_ref().or(i.medium.as_ref()))
                .is_some(),
        );
        sqlx::query(
            "INSERT INTO live_subjects (aks_id, payload_json, has_images, fetched_at, expires_at)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (aks_id) DO UPDATE SET
                payload_json = EXCLUDED.payload_json,
                has_images = EXCLUDED.has_images,
                fetched_at = EXCLUDED.fetched_at,
                expires_at = EXCLUDED.expires_at",
        )
        .bind(&subject.id)
        .bind(payload)
        .bind(has_images)
        .bind(now.to_rfc3339())
        .bind(expires.to_rfc3339())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn get_live_episodes(
        &self,
        subject_id: &str,
    ) -> Result<Option<CachedEntry<Vec<Episode>>>> {
        let row: Option<(String, String, String)> = sqlx::query_as(
            "SELECT payload_json, fetched_at, expires_at FROM live_episodes WHERE aks_subject_id = $1",
        )
        .bind(subject_id)
        .fetch_optional(&self.pool)
        .await?;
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
        let now = Utc::now();
        let expires = now + chrono::Duration::seconds(ttl_secs);
        let payload = serde_json::to_string(episodes)?;
        sqlx::query(
            "INSERT INTO live_episodes (aks_subject_id, payload_json, fetched_at, expires_at)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (aks_subject_id) DO UPDATE SET
                payload_json = EXCLUDED.payload_json,
                fetched_at = EXCLUDED.fetched_at,
                expires_at = EXCLUDED.expires_at",
        )
        .bind(subject_id)
        .bind(payload)
        .bind(now.to_rfc3339())
        .bind(expires.to_rfc3339())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn is_negatively_cached(&self, key: &str) -> Result<bool> {
        let expires: Option<String> =
            sqlx::query_scalar("SELECT expires_at FROM negative_cache WHERE cache_key = $1")
                .bind(key)
                .fetch_optional(&self.pool)
                .await?;
        let Some(exp) = expires else {
            return Ok(false);
        };
        let active = chrono::DateTime::parse_from_rfc3339(&exp)
            .map(|dt| dt.with_timezone(&Utc) > Utc::now())
            .unwrap_or(false);
        Ok(active)
    }

    async fn set_negative_cache(&self, key: &str, reason: &str, ttl_secs: i64) -> Result<()> {
        let expires = (Utc::now() + chrono::Duration::seconds(ttl_secs)).to_rfc3339();
        sqlx::query(
            "INSERT INTO negative_cache (cache_key, reason, expires_at) VALUES ($1, $2, $3)
             ON CONFLICT (cache_key) DO UPDATE SET
                reason = EXCLUDED.reason,
                expires_at = EXCLUDED.expires_at",
        )
        .bind(key)
        .bind(reason)
        .bind(expires)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn record_ingest(&self, record: &IngestRecord) -> Result<()> {
        let counts_json = record
            .counts
            .as_ref()
            .and_then(|v| serde_json::to_string(v).ok());
        sqlx::query(
            "INSERT INTO ingest_history (version, source, status, started_at, completed_at, counts_json, error)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(&record.version)
        .bind(&record.source)
        .bind(&record.status)
        .bind(&record.started_at)
        .bind(&record.completed_at)
        .bind(counts_json)
        .bind(&record.error)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn list_ingest_history(&self, limit: usize) -> Result<Vec<IngestRecord>> {
        let rows = sqlx::query(
            "SELECT version, source, status, started_at, completed_at, counts_json, error
             FROM ingest_history ORDER BY id DESC LIMIT $1",
        )
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let counts_json: Option<String> = r.get(5);
            out.push(IngestRecord {
                version: r.get(0),
                source: r.get(1),
                status: r.get(2),
                started_at: r.get(3),
                completed_at: r.get(4),
                counts: counts_json.and_then(|s| serde_json::from_str(&s).ok()),
                error: r.get(6),
            });
        }
        Ok(out)
    }

    async fn export_curated(&self) -> Result<RegistryExport> {
        let ext_rows = sqlx::query(
            "SELECT aks_id, provider, entity_type, external_id, mapping_status, confidence,
                    season_number, episode_offset, meta_json, source, updated_by, updated_at
             FROM external_refs
             ORDER BY aks_id ASC, provider ASC, entity_type ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        let external_refs = ext_rows
            .into_iter()
            .map(|r| {
                let season_number: Option<i32> = r.get(6);
                let episode_offset: Option<i32> = r.get(7);
                let meta_json: Option<String> = r.get(8);
                ExportedExternalRef {
                    aks_id: r.get(0),
                    provider: r.get(1),
                    entity_type: r.get(2),
                    external_id: r.get(3),
                    mapping_status: r.get(4),
                    confidence: r.get(5),
                    season_number: season_number.map(i64::from),
                    episode_offset: episode_offset.map(i64::from),
                    meta: meta_json.and_then(|s| serde_json::from_str(&s).ok()),
                    source: r.get(9),
                    updated_by: r.get(10),
                    updated_at: r.get(11),
                }
            })
            .collect();

        let redir_rows = sqlx::query(
            "SELECT old_aks_id, new_aks_id, reason, updated_by, created_at
             FROM entity_redirects ORDER BY old_aks_id ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        let entity_redirects = redir_rows
            .into_iter()
            .map(|r| ExportedRedirect {
                old_aks_id: r.get(0),
                new_aks_id: r.get(1),
                reason: r.get(2),
                updated_by: r.get(3),
                created_at: r.get(4),
            })
            .collect();

        let work_rows = sqlx::query("SELECT payload_json FROM works ORDER BY aks_work_id ASC")
            .fetch_all(&self.pool)
            .await?;
        let works = work_rows
            .into_iter()
            .filter_map(|r| {
                let json: String = r.get(0);
                serde_json::from_str::<Work>(&json).ok()
            })
            .collect();

        let pin_rows = sqlx::query(
            "SELECT character_aks_id, work_aks_id, status, updated_by, updated_at
             FROM character_work_pins ORDER BY character_aks_id ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        let character_work_pins = pin_rows
            .into_iter()
            .map(|r| ExportedCharacterWorkPin {
                character_aks_id: r.get(0),
                work_aks_id: r.get(1),
                status: r.get(2),
                updated_by: r.get(3),
                updated_at: r.get(4),
            })
            .collect();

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

    async fn resolve_redirects_batch(&self, aks_ids: &[String]) -> Result<HashMap<String, String>> {
        if aks_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let mut current_map: HashMap<String, String> =
            aks_ids.iter().map(|id| (id.clone(), id.clone())).collect();
        let mut frontier: Vec<String> = aks_ids.to_vec();

        for _ in 0..8 {
            if frontier.is_empty() {
                break;
            }
            let rows: Vec<(String, String)> = sqlx::query_as(
                "SELECT old_aks_id, new_aks_id FROM entity_redirects WHERE old_aks_id = ANY($1)",
            )
            .bind(&frontier)
            .fetch_all(&self.pool)
            .await?;
            if rows.is_empty() {
                break;
            }
            let step: HashMap<String, String> = rows.into_iter().collect();
            let mut next_frontier = Vec::new();
            for cur in current_map.values_mut() {
                if let Some(target) = step.get(cur) {
                    if target != cur {
                        *cur = target.clone();
                        next_frontier.push(target.clone());
                    }
                }
            }
            next_frontier.sort();
            next_frontier.dedup();
            frontier = next_frontier;
        }

        Ok(current_map
            .into_iter()
            .filter(|(orig, final_id)| orig != final_id)
            .collect())
    }

    async fn get_external_refs_batch(
        &self,
        aks_ids: &[String],
    ) -> Result<HashMap<String, Vec<ExternalRef>>> {
        if aks_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows = sqlx::query(
            "SELECT aks_id, provider, entity_type, external_id, mapping_status, confidence,
                    season_number, episode_offset, meta_json, source
             FROM external_refs
             WHERE aks_id = ANY($1)
             ORDER BY aks_id ASC, provider ASC, entity_type ASC",
        )
        .bind(aks_ids)
        .fetch_all(&self.pool)
        .await?;

        let mut out: HashMap<String, Vec<ExternalRef>> = HashMap::new();
        for r in rows {
            let aks_id: String = r.get(0);
            let provider: String = r.get(1);
            let entity_type: String = r.get(2);
            let external_id: String = r.get(3);
            let status_str: String = r.get(4);
            let confidence: f64 = r.get(5);
            let season_number: Option<i32> = r.get(6);
            let episode_offset: Option<i32> = r.get(7);
            let meta_json: Option<String> = r.get(8);
            let source: String = r.get(9);
            let meta: Option<ExternalRefMeta> =
                meta_json.and_then(|s| serde_json::from_str(&s).ok());
            out.entry(aks_id).or_default().push(ExternalRef {
                url: build_external_url(&provider, &entity_type, &external_id),
                provider,
                entity_type,
                external_id,
                mapping_status: MappingStatus::parse_lossy(&status_str),
                confidence,
                season_number: season_number.map(i64::from),
                episode_offset: episode_offset.map(i64::from),
                meta,
                source: Some(source),
            });
        }
        Ok(out)
    }

    async fn get_work_ids_for_subjects_batch(
        &self,
        subject_ids: &[String],
    ) -> Result<HashMap<String, String>> {
        if subject_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT aks_subject_id, aks_work_id FROM work_members WHERE aks_subject_id = ANY($1)",
        )
        .bind(subject_ids)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().collect())
    }

    async fn get_works_batch(&self, work_ids: &[String]) -> Result<HashMap<String, Work>> {
        if work_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT aks_work_id, payload_json FROM works WHERE aks_work_id = ANY($1)",
        )
        .bind(work_ids)
        .fetch_all(&self.pool)
        .await?;
        let mut out = HashMap::new();
        for (wid, json) in rows {
            if let Ok(w) = serde_json::from_str::<Work>(&json) {
                out.insert(wid, w);
            }
        }
        Ok(out)
    }

    async fn get_live_subjects_batch(
        &self,
        aks_ids: &[String],
    ) -> Result<HashMap<String, CachedEntry<Subject>>> {
        if aks_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<(String, String, String, String)> = sqlx::query_as(
            "SELECT aks_id, payload_json, fetched_at, expires_at
             FROM live_subjects WHERE aks_id = ANY($1)",
        )
        .bind(aks_ids)
        .fetch_all(&self.pool)
        .await?;
        let mut out = HashMap::new();
        for (id, json, fetched_at, expires_at) in rows {
            if let Ok(value) = serde_json::from_str::<Subject>(&json) {
                out.insert(
                    id,
                    CachedEntry {
                        value,
                        fetched_at,
                        expires_at,
                    },
                );
            }
        }
        Ok(out)
    }

    async fn get_live_episodes_batch(
        &self,
        subject_ids: &[String],
    ) -> Result<HashMap<String, CachedEntry<Vec<Episode>>>> {
        if subject_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<(String, String, String, String)> = sqlx::query_as(
            "SELECT aks_subject_id, payload_json, fetched_at, expires_at
             FROM live_episodes WHERE aks_subject_id = ANY($1)",
        )
        .bind(subject_ids)
        .fetch_all(&self.pool)
        .await?;
        let mut out = HashMap::new();
        for (id, json, fetched_at, expires_at) in rows {
            if let Ok(value) = serde_json::from_str::<Vec<Episode>>(&json) {
                out.insert(
                    id,
                    CachedEntry {
                        value,
                        fetched_at,
                        expires_at,
                    },
                );
            }
        }
        Ok(out)
    }

    async fn upsert_schedule_overlay_batch(
        &self,
        entries: &[ScheduleOverlayEntry],
    ) -> Result<usize> {
        if entries.is_empty() {
            return Ok(0);
        }
        let mut ids = Vec::with_capacity(entries.len());
        let mut payloads = Vec::with_capacity(entries.len());
        let mut sources = Vec::with_capacity(entries.len());
        let mut synced_ats = Vec::with_capacity(entries.len());
        let mut expires_ats = Vec::with_capacity(entries.len());

        for entry in entries {
            ids.push(entry.subject.id.clone());
            payloads.push(serde_json::to_string(entry)?);
            sources.push(entry.source.clone());
            synced_ats.push(entry.synced_at.clone());
            expires_ats.push(entry.expires_at.clone());
        }

        let mut tx = self.pool.begin().await?;
        // Atomically replace the overlay table so prior-season ghost CALENDAR rows are pruned immediately.
        sqlx::query("DELETE FROM live_schedule_overlay")
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO live_schedule_overlay (aks_id, payload_json, source, synced_at, expires_at)
             SELECT * FROM UNNEST($1::text[], $2::text[], $3::text[], $4::text[], $5::text[])
             ON CONFLICT (aks_id) DO UPDATE SET
                payload_json = EXCLUDED.payload_json,
                source = EXCLUDED.source,
                synced_at = EXCLUDED.synced_at,
                expires_at = EXCLUDED.expires_at",
        )
        .bind(&ids)
        .bind(&payloads)
        .bind(&sources)
        .bind(&synced_ats)
        .bind(&expires_ats)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(entries.len())
    }

    async fn list_schedule_overlay(&self) -> Result<(Vec<ScheduleOverlayEntry>, Option<String>)> {
        let now = Utc::now().to_rfc3339();
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT payload_json, synced_at FROM live_schedule_overlay WHERE expires_at > $1",
        )
        .bind(&now)
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        let mut latest_sync: Option<String> = None;
        for (json, synced_at) in rows {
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
        let now = Utc::now().to_rfc3339();
        let json_opt: Option<String> = sqlx::query_scalar(
            "SELECT payload_json FROM live_schedule_overlay WHERE aks_id = $1 AND expires_at > $2",
        )
        .bind(aks_id)
        .bind(&now)
        .fetch_optional(&self.pool)
        .await?;
        Ok(json_opt.and_then(|j| serde_json::from_str::<ScheduleOverlayEntry>(&j).ok()))
    }

    async fn get_schedule_overlay_batch(
        &self,
        aks_ids: &[String],
    ) -> Result<HashMap<String, ScheduleOverlayEntry>> {
        if aks_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let now = Utc::now().to_rfc3339();
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT aks_id, payload_json
             FROM live_schedule_overlay
             WHERE aks_id = ANY($1) AND expires_at > $2",
        )
        .bind(aks_ids)
        .bind(&now)
        .fetch_all(&self.pool)
        .await?;
        let mut out = HashMap::with_capacity(rows.len());
        for (aks_id, json) in rows {
            if let Ok(entry) = serde_json::from_str::<ScheduleOverlayEntry>(&json) {
                out.insert(aks_id, entry);
            }
        }
        Ok(out)
    }

    async fn get_schedule_overlay_last_sync(&self) -> Result<Option<String>> {
        let val: Option<Option<String>> =
            sqlx::query_scalar("SELECT MAX(synced_at) FROM live_schedule_overlay")
                .fetch_optional(&self.pool)
                .await?;
        Ok(val.flatten())
    }

    async fn export_full_mirror(&self) -> Result<RegistryMirrorSnapshot> {
        let now = Utc::now().to_rfc3339();
        let (curated, overlay_res, ingest_history, live_subj_rows, live_ep_rows) = tokio::try_join!(
            self.export_curated(),
            self.list_schedule_overlay(),
            self.list_ingest_history(50),
            async {
                let rows = sqlx::query(
                    "SELECT aks_id, payload_json, has_images, fetched_at, expires_at
                     FROM live_subjects
                     WHERE expires_at > $1",
                )
                .bind(&now)
                .fetch_all(&self.pool)
                .await?;
                let mut out = Vec::with_capacity(rows.len());
                for r in rows {
                    let has_images: i32 = r.get(2);
                    out.push(LiveSubjectMirrorRow {
                        aks_id: r.get(0),
                        payload_json: r.get(1),
                        has_images: i64::from(has_images),
                        fetched_at: r.get(3),
                        expires_at: r.get(4),
                    });
                }
                Ok::<Vec<LiveSubjectMirrorRow>, anyhow::Error>(out)
            },
            async {
                let rows = sqlx::query(
                    "SELECT aks_subject_id, payload_json, fetched_at, expires_at
                     FROM live_episodes
                     WHERE expires_at > $1",
                )
                .bind(&now)
                .fetch_all(&self.pool)
                .await?;
                let mut out = Vec::with_capacity(rows.len());
                for r in rows {
                    out.push(LiveEpisodeMirrorRow {
                        aks_subject_id: r.get(0),
                        payload_json: r.get(1),
                        fetched_at: r.get(2),
                        expires_at: r.get(3),
                    });
                }
                Ok::<Vec<LiveEpisodeMirrorRow>, anyhow::Error>(out)
            },
        )?;

        Ok(RegistryMirrorSnapshot {
            curated,
            schedule_overlay: overlay_res.0,
            live_subjects: live_subj_rows,
            live_episodes: live_ep_rows,
            ingest_history,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{LocalizedNames, WorkMember};

    #[tokio::test]
    async fn test_postgres_registry_contract() {
        let Ok(url) = std::env::var("TEST_POSTGRES_URL") else {
            eprintln!("Skipping test_postgres_registry_contract (TEST_POSTGRES_URL not set)");
            return;
        };
        let store = PostgresRegistryStore::connect(&url).await.unwrap();
        assert_eq!(store.backend_name(), "postgres");
        assert!(store.health_check().await.unwrap());

        let suffix = uuid::Uuid::new_v4().simple().to_string();
        let subj_id = format!("aks_subj_test_{suffix}");
        let old_id = format!("aks_subj_old_{suffix}");
        let work_id = format!("aks_work_test_{suffix}");
        let char_id = format!("aks_char_test_{suffix}");

        let ext = ExternalRef {
            provider: "tmdb".to_string(),
            entity_type: "tv".to_string(),
            external_id: "95479".to_string(),
            url: build_external_url("tmdb", "tv", "95479"),
            mapping_status: MappingStatus::ManualPinned,
            confidence: 1.0,
            season_number: Some(2),
            episode_offset: Some(24),
            meta: None,
            source: Some("MANUAL_PINNED".to_string()),
        };
        assert!(store
            .upsert_external_ref(&subj_id, &ext, false)
            .await
            .unwrap());

        // Non-manual update must NOT overwrite MANUAL_PINNED.
        let lower = ExternalRef {
            mapping_status: MappingStatus::Candidate,
            external_id: "11111".to_string(),
            ..ext.clone()
        };
        assert!(!store
            .upsert_external_ref(&subj_id, &lower, false)
            .await
            .unwrap());

        let refs = store.get_external_refs(&subj_id).await.unwrap();
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].external_id, "95479");
        assert_eq!(refs[0].season_number, Some(2));

        // Redirects
        store
            .add_redirect(&old_id, &subj_id, "test merge")
            .await
            .unwrap();
        assert_eq!(
            store.resolve_redirect(&old_id).await.unwrap(),
            Some(subj_id.clone())
        );

        // Work save & lookup
        let work = Work {
            id: work_id.clone(),
            names: LocalizedNames {
                original: "Test Work".to_string(),
                zh: None,
                en: None,
                aliases: vec![],
            },
            summary: None,
            first_air_year: Some(2026),
            images: None,
            members: vec![WorkMember {
                subject_id: subj_id.clone(),
                media_type: "ANIME".to_string(),
                format: "TV".to_string(),
                names: LocalizedNames {
                    original: "Test".to_string(),
                    zh: None,
                    en: None,
                    aliases: vec![],
                },
                air_date: None,
                relation_to_work: "ROOT".to_string(),
                external_refs: vec![],
            }],
        };
        store.save_work(&work).await.unwrap();
        assert_eq!(
            store.get_work_id_for_subject(&subj_id).await.unwrap(),
            Some(work_id.clone())
        );
        assert!(store.get_work(&work_id).await.unwrap().is_some());

        // Character pin
        store
            .upsert_character_work_pin(&char_id, &work_id, "MANUAL_PINNED")
            .await
            .unwrap();
        assert_eq!(
            store.get_character_work_pin(&char_id).await.unwrap(),
            Some((work_id.clone(), "MANUAL_PINNED".to_string()))
        );

        // Batch methods (single round-trip per table)
        let batch_redir = store
            .resolve_redirects_batch(std::slice::from_ref(&old_id))
            .await
            .unwrap();
        assert_eq!(batch_redir.get(&old_id), Some(&subj_id));
        let batch_refs = store
            .get_external_refs_batch(std::slice::from_ref(&subj_id))
            .await
            .unwrap();
        assert_eq!(batch_refs.get(&subj_id).unwrap().len(), 1);
        let batch_wids = store
            .get_work_ids_for_subjects_batch(std::slice::from_ref(&subj_id))
            .await
            .unwrap();
        assert_eq!(batch_wids.get(&subj_id), Some(&work_id));
        let batch_works = store
            .get_works_batch(std::slice::from_ref(&work_id))
            .await
            .unwrap();
        assert!(batch_works.contains_key(&work_id));

        // Schedule overlay batch upsert & list
        let ov_id = format!("aks_subj_ov_{suffix}");
        let ov_entry = ScheduleOverlayEntry {
            subject: crate::models::SubjectSummary {
                id: ov_id.clone(),
                work_id: None,
                media_type: "ANIME".to_string(),
                format: "TV".to_string(),
                names: LocalizedNames {
                    original: "Overlay Test".to_string(),
                    zh: None,
                    en: None,
                    aliases: vec![],
                },
                air_date: Some("2026-06-21".to_string()),
                total_episodes: Some(12),
                score: None,
                rank: None,
                images: None,
                external_refs: vec![],
                broadcast: None,
            },
            broadcast: crate::models::BroadcastInfo {
                origin_country: "JP".to_string(),
                air_year: Some(2026),
                premiere_month: Some("2026-06".to_string()),
                debut_season: Some("2026-07".to_string()),
                airing_seasons: vec!["2026-07".to_string()],
                run_type: "SINGLE_COUR".to_string(),
                broadcast_weekday: Some(7),
                season_cutoff_day: 10,
                schedule_tags: vec!["2026-07".to_string(), "SINGLE_COUR".to_string()],
                ..Default::default()
            },
            nsfw: false,
            source: "CALENDAR".to_string(),
            synced_at: Utc::now().to_rfc3339(),
            expires_at: (Utc::now() + chrono::Duration::days(1)).to_rfc3339(),
        };
        assert_eq!(
            store
                .upsert_schedule_overlay_batch(&[ov_entry])
                .await
                .unwrap(),
            1
        );
        let (ov_list, ov_sync) = store.list_schedule_overlay().await.unwrap();
        assert!(ov_sync.is_some());
        assert!(ov_list.iter().any(|e| e.subject.id == ov_id));
        sqlx::query("DELETE FROM live_schedule_overlay WHERE aks_id = $1")
            .bind(&ov_id)
            .execute(store.pool())
            .await
            .unwrap();

        // Clean up synthetic test records
        sqlx::query("DELETE FROM external_refs WHERE aks_id = $1")
            .bind(&subj_id)
            .execute(store.pool())
            .await
            .unwrap();
        sqlx::query("DELETE FROM entity_redirects WHERE old_aks_id = $1")
            .bind(&old_id)
            .execute(store.pool())
            .await
            .unwrap();
        sqlx::query("DELETE FROM work_members WHERE aks_work_id = $1")
            .bind(&work_id)
            .execute(store.pool())
            .await
            .unwrap();
        sqlx::query("DELETE FROM works WHERE aks_work_id = $1")
            .bind(&work_id)
            .execute(store.pool())
            .await
            .unwrap();
        sqlx::query("DELETE FROM character_work_pins WHERE character_aks_id = $1")
            .bind(&char_id)
            .execute(store.pool())
            .await
            .unwrap();
    }
}
