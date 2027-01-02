# Completed Backlog

Completed backlog items moved out of [`backlog.md`](backlog.md) to keep the active queue focused.

---

## Hot-Season Daily `live_episodes` Sync, Detail/Batch Overlay Merge & Wednesday R2 Snapshot Alignment *(Implemented & Verified)*

> **Status**: Implemented in `.github/workflows/sync-bangumi-r2.yml`, `src/db/registry.rs`, `src/db/postgres_registry.rs`, `src/db/mirrored_registry.rs`, `src/models.rs`, `src/service.rs`, and `tests/aks_integration.rs`. See [ADR 0013](adr/0013-hot-season-daily-episode-sync-and-wednesday-snapshot-alignment.md).

- Realigned weekly GitHub Actions `Sync Bangumi Archive to R2` cron from Monday `06:00 UTC` to Wednesday `02:00 UTC` (`0 2 * * 3`), ~5 hours after Bangumi Archive's Tuesday `~21:04 UTC` release.
- Added `RegistryStore::get_schedule_overlay` & `get_schedule_overlay_batch` and merged unexpired local `live_schedule_overlay` metadata into `GET /v1/subjects/{id}` and `POST /v1/subjects/batch` (including direct hydration for brand-new seasonal subjects not yet in `archive.db`).
- Added daily 24h-throttled background `/v0/episodes` sync into Neon + local SQLite `live_episodes` (`48h` TTL, immediate refresh on `totalEpisodes` mismatch) inside `sync_schedule_overlay`, exposing `episodesRefreshed` on `ScheduleSyncResponse`.
- Updated `get_subject`, `batch_subjects`, and `get_subject_episodes` to always prefer unexpired non-empty locally cached `live_episodes` over stale `archive.db` placeholders (even on `refresh=snapshot` and when episode counts shrink, e.g. `12 -> 2`).

---

## Dynamic `airStatus`/`isOngoing`, Partial Date Precision, True `RANK_ASC` & Schedule Hygiene *(Implemented & Verified Live on OCI)*

> **Status**: Implemented in `src/schedule.rs`, `src/bangumi/infobox.rs`, `src/db/archive.rs`, `src/models.rs`, and `src/service.rs`. Verified live on OCI (`22` unit tests + `5` integration tests passing). See [ADR 0011](adr/0011-sqlite-local-mirror-tradeoffs-and-scaling-playbook.md) and [ADR 0012](adr/0012-dynamic-air-status-is-ongoing-and-episode-count-heuristics.md).

- Made `broadcast.airStatus` (`UPCOMING` | `AIRING` | `FINISHED`) and `broadcast.isOngoing` dynamically evaluated at serve time against `Utc::now().date_naive()`, fixing 3,668+ false `is_ongoing=1` archive rows (`MOVIE`/`OVA`/antiques) and requiring `>= 365 days` run history before unbounded series qualify as long-running/ongoing.
- Added authoritative `Subject.mainEpisodeCount` and `Subject.airedEpisodeCount` alongside `totalEpisodes`, and preserved partial Bangumi air-date precision (`YYYY` / `YYYY-MM` / `YYYY-MM-DD`) without fabricating `-01`.
- Added `SubjectSummary.rank`, implemented true `RANK_ASC` sorting in `get_anime_schedule`, raised schedule `limit` clamp `200 -> 500`, excluded legacy `YYYY-01-01` year-only TBA placeholders from seasonal schedule queries, and switched `infer_origin_country` strictly to Bangumi `meta_tags`/explicit region tags (paginating `/v0/search/subjects` `sort=match` + enriching tagless `/calendar` entries via `/v0/subjects/{id}` `meta_tags`, with untagged entries classified as `UNKNOWN` rather than guessed as `JP`).

---

## Local SQLite Registry Mirror (`MirroredRegistryStore`) & Single-Hop `workMembers` *(Implemented & Verified)*

> **Status**: Implemented in `src/db/mirrored_registry.rs`, `src/db/registry.rs`, `src/db/postgres_registry.rs`, `src/db/archive.rs`, `src/models.rs`, `src/service.rs`, `src/config.rs`, `src/api.rs`, and `src/main.rs`. See [ADR 0010](adr/0010-local-sqlite-registry-mirror-and-single-hop-work-members.md).

- Added `MirroredRegistryStore` (`postgres+sqlite-mirror`) mirroring Neon Postgres into `<data_root>/registry_mirror.db` on startup, periodically (`REGISTRY_MIRROR_SYNC_SECONDS`, default `600s`), and via Tier 3 Admin `POST /v1/admin/registry/sync`.
- Served 100% of read queries from local SQLite WAL (`< 0.3ms`), synchronous Write-Through for curated writes, and local-first + async Neon persistence for ephemeral caches — eliminating cross-region Neon RTTs and scale-to-zero stalls.
- Added `WorkMember.externalRefs` (`bgm_id` from local SQLite) and `include=workMembers` on `GET /v1/subjects/{id}` & `POST /v1/subjects/batch` for single-hop mobile detail hydration.

