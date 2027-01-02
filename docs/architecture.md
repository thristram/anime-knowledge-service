# Architecture

## System Components

```text
src/
├── main.rs            # CLI entry point (serve, mcp, ingest, doctor)
├── lib.rs             # Module exports
├── config.rs          # Env configuration & loopback auth validation
├── error.rs           # Structured HTTP error mapping
├── identity.rs        # Deterministic UUIDv5 base32 IDs + legacy Host ID translator
├── models.rs          # Standardized DTOs (utoipa OpenAPI 3.1 schemas)
├── service.rs         # Core domain logic (merge precedence, batch, works, live cache)
├── api.rs             # Axum router, Bearer auth middleware, OpenAPI, HTTP /mcp
├── mcp.rs             # Read-only JSON-RPC 2.0 MCP server (stdio + HTTP)
├── schedule.rs        # Season cutoff, multi-cour/long-running tags & origin country engine
├── search/
│   └── mod.rs         # Embedded Tantivy search index (CJK 2-gram, Pinyin, typo tolerance, popularity ranking)
├── bangumi/
│   ├── codetables.rs  # Official bangumi/common numeric -> enum decoders (296 positions, UNKNOWN_<code> fallback)
│   └── infobox.rs     # Wiki infobox parser (aliases, names, date, eps, website)
├── db/
│   ├── mod.rs               # Text normalization, Romaji variants, prefix upper bound & duration parser
│   ├── archive.rs           # Read-only snapshot SQLite (FTS5 + name_lookup + bidirectional graph)
│   ├── registry.rs          # RegistryStore trait + SQLite WAL implementation
│   ├── postgres_registry.rs # Neon Postgres RegistryStore backend
│   └── mirrored_registry.rs # Local SQLite read-replica + Write-Through Neon mirror (postgres+sqlite-mirror)
├── ingest/
│   └── bangumi.rs     # JSONL -> archive.db builder + GitHub Release/Fribb downloader
├── snapshot/
│   ├── r2.rs          # AWS SigV4 R2 client + zstd + SHA256 verification
│   └── manager.rs     # Atomic active.json swap, drop-folder, and R2 sync orchestration
└── providers/
    ├── guard.rs       # Per-provider rate limiter + circuit breaker
    ├── bangumi.rs     # Bangumi API v0 + next.bgm.tv/p1 image fallback
    ├── tmdb.rs        # TMDB API v3 TV/Movie search & details
    ├── mal.rs         # Jikan v4 (MAL) rate-limited search
    └── matcher.rs     # 3-tier matching & PREQUEL-chain season/offset inference
```

## Dual SQLite Storage Design

Separating immutable catalog data from mutable operational state gives us atomic zero-downtime weekly refreshes and keeps cloud database costs near zero.

### 1. `archive.db` (Read-Only Snapshot, Schema v3)
Built offline (locally or weekly in GitHub Actions), compressed with `zstd`, and atomically swapped via `active.json`.

| Table | Purpose |
| --- | --- |
| `meta` | `schema_version` (`3`), `version`, `built_at`, `person_characters_available`, `season_cutoff_day` |
| `subjects` | All 5 media types (normalized metadata, top 20 tags, summary ≤ 2000 chars; no raw `infobox`) |
| `anime_schedule_meta` | Indexed precomputed broadcast metadata for `ANIME` (`origin_country`, `air_year`, `premiere_month`, `debut_season`, `end_date`, `end_season`, `cour_count`, `run_type`, `is_ongoing`, `broadcast_weekday`, `broadcast_time`, `airing_seasons_json`, `schedule_tags_json`). Backwards-compatible fallback supports older v2 snapshots. |
| `episodes` | 100% of `ANIME` & `REAL` episodes (`MUSIC` tracks skipped) |
| `persons` | Individuals, companies, and groups |
| `characters` | Characters, mecha, organizations |
| `subject_relations` | Subject↔Subject edges with reverse index |
| `subject_persons` | Subject↔Person staff edges with reverse index |
| `subject_characters` | Subject↔Character edges with reverse index |
| `person_characters` | Optional VA→Character→Subject edges (when present in archive) |
| `community_mappings` | `Fribb/anime-lists` BGM↔MAL/AniList/AniDB/TMDB mappings |
| `archive_works` / `archive_work_members` | Offline-materialized default Anime Works (bounded strong-relation components, deterministic `aks_work_*`) |
| `archive_work_relations` | Cross-Work edges (`SPINOFF`, `SAME_SETTING`, etc.) preserved without merging |
| `archive_character_works` | Precomputed Character→Work prominence (`highest_role`, `anime_member_count`, `prominence_score`, `is_default_primary`) |
| `name_lookup` | B-tree index on normalized titles/aliases (serves 1–2 char queries & boosts exact hits) |
| `subjects_fts` / `persons_fts` / `characters_fts` / `works_fts` | SQLite FTS5 `trigram` virtual tables for ≥ 3 char substring search |

