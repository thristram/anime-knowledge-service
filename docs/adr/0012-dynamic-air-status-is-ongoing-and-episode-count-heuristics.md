# ADR 0012 — Dynamic `airStatus` / `isOngoing` Evaluation, `mainEpisodeCount` & Date Precision Heuristics

- **Status**: Accepted & Implemented (2027-01-01)
- **Related ADRs**:
  - [ADR 0008](0008-anime-broadcast-schedule-and-live-overlay.md) — Anime Broadcast Schedule & Schema v3 Metadata
  - [ADR 0010](0010-local-sqlite-registry-mirror-and-single-hop-work-members.md) — Local SQLite Registry Mirror

---

## 1. Context & Observed Production Bugs

AKS is the canonical source of truth for downstream anime clients (`AnimeHostService`, `Cour` iOS, `AnimeReactDownloadHelper`, `KitaCon`). Live production usage of `Cour` against the 724k-subject Bangumi Archive snapshot revealed four systematic data-semantics defects:

1. **Bangumi `total_episodes` SP/OVA Inflation (696+ finished anime affected)**:
   - Bangumi's wiki-edited `eps` field (`subjects.total_episodes`) frequently counts BD/OVA `SP` episodes alongside `MAIN` broadcast episodes (e.g., *Dropkick on My Devil* `total=12` vs `11 MAIN + 2 SP`; *Mini Dragon* `total=21` vs `13 MAIN + 8 SP`; *Amagi Brilliant Park* & *Miss Kobayashi's Dragon Maid* `total=14` vs `13 MAIN + 8 SP`; *AIR* `total=13` vs `12 MAIN + 1 SP`; *×××HOLiC* `total=24` vs `23 MAIN + 1 SP`).
   - Because AKS did not expose authoritative `broadcast.airStatus`, `mainEpisodeCount`, or `airedEpisodeCount`, downstream BFFs guessed airing status via `airedMainEpisodes < totalEpisodes`, falsely classifying finished anime from 2005–2021 as `AIRING` (`连载中`) and preventing progress bars from ever reaching `100%`.
2. **Stale Static `anime_schedule_meta.is_ongoing` Flags (3,847 rows in `archive.db`)**:
   - Previously, `is_ongoing` was computed once during weekly `archive.db` ingestion and persisted statically.
   - Live audit of `archive.db` (`2026-12-22.210341Z`) found `3,847` rows marked `is_ongoing = 1`:
     - `977` `MOVIE` + `2` `OVA` + `2,687` `OTHER` + `2` `UNKNOWN_*` rows (non-serial formats with missing `total_episodes` and `air_date > 540 days` ago).
     - Historical `TV`/`WEB` antiques with missing `total_episodes` and zero episode dates (e.g., 1993 *Madeline*, 2010 *Annoying Orange*).
     - Finite `60+`-episode series that finished airing between weekly archive rebuilds remained frozen as `is_ongoing = true` (and had their `end_date` cleared to `NULL` at ingest time).
3. **Premiere Date Precision Fabrication**:
   - `normalize_bangumi_date` previously padded partial dates (`"2027"` → `"2027-01-01"`, `"2027-04"` → `"2027-04-01"`), destroying whether the exact day or month was actually known and pushing year-only TBA announcements into Q1 Winter schedules.

---

## 2. Decisions

### Decision 1 — 100% Serve-Time Dynamic `isOngoing` & `airStatus` (`src/schedule.rs`)
Every served `Subject` and `SubjectSummary` (`get_subject`, `batch_subjects`, `get_anime_schedule`, `raw_to_summary`) dynamically recomputes **`broadcast.isOngoing`** and **`broadcast.airStatus`** (`"UPCOMING"` | `"AIRING"` | `"FINISHED"`) against `Utc::now().date_naive()` via `reconcile_broadcast_and_episodes(...)` — **never blindly trusting the static `anime_schedule_meta.is_ongoing` column**.

