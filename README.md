# Anime Knowledge Service (AKS)

A standalone, **zero-LLM**, single-binary Rust service that acts as the canonical knowledge base and external-connector hub for anime, manga, games, music, live-action works, people/studios, and characters.

Consumers (`AnimeHostService`, `AnimeReactDownloadHelper`, `kita-platform`, Resolution Agents, and external AI agents via MCP) speak **only AKS IDs** (`aks_work_*`, `aks_subj_*`, `aks_ep_*`, `aks_person_*`, `aks_char_*`). Every external connector (Bangumi Archive, Bangumi Online API, TMDB, Jikan/MAL, Fribb community lists) lives inside AKS.

## Architecture

```mermaid
flowchart TB
  subgraph External["External Data Sources"]
    BGM_ARC["Bangumi Archive (GitHub Releases)"]
    FRIBB["Fribb / anime-lists"]
    BGM_API["Bangumi API (v0 / next p1)"]
    TMDB_API["TMDB API v3"]
    JIKAN_API["Jikan v4 (MAL)"]
  end

  subgraph AKS["Anime Knowledge Service (Rust / Axum / Dual SQLite)"]
    SCHED["Ingest & R2 Snapshot Manager"]
    PROXY["Live Provider Proxy\n(Rate Limit / Neg Cache / Circuit Breaker)"]
    CORE["Canonical Domain Engine"]
    ARC[("archive_<ver>.db (Read-Only)\nFTS5 + name_lookup + Full Graph")]
    REG[("registry.db (WAL / RegistryStore)\nExternal Refs / MANUAL_PINNED / Live Cache")]
    REST["REST API + OpenAPI 3.1 (/v1/*)"]
    MCP["Read-Only MCP (stdio & POST /mcp)"]
  end

  R2[("Cloudflare R2\n(zstd SQLite snapshots)")]

  BGM_ARC --> SCHED
  FRIBB --> SCHED
  SCHED --> ARC
  SCHED <--> R2
  BGM_API <--> PROXY
  TMDB_API <--> PROXY
  JIKAN_API <--> PROXY
  PROXY <--> REG
  CORE <--> ARC
  CORE <--> REG
  CORE <--> PROXY
  REST --> CORE
  MCP --> CORE
```

## Quickstart

### 1. Local Binary

```bash
cp .env.example .env
# Edit .env with TMDB_ACCESS_TOKEN and optional R2_* / BGM_ACCESS_TOKEN
cargo build --release --locked

# Build & activate a snapshot locally (or add --upload-r2 to push to Cloudflare R2)
./target/release/aks ingest fetch-bangumi

# Check active snapshot & capabilities
./target/release/aks doctor

# Start HTTP REST API (default http://127.0.0.1:4320)
./target/release/aks serve
```

### 2. Docker Compose (NAS / Self-Hosted / Cloud)

```bash
cp .env.example .env
# For NAS pulling pre-built R2 snapshots set:
#   SNAPSHOT_SOURCE=r2
#   SNAPSHOT_POLL_SECONDS=3600
#   AKS_AUTH_TOKEN=<at-least-32-random-chars>
docker compose up -d
curl -fsS http://127.0.0.1:4320/ready
```

For a self-contained inline-env YAML (ready to paste into Portainer / Synology Container Manager / Dockge without a `.env` file), use [`docker-compose.example.yml`](docker-compose.example.yml). For Render cloud deployments, see [`deploy/render.example.yaml`](deploy/render.example.yaml).

## CLI Subcommands

| Command | Description |
| --- | --- |
| `aks serve` | Run the Axum REST API server, `/openapi.json`, and read-only HTTP `POST /mcp`. |
| `aks mcp` | Run the read-only stdio JSON-RPC 2.0 MCP server (logs go to stderr). |
| `aks ingest build --input <dir> [--mappings <fribb.json>] [--version <ver>] [--upload-r2]` | Build `archive.db` from a local Bangumi Archive directory and atomically activate it. |
| `aks ingest fetch-bangumi [--upload-r2]` | Download latest `bangumi/Archive` release + `Fribb/anime-lists`, build `archive.db`, activate, and optionally push `.zst` to R2. |
| `aks ingest sync-r2` | Fetch `manifest.json` from Cloudflare R2, download/verify/decompress if newer, and atomically swap. |
| `aks doctor` | Print JSON status of the active snapshot, entity counts, and enabled providers. |
| `aks schedule sync [--force]` | Sync upcoming/current anime broadcast schedule overlay (`GET /calendar` + `POST /v0/search/subjects`) into `registry`. |

