use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;

use crate::db::registry::{
    CachedEntry, ImportSummary, MirrorSyncStats, RegistryExport, RegistryStore,
    ScheduleOverlayEntry, SqliteRegistryStore,
};
use crate::models::{Episode, ExternalRef, IngestRecord, Subject, Work};

/// Local SQLite read-replica + Write-Through wrapper around a remote primary `RegistryStore` (Neon Postgres).
///
/// - **Reads (99.9% of traffic)**: Served exclusively from local SQLite WAL (`< 0.3ms`), eliminating
///   cross-region Postgres RTTs and Neon scale-to-zero wake-up stalls.
/// - **Curated writes** (`external_refs`, `entity_redirects`, `works`, `character_work_pins`, `import_curated`):
///   Write-Through — written to remote primary first for durability, then immediately mirrored to local SQLite
///   for instant read-your-writes consistency.
/// - **Ephemeral/cache writes** (`live_subjects`, `live_episodes`, `negative_cache`, `live_schedule_overlay`,
///   `ingest_history`): Written to local SQLite immediately and persisted to remote primary asynchronously
///   via `tokio::spawn` so user requests never block on remote Postgres.
/// - **Periodic & on-demand sync**: `sync_from_primary()` pulls a complete snapshot from primary into local
///   SQLite inside a single atomic transaction (startup + background interval + `POST /v1/admin/registry/sync`).
pub struct MirroredRegistryStore {
    primary: Arc<dyn RegistryStore>,
    local: Arc<SqliteRegistryStore>,
}

impl MirroredRegistryStore {
    pub fn new(primary: Arc<dyn RegistryStore>, local: Arc<SqliteRegistryStore>) -> Self {
        Self { primary, local }
    }

    pub async fn sync_from_primary(&self) -> Result<MirrorSyncStats> {
        let started = std::time::Instant::now();
        let snap = self.primary.export_full_mirror().await?;
        let stats = self.local.replace_mirror_snapshot(&snap)?;
        let elapsed_ms = started.elapsed().as_millis() as u64;
        tracing::info!(
            external_refs = stats.external_refs,
            works = stats.works,
            redirects = stats.redirects,
            character_pins = stats.character_pins,
            schedule_overlay = stats.schedule_overlay,
            live_subjects = stats.live_subjects,
            live_episodes = stats.live_episodes,
            elapsed_ms,
            "Synced remote registry into local SQLite mirror"
        );
        Ok(MirrorSyncStats {
            elapsed_ms,
            ..stats
        })
    }
}