#### Dynamic `compute_dynamic_is_ongoing(...)` Algorithm
1. **Serial Format Gate**: Only `TV` and `WEB` can be `is_ongoing = true`. All other formats (`MOVIE`, `OVA`, `OTHER`, `MUSIC_VIDEO`, `UNKNOWN_*`) return `false`.
2. **Must Have Premiered**: Future `air_date` (or missing `air_date` with no episode dates) returns `false`.
3. **Normal Seasonal Series (`< 60` episodes)**: Always `is_ongoing = false`. Their day-to-day `UPCOMING` → `AIRING` → `FINISHED` transition is governed directly by `airStatus` with zero grace lag.
4. **Long-Running Series (`>= 60` episodes or unbounded `total_episodes == None`)**:
   - Let `latest_signal = max(broadcast.end_date, max_main_episode_date)`.
   - Grace window:
     - `ONGOING_LONG_RUNNER_GRACE_DAYS = 90` days for unbounded (`total_episodes == None`) or ultra-long-runners (`>= 100` eps, e.g. *Pokemon Horizons*, *Doraemon*, *Crayon Shin-chan*, *Detective Conan*).
     - `ONGOING_FINITE_LONG_GRACE_DAYS = 30` days for finite `60..=99`-ep series.
   - If `latest_signal` exists: `is_ongoing = (latest_signal >= today - grace)`.
   - If `latest_signal` is `None` (e.g., lean query without `include=episodes` on legacy snapshot where `end_date` was cleared):
     - For `total_episodes >= 60` with full `air_date`: estimate `est_end = start_date + (eps - 1) * 8 days` (`LONG_RUNNER_EST_DAYS_PER_EP = 8`, accounting for ~15% holiday/special broadcast breaks) and check `est_end >= today - grace`.
     - For `total_episodes == None` with zero episode signals: return `false` (eliminates eternal-ongoing antiques like 1993 *Madeline*).
5. **Preserve `end_date` on Ingest**: Future `archive.db` builds keep `end_date` populated even when `is_ongoing = true` (only clearing `end_season`), ensuring serve-time dynamic evaluation always has the freshest known episode date even without `include=episodes`.

#### Dynamic `compute_air_status(...)` Algorithm
1. **Future `air_date`** (full date `> today`, `YYYY-MM > today_ym`, `YYYY > today_year`, or year-only/legacy `YYYY-01-01` TBA with `0` episodes) → **`"UPCOMING"`**.
2. **Single-release formats (`MOVIE`, `OVA`, `MUSIC_VIDEO`)** on or after release date (unless an explicit future `MAIN` episode exists) → **`"FINISHED"`**.
3. **Dynamic `is_ongoing == true`** → **`"AIRING"`**.
4. **Explicit future `MAIN` episode (`max_main_episode_date > today`)** → **`"AIRING"`** (handles delayed/hiatus finales even if initial `estimated_end_date` passed).
5. **Known `effective_end = max(end_date, max_main_episode_date)`**:
   - Strictly in the past (`effective_end < today`) → **`"FINISHED"`** (immune to SP-inflated `total_episodes`).
   - Ending today or later → `"FINISHED"` only if `aired_episode_count >= target`, else `"AIRING"`.
6. **Fallback when no `end_date`**: `"FINISHED"` if `aired >= target` or premiere is `> 180` days old, else `"AIRING"`.

### Decision 2 — Authoritative `mainEpisodeCount` & `airedEpisodeCount` on `Subject`
Expose optional `mainEpisodeCount` and `airedEpisodeCount` on `Subject` whenever episodes are hydrated (`get_subject`, `batch_subjects`):
- `mainEpisodeCount`: exact count of `episode_type == "MAIN"` episodes.
- `airedEpisodeCount`: count of `MAIN` episodes aired as of `today` (handling sparse missing episode dates via `airStatus == "FINISHED"` or `idx < last_explicitly_aired_idx`).
- Downstream BFFs (e.g., AHS) keep raw `totalEpisodes` for airing/upcoming shows, and prefer `mainEpisodeCount` for `FINISHED` shows so progress tracking aligns 1:1 with the trackable `MAIN` episode list.

### Decision 3 — Preserve Date Precision in `normalize_bangumi_date`
`normalize_bangumi_date` (`src/bangumi/infobox.rs`) now preserves exact source precision:
- Full date → `YYYY-MM-DD`
- Year + month → `YYYY-MM` (no fabricated `-01`)
- Year only → `YYYY` (no fabricated `-01-01`; `compute_broadcast_info` leaves `debut_season = None` and `broadcast_weekday = None` so TBA shows never pollute Winter Q1).

---

## 3. Known Edge Cases & Future Pitfalls (Reference Checklist)

