use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::config::{AppConfig, SnapshotSourceMode};
use crate::db::archive::ArchiveDb;
use crate::db::registry::RegistryStore;
use crate::ingest::bangumi::{build_archive_db_with_cutoff, download_latest_bangumi_archive};
use crate::models::IngestRecord;
use crate::search::{TantivySearchIndex, TANTIVY_SCHEMA_VERSION};
use crate::snapshot::r2::{decompress_zstd_verified, R2Client, SnapshotManifest};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivePointer {
    pub version: String,
    pub path: String,
    pub activated_at: String,
}

pub struct SnapshotManager {
    pub config: AppConfig,
    active: Arc<RwLock<Option<Arc<ArchiveDb>>>>,
    search_index: Arc<RwLock<Option<Arc<TantivySearchIndex>>>>,
    registry: Arc<dyn RegistryStore>,
    pub r2: Option<R2Client>,
}

impl SnapshotManager {
    pub fn new(config: AppConfig, registry: Arc<dyn RegistryStore>) -> Result<Self> {
        let r2 = match &config.r2 {
            Some(c) => Some(R2Client::new(c.clone())?),
            None => None,
        };
        Ok(Self {
            config,
            active: Arc::new(RwLock::new(None)),
            search_index: Arc::new(RwLock::new(None)),
            registry,
            r2,
        })
    }

    pub async fn initialize(&self) -> Result<()> {
        std::fs::create_dir_all(self.config.snapshots_dir())?;
        std::fs::create_dir_all(self.config.staging_dir())?;
        std::fs::create_dir_all(self.config.imports_dir())?;

        // Load existing active pointer if present.
        if let Some(pointer) = self.read_active_pointer() {
            let db_path = PathBuf::from(&pointer.path);
            if db_path.is_file() {
                match ArchiveDb::open_readonly(&db_path) {
                    Ok(db) => {
                        let ver = db.version.clone();
                        let path = db.path.clone();
                        tracing::info!(version = %ver, subjects = db.counts.subjects, "Loaded active archive snapshot");
                        *self.active.write().await = Some(Arc::new(db));
                        self.load_or_build_search_index(path, ver).await;
                    }
                    Err(err) => tracing::warn!(
                        "Failed to open active snapshot {}: {err}",
                        db_path.display()
                    ),
                }
            }
        }

        // On startup, sync from R2 if configured and no snapshot loaded yet.
        if self.config.snapshot_source == SnapshotSourceMode::R2
            && self.active.read().await.is_none()
        {
            if let Err(err) = self.sync_from_r2().await {
                tracing::warn!("Initial R2 snapshot sync failed: {err}");
            }
        }
        Ok(())
    }

    pub async fn current(&self) -> Option<Arc<ArchiveDb>> {
        self.active.read().await.clone()
    }

    pub async fn search_index(&self) -> Option<Arc<TantivySearchIndex>> {
        self.search_index.read().await.clone()
    }

    /// Synchronously open an existing Tantivy index if already cached on disk (<10ms),
    /// otherwise build it in a background blocking thread and hot-swap atomically once ready.
    async fn load_or_build_search_index(&self, db_path: PathBuf, version: String) {
        let Some(parent) = db_path.parent() else {
            return;
        };
        let index_dir = parent.join(TANTIVY_SCHEMA_VERSION);
        let ready_marker = index_dir.join(".ready");
        if ready_marker.is_file() {
            if let Ok(ver) = std::fs::read_to_string(&ready_marker) {
                if ver.trim() == TANTIVY_SCHEMA_VERSION {
                    match TantivySearchIndex::open_existing(&index_dir) {
                        Ok(idx) => {
                            tracing::info!(version = %version, dir = %index_dir.display(), "Loaded cached Tantivy search index");
                            *self.search_index.write().await = Some(Arc::new(idx));
                            return;
                        }
                        Err(err) => {
                            tracing::warn!(version = %version, "Cached Tantivy index failed to open, rebuilding: {err}");
                        }
                    }
                }
            }
        }

        // Clear stale search index from a previous snapshot version while building in background
        *self.search_index.write().await = None;
        let active_ref = self.active.clone();
        let search_ref = self.search_index.clone();
        tokio::spawn(async move {
            let db_for_build = db_path.clone();
            let dir_for_build = index_dir.clone();
            let built = tokio::task::spawn_blocking(move || {
                TantivySearchIndex::open_or_build(&db_for_build, &dir_for_build)
            })
            .await;

            match built {
                Ok(Ok(idx)) => {
                    let still_active = active_ref
                        .read()
                        .await
                        .as_ref()
                        .map(|a| a.version == version)
                        .unwrap_or(false);
                    if still_active {
                        *search_ref.write().await = Some(Arc::new(idx));
                        tracing::info!(version = %version, "Activated embedded Tantivy search index");
                    }
                }
                Ok(Err(err)) => {
                    tracing::error!(version = %version, "Failed to build Tantivy search index (falling back to SQLite): {err}");
                }
                Err(err) => {
                    tracing::error!(version = %version, "Tantivy build task panicked: {err}");
                }
            }
        });
    }

