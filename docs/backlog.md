# Backlog

Planned improvements beyond the initial M1–M3 release. Items are ordered roughly by production priority.

> Completed items (`BL-2`, `BL-9`) have been moved to [`completed-backlog.md`](completed-backlog.md).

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
`AnimeReactDownloadHelper` currently sends a hardcoded `Customer-Id: 60000215` header, talks only to AHS (which still fails with `ECONNREFUSED 127.0.0.1:4320` if AHS is not pointed at the TrueNAS AKS), and cannot keep `AKS_AUTH_TOKEN` out of browser JS if calling AKS directly. In addition, user collections already exceed 200 items (e.g., 290 IDs), exceeding AKS's per-request `POST /v1/subjects/batch` limit of 200.

**Plan (Split into 2 Phases)**

### BL-6a — Next.js Server-Side BFF Direct to AKS (Unblocks DownloadHelper First)
- Add Next.js server-side BFF routes (`src/app/api/aks/*`) calling AKS directly with server-side `AKS_BASE_URL` / `AKS_AUTH_TOKEN`:
  - `POST /v1/search`
  - `POST /v1/subjects/batch` (with automatic **≤ 200 ID chunking** and merged response)
  - `GET /v1/subjects/{id}/episodes`
  - `PUT /v1/subjects/{id}/mappings`
- Refactor `AnimeReactDownloadHelper` to fetch anime metadata/search/episodes directly through its Next.js BFF and join with AHS personal preferences/collection records by `aksSubjectId`.
- Support resolving legacy numeric Host IDs via `POST /v1/resolve/external` only if needed during transition before MongoDB migration runs.

### BL-6b — `thristram-auth` OIDC Login & Local File Adapter
- Integrate `thristram-auth` OIDC login (`openid-client`, keeping the `client_secret_post` compatibility note for `thristram-auth` 1.6.x) with HttpOnly session cookies, removing hardcoded `Customer-Id: 60000215`.
- Forward the user's OAuth token to cloud AHS (paired with `BL-5`).
- Move local directory scanning and `rclone` move/rename execution behind an isolated local file adapter (used when Next.js runs on NAS/Mac, and later paired with or superseded by a native macOS Swift client).

**Done when**
- **BL-6a**: DownloadHelper renders anime lists (including > 200 IDs), search, and episodes directly from AKS via Next.js BFF with zero `AKS_AUTH_TOKEN` in browser bundles.
- **BL-6b**: No hardcoded `Customer-Id` exists; login uses `thristram-auth`; local file scanning and `rclone` workflows run through the isolated Next.js server adapter.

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
