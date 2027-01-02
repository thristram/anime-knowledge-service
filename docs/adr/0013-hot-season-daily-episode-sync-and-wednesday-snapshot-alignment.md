# ADR 0013 — Hot-Season Daily Episode Sync, Detail Overlay Merge & Wednesday Snapshot Alignment

- **Status**: Accepted & Implemented (2027-01-02)
- **Related ADRs**:
  - [ADR 0008](0008-anime-broadcast-schedule-and-live-overlay.md) — Anime Broadcast Schedule, Strict `meta_tags` `originCountry` & Live Overlay
  - [ADR 0010](0010-local-sqlite-registry-mirror-and-single-hop-work-members.md) — Local SQLite Registry Mirror (`MirroredRegistryStore`)
  - [ADR 0012](0012-dynamic-air-status-is-ongoing-and-episode-count-heuristics.md) — Dynamic `airStatus` / `isOngoing` & `mainEpisodeCount`

---

## 1. Context & Observed Failure Mode

Live production inspection of *Monogatari Series: Off & Monster Season — Wazamonogatari (Karen Ogre)* (`bgm_id = 567936`, `aks_subj_x6qupkhpezop3lznh435adxrnq`) revealed three freshness gaps between Bangumi Live and AKS detail/library reads:

1. **Weekly Snapshot Schedule Misalignment (6–13 Days of Avoidable Lag)**:
   - `bangumi/Archive` publishes its weekly snapshot every **Tuesday around `21:04 UTC`** (`dump-2026-12-22.210341Z.zip`, `dump-2026-12-29.210402Z.zip`).
   - `.github/workflows/sync-bangumi-r2.yml` previously ran every **Monday at `06:00 UTC`** (`0 6 * * 1`), missing Tuesday's dump by 39 hours and leaving OCI serving a 10–13 day old `archive.db`.
2. **In-Season Episode Corrections Cannot Wait for Weekly Dumps**:
   - Before premiere, Bangumi editors frequently enter placeholder episode lists (e.g., 12 weekly placeholders from `2026-12-31` to `2027-03-18` for *Karen Ogre*), then revise the entry once it airs (2 actual episodes on `2026-12-31` with titles `かれんオウガ 其ノ壹` / `其ノ貮`).
   - Even after `live_schedule_overlay` pulled `totalEpisodes = 2` from Bangumi `/v0/search/subjects`, `GET /v1/subjects/{id}` and `POST /v1/subjects/batch` never merged `live_schedule_overlay`, and no background job refreshed `/v0/episodes` for hot-season shows.
3. **Downward Episode Corrections Blocked by Legacy Guard**:
   - `get_subject`, `batch_subjects`, and `get_subject_episodes` previously ignored locally cached `live_episodes` on `refresh=snapshot` AND required `live_episodes.len() >= archive_episodes.len()`, rejecting valid downward corrections (`12 -> 2`).

---

## 2. Decision — Cold/Hot Tiered Freshness Architecture

We separate the 724k-subject catalog into two clean freshness tiers while preserving **zero live upstream latency on user requests**:

### Tier 1 — Cold Catalog (99.5% of DB): Weekly Wednesday Snapshot
- Update `.github/workflows/sync-bangumi-r2.yml` to **`cron: "0 2 * * 3"` (Wednesday `02:00 UTC`)**, ~5 hours after Bangumi Archive's Tuesday dump.
- Offline ingest (`src/ingest/bangumi.rs`) preserves Bangumi official `meta_tags` alongside top user `tags`, so historical seasons inherit authoritative `originCountry` automatically upon R2 hot-swap.

### Tier 2 — Hot Seasonal Catalog (~150–180 Current + Upcoming Anime): Daily Background Sync to Neon + Local SQLite Mirror
1. **Schedule Overlay Metadata (`live_schedule_overlay`)**:
   - Background `sync_schedule_overlay` (every 6h or via `POST /v1/admin/schedule/sync`) fetches `/calendar` + paginated `/v0/search/subjects` (`sort=match`, up to 240 items with official `meta_tags`) + `/v0/subjects/{id}` for untagged `/calendar` rows, and **atomically replaces** `live_schedule_overlay` inside a single transaction (guarded against empty upstream responses) in Neon Postgres and local SQLite mirror (`14d` TTL) so stale prior-season `/calendar` ghost rows are immediately pruned.
2. **Daily Throttled Episode Refresh (`live_episodes`)**:
   - At the end of `sync_schedule_overlay`, AKS inspects existing `live_episodes` in batch and refreshes `/v0/episodes?subject_id={bgm_id}` for hot-season entries whose cache is missing, expired, older than **24 hours**, or whose `MAIN` episode count disagrees with the overlay's latest `totalEpisodes` (capped at 200 subjects per run, rate-limited by `ProviderGuard` at 5 req/s).
   - Non-empty results are persisted via `put_live_episodes(..., 48h TTL)` into both local SQLite mirror and Neon Postgres (`~220 KB` total steady-state footprint; auto-expires cleanly once shows leave the active season window and enter the weekly Wednesday `archive.db`).
   - `ScheduleSyncResponse` exposes `episodesRefreshed` for observability.
3. **Zero-RTT Local Hydration on Detail & Batch Reads**:
   - `RegistryStore` adds `get_schedule_overlay(aks_id)` and `get_schedule_overlay_batch(aks_ids)` (served `< 0.1ms` from local SQLite mirror).
   - `get_subject` and `batch_subjects` merge unexpired `live_schedule_overlay` fields (`totalEpisodes`, `airDate`, `score`, `rank`, `images`, `broadcast`) on top of `archive.db`, and can even hydrate brand-new seasonal subjects directly from `live_schedule_overlay` before the Wednesday snapshot arrives.
   - `get_subject`, `batch_subjects`, and `get_subject_episodes` always prefer unexpired, non-empty locally cached `live_episodes` over stale `archive.db` episodes — even when `refresh=snapshot` (zero upstream network calls) and even when the episode count shrinks (`12 -> 2`).

---

## 3. Consequences

- **Positive**:
  - User-facing `GET /v1/subjects/{id}` and `POST /v1/subjects/batch` remain `< 5ms` pure local SQLite reads with zero Bangumi HTTP calls in the hot path.
  - Current and upcoming seasonal anime reflect Bangumi episode-count revisions, delays, and episode titles within 24 hours (and immediately on `totalEpisodes` mismatch during 6-hour overlay syncs).
  - Weekly R2 snapshots lag Bangumi Archive by ~5 hours instead of 6–13 days.
  - Neon storage impact is bounded (~220 KB) and self-cleaning via 48h TTLs.
- **Trade-offs**:
  - The first daily `sync_schedule_overlay` pass takes ~30–40 seconds in the background to refresh ~150–180 hot-season episode lists at 5 req/s; subsequent 6-hour syncs within the same 24h window skip already-fresh entries and finish in ~2–3 seconds.
