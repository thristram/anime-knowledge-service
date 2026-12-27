# Backlog

Planned improvements beyond the initial M1–M3 release. Items are ordered roughly by production priority.

## BL-1 — `PostgresRegistryStore` (Shared Multi-Node Registry on Neon Postgres)

**Problem**  
Every AKS node already generates **100% identical `aks_*` IDs** via deterministic UUIDv5 (`src/identity.rs`), so read-only catalog queries are consistent across Mac, NAS, and cloud replicas. However, mutable writes in `registry.db` (`MANUAL_PINNED` TMDB/Mikanani overrides, confirmed `works`/`work_members`, `entity_redirects`, and live proxy caches) are currently local to each node's SQLite file.

**Plan**
- Implement the existing async `RegistryStore` trait (`src/db/registry.rs`) backed by PostgreSQL (Neon Postgres free 1 GB tier fits easily because only small mutable deltas live here).
- Keep `archive.db` distributed via Cloudflare R2 and loaded onto local ephemeral read-only SQLite (1–5 ms queries, $0 egress).
- Select backend via environment variable `REGISTRY_DB_URL` (`sqlite://...` default, `postgres://...` for shared prod).
- Add a one-shot migration CLI (`aks registry export` / `aks registry import`) to promote local `registry.db` entries (`MANUAL_PINNED`, `works`, `entity_redirects`) into Postgres cleanly.

**Done when**
- Multiple stateless AKS replicas share the same `MANUAL_PINNED` overrides, `works`, and `entity_redirects` with zero domain or API changes.
- Automated integration test exercises `PostgresRegistryStore` against the full `RegistryStore` contract.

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

## BL-3 — `kita-platform` M4 Integration (Move Event LLM Out of Legacy AKS)

**Problem**  
`kita-platform` still contains the legacy TypeScript `@kita/anime-knowledge-service` package coupling deterministic knowledge lookup with Ollama-backed event enrichment.

**Plan**
- Move the event LLM enrichment pipeline into `kita-platform/packages/resolution-agent`.
- Add Web UI configuration in KitaCon Console Settings for selecting local (Ollama) or cloud LLM providers.
- Switch `kita-platform` Web and Resolution Agent to consume the standalone Rust AKS via REST and read-only MCP.
- Retire `kita-platform/packages/anime-knowledge-service` after shadow verification.

---

## BL-4 — Automated R2 Snapshot Lifecycle & Retention Helper

**Problem**  
Weekly GitHub Actions runs push immutable `snapshots/<version>/archive.db.zst` objects to R2. Without cleanup, old snapshots accumulate over time.

**Plan**
- Document/provide an optional R2 retention CLI (`aks ingest prune-r2 --keep 10`) alongside Cloudflare R2 Object Lifecycle Rules (e.g., 90-day expiry on `aks/snapshots/`).
- Never prune the version currently referenced by `manifest.json` or the immediately preceding rollback version.

---

## BL-5 — Decouple `AnimeHostService` into a Cloud-Native Personal CRUD API + `thristram-auth` OAuth

**Problem**  
Future iOS and macOS native clients require a cloud-hosted backend for personal watch/download state CRUD against cloud MongoDB. Currently `AnimeHostService` (AHS) still carries a hard runtime dependency on AKS, local filesystem / `rclone` operations (`FileManager`, `RcloneHttpClient`, `/api/downloads/scan`), and a hardcoded client-supplied `customer-id` header.

**Plan**
- **Remove runtime AKS dependency**: Keep `AKSHttpClient` only inside the one-shot migration script (`scripts/migrate-to-aks.js`). Clients (Next.js BFF, future iOS/macOS) query AKS directly and join personal records with public metadata by `aksSubjectId`.
- **Remove local disk / `rclone` operations**: Delete `FileManager`, `RcloneHttpClient`, `/api/downloads/scan`, `fs-extra`, `multer`, and local SSL management routes so AHS is 100% stateless and cloud-deployable (`Dockerfile` + Render Blueprint).
- **Agreed MongoDB schema**:
  - `anime_collection_status`: keep field name **`customerId`**, change type from `Number` to **`String`** to store the `thristram-auth` `sub` (openId).
  - `anime_info`: keep strictly for personal file-organization preferences (`aksSubjectId`, `preferredFileName`, `preferredFolderPath`, `nsfwFolder`) with zero public metadata cache.
  - `anime_file_keywords`: keep as-is without `customerId`/`sub` (`keyword`, `animeId`, `offset`, `isPreferred`).