    /// Synchronously ensure the Tantivy index is built and loaded for the active snapshot (used in tests/CLI).
    pub async fn ensure_search_index_ready(&self) -> Result<()> {
        if self.search_index.read().await.is_some() {
            return Ok(());
        }
        let Some(arc) = self.current().await else {
            return Ok(());
        };
        let Some(parent) = arc.path.parent() else {
            return Ok(());
        };
        let db_path = arc.path.clone();
        let index_dir = parent.join(TANTIVY_SCHEMA_VERSION);
        let idx = tokio::task::spawn_blocking(move || {
            TantivySearchIndex::open_or_build(&db_path, &index_dir)
        })
        .await??;
        *self.search_index.write().await = Some(Arc::new(idx));
        Ok(())
    }

    pub async fn active_version(&self) -> Option<String> {
        self.active
            .read()
            .await
            .as_ref()
            .map(|db| db.version.clone())
    }

    pub fn read_active_pointer(&self) -> Option<ActivePointer> {
        let data = std::fs::read_to_string(self.config.active_file()).ok()?;
        serde_json::from_str(&data).ok()
    }

    fn write_active_pointer_atomic(&self, version: &str, db_path: &Path) -> Result<()> {
        let pointer = ActivePointer {
            version: version.to_string(),
            path: db_path.to_string_lossy().to_string(),
            activated_at: Utc::now().to_rfc3339(),
        };
        let tmp = self
            .config
            .data_root
            .join(format!("active.json.tmp-{}", uuid::Uuid::new_v4()));
        std::fs::write(&tmp, serde_json::to_vec_pretty(&pointer)?)?;
        std::fs::rename(&tmp, self.config.active_file())?;
        Ok(())
    }

    pub async fn activate_staged_db(
        &self,
        version: &str,
        staged_db: &Path,
    ) -> Result<Arc<ArchiveDb>> {
        let counts = ArchiveDb::smoke_test(staged_db)?;
        let version_dir = self.config.snapshots_dir().join(version);
        std::fs::create_dir_all(&version_dir)?;
        let final_path = version_dir.join("archive.db");
        std::fs::rename(staged_db, &final_path)?;
        let db = Arc::new(ArchiveDb::open_readonly(&final_path)?);
        self.write_active_pointer_atomic(version, &final_path)?;
        *self.active.write().await = Some(db.clone());
        self.load_or_build_search_index(final_path, version.to_string())
            .await;
        tracing::info!(
            version,
            subjects = counts.subjects,
            episodes = counts.episodes,
            "Activated snapshot"
        );
        Ok(db)
    }

    pub async fn build_and_activate_local(
        &self,
        input_dir: &Path,
        version: &str,
        mappings_json: Option<&Path>,
        upload_r2: bool,
    ) -> Result<(Arc<ArchiveDb>, Option<SnapshotManifest>)> {
        let started_at = Utc::now().to_rfc3339();
        let staged = self
            .config
            .staging_dir()
            .join(format!("{version}-{}.db", uuid::Uuid::new_v4()));
        match build_archive_db_with_cutoff(
            input_dir,
            &staged,
            version,
            mappings_json,
            self.config.season_cutoff_day,
        ) {
            Ok(counts) => {
                let db = self.activate_staged_db(version, &staged).await?;
                let manifest = if upload_r2 {
                    let r2 = self.r2.as_ref().context("R2 is not configured")?;
                    let zst_path = self.config.staging_dir().join(format!("{version}.db.zst"));
                    let m = r2.upload_snapshot(version, &db.path, &zst_path).await?;
                    let _ = std::fs::remove_file(&zst_path);
                    Some(m)
                } else {
                    None
                };
                let _ = self
                    .registry
                    .record_ingest(&IngestRecord {
                        version: version.to_string(),
                        source: if upload_r2 { "local+r2" } else { "local" }.to_string(),
                        status: "ACTIVE".to_string(),
                        started_at,
                        completed_at: Some(Utc::now().to_rfc3339()),
                        counts: Some(serde_json::json!({
                            "subjects": counts.subjects,
                            "episodes": counts.episodes,
                            "persons": counts.persons,
                            "characters": counts.characters,
                            "communityMappings": counts.community_mappings
                        })),
                        error: None,
                    })
                    .await;
                Ok((db, manifest))
            }
            Err(err) => {
                let _ = std::fs::remove_file(&staged);
                let _ = self
                    .registry
                    .record_ingest(&IngestRecord {
                        version: version.to_string(),
                        source: "local".to_string(),
                        status: "FAILED".to_string(),
                        started_at,
                        completed_at: Some(Utc::now().to_rfc3339()),
                        counts: None,
                        error: Some(err.to_string()),
                    })
                    .await;
                Err(err)
            }
        }
    }