Because Bangumi Archive does not provide a native boolean `status = AIRING | FINISHED | HIATUS` field, this heuristic is intentionally documented with its **known failure modes** for future debugging:

| Edge Case / Pitfall | Why It Happens | Current Behavior | Future Mitigation If Hit |
| --- | --- | --- | --- |
| **Long Hiatus (`> 90` days) on an Ultra-Long-Runner** (e.g. *ONE PIECE* pausing 6 months, *Hunter × Hunter*) | `max_main_episode_date` falls `> 90` days behind `today` while the show is technically on hiatus rather than permanently ended. (Live example: `archive.db 2026-12-22` has *ONE PIECE* `max_ep_date = 2025-12-28`.) | Flips to `is_ongoing = false` / `airStatus = "FINISHED"` during the >90-day hiatus, then flips back to `AIRING` automatically once Bangumi adds a new episode date. | Introduce an optional `HIATUS` state or consume TMDB/AniList/MAL explicit series `status` (`Returning Series` / `Ended`) into `registry` overlay. |
| **Daily / Multi-Ep-Per-Week Shorts with Missing Episode Dates** (e.g., 1994 *Oyako Club* with `total_episodes = 1818`, `episodes = 0`) | Without episode dates, `est_end = start + (eps - 1) * 8 days` assumes weekly cadence (~45 eps/yr), projecting 1,818 daily 5-minute shorts ~40 years into the future (`2029`). | Shows `is_ongoing = true` if Bangumi has zero `episodes` rows for it. | Cross-check `duration` (`< 10 min`) or enrich `end_date` from MAL/AniList/TMDB when `episodes` is empty and `total_episodes >= 200`. |
| **Monthly / Irregular Release Cadence (`< 60` eps)** (e.g., 12-ep OVA/WEB released once per month over 1 year) | When Bangumi hasn't entered future episode dates yet, `estimated_end_date = start + (eps - 1) * 7 days` underestimates end date to ~3 months instead of 12 months. | May prematurely flip to `FINISHED` between month 4 and the next episode entry, then flip back to `AIRING` when future ep dates appear. | Fetch live Bangumi `/v0/episodes` on demand or rely on `live_schedule_overlay` / external `status` field. |
| **Incomplete Bangumi Archive Episode Lists on Finished Historical Anime** (e.g., 1979 *Doraemon* `total=1787` vs `1110 MAIN` entered) | Bangumi community never entered all 1,787 episodes. | `mainEpisodeCount = 1110` matches the 1,110 trackable episodes in Cour, while raw `totalEpisodes = 1787` remains available on AKS. | Keep both `totalEpisodes` and `mainEpisodeCount` on AKS so metadata consumers see `1787` while episode trackers use `1110`. |
| **Legacy `archive.db` Rows Where `end_date` Was Cleared to `NULL`** | Existing `2026-12-22` snapshot cleared `end_date` for rows that were `is_ongoing = 1` at build time. | Resolved immediately on endpoints with `include=episodes` (reads `max_main_episode_date`) and approximated via `8 days/ep` on lean endpoints; fully resolved on the next weekly `archive.db` rebuild. | Next weekly GitHub Actions snapshot rebuild will populate `end_date` for all rows automatically. |
| **Bangumi Placeholder Sentinel Dates** (e.g., *Detective Conan* `2099-01-01`) | Community editors insert far-future sentinel episode dates to keep unbounded shows active. | Works seamlessly today (`2099-01-01 >= today - 90d` → `is_ongoing = true`, `AIRING`), but `end_date` displays `"2099-01-01"` if rendered raw. | Never render `end_date` when `is_ongoing == true` or `year >= 2090`. |

---

## 4. Consequences

- **Positive**:
  - Zero stale airing status across seasonal transitions — shows automatically transition `UPCOMING → AIRING → FINISHED` on the exact day without snapshot rebuilds.
  - Eliminates `3,668+` false `is_ongoing = 1` flags across `MOVIE`/`OVA`/`OTHER` and antique missing-metadata entries immediately on read.
  - Fixes `696+` SP-inflated finished anime progress/status bugs at the canonical source of truth.
- **Trade-offs**:
  - Heuristic relies on Bangumi `air_date` and episode dates until/unless an authoritative external `series_status` (`AIRING`/`HIATUS`/`FINISHED` from AniList/MAL/TMDB) is ingested into AKS (tracked as a clean future enhancement if any edge case in Section 3 becomes user-visible).
