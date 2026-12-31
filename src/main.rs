use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

use anime_knowledge_service::api::build_router;
use anime_knowledge_service::config::{AppConfig, SnapshotSourceMode};
use anime_knowledge_service::db::registry::{
    open_registry_store, open_registry_store_with_mirror, ExportedExternalRef, RegistryExport,
};
use anime_knowledge_service::mcp::run_stdio_mcp;
use anime_knowledge_service::models::BatchSubjectsResponse;
use anime_knowledge_service::service::AksService;
use anime_knowledge_service::snapshot::manager::SnapshotManager;

#[derive(Parser)]
#[command(
    name = "aks",
    about = "Anime Knowledge Service (standalone Rust binary)"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Start the HTTP REST API server (includes /openapi.json and read-only /mcp).
    Serve,
    /// Start the read-only stdio JSON-RPC 2.0 MCP server.
    Mcp,
    /// Ingestion and snapshot distribution commands.
    Ingest {
        #[command(subcommand)]
        action: IngestCommands,
    },
    /// Registry export / import commands (SQLite <-> Postgres).
    Registry {
        #[command(subcommand)]
        action: RegistryCommands,
    },
    /// Broadcast schedule live overlay commands.
    Schedule {
        #[command(subcommand)]
        action: ScheduleCommands,
    },
    /// Verify configuration, storage, and active snapshot health.
    Doctor,
}

#[derive(Subcommand)]
enum ScheduleCommands {
    /// Sync current & upcoming season anime from Bangumi calendar/search into registry overlay.
    Sync {
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand)]
enum IngestCommands {
    /// Build an archive.db snapshot from a local Bangumi Archive directory.
    Build {
        #[arg(long)]
        input: PathBuf,
        #[arg(long)]
        version: Option<String>,
        #[arg(long)]
        mappings: Option<PathBuf>,
        #[arg(long)]
        upload_r2: bool,
    },
    /// Download latest bangumi/Archive release + Fribb anime-lists and activate snapshot.
    FetchBangumi {
        #[arg(long)]
        upload_r2: bool,
    },
    /// Pull latest snapshot manifest from Cloudflare R2 and atomically activate.
    SyncR2,
}

#[derive(Subcommand)]
enum RegistryCommands {
    /// Export curated registry entries (external_refs, redirects, works, character pins) to JSON.
    Export {
        #[arg(long)]
        output: PathBuf,
        /// Optional source REGISTRY_DB_URL (defaults to env REGISTRY_DB_URL or local SQLite).
        #[arg(long)]
        from: Option<String>,
    },
    /// Import curated registry entries JSON into SQLite or Postgres.
    Import {
        #[arg(long)]
        input: PathBuf,
        /// Optional target REGISTRY_DB_URL (defaults to env REGISTRY_DB_URL or local SQLite).
        #[arg(long)]
        to: Option<String>,
        /// Force overwrite even when target has higher-precedence mapping status.
        #[arg(long)]
        force: bool,
    },
    /// Export MANUAL_PINNED external_refs from a running AKS instance over HTTP.
    ExportHttp {
        #[arg(long)]
        base_url: String,
        #[arg(long)]
        token: Option<String>,
        /// Text file with one aks_subj_* ID per line (or JSON string array).
        #[arg(long)]
        ids_file: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
}

async fn bootstrap(config: AppConfig) -> Result<Arc<AksService>> {
    std::fs::create_dir_all(&config.data_root)?;
    let mirror_path = config
        .registry_mirror_enabled
        .then(|| config.registry_mirror_db_path());
    let registry = open_registry_store_with_mirror(
        config.registry_db_url.as_deref(),
        &config.registry_db_path(),
        mirror_path.as_deref(),
    )
    .await?;
    let snapshots = Arc::new(SnapshotManager::new(config.clone(), registry.clone())?);
    snapshots.initialize().await?;
    Ok(Arc::new(AksService::new(config, snapshots, registry)))
}

fn load_ids_file(path: &PathBuf) -> Result<Vec<String>> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read ids file {}", path.display()))?;
    let trimmed = raw.trim();
    let parsed: Vec<String> = if trimmed.starts_with('[') {
        serde_json::from_str(trimmed).context("Invalid JSON array in ids file")?
    } else {
        trimmed
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(ToOwned::to_owned)
            .collect()
    };
    let mut seen = HashSet::new();
    Ok(parsed
        .into_iter()
        .filter(|id| seen.insert(id.clone()))
        .collect())
}