#[async_trait]
impl RegistryStore for MirroredRegistryStore {
    fn backend_name(&self) -> &'static str {
        "postgres+sqlite-mirror"
    }

    async fn health_check(&self) -> Result<bool> {
        // Keep /ready fast and avoid waking Neon on health probes.
        self.local.health_check().await
    }

    async fn sync_mirror(&self) -> Result<Option<MirrorSyncStats>> {
        Ok(Some(self.sync_from_primary().await?))
    }

    // --- Pure Local SQLite Read Path (<0.3ms, zero Neon RTT) ---

    async fn count_external_refs(&self) -> Result<i64> {
        self.local.count_external_refs().await
    }

    async fn resolve_redirect(&self, aks_id: &str) -> Result<Option<String>> {
        self.local.resolve_redirect(aks_id).await
    }

    async fn resolve_redirects_batch(&self, aks_ids: &[String]) -> Result<HashMap<String, String>> {
        self.local.resolve_redirects_batch(aks_ids).await
    }

    async fn get_external_refs(&self, aks_id: &str) -> Result<Vec<ExternalRef>> {
        self.local.get_external_refs(aks_id).await
    }

    async fn get_external_refs_batch(
        &self,
        aks_ids: &[String],
    ) -> Result<HashMap<String, Vec<ExternalRef>>> {
        self.local.get_external_refs_batch(aks_ids).await
    }

    async fn find_aks_id_by_external(
        &self,
        provider: &str,
        external_id: &str,
    ) -> Result<Option<String>> {
        self.local
            .find_aks_id_by_external(provider, external_id)
            .await
    }

    async fn get_work(&self, work_id: &str) -> Result<Option<Work>> {
        self.local.get_work(work_id).await
    }

    async fn get_works_batch(&self, work_ids: &[String]) -> Result<HashMap<String, Work>> {
        self.local.get_works_batch(work_ids).await
    }

    async fn get_work_id_for_subject(&self, subject_id: &str) -> Result<Option<String>> {
        self.local.get_work_id_for_subject(subject_id).await
    }

    async fn get_work_ids_for_subjects_batch(
        &self,
        subject_ids: &[String],
    ) -> Result<HashMap<String, String>> {
        self.local
            .get_work_ids_for_subjects_batch(subject_ids)
            .await
    }

    async fn get_character_work_pin(&self, character_id: &str) -> Result<Option<(String, String)>> {
        self.local.get_character_work_pin(character_id).await
    }

    async fn get_live_subject(&self, aks_id: &str) -> Result<Option<CachedEntry<Subject>>> {
        self.local.get_live_subject(aks_id).await
    }

    async fn get_live_subjects_batch(
        &self,
        aks_ids: &[String],
    ) -> Result<HashMap<String, CachedEntry<Subject>>> {
        self.local.get_live_subjects_batch(aks_ids).await
    }

    async fn get_live_episodes(
        &self,
        subject_id: &str,
    ) -> Result<Option<CachedEntry<Vec<Episode>>>> {
        self.local.get_live_episodes(subject_id).await
    }

    async fn get_live_episodes_batch(
        &self,
        subject_ids: &[String],
    ) -> Result<HashMap<String, CachedEntry<Vec<Episode>>>> {
        self.local.get_live_episodes_batch(subject_ids).await
    }

    async fn is_negatively_cached(&self, key: &str) -> Result<bool> {
        self.local.is_negatively_cached(key).await
    }

    async fn list_ingest_history(&self, limit: usize) -> Result<Vec<IngestRecord>> {
        self.local.list_ingest_history(limit).await
    }

    async fn export_curated(&self) -> Result<RegistryExport> {
        self.local.export_curated().await
    }

    async fn list_schedule_overlay(&self) -> Result<(Vec<ScheduleOverlayEntry>, Option<String>)> {
        self.local.list_schedule_overlay().await
    }

    async fn get_schedule_overlay(&self, aks_id: &str) -> Result<Option<ScheduleOverlayEntry>> {
        self.local.get_schedule_overlay(aks_id).await
    }

    async fn get_schedule_overlay_batch(
        &self,
        aks_ids: &[String],
    ) -> Result<HashMap<String, ScheduleOverlayEntry>> {
        self.local.get_schedule_overlay_batch(aks_ids).await
    }

    async fn get_schedule_overlay_last_sync(&self) -> Result<Option<String>> {
        self.local.get_schedule_overlay_last_sync().await
    }

    // --- Synchronous Write-Through for Authoritative Curated State ---

    async fn add_redirect(&self, old_aks_id: &str, new_aks_id: &str, reason: &str) -> Result<()> {
        self.primary
            .add_redirect(old_aks_id, new_aks_id, reason)
            .await?;
        self.local
            .add_redirect(old_aks_id, new_aks_id, reason)
            .await
    }

    async fn upsert_external_ref(
        &self,
        aks_id: &str,
        r: &ExternalRef,
        force: bool,
    ) -> Result<bool> {
        let applied = self.primary.upsert_external_ref(aks_id, r, force).await?;
        if applied {
            let _ = self.local.upsert_external_ref(aks_id, r, true).await;
        }
        Ok(applied)
    }

    async fn upsert_external_ref_as(
        &self,
        aks_id: &str,
        r: &ExternalRef,
        force: bool,
        updated_by: Option<&str>,
    ) -> Result<bool> {
        let applied = self
            .primary
            .upsert_external_ref_as(aks_id, r, force, updated_by)
            .await?;
        if applied {
            let _ = self
                .local
                .upsert_external_ref_as(aks_id, r, true, updated_by)
                .await;
        }
        Ok(applied)
    }

    async fn save_work(&self, work: &Work) -> Result<()> {
        self.primary.save_work(work).await?;
        self.local.save_work(work).await
    }

    async fn save_work_as(&self, work: &Work, updated_by: Option<&str>) -> Result<()> {
        self.primary.save_work_as(work, updated_by).await?;
        self.local.save_work_as(work, updated_by).await
    }

    async fn upsert_character_work_pin(
        &self,
        character_id: &str,
        work_id: &str,
        status: &str,
    ) -> Result<()> {
        self.primary
            .upsert_character_work_pin(character_id, work_id, status)
            .await?;
        self.local
            .upsert_character_work_pin(character_id, work_id, status)
            .await
    }

    async fn upsert_character_work_pin_as(
        &self,
        character_id: &str,
        work_id: &str,
        status: &str,
        updated_by: Option<&str>,
    ) -> Result<()> {
        self.primary
            .upsert_character_work_pin_as(character_id, work_id, status, updated_by)
            .await?;
        self.local
            .upsert_character_work_pin_as(character_id, work_id, status, updated_by)
            .await
    }

    async fn import_curated(&self, bundle: &RegistryExport, force: bool) -> Result<ImportSummary> {
        let summary = self.primary.import_curated(bundle, force).await?;
        let _ = self.local.import_curated(bundle, force).await;
        Ok(summary)
    }

    // --- Local-First + Non-Blocking Async Primary Writes for Ephemeral/Operational Tables ---

    async fn put_live_subject(&self, subject: &Subject, ttl_secs: i64) -> Result<()> {
        self.local.put_live_subject(subject, ttl_secs).await?;
        let primary = self.primary.clone();
        let subj = subject.clone();
        tokio::spawn(async move {
            if let Err(err) = primary.put_live_subject(&subj, ttl_secs).await {
                tracing::warn!("Async mirror put_live_subject to primary failed: {err}");
            }
        });
        Ok(())
    }

    async fn put_live_episodes(
        &self,
        subject_id: &str,
        episodes: &[Episode],
        ttl_secs: i64,
    ) -> Result<()> {
        self.local
            .put_live_episodes(subject_id, episodes, ttl_secs)
            .await?;
        let primary = self.primary.clone();
        let sid = subject_id.to_string();
        let eps = episodes.to_vec();
        tokio::spawn(async move {
            if let Err(err) = primary.put_live_episodes(&sid, &eps, ttl_secs).await {
                tracing::warn!("Async mirror put_live_episodes to primary failed: {err}");
            }
        });
        Ok(())
    }

    async fn set_negative_cache(&self, key: &str, reason: &str, ttl_secs: i64) -> Result<()> {
        self.local.set_negative_cache(key, reason, ttl_secs).await?;
        let primary = self.primary.clone();
        let k = key.to_string();
        let r = reason.to_string();
        tokio::spawn(async move {
            if let Err(err) = primary.set_negative_cache(&k, &r, ttl_secs).await {
                tracing::warn!("Async mirror set_negative_cache to primary failed: {err}");
            }
        });
        Ok(())
    }

    async fn record_ingest(&self, record: &IngestRecord) -> Result<()> {
        self.local.record_ingest(record).await?;
        let primary = self.primary.clone();
        let rec = record.clone();
        tokio::spawn(async move {
            if let Err(err) = primary.record_ingest(&rec).await {
                tracing::warn!("Async mirror record_ingest to primary failed: {err}");
            }
        });
        Ok(())
    }

    async fn upsert_schedule_overlay_batch(
        &self,
        entries: &[ScheduleOverlayEntry],
    ) -> Result<usize> {
        let count = self.local.upsert_schedule_overlay_batch(entries).await?;
        let primary = self.primary.clone();
        let batch = entries.to_vec();
        tokio::spawn(async move {
            if let Err(err) = primary.upsert_schedule_overlay_batch(&batch).await {
                tracing::warn!("Async mirror upsert_schedule_overlay_batch failed: {err}");
            }
        });
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{build_external_url, MappingStatus};

    #[tokio::test]
    async fn test_mirrored_registry_sync_and_write_through() {
        let primary = Arc::new(SqliteRegistryStore::open_in_memory().unwrap());
        let local = Arc::new(SqliteRegistryStore::open_in_memory().unwrap());

        // Seed primary with a curated mapping (simulating Neon Postgres)
        let ext = ExternalRef {
            provider: "tmdb".to_string(),
            entity_type: "tv".to_string(),
            external_id: "203737".to_string(),
            url: build_external_url("tmdb", "tv", "203737"),
            mapping_status: MappingStatus::ManualPinned,
            confidence: 1.0,
            season_number: Some(1),
            episode_offset: Some(12),
            meta: None,
            source: Some("MANUAL_PINNED".to_string()),
        };
        primary
            .upsert_external_ref("aks_subj_seed", &ext, false)
            .await
            .unwrap();

        let mirror = MirroredRegistryStore::new(primary.clone(), local.clone());
        // Local starts empty until sync_from_primary runs
        assert!(mirror
            .get_external_refs("aks_subj_seed")
            .await
            .unwrap()
            .is_empty());

        let stats = mirror.sync_from_primary().await.unwrap();
        assert_eq!(stats.external_refs, 1);

        // Reads hit local mirror immediately
        let mirrored_refs = mirror.get_external_refs("aks_subj_seed").await.unwrap();
        assert_eq!(mirrored_refs.len(), 1);
        assert_eq!(mirrored_refs[0].episode_offset, Some(12));

        // Write-through writes to BOTH primary and local mirror
        let ext2 = ExternalRef {
            provider: "mikanani".to_string(),
            entity_type: "subject".to_string(),
            external_id: "3456".to_string(),
            url: build_external_url("mikanani", "subject", "3456"),
            mapping_status: MappingStatus::ManualPinned,
            confidence: 1.0,
            season_number: None,
            episode_offset: None,
            meta: None,
            source: Some("MANUAL_PINNED".to_string()),
        };
        assert!(mirror
            .upsert_external_ref("aks_subj_new", &ext2, false)
            .await
            .unwrap());
        assert_eq!(
            primary
                .get_external_refs("aks_subj_new")
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            local.get_external_refs("aks_subj_new").await.unwrap().len(),
            1
        );
    }
}