---

## Embedded Tantivy Search Engine, Single-Hop Expansion & Parallel Registry Queries *(Implemented & Verified Live on OCI)*

> **Status**: Implemented in `src/search/mod.rs`, `src/snapshot/manager.rs`, `src/models.rs`, `src/service.rs`, `src/mcp.rs`, and `Cargo.toml`. Verified live on OCI (`1,081,804` indexed docs, `122.3 MiB` RAM, `16–26ms` search latency). See [ADR 0009](adr/0009-embedded-tantivy-search-and-parallel-registry-queries.md).

- Embedded Rust `tantivy` (`0.22`) + `pinyin` (`0.10`) directly into the single `aks` binary with automatic disk-cached build at `/data/snapshots/<version>/tantivy-v1` (zero R2 snapshot format changes).
- Added CJK 2-gram + 1-gram tokenizer, Chinese Pinyin full/suffix/initials indexing, Traditional↔Simplified bridging, Levenshtein typo tolerance (`FuzzyTermQuery`), native `mediaType` filtering, and popularity-weighted BM25 ranking.
- Added `fast: true` and `expandRelatedAnime: true` on `POST /v1/search` with localized `matchReason`, and moved `fallback=live` cache writes to background `tokio::spawn`.
- Parallelized remote `RegistryStore` queries in `get_subject`, `get_work`, `get_subject_episodes`, and `get_anime_schedule` via `tokio::try_join!`.

---

## Anime Broadcast Schedule, Schema v3 & Live Overlay *(Implemented & Verified)*

> **Status**: Implemented in `src/schedule.rs`, `src/bangumi/infobox.rs`, `src/models.rs`, `src/config.rs`, `src/db/archive.rs` (Schema v3), `src/ingest/bangumi.rs`, `src/db/registry.rs`, `src/db/postgres_registry.rs`, `src/providers/bangumi.rs`, `src/service.rs`, `src/api.rs`, `src/mcp.rs`, and `src/main.rs`. See [ADR 0008](adr/0008-anime-broadcast-schedule-and-live-overlay.md).

- Added configurable `AKS_SEASON_CUTOFF_DAY` (default `10`) for early-airing seasonal anime attribution (e.g., `2026-06-21` maps to `2026-07` debut season while preserving `premiereMonth: "2026-06"`).
- Added Schema v3 `anime_schedule_meta` table (with automatic Schema v2 fallback) and first-class `Subject.broadcast` metadata (`runType`, `courCount`, `airingSeasons`, `airingSeasonsTruncated`, `isOngoing`, `scheduleTags`).
- Added Tier 1 `POST /v1/anime/schedule` & `GET /v1/anime/schedule` (OR-combined `years`/`seasons`/`premiereMonths`, AND defaults `formats=["TV"]`, `originCountries=["JP"]`, `seasonMode="AIRING"|"DEBUT"`, `includeLongRunning=false`, `groupBy="WEEKDAY"|"NONE"`) and 10th MCP tool `aks_get_anime_schedule`.
- Added `live_schedule_overlay` in both SQLite and Neon Postgres (`UNNEST` batch upsert) synced out-of-band via Tier 3 `POST /v1/admin/schedule/sync`, CLI `aks schedule sync [--force]`, or optional `SCHEDULE_SYNC_INTERVAL_SECONDS` ticker (Bangumi `GET /calendar` + `POST /v0/search/subjects`).

---

## BL-1 — `PostgresRegistryStore` (Shared Multi-Node Registry on Neon Postgres) *(Implemented & Verified)*

> **Status**: Implemented in `src/db/postgres_registry.rs`, `src/db/registry.rs`, `src/config.rs`, and `src/main.rs` (`aks registry export/import/export-http`). Verified live against Neon Postgres project `aks-registry` (`square-sound-18702099`, `aws-us-east-2`, Postgres 18). See [ADR 0006](adr/0006-postgres-registry-store.md).

- Added optional `sqlx` (pure Rust `tls-rustls`, `statement_cache_capacity(0)` for Neon PgBouncer pooler) backend behind `RegistryStore`, selected via `REGISTRY_DB_URL`.
- Added idempotent `updated_by` column across curated tables (`external_refs`, `entity_redirects`, `works`, `character_work_pins`) in both SQLite and Postgres.
- Added `registryBackend` to `GET /v1/status` and CLI migration commands (`aks registry export`, `aks registry import`, `aks registry export-http`).
- Passed full `RegistryStore` Postgres contract test live on Neon and imported all 525 `MANUAL_PINNED` mappings (`mikanani: 275`, `tmdb: 250`).