async fn export_http_registry(
    base_url: &str,
    token: Option<&str>,
    ids_file: &PathBuf,
    output: &PathBuf,
) -> Result<()> {
    let ids = load_ids_file(ids_file)?;
    let root = base_url.trim_end_matches('/');
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()?;
    let now = chrono::Utc::now().to_rfc3339();
    let mut external_refs = Vec::new();
    let mut missing_total = 0usize;

    for chunk in ids.chunks(200) {
        let mut req = client
            .post(format!("{root}/v1/subjects/batch"))
            .json(&serde_json::json!({
                "ids": chunk,
                "include": [],
                "refresh": "snapshot"
            }));
        if let Some(tok) = token.filter(|t| !t.trim().is_empty()) {
            req = req.bearer_auth(tok.trim());
        }
        let resp = req
            .send()
            .await
            .context("Failed calling AKS /v1/subjects/batch")?
            .error_for_status()
            .context("AKS /v1/subjects/batch returned error status")?;
        let env: serde_json::Value = resp.json().await?;
        let batch: BatchSubjectsResponse = serde_json::from_value(
            env.get("data")
                .cloned()
                .context("Missing data envelope from /v1/subjects/batch")?,
        )?;
        missing_total += batch.missing.len();

        for (aks_id, subj) in batch.items {
            for r in subj.external_refs {
                if r.mapping_status == anime_knowledge_service::models::MappingStatus::ManualPinned
                {
                    external_refs.push(ExportedExternalRef {
                        aks_id: aks_id.clone(),
                        provider: r.provider,
                        entity_type: r.entity_type,
                        external_id: r.external_id,
                        mapping_status: r.mapping_status.as_str().to_string(),
                        confidence: r.confidence,
                        season_number: r.season_number,
                        episode_offset: r.episode_offset,
                        meta: r.meta,
                        source: r.source.unwrap_or_else(|| "MANUAL_PINNED".to_string()),
                        updated_by: None,
                        updated_at: now.clone(),
                    });
                }
            }
        }
    }

    external_refs.sort_by(|a, b| {
        (&a.aks_id, &a.provider, &a.entity_type).cmp(&(&b.aks_id, &b.provider, &b.entity_type))
    });

    let bundle = RegistryExport {
        exported_at: now,
        external_refs,
        entity_redirects: vec![],
        works: vec![],
        character_work_pins: vec![],
    };
    if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(output, serde_json::to_vec_pretty(&bundle)?)?;
    println!(
        "Exported {} MANUAL_PINNED external refs from {} subjects (missing={}) to {}",
        bundle.external_refs.len(),
        ids.len(),
        missing_total,
        output.display()
    );
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let _ = dotenvy::dotenv();
    let filter = EnvFilter::try_from_env("AKS_LOG").unwrap_or_else(|_| EnvFilter::new("info"));
    let cli = Cli::parse();

    // Keep stdout clean for stdio MCP JSON-RPC framing.
    let is_mcp = matches!(cli.command, Commands::Mcp);
    if is_mcp {
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(std::io::stderr)
            .init();
    } else {
        tracing_subscriber::fmt().with_env_filter(filter).init();
    }

    let config = AppConfig::from_env()?;

    match cli.command {
        Commands::Serve => {
            config.validate_for_serve()?;
            let service = bootstrap(config.clone()).await?;

            if config.snapshot_poll_seconds > 0 {
                let snaps = service.snapshots.clone();
                let interval = Duration::from_secs(config.snapshot_poll_seconds);
                let mode = config.snapshot_source;
                tokio::spawn(async move {
                    let mut ticker = tokio::time::interval(interval);
                    ticker.tick().await;
                    loop {
                        ticker.tick().await;
                        let res = match mode {
                            SnapshotSourceMode::R2 => snaps.sync_from_r2().await.map(|_| ()),
                            SnapshotSourceMode::Local => snaps.scan_drop_folder().await.map(|_| ()),
                        };
                        if let Err(err) = res {
                            tracing::warn!("Background snapshot poll failed: {err}");
                        }
                    }
                });
            }

            if config.schedule_sync_interval_seconds > 0 {
                let svc = service.clone();
                let interval = Duration::from_secs(config.schedule_sync_interval_seconds);
                tokio::spawn(async move {
                    let mut ticker = tokio::time::interval(interval);
                    loop {
                        ticker.tick().await;
                        if let Err(err) = svc.sync_schedule_overlay(false).await {
                            tracing::warn!("Background schedule overlay sync failed: {err}");
                        }
                    }
                });
            }

            if config.registry_mirror_enabled
                && config.registry_mirror_sync_seconds > 0
                && service.registry.backend_name() == "postgres+sqlite-mirror"
            {
                let reg = service.registry.clone();
                let interval = Duration::from_secs(config.registry_mirror_sync_seconds);
                tokio::spawn(async move {
                    let mut ticker = tokio::time::interval(interval);
                    ticker.tick().await;
                    loop {
                        ticker.tick().await;
                        if let Err(err) = reg.sync_mirror().await {
                            tracing::warn!("Background registry mirror sync failed: {err}");
                        }
                    }
                });
            }

            let addr = format!("{}:{}", config.host, config.port);
            let listener = tokio::net::TcpListener::bind(&addr).await?;
            tracing::info!(
                url = %format!("http://{addr}"),
                active_version = ?service.snapshots.active_version().await,
                source = ?config.snapshot_source,
                registry_backend = service.registry.backend_name(),
                "Anime Knowledge Service listening"
            );
            axum::serve(listener, build_router(service)).await?;
        }
        Commands::Mcp => {
            let service = bootstrap(config).await?;
            run_stdio_mcp(service).await?;
        }
        Commands::Ingest { action } => {
            let service = bootstrap(config).await?;
            match action {
                IngestCommands::Build {
                    input,
                    version,
                    mappings,
                    upload_r2,
                } => {
                    let ver = version
                        .unwrap_or_else(|| chrono::Utc::now().format("%Y-%m-%d").to_string());
                    let (db, manifest) = service
                        .snapshots
                        .build_and_activate_local(&input, &ver, mappings.as_deref(), upload_r2)
                        .await?;
                    println!(
                        "Built & activated snapshot '{}' (subjects={}, episodes={}, persons={}, characters={}, mappings={})",
                        db.version,
                        db.counts.subjects,
                        db.counts.episodes,
                        db.counts.persons,
                        db.counts.characters,
                        db.counts.community_mappings
                    );
                    if let Some(m) = manifest {
                        println!(
                            "Uploaded to R2: {} ({} bytes zstd, sha256={})",
                            m.object_key, m.compressed_bytes, m.sha256
                        );
                    }
                }
                IngestCommands::FetchBangumi { upload_r2 } => {
                    let (db, manifest) = service
                        .snapshots
                        .fetch_bangumi_and_activate(upload_r2)
                        .await?;
                    println!(
                        "Fetched & activated Bangumi snapshot '{}' (subjects={})",
                        db.version, db.counts.subjects
                    );
                    if let Some(m) = manifest {
                        println!(
                            "Uploaded to R2: {} ({} bytes zstd)",
                            m.object_key, m.compressed_bytes
                        );
                    }
                }
                IngestCommands::SyncR2 => match service.snapshots.sync_from_r2().await? {
                    Some(v) => println!("Synced & activated R2 snapshot '{v}'"),
                    None => println!("Already on latest R2 snapshot"),
                },
            }
        }
        Commands::Registry { action } => match action {
            RegistryCommands::Export { output, from } => {
                let url = from.as_deref().or(config.registry_db_url.as_deref());
                let store = open_registry_store(url, &config.registry_db_path()).await?;
                let bundle = store.export_curated().await?;
                if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty()) {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&output, serde_json::to_vec_pretty(&bundle)?)?;
                println!(
                    "Exported from {} registry: {} external_refs, {} redirects, {} works, {} character_pins -> {}",
                    store.backend_name(),
                    bundle.external_refs.len(),
                    bundle.entity_redirects.len(),
                    bundle.works.len(),
                    bundle.character_work_pins.len(),
                    output.display()
                );
            }
            RegistryCommands::Import { input, to, force } => {
                let raw = std::fs::read_to_string(&input)
                    .with_context(|| format!("Failed to read {}", input.display()))?;
                let bundle: RegistryExport =
                    serde_json::from_str(&raw).context("Invalid RegistryExport JSON")?;
                let url = to.as_deref().or(config.registry_db_url.as_deref());
                let store = open_registry_store(url, &config.registry_db_path()).await?;
                let summary = store.import_curated(&bundle, force).await?;
                println!(
                    "Imported into {} registry: external_refs={} (skipped={}), redirects={}, works={}, character_pins={}",
                    store.backend_name(),
                    summary.external_refs_imported,
                    summary.external_refs_skipped,
                    summary.redirects_imported,
                    summary.works_imported,
                    summary.character_pins_imported
                );
            }
            RegistryCommands::ExportHttp {
                base_url,
                token,
                ids_file,
                output,
            } => {
                export_http_registry(&base_url, token.as_deref(), &ids_file, &output).await?;
            }
        },
        Commands::Schedule { action } => match action {
            ScheduleCommands::Sync { force } => {
                let service = bootstrap(config).await?;
                let res = service.sync_schedule_overlay(force).await?;
                println!("{}", serde_json::to_string_pretty(&res)?);
            }
        },
        Commands::Doctor => {
            let service = bootstrap(config).await?;
            let status = service.status().await?;
            println!("{}", serde_json::to_string_pretty(&status)?);
        }
    }

    Ok(())
}