- **Authentication**: Verify `thristram-auth` OIDC/OAuth Bearer tokens (JWKS / Introspection, reusing the `thristram-auth` 1.6.x lessons documented in `kita-platform/docs/runbooks/console-auth.md`), assign `req.customerId = token.sub`, and stop trusting raw `customer-id` headers in production (keep an explicit `DEV_BYPASS_CUSTOMER_ID` flag for local testing only).
- **Single-pass migration sequence**: Finish Batch 1 (AHS) and Batch 2 (Next.js) code first, extend `AnimeHostService/scripts/migrate-to-aks.js` with `--customer-id <sub_value>`, then execute **one** backup → `--dry-run` → `--apply` cutover rewriting legacy numeric IDs to `aks_*` and updating `anime_collection_status.customerId`.

**Open Decisions Before Starting BL-5**
- Keep Mikanani RSS fetching (`/api/downloads/torrent/mikanani`) in cloud AHS (so iOS can browse new episode releases) or move it to clients?
- Keep `anime_tasks` and `anime_scan` as pure cloud CRUD tables or drop them (leaving only `anime_collection_status`, `anime_info`, and `anime_file_keywords`)?

**Done when**
- AHS runs statelessly in Docker / cloud with zero AKS calls and zero local filesystem access.
- All endpoints require a valid `thristram-auth` Bearer token (outside dev bypass).
- `migrate-to-aks.js` supports `--customer-id` and passes unit tests plus dry-run verification against a backed-up snapshot.

---

## BL-6 — Upgrade `AnimeReactDownloadHelper` (Next.js BFF + `thristram-auth` OIDC + Local File Adapter)

**Problem**  
`AnimeReactDownloadHelper` currently sends a hardcoded `Customer-Id: 60000215` header, talks only to AHS, and cannot keep `AKS_AUTH_TOKEN` out of browser JS if calling AKS directly.

**Plan**
- Integrate `thristram-auth` OIDC login (`openid-client`, keeping the `client_secret_post` compatibility note for `thristram-auth` 1.6.x) with HttpOnly session cookies.
- Add Next.js server-side BFF routes (`src/app/api/*`) that call AKS (keeping `AKS_AUTH_TOKEN` server-side) and cloud AHS (forwarding the user's OAuth token), joining public metadata with personal preferences by `aksSubjectId`.
- Move local directory scanning and `rclone` move/rename execution behind an isolated local file adapter (used when Next.js runs on NAS/Mac, and later paired with or superseded by a native macOS Swift client).

**Done when**
- No `AKS_AUTH_TOKEN` or hardcoded `Customer-Id` exists in browser bundles.
- Web UI loads personal watch state from cloud AHS and metadata/search from AKS seamlessly.
- Local file scanning and `rclone` workflows work through the isolated Next.js server adapter.

---

## BL-7 — AKS Auth Layering & `thristram-auth` OIDC Support (for Native iOS / macOS Clients)

**Problem**  
AKS currently uses a single static `AKS_AUTH_TOKEN` with equal read and write/admin privileges, and `POST /mcp` is mounted outside `bearer_auth` in `src/api.rs`. Native iOS and macOS clients cannot safely embed an admin token.

**Plan**
- Split read-only vs write/admin permissions (`PUT /v1/subjects/{id}/mappings`, `PUT /v1/works/{id}`, `PUT /v1/characters/{id}/primary-work`, `POST /v1/admin/*`).
- Add optional `thristram-auth` OIDC/JWKS Bearer token validation (and/or scoped read-only API keys) on read routes so future iOS/macOS clients can authenticate via OAuth2 PKCE with the same identity provider as AHS.
- Place `POST /mcp` behind auth middleware whenever non-loopback authentication is enabled.

**Done when**
- Read-only tokens / OIDC user tokens can query catalog routes without accessing admin/ingest or manual override mutations.
- `POST /mcp` enforces auth when `AKS_AUTH_TOKEN` (or OIDC) is configured.

---

## BL-8 — Offline Cross-Source Mapping Enrichment (`bgm_id ↔ mal_id / tmdb_id`)

**Problem**  
Live sync run `#52043990882` revealed that upstream `Fribb/anime-lists` `anime-list-full.json` currently omits the `bangumi_id` field (containing `anidb_id`, `anilist_id`, `mal_id`, `themoviedb_id`, etc. instead), and occasionally returns transient HTTP 503 responses.

**Plan**
- Evaluate adding `bangumi-data` or an AniDB/MAL bridge table during the weekly GitHub Actions R2 snapshot build to populate `community_mappings` offline for a larger share of Bangumi subjects.
- Add retry/backoff for upstream mapping downloads while continuing to fail soft if an auxiliary mapping source is temporarily unavailable.

**Done when**
- Weekly R2 snapshots populate non-zero offline `community_mappings` linking Bangumi IDs to TMDB/MAL/AniList IDs.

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
