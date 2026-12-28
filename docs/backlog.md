# Backlog

Planned improvements beyond the initial M1–M3 release. Items are ordered roughly by production priority.

> Completed items (`BL-1`, `BL-2`, `BL-5`, `BL-6a`, `BL-6b`, `BL-7`, `BL-9`) have been moved to [`completed-backlog.md`](completed-backlog.md).

---

## BL-3 — `kita-platform` M4 Integration (Move Event LLM Out of Legacy AKS)

**Problem**  
`kita-platform` still contains the legacy TypeScript `@kita/anime-knowledge-service` package coupling deterministic knowledge lookup with Ollama-backed event enrichment.

**Plan**
- Move the event LLM enrichment pipeline into `kita-platform/packages/resolution-agent`.
- Add Web UI configuration in KitaCon Console Settings for selecting local (Ollama) or cloud LLM providers.
- Switch `kita-platform` Web and Resolution Agent to consume the standalone Rust AKS via REST and read-only MCP (using a Tier 1 `AKS_READ_TOKEN`).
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

## BL-8 — Offline Cross-Source Mapping Enrichment (`bgm_id ↔ mal_id / tmdb_id`)

**Problem**  
Live sync run `#52043990882` revealed that upstream `Fribb/anime-lists` `anime-list-full.json` currently omits the `bangumi_id` field (containing `anidb_id`, `anilist_id`, `mal_id`, `themoviedb_id`, etc. instead), and occasionally returns transient HTTP 503 responses.

**Plan**
- Evaluate adding `bangumi-data` or an AniDB/MAL bridge table during the weekly GitHub Actions R2 snapshot build to populate `community_mappings` offline for a larger share of Bangumi subjects.
- Add retry/backoff for upstream mapping downloads while continuing to fail soft if an auxiliary mapping source is temporarily unavailable.

**Done when**
- Weekly R2 snapshots populate non-zero offline `community_mappings` linking Bangumi IDs to TMDB/MAL/AniList IDs.
