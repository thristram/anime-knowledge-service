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