### 2. `registry.db` (Read-Write WAL via `RegistryStore` trait)
Only stores small mutable deltas so the entire dynamic store stays well under free-tier Postgres limits (1 GB) when swapped to Neon in production.

| Table | Purpose |
| --- | --- |
| `external_refs` | Cross-source mappings (`MANUAL_PINNED`, `REJECTED`, `AUTO_VERIFIED`, `CANDIDATE`) |
| `entity_redirects` | Merged `old_aks_id -> new_aks_id` pointers (followed up to 8 hops) |
| `works` / `work_members` | Manual `MANUAL_PINNED` Work overrides (take precedence over `archive_works`) |
| `character_work_pins` | Manual `primaryWork` pins for characters (never hide objective appearances) |
| `live_subjects` / `live_episodes` | TTL-cached Bangumi live proxy responses & cover images |
| `live_schedule_overlay` | Lightweight current + next season Bangumi `/calendar` & `/v0/search/subjects` overlay (14-day TTL, refreshed every 6h in background or via `POST /v1/admin/schedule/sync` so schedule reads never block on upstream live calls) |
| `negative_cache` | TTL cache preventing repeated upstream hits on 404/unavailable items |
| `ingest_history` | Audit trail of local, `local+r2`, and `r2` activations and failures |

## External Reference Merge Precedence

When merging archive snapshot refs, community mappings, live matches, and manual overrides for the same `(provider, entityType)`:

1. `MANUAL_PINNED` (rank 100) — **Always wins**, never overwritten by automated jobs.
2. `REJECTED` (rank 95) — Suppresses matching automatic candidate from surfacing.
3. `AUTO_VERIFIED` (rank 60) — Community mappings & high-confidence (≥ 0.85) API matches.
4. `CANDIDATE` (rank 30) — Lower-confidence suggestions awaiting confirmation.

Filtered responses omit `REJECTED` entries from `externalRefs`.

## Failure & Degradation Model

- **Upstream provider failure**: `ProviderGuard` tracks consecutive failures per provider. After `PROVIDER_FAILURE_THRESHOLD` failures, the circuit breaker opens for `PROVIDER_OPEN_SECONDS`, failing open to local SQLite with a warning instead of stalling requests.
- **Missing `person-characters`**: Never guessed from `subject-persons`. Responses explicitly report `capabilities.personCharactersAvailable: false`.
- **Snapshot ingest failure**: Build happens in `staging/`, validated with `PRAGMA quick_check` and non-empty FTS5 check. On failure (or R2 SHA256 mismatch), the staging file is deleted, `FAILED` is logged in `ingest_history`, and the existing `active.json` snapshot continues serving.

## Broadcast Schedule & Live Overlay Flow