---

## BL-5 — Cloud-Native `AnimeHostService` Generic OIDC Auth & Deployment *(Implemented)*

> **Status**: Implemented in `AnimeHostService` (`models/IdentityLink.js`, `middleware/oidcAuth.js`, `models/Collection.js`, `lib/data_manager/CustomerCollectionManager.js`, `routes/collection.js`, `server.js`, `Dockerfile`, `deploy/render.example.yaml`). See [ADR 0007](adr/0007-three-tier-auth-and-generic-oidc.md).

- Added generic OIDC JWT verification using `jose` (`createRemoteJWKSet` + `jwtVerify`, `EdDSA`/`RS256`/`ES256`, discovery fallback).
- Added `identity_links` collection mapping `(issuer, subject)` → stable `customerId` + `OIDC_BOOTSTRAP_LINKS` to preserve existing `60000215` history with zero rewrite.
- Added `GET /api/me`, `DEV_BYPASS_CUSTOMER_ID` local dev mode, `Dockerfile`, `.dockerignore`, `.env.example`, and `deploy/render.example.yaml`.
- Verified with ephemeral Ed25519 Mock OIDC discovery/JWKS integration test (`scripts/oidc-auth.test.mjs`).

---

## BL-6b — `AnimeReactDownloadHelper` Generic OIDC Login & JWT Forwarding *(Implemented)*

> **Status**: Implemented in `AnimeReactDownloadHelper` (`src/server/auth/*`, `src/app/api/auth/*`, `src/app/api/ahs/[...path]/route.js`, `src/app/api/aks/*`, `src/lib/HTTPClient.js`, `src/AppContext.js`, `src/app/page.js`). See [ADR 0007](adr/0007-three-tier-auth-and-generic-oidc.md).

- Integrated `openid-client` v6 (PKCE `S256` + `state` + `nonce`, `client_secret_post` compatibility) with `jose` encrypted HttpOnly JWE cookies (`adh_session` / `adh_oidc_tx`).
- Removed hardcoded `Customer-Id: 60000215` and direct browser calls to `localhost:3008`; all browser traffic routes through same-origin `/api/ahs/*` and `/api/aks/*` BFFs.
- Forwarded the user's bearer JWT server-side to both cloud AHS and cloud AKS (zero tokens returned to browser JS).
- Added Sign-In screen and sidebar account footer/Sign-Out button while keeping seamless Local Dev Mode when OIDC env vars are unset.
- Verified with `scripts/oidc-session.test.mjs`, `eslint` (0 errors), and `next build --turbopack`.

---

## BL-7 — AKS 3-Tier Auth Layering & Generic OIDC Support *(Implemented)*

> **Status**: Implemented in `anime-knowledge-service` (`src/auth.rs`, `src/config.rs`, `src/error.rs`, `src/api.rs`, `src/service.rs`, `src/db/registry.rs`, `src/db/postgres_registry.rs`). See [ADR 0007](adr/0007-three-tier-auth-and-generic-oidc.md).

- Added pure-Rust `jsonwebtoken` (ring backend) OIDC JWT verification with JWKS caching + key-rotation refresh.
- Implemented 3-tier authorization (`Read` / `Write` / `Admin`) across static tokens (`AKS_READ_TOKEN`, `AKS_WRITE_TOKEN`, `AKS_ADMIN_TOKEN`, legacy `AKS_AUTH_TOKEN`) and generic OIDC (`AKS_CURATOR_SUBS`, `AKS_ADMIN_SUBS`, `scope: aks:write`, `role: admin`).
- Protected `POST /mcp` behind Tier 1 (`Read`) auth whenever auth is enabled.
- Clamped live upstream `fallback=live` / `refresh=live|auto` to snapshot for Read-tier callers.
- Plumbed `updated_by` audit tracking into SQLite and Postgres `registry` mutations.
- Verified with `bl7_three_tier_auth_oidc_jwks_and_mcp_protection` integration test against an ephemeral Ed25519 Mock OIDC server.

---

## BL-2 — Materialized `Work` Aggregation & `Character -> Work` Attribution *(Implemented)*

> **Status**: Implemented in schema v2 (`src/db/archive.rs`, `src/ingest/bangumi.rs`, `src/db/registry.rs`, `src/service.rs`, `src/api.rs`, `src/mcp.rs`). See [ADR 0004](adr/0004-offline-work-materialization-and-character-attribution.md).

**Problem**  
Bangumi models each season, movie, and OVA as an independent subject (e.g., *A Certain Scientific Railgun*, *Railgun S*, *Railgun T*, and OVAs), and characters also appear across manga spinoffs and sibling series (*A Certain Magical Index*). Downstream consumers such as `kita-platform` need Work-level groupings and clear prominence signals instead of flat subject lists.

