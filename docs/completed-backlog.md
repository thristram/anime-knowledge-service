# Completed Backlog

Completed backlog items moved out of [`backlog.md`](backlog.md) to keep the active queue focused.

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
