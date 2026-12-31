# ADR 0010 — Local SQLite Registry Mirror (`MirroredRegistryStore`) & Single-Hop `workMembers`

- **Status**: Accepted & Implemented (2026-12-31)
- **Context**: Production profiling of Cour iOS detail loads via Vercel AHS (`GET /api/app/anime/:id`) showed that even after parallelizing Postgres queries (ADR 0009), detail requests still took `900ms–1350ms` warm and `2150ms–2778ms` cold:
  1. Every `GET /v1/subjects/:id`, `POST /v1/subjects/batch`, and `GET /v1/works/:workId` crossed the WAN from OCI to remote Neon Postgres (`us-east-2`, ~170ms per RTT), and Neon's 5-minute scale-to-zero wake-up added ~1.6–1.8s on cold hits.
  2. In reality, Neon's `RegistryStore` holds a tiny dataset (~663 `external_refs`, a handful of `works`/`redirects`/`character_work_pins`, and ~100–200 `live_schedule_overlay` rows — well under a few MB total).
  3. `WorkMember` omitted `externalRefs` (`bgm_id`), forcing AHS to issue a third serial HTTP hop (`POST /v1/subjects/batch`) just to compute series cover URLs (+400ms, frequently hitting its 400ms timeout).

## Decisions

### 1. Local SQLite Read-Replica + Write-Through (`MirroredRegistryStore`)
Wrap `PostgresRegistryStore` (Neon) with `MirroredRegistryStore` (`src/db/mirrored_registry.rs`), reusing the exact existing `SqliteRegistryStore` schema at `<data_root>/registry_mirror.db`:
- **Reads (99.9% of traffic)**: Served 100% from local SQLite WAL (`< 0.3ms`), eliminating all cross-region Neon RTTs and Neon scale-to-zero wake-up stalls across Detail, Schedule, Library, Batch, Work, and Search endpoints. `/ready` health checks local SQLite so health probes never wake Neon.
- **Curated Authoritative Writes (`external_refs`, `entity_redirects`, `works`, `character_work_pins`, `import_curated`)**: Synchronous **Write-Through** — written to Neon primary first for durability, then immediately mirrored into local SQLite for instant read-your-writes consistency.
- **Ephemeral/Operational Writes (`live_subjects`, `live_episodes`, `negative_cache`, `live_schedule_overlay`, `ingest_history`)**: Written to local SQLite immediately (0ms blocking) and persisted asynchronously to Neon via `tokio::spawn`.
- **Startup, Periodic & On-Demand Sync**:
  - `REGISTRY_MIRROR_ENABLED` (default `true` whenever `REGISTRY_DB_URL` is Postgres).
  - Full mirror snapshot sync (`PostgresRegistryStore::export_full_mirror` in parallel `tokio::try_join!` → single atomic SQLite transaction `SqliteRegistryStore::replace_mirror_snapshot`) runs on startup and periodically every `REGISTRY_MIRROR_SYNC_SECONDS` (default `600s` = 10 min; `0` disables periodic sync), plus on-demand via Tier 3 Admin `POST /v1/admin/registry/sync`.
  - `GET /v1/status` reports `registryBackend: "postgres+sqlite-mirror"`.

### 2. Single-Hop `WorkMember.externalRefs` & `Subject.workMembers`
- Populate `WorkMember.external_refs` (`bgm_id`) directly from `archive_work_members JOIN subjects` in SQLite (zero extra queries).
- Support `include=workMembers` on `GET /v1/subjects/{subjectId}` and `POST /v1/subjects/batch` so clients fetch full subject metadata, episodes, characters, staff, and series members (with cover `bgm_id`s) in **one single HTTP hop**.

## Impact
- Removes 3× cross-region AKS HTTP calls + 5× Neon Postgres round-trips per detail load down to **1 AKS HTTP call** served in `< 5ms` on OCI.
- Allows AHS to delete all complex `hintedWorkId`, `batchSubjects([id])` fallback, and 400ms `series` timeout workarounds.
- Dramatically reduces Neon active compute usage because read traffic never wakes Neon.