**Plan**
- Persist confirmed `Work` groupings in `RegistryStore` (`works` / `work_members`), aggregating TV seasons, movies, and OVAs linked by strong anime relations (`PREQUEL`, `SEQUEL`, `SUMMARY`, `FULL_STORY`, `SIDE_STORY`, `MAIN_STORY`, `ALTERNATIVE_VERSION`) under one canonical display title (defaulting to the earliest main entry, overridable manually).
- Keep sibling series linked only by `SPINOFF`, `SAME_SETTING`, or `ADAPTATION` (e.g., *Index* vs *Railgun*, or manga spinoffs) as separate Works.
- Add `workAppearances` on `Character` (and `workCredits` on `Person`), grouped by `aks_work_*`, supporting `mediaTypes` (e.g., `ANIME`) and `roles` (e.g., `MAIN,SUPPORTING`) filters to exclude manga spinoffs or cameos when requested.
- Expose deterministic prominence signals per Work appearance without hiding objective appearances:
  - `highestRole` (`MAIN` > `SUPPORTING` > `CAMEO` > `OTHER`)
  - `animeMemberCount` / `appearanceCount` within the Work
  - `isPrimaryWork` (deterministic candidate, overridable via `MANUAL_PINNED` in registry)
- Expose these signals through both REST and read-only MCP tools so `kita-platform`'s Resolution Agent can resolve context-dependent attributions (e.g., an *Index*-themed panel mentioning Mikoto Misaka) while UI displays without context can fall back to the primary Work.

**Done when**
- Querying Mikoto Misaka with `mediaTypes=ANIME&roles=MAIN,SUPPORTING` groups S1/S/T/OVAs into one `Railgun` Work entry alongside separate `Index` Work entry with objective prominence metadata.
- Manual `primaryWork` pin survives Archive snapshot rebuilds.

---

## BL-6a — `AnimeReactDownloadHelper` Next.js Server-Side BFF Direct to AKS *(Implemented)*

> **Status**: Implemented in `AnimeReactDownloadHelper` (`src/server/aks/*`, `src/app/api/aks/*`, `src/server/downloads/scanService.js`, `src/lib/HTTPClient.js`).

- Added server-side AKS client (`≤ 200` ID batch chunking, `AKS_BASE_URL` / `AKS_AUTH_TOKEN` never exposed to browser).
- Added Next.js BFF routes: `GET /api/aks/search`, `POST /api/aks/subjects/batch`, `GET /api/aks/subjects/[id]`, `GET /api/aks/subjects/[id]/episodes`, `PUT /api/aks/subjects/[id]/mappings`.
- Joined AKS public metadata with AHS personal preferences (`anime_preferences` including `preferredSubtitle`) inside the BFF and `scanService.js`.
- Removed `AKSHttpClient` runtime dependency from `AnimeHostService` and migrated `anime_info` + `statusType=66` subtitle rows into `anime_preferences`.

---

## BL-9 — Search Latency, Romaji Name Normalization, Work Root Selection & Official Bangumi Position Tables *(Implemented)*

> **Status**: Implemented in `src/bangumi/codetables.rs`, `src/db/mod.rs`, `src/db/archive.rs`, and `src/ingest/bangumi.rs`. See [ADR 0005](adr/0005-search-latency-romaji-normalization-and-codetables.md).

**Problem**  
The *CloverWorks Industry Panel* stress test on the 724k-subject snapshot revealed:
1. *Bocchi the Rock!* elected its 2024 recap movie (`Re:`) as canonical Work root instead of 2022 TV S1.
2. Common anime staff positions (`67`, `87`, `84`, `56`, `42`, `125`) rendered as `Unknown (<code>)`.
3. Western-order English Romaji names (`Mai Sakurajima`, `Sakuta Azusagawa`, `Honoka Kato`) missed Japanese-order / long-vowel Bangumi aliases (`Sakurajima Mai`, `Azusagawa Sakuta`, `Katou Honoka`).
4. Search averaged ~400 ms per request due to `WHERE norm_text = ?1 OR norm_text LIKE ?2` scanning `name_lookup`.

**Tasks**
- [x] Fix Work root election to deprioritize `SUMMARY`/`SIDE_STORY` entries and only count earlier-aired prequels.
- [x] Import all 296 official `bangumi/common/subject_staffs.yml` position codes across Anime, Game, Book, Music, and Real.
- [x] Add query-time 2-word Romaji reversal + long-vowel folding/expansion and ingest-time folded `name_lookup` indexing for `PERSON`/`CHARACTER`.
- [x] Replace `OR LIKE` scan with exact B-tree lookup + exclusive upper-bound range scan + FTS5 short-circuiting.
- [x] Add unit tests, integration test (`bl9_search_romaji_codetables_and_work_root_selection`), and re-benchmark against the live 724k-subject archive.
