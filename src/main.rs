use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

use anime_knowledge_service::api::build_router;
use anime_knowledge_service::config::{AppConfig, SnapshotSourceMode};
use anime_knowledge_service::db::registry::SqliteRegistryStore;
use anime_knowledge_service::mcp::run_stdio_mcp;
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
    /// Verify configuration, storage, and active snapshot health.
    Doctor,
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

async fn bootstrap(config: AppConfig) -> Result<Arc<AksService>> {
    std::fs::create_dir_all(&config.data_root)?;
    let registry = Arc::new(SqliteRegistryStore::open(&config.registry_db_path())?);
    let snapshots = Arc::new(SnapshotManager::new(config.clone(), registry.clone())?);
    snapshots.initialize().await?;
    Ok(Arc::new(AksService::new(config, snapshots, registry)))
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

            let addr = format!("{}:{}", config.host, config.port);
            let listener = tokio::net::TcpListener::bind(&addr).await?;
            tracing::info!(
                url = %format!("http://{addr}"),
                active_version = ?service.snapshots.active_version().await,
                source = ?config.snapshot_source,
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
        Commands::Doctor => {
            let service = bootstrap(config).await?;
            let status = service.status().await?;
            println!("{}", serde_json::to_string_pretty(&status)?);
        }
    }

    Ok(())
}