1. **Offline snapshot (`archive.db` Schema v3)**: Parses Bangumi infobox fields (`放送星期`, `放送时间`, `电视台`, `制片国家/地区`) preserving partial air-date precision (`YYYY` / `YYYY-MM` / `YYYY-MM-DD`), preserves Bangumi official `meta_tags` (`日本`/`中国`/`欧美`/`韩国`) alongside top user `tags`, combines with `episodes` `MAIN` max `air_date`, and classifies `originCountry` strictly from explicit `country_hint`, `meta_tags`/`tags`, or Japanese TV station — never guessing from script or weekday (missing region metadata maps cleanly to `"UNKNOWN"`). Computes `debutSeason` (configurable `AKS_SEASON_CUTOFF_DAY`, default `10`), `airingSeasons`, `runType` (`SINGLE_COUR` / `MULTI_COUR` / `LONG_RUNNING`), and `scheduleTags`.
2. **Dynamic Serve-Time Air Status (`compute_dynamic_is_ongoing` & `compute_air_status`)**: Evaluates `broadcast.airStatus` (`UPCOMING` | `AIRING` | `FINISHED`) and `broadcast.isOngoing` dynamically against `Utc::now().date_naive()` on every read — never relying on frozen snapshot flags. Only `TV`/`WEB` series can be `isOngoing`, unbounded open-ended series require `>= 365 days` run history + recent episode proof (preventing brand-new premieres like `2026-12-31` from being tagged as long-running/ongoing), and seasonal queries exclude legacy `YYYY-01-01` year-only TBA placeholders. `Subject` also exposes `mainEpisodeCount` and `airedEpisodeCount` alongside `totalEpisodes`. See [ADR 0012](adr/0012-dynamic-air-status-is-ongoing-and-episode-count-heuristics.md).
3. **Background overlay & daily hot-season episode sync (`live_schedule_overlay` + `live_episodes`)**: Calls `GET /calendar` + paginated `POST /v0/search/subjects` (`sort=match`, up to 240 items covering current + next season with official Bangumi `meta_tags`), enriches any remaining tagless `/calendar` entries from `archive.db` or `/v0/subjects/{id}` `meta_tags`, batch-upserts into `live_schedule_overlay` (Neon Postgres + local SQLite mirror), and performs a daily 24h-throttled refresh of `/v0/episodes` into `live_episodes` (`48h` TTL) for hot current/upcoming season anime (also triggering immediately if `totalEpisodes` changes). Multi-node replicas skip duplicate syncs using `MAX(synced_at)`.
4. **Zero-wait query merge across Schedule, Detail & Batch**: `POST/GET /v1/anime/schedule`, `GET /v1/subjects/{id}`, and `POST /v1/subjects/batch` all merge local `archive.db` + unexpired `live_schedule_overlay` + non-empty `live_episodes` (allowing downward corrections like `12 -> 2` even on `refresh=snapshot`) + `external_refs` (`MANUAL_PINNED`) with zero live upstream HTTP calls during user requests, `limit` up to `500`, true `RANK_ASC` ordering via `SubjectSummary.rank`, and zero TMDB dependency. Weekly R2 snapshot builds run Wednesday `02:00 UTC` right after Bangumi's Tuesday dump. See [ADR 0008](adr/0008-anime-broadcast-schedule-and-live-overlay.md), [ADR 0011](adr/0011-sqlite-local-mirror-tradeoffs-and-scaling-playbook.md), and [ADR 0013](adr/0013-hot-season-daily-episode-sync-and-wednesday-snapshot-alignment.md).

## Embedded Tantivy Search & Local SQLite Registry Mirror

1. **Disk-cached mmap index (`/data/snapshots/<version>/tantivy-v1/`)**: Automatically opened on startup in `< 10ms` if `.ready` matches `TANTIVY_SCHEMA_VERSION`, or built once in a background blocking thread (32 MB writer heap, ~122 MiB steady-state container RAM for 1.08M docs) and atomically swapped into `SnapshotManager`. Existing R2 snapshot format stays 100% unchanged; SQLite remains an automatic fallback during initial build.
2. **Search capabilities**: CJK 2-gram + 1-gram tokenization (fixes 2-char queries like `锯人`), Chinese Pinyin full/sub-segment/initials + Traditional↔Simplified bridging, Levenshtein typo tolerance (`FuzzyTermQuery`), native `mediaType` filtering, popularity-blended BM25 scoring, and optional single-hop `fast` + `expandRelatedAnime` local SQLite expansion (`16–26ms` live on OCI).
3. **Local SQLite Registry Mirror (`MirroredRegistryStore`, `postgres+sqlite-mirror`)**: When `REGISTRY_DB_URL` points to Neon Postgres and `REGISTRY_MIRROR_ENABLED=true` (default), AKS syncs the small Neon registry into `<data_root>/registry_mirror.db` on startup, periodically (`REGISTRY_MIRROR_SYNC_SECONDS=600`), and on demand (`POST /v1/admin/registry/sync`). All reads hit local SQLite WAL (`< 0.3ms`, zero Neon RTT or scale-to-zero wake-up stalls), curated writes are synchronous Write-Through (Neon + local), and ephemeral cache writes are local-first with async Neon persistence. See [ADR 0009](adr/0009-embedded-tantivy-search-and-parallel-registry-queries.md) and [ADR 0010](adr/0010-local-sqlite-registry-mirror-and-single-hop-work-members.md).