    pub async fn fetch_bangumi_and_activate(
        &self,
        upload_r2: bool,
    ) -> Result<(Arc<ArchiveDb>, Option<SnapshotManifest>)> {
        let dl_dir = self.config.staging_dir().join("downloads");
        let (version, extract_dir, mappings_opt) = download_latest_bangumi_archive(
            &self.config.bangumi_archive_release_url,
            &self.config.fribb_anime_lists_url,
            &dl_dir,
        )
        .await?;
        let res = self
            .build_and_activate_local(&extract_dir, &version, mappings_opt.as_deref(), upload_r2)
            .await;
        let _ = std::fs::remove_dir_all(&extract_dir);
        res
    }

    pub async fn sync_from_r2(&self) -> Result<Option<String>> {
        let r2 = self.r2.as_ref().context("R2 is not configured")?;
        let manifest = r2.fetch_manifest().await?;
        if self.active_version().await.as_deref() == Some(manifest.version.as_str()) {
            return Ok(None);
        }
        let started_at = Utc::now().to_rfc3339();
        let zst_path = self
            .config
            .staging_dir()
            .join(format!("r2-{}.db.zst", manifest.version));
        let staged_db = self
            .config
            .staging_dir()
            .join(format!("r2-{}.db", manifest.version));
        let bytes = r2.get_bytes(&manifest.object_key).await?;
        std::fs::write(&zst_path, &bytes)?;
        let res = (|| -> Result<()> {
            decompress_zstd_verified(&zst_path, &staged_db, &manifest.sha256)?;
            Ok(())
        })();
        let _ = std::fs::remove_file(&zst_path);
        match res {
            Ok(()) => {
                let db = self
                    .activate_staged_db(&manifest.version, &staged_db)
                    .await?;
                let _ = self
                    .registry
                    .record_ingest(&IngestRecord {
                        version: manifest.version.clone(),
                        source: "r2".to_string(),
                        status: "ACTIVE".to_string(),
                        started_at,
                        completed_at: Some(Utc::now().to_rfc3339()),
                        counts: Some(serde_json::json!({
                            "subjects": db.counts.subjects,
                            "episodes": db.counts.episodes,
                            "persons": db.counts.persons,
                            "characters": db.counts.characters
                        })),
                        error: None,
                    })
                    .await;
                Ok(Some(manifest.version))
            }
            Err(err) => {
                let _ = std::fs::remove_file(&staged_db);
                let _ = self
                    .registry
                    .record_ingest(&IngestRecord {
                        version: manifest.version.clone(),
                        source: "r2".to_string(),
                        status: "FAILED".to_string(),
                        started_at,
                        completed_at: Some(Utc::now().to_rfc3339()),
                        counts: None,
                        error: Some(err.to_string()),
                    })
                    .await;
                Err(err)
            }
        }
    }

    /// Scan drop-folder `imports/<version>/READY` for local builds.
    pub async fn scan_drop_folder(&self) -> Result<Option<String>> {
        let imports = self.config.imports_dir();
        if !imports.is_dir() {
            return Ok(None);
        }
        let mut versions: Vec<PathBuf> = std::fs::read_dir(&imports)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir() && p.join("READY").is_file())
            .collect();
        versions.sort();
        for dir in versions {
            let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if self.active_version().await.as_deref() == Some(name) {
                continue;
            }
            let mappings = dir.join("anime-list-full.json");
            let mappings_opt = mappings.is_file().then_some(mappings.as_path());
            let (db, _) = self
                .build_and_activate_local(&dir, name, mappings_opt, false)
                .await?;
            return Ok(Some(db.version.clone()));
        }
        Ok(None)
    }
}
