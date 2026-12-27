# Backlog

Planned improvements beyond the initial M1–M3 release. Items are ordered roughly by production priority.

> Completed items (`BL-1`, `BL-2`, `BL-6a`, `BL-9`) have been moved to [`completed-backlog.md`](completed-backlog.md).

---

## BL-3 — `kita-platform` M4 Integration (Move Event LLM Out of Legacy AKS)

**Problem**  
`kita-platform` still contains the legacy TypeScript `@kita/anime-knowledge-service` package coupling deterministic knowledge lookup with Ollama-backed event enrichment.

**Plan**
- Move the event LLM enrichment pipeline into `kita-platform/packages/resolution-agent`.
- Add Web UI configuration in KitaCon Console Settings for selecting local (Ollama) or cloud LLM providers.
- Switch `kita-platform` Web and Resolution Agent to consume the standalone Rust AKS via REST and read-only MCP.
- Retire `kita-platform/packages/anime-knowledge-service` after shadow verification.
- See `kita-platform/docs/resolution-agent-m4-handoff.md` and ADR 0005.

---

## BL-4 — Automated R2 Snapshot Lifecycle & Retention Helper

**Problem**  
Weekly GitHub Actions runs push immutable `snapshots/<version>/archive.db.zst` objects to R2. Without cleanup, old snapshots accumulate over time.

**Plan**
- Document/provide an optional R2 retention CLI (`aks ingest prune-r2 --keep 10`) alongside Cloudflare R2 Object Lifecycle Rules (e.g., 90-day expiry on `aks/snapshots/`).
- Never prune the version currently referenced by `manifest.json` or the immediately preceding rollback version.

---

## BL-5 — Cloud-Native `AnimeHostService` OIDC Auth & Deployment

**Completed prerequisites (Scheme B + BL-6a)**:
- Runtime AKS dependency removed from AHS (`routes/anime.js` and `routes/collection.js` are now pure MongoDB CRUD).
- `anime_info` + `anime_collection_status` (`statusType=66` subtitle) migrated into `anime_preferences` (`aksSubjectId`, `preferredFileName`, `preferredFolderPath`, `nsfwFolder`, `preferredSubtitle`).
- `anime_file_keywords` (BT filename → BGM/AKS episode offset) stays strictly in AHS.
- Local filesystem scan routes moved to `AnimeReactDownloadHelper`.

**Remaining work**
- **Generic OIDC identity mapping**: Validate standard OIDC Bearer tokens (starting with `thristram-auth`, future swap to KitaCon OIDC via `OIDC_ISSUER`/`OIDC_JWKS_URI` env config). Map `(issuer, sub)` → internal stable `customerId` via a small `identity_links` collection so migrating OIDC providers later never requires rewriting `anime_collection_status`.
- Stop trusting raw `customer-id` headers in production (keep an explicit `DEV_BYPASS_CUSTOMER_ID` flag for local dev only).
- Add stateless `Dockerfile` + cloud deployment blueprint (Render / Fly).

**Done when**
- AHS runs statelessly in Docker / cloud with OIDC JWKS verification and `(issuer, sub)` identity mapping.

---

## BL-6b — `AnimeReactDownloadHelper` OIDC Login & Local File Adapter

**Prerequisite completed**: `BL-6a` (Next.js BFF direct to AKS with ≤ 200 chunking).

**Plan**
- Integrate generic OIDC login (`openid-client`, keeping the `client_secret_post` compatibility note for `thristram-auth` 1.6.x) with HttpOnly session cookies, removing hardcoded `Customer-Id: 60000215`.
- Forward the user's OAuth JWT to cloud AHS (paired with `BL-5`) and cloud AKS (paired with `BL-7`).
- Keep local directory scanning and `rclone` move/rename execution isolated behind the server-side local adapter (and future macOS Swift client).

---

## BL-7 — AKS 3-Tier Auth Layering & Generic OIDC Support

**Problem**  
AKS currently uses a single static `AKS_AUTH_TOKEN` with equal read and write/admin privileges, and `POST /mcp` is mounted outside `bearer_auth` in `src/api.rs`. Before exposing AKS publicly, read-only consumers (`resolution-agent`, standard users) must be prevented from mutating shared `registry` mappings.

**Plan**
- **Tier 1 — Read-Only** (`GET /v1/*`, `POST /v1/search`, `POST /v1/subjects/batch`, `POST /v1/resolve/external`, `POST /v1/works/propose`, `POST /mcp`): allow `AKS_READ_TOKEN` or any valid OIDC JWT (`OIDC_ISSUER` / `OIDC_JWKS_URI`). Restrict `fallback=live` / `refresh=live` upstream fetches to curators/trusted tokens or rate-limit them.
- **Tier 2 — Curator / Write** (`PUT /v1/subjects/{id}/mappings`, `PUT /v1/works/{id}`, `PUT /v1/characters/{id}/primary-work`, `POST /v1/subjects/{id}/sync`): allow only `AKS_WRITE_TOKEN` or OIDC JWT whose `(issuer, sub)` is in `AKS_CURATOR_SUBS` (or has `aks:write` scope). Populate `updated_by` audit column on all mutations.
- **Tier 3 — Admin** (`POST /v1/admin/*`): require `AKS_ADMIN_TOKEN` (or `admin` role).
- Place `POST /mcp` behind Tier 1 auth middleware whenever non-loopback auth is enabled.
- Test with an in-memory local mock JWKS / ephemeral keypair (never put test backdoors in production `thristram-auth`).

**Done when**
- Read-only / agent / ordinary user tokens can query catalog and MCP routes without accessing `registry` mutations or admin/ingest endpoints.
- Mutations record `updated_by` in SQLite/Postgres `registry`.

---

## BL-8 — Offline Cross-Source Mapping Enrichment (`bgm_id ↔ mal_id / tmdb_id`)

**Problem**  
Live sync run `#52043990882` revealed that upstream `Fribb/anime-lists` `anime-list-full.json` currently omits the `bangumi_id` field (containing `anidb_id`, `anilist_id`, `mal_id`, `themoviedb_id`, etc. instead), and occasionally returns transient HTTP 503 responses.

**Plan**
- Evaluate adding `bangumi-data` or an AniDB/MAL bridge table during the weekly GitHub Actions R2 snapshot build to populate `community_mappings` offline for a larger share of Bangumi subjects.
- Add retry/backoff for upstream mapping downloads while continuing to fail soft if an auxiliary mapping source is temporarily unavailable.

**Done when**
- Weekly R2 snapshots populate non-zero offline `community_mappings` linking Bangumi IDs to TMDB/MAL/AniList IDs.