## Documentation

| Document | Purpose |
| --- | --- |
| [User Stories](docs/user-stories.md) | Personas, end-to-end flows, and the 《咒术回战》 walkthrough |
| [Requirements](docs/requirements.md) | Functional (`FR-1`–`FR-9`) and non-functional requirements |
| [Architecture](docs/architecture.md) | Dual SQLite design, retention rules, precedence, and degradation |
| [API & MCP Contract](docs/api-contract.md) | Standardized DTOs, REST endpoints, OpenAPI, and 10 MCP tools |
| [Postman Collection](docs/postman/anime-knowledge-service.postman_collection.json) | Importable Postman v2.1 collection covering all AKS REST & HTTP MCP APIs |
| [Testing](docs/testing.md) | Test inventory, fixture strategy, and verification checklist |
| [Backlog](docs/backlog.md) | Active planned milestones (Postgres RegistryStore, AHS/DownloadHelper, M4, auth layering) |
| [Completed Backlog](docs/completed-backlog.md) | Completed backlog items moved out of the active queue (`BL-1`, `BL-2`, `BL-5`, `BL-6a`, `BL-6b`, `BL-7`, `BL-9`) |
| [OIDC Setup Guide](docs/oidc-setup.md) | Configuring `thristram-auth` (or any generic OIDC provider) across DownloadHelper, AHS, and AKS |
| [Cloudflare R2 Setup](docs/r2-setup.md) | Bucket, scoped token, GitHub secrets, verification, and rollback |
| [Setup & Automation](docs/setup-and-automation.md) | GitHub Actions weekly sync, GHCR Docker builds, NAS & cloud deploy |
| [ADR 0001](docs/adr/0001-standalone-rust-zero-llm.md) | Standalone Rust service with zero LLM dependency |
| [ADR 0002](docs/adr/0002-dual-sqlite-and-r2-snapshots.md) | Dual SQLite + Cloudflare R2 snapshot distribution |
| [ADR 0003](docs/adr/0003-opaque-deterministic-identity.md) | Opaque deterministic AKS IDs & legacy Host ID translation |
| [ADR 0004](docs/adr/0004-offline-work-materialization-and-character-attribution.md) | Offline Work materialization & Character→Work attribution |
| [ADR 0005](docs/adr/0005-search-latency-romaji-normalization-and-codetables.md) | Search latency, Romaji normalization, Work root fix & official position tables |
| [ADR 0006](docs/adr/0006-postgres-registry-store.md) | Optional shared `PostgresRegistryStore` on Neon Postgres |
| [ADR 0007](docs/adr/0007-three-tier-auth-and-generic-oidc.md) | 3-tier auth & generic OIDC across AKS, AHS, and DownloadHelper |
| [ADR 0008](docs/adr/0008-anime-broadcast-schedule-and-live-overlay.md) | Anime broadcast schedule, Schema v3 metadata & live overlay |
| [ADR 0009](docs/adr/0009-embedded-tantivy-search-and-parallel-registry-queries.md) | Embedded Tantivy search (CJK 2-gram, Pinyin, typo tolerance), single-hop expansion & parallel Postgres queries |
| [ADR 0010](docs/adr/0010-local-sqlite-registry-mirror-and-single-hop-work-members.md) | Local SQLite registry mirror (`MirroredRegistryStore`) & single-hop `workMembers` detail hydration |
| [ADR 0011](docs/adr/0011-sqlite-local-mirror-tradeoffs-and-scaling-playbook.md) | Local SQLite read-replica mirror trade-offs, bottlenecks & high-TPS scaling playbook |
| [ADR 0012](docs/adr/0012-dynamic-air-status-is-ongoing-and-episode-count-heuristics.md) | Dynamic `airStatus` / `isOngoing` evaluation, `mainEpisodeCount` & date precision heuristics (plus known pitfalls) |
| [ADR 0013](docs/adr/0013-hot-season-daily-episode-sync-and-wednesday-snapshot-alignment.md) | Hot-season daily `live_episodes` sync, detail/batch overlay merge & Wednesday snapshot alignment |
