# ADR 0008 — Anime Broadcast Schedule, Multi-Cour Classification & Live Overlay

- **Status**: Accepted (Implemented)
- **Date**: 2026-12-27

## Context

Previously, `AnimeReactDownloadHelper` computed `xxxx年x月新番` client-side solely from the user's collected anime list using whole-month buckets (`Dec -> Jan`, `Mar-May -> Apr`, etc.). This had three limitations:

1. No full-catalog seasonal timetable endpoint for discovering new shows before collecting them.
2. Early-premiere anime (e.g. June 21) were misclassified as the prior cour (April) instead of the July cour.
3. Multi-cour (24-episode) and ongoing long-running series (e.g. *Detective Conan*, *One Piece*) lacked explicit continuation/run-type tags, and weekly Bangumi Archive snapshots introduce up to 7 days of lag right when new seasons launch (when TMDB typically has no entry yet).

## Decision

1. **Configurable early-premiere cutoff (`AKS_SEASON_CUTOFF_DAY`, default `10`)**:
   - `12/cutoff..=03/(cutoff-1)` → `01` (Dec dates roll to `year + 1`)
   - `03/cutoff..=06/(cutoff-1)` → `04`
   - `06/cutoff..=09/(cutoff-1)` → `07`
   - `09/cutoff..=12/(cutoff-1)` → `10`
   - Changing the cutoff requires updating one env var and rebuilding the snapshot — zero code changes.
   - **Finale grace window (`END_SEASON_GRACE_DAYS = 21`)**: `endSeason` uses pure calendar quarters shifted back by 21 days (NOT the early-premiere cutoff), clamped to `>= debutSeason`. Normal single-cour shows ending in late Mar/Jun/Sep/Dec or spilling up to ~3 weeks into the next month due to late starts/delays stay `SINGLE_COUR` (no false `CROSS_SEASON`).

2. **First-class `Subject.broadcast` object (`BroadcastInfo`)**:
   - Added to both `Subject` and `SubjectSummary` (without polluting Bangumi community `tags`).
   - Captures `originCountry`, `airYear`, `premiereMonth`, `debutSeason`, `endDate`, `endSeason`, `airingSeasons`, `airingSeasonsTruncated`, `courCount`, `runType` (`SINGLE_COUR` | `MULTI_COUR` | `LONG_RUNNING` | `UNKNOWN`), `isOngoing`, `broadcastWeekday` (`1..=7`), `broadcastTime`, `seasonCutoffDay`, and `scheduleTags`.
   - For long-running series (> 8 cours or ongoing), `airingSeasons` stores the first 4 seasons with `airingSeasonsTruncated: true` while schedule queries evaluate the full interval accurately.

3. **Archive Schema v3 (`anime_schedule_meta`) with v2 backwards compatibility**:
   - Precomputes and indexes schedule metadata offline during snapshot build (using `episodes` `MAIN` max `air_date` and parsed infobox `放送星期` / `放送时间` / `电视台` / `制片国家/地区`).
   - Older v2 snapshots remain supported via an automatic on-the-fly fallback.

4. **Multi-mode schedule query (`POST/GET /v1/anime/schedule` + MCP `aks_get_anime_schedule`)**:
   - Time filters (`years`, `seasons`, `premiereMonths`) combine with **OR** (union) and intersect (**AND**) with `formats` (default `["TV"]`), `originCountries` (default `["JP"]`), `weekdays`, `includeNsfw` (`false`), and `includeLongRunning` (`false`).
   - `seasonMode`: `"AIRING"` (default; includes cross-season continuations with contextual `isContinuing: true`) or `"DEBUT"` (debuting shows only).
   - `groupBy`: `"NONE"` | `"WEEKDAY"` (`1..=7` + `"unknown"`) | `"SEASON"`.

5. **Zero-wait `live_schedule_overlay` (eliminates 7-day lag without live query latency)**:
   - User schedule queries **never** call Bangumi Live or TMDB directly.
   - A lightweight background sync (`aks schedule sync`, `POST /v1/admin/schedule/sync`, or `SCHEDULE_SYNC_INTERVAL_SECONDS=21600`) calls `GET /calendar` + paginated `POST /v0/search/subjects` (`sort=match`, 20/page up to 240 items covering current + next season with Bangumi official `meta_tags`), enriches any remaining tagless `/calendar` entries from `archive.db` or `/v0/subjects/{id}` `meta_tags`, and batch-upserts into `registry.live_schedule_overlay` (SQLite or Neon Postgres `UNNEST` in 1 round-trip).
   - Schedule queries merge local `archive.db` + `live_schedule_overlay` + `external_refs` (`MANUAL_PINNED`) in `< 10 ms` (local SQLite mirror), exposing `overlaySyncedAt` and `meta.freshness`.
   - TMDB lookups are strictly decoupled from schedule queries (new-season anime render seamlessly with Bangumi data alone).

6. **Strict `meta_tags`-driven `originCountry` (Zero Script/Weekday Guessing — Updated 2027-01-02)**:
   - Bangumi's official region taxonomy lives in `meta_tags` (e.g. `["TV", "日本"]`, `["TV", "中国"]`, `["欧美"]`, `["韩国"]`). Both offline ingest (`src/ingest/bangumi.rs`) and live Bangumi parsing (`src/providers/bangumi.rs`) preserve `meta_tags` alongside user `tags`.
   - `infer_origin_country` strictly requires explicit region evidence: `infobox` country hint → `meta_tags`/region `tags` (`CN`/`KR`/`US`/`JP`, with non-JP prioritized to block Japanese-dubbed foreign shows) → explicit Japanese TV station (`TOKYO MX`, `NHK`, etc.).
   - Script heuristics (kana/simplified Chinese) and `/calendar` weekday defaults are **intentionally disallowed**: entries with no explicit region metadata remain `"UNKNOWN"` (surfaced under 「其他」 in downstream clients rather than polluting `"JP"`).
