# ADR 0005: Search Latency, Romaji Name Normalization, Work Root Selection & Official Bangumi Position Tables

- **Status**: Accepted (Implemented)
- **Date**: 2026-12-27

## Context

During a real-world Resolution Agent stress test using the *CloverWorks Industry Panel* description against the live 724,319-subject Bangumi Archive snapshot (`2026-12-22.210341Z`) on TrueNAS, four concrete defects/gaps surfaced:

1. **Work Root Selection Bug (*Bocchi the Rock!*)**:
   - The *Bocchi the Rock!* Work (`aks_work_bbtw7qdwvfmotflvbo3kk3l5ve`) correctly grouped 5 entries (TV S1, TV S2, two recap movies, and a 2027 prequel movie), but chose `剧场总集篇孤独摇滚！ Re:` (2024 MOVIE) as its canonical root instead of TV S1 (2022-10-08).
   - Root cause: `has_internal_prequel` treated a `PREQUEL` edge to the **future-aired** 2027 movie as disqualifying TV S1, and recap/summary (`SUMMARY` / `FULL_STORY`) and side-story (`SIDE_STORY` / `MAIN_STORY`) entries were not penalized during root election.

2. **Incomplete Staff Position Code Table**:
   - Real Bangumi Anime credits frequently returned `Unknown (67)` (*Animation Work*), `Unknown (87)` (*Animation Producer*), `Unknown (84)` (*Design Manager*), `Unknown (56)` (*Assistant Production Manager*), `Unknown (42)` (*Production*), `Unknown (125)` (*Literary Producer*), etc. because `decode_staff_position` only had a partial handwritten table of ~45 codes.
   - Accurate role labels are critical for Resolution Agents disambiguating convention panelists against staff credits.

3. **Romaji Name Order & Long-Vowel Mismatches (`PERSON` / `CHARACTER`)**:
   - All 5 English anime titles matched verbatim, yet English names from the panel (`Sakuta Azusagawa`, `Mai Sakurajima`, `Rintaro Tsumugi`, `Honoka Kato`) returned 0 hits even though Bangumi stores their romaji aliases in Japanese family-name-first order (`Azusagawa Sakuta`, `Sakurajima Mai`, `Tsumugi Rintaro`, `Katou Honoka`).

4. **~400 ms Search Latency**:
   - Every `aks_search` call took ~385–435 ms on the 724k-subject snapshot because `ArchiveDb::search` used `WHERE norm_text = ?1 OR norm_text LIKE ?2`, preventing SQLite from using an optimal B-tree range scan across ~2.5M `name_lookup` rows and always executing FTS5 queries even after strong exact hits.

## Decisions

1. **Work Root Election Rules (`src/ingest/bangumi.rs`)**:
   - Classify nodes via directed graph relations before electing a root:
     - `SUMMARY` target / `FULL_STORY` source → `is_summary_node`
     - `SIDE_STORY` target / `MAIN_STORY` source → `is_side_story_node`
   - Only mark a subject as `has_earlier_prequel` when its prequel is neither a summary nor a side story AND aired on or before the subject (preventing future-aired prequels from demoting an already-aired TV S1).
   - Elect root by tuple minimum: `(is_summary, is_side_story, format != "TV", has_earlier_prequel, air_date, bgm_id)`.

2. **Full Official `bangumi/common` Position Table (`src/bangumi/codetables.rs`)**:
   - Populate all 296 official entries from `bangumi/common/subject_staffs.yml` across Anime (`1..182`), Game (`1001..1035`), Book (`2001..2017`), Music (`3001..3023`), and Real (`4001..4044`).
   - Use the official English label when present (falling back to official Chinese label when English is empty).
   - Continue returning `UNKNOWN_<code>` / `Unknown (<code>)` for any unrecognized future code (never fabricate).

3. **Romaji Name Order & Long-Vowel Normalization (`src/db/mod.rs`, `src/db/archive.rs`, `src/ingest/bangumi.rs`)**:
   - At **query time** (zero storage bloat) for `PERSON`/`CHARACTER` queries consisting of exactly 2 Latin tokens (`A B`), generate bounded, deduplicated exact-lookup variants: reversed order (`BA`), long-vowel folded forms (`ou/oo/ō/ô → o`, `uu/ū/û → u`, `oh → o`), and trailing-`o`/`u` long-vowel expansions (`kato → katou`).
   - At **ingest time**, index folded Latin `PERSON`/`CHARACTER` forms in `name_lookup` (weight `0.78`) and FTS when the folded form differs from the raw normalized string.
   - When FTS5 fallback runs and primary hits are empty for a 2-word Romaji query, also try the reversed variant in `persons_fts`/`characters_fts`.

4. **O(log N) B-Tree Exact/Prefix Scan & FTS5 Short-Circuit (`src/db/archive.rs`)**:
   - Replace `WHERE norm_text = ?1 OR norm_text LIKE ?2` with:
     1. Exact B-tree lookup: `WHERE norm_text = ?1 ORDER BY weight DESC LIMIT ?2`
     2. Romaji exact variants (only for `PERSON`/`CHARACTER` 2-word Latin queries)
     3. Exclusive upper-bound B-tree prefix range scan: `WHERE norm_text > ?1 AND norm_text < ?2 ORDER BY weight DESC LIMIT ?3` (using Unicode-safe `prefix_upper_bound`)
   - Short-circuit FTS5 trigram queries when B-tree exact/prefix results already satisfy `limit` with hits for every requested entity type.

## Consequences

- **Positive**:
  - Exact lookups drop from ~400 ms full table scan to single-digit milliseconds via B-tree seeks.
  - English Western-order guest/character names (`Mai Sakurajima`, `Sakuta Azusagawa`, `Rintaro Tsumugi`, `Honoka Kato`) match directly against Bangumi without requiring LLM pre-translation.
  - *Bocchi the Rock!* and similar franchises with future prequel movies or recap films elect TV S1 as canonical Work root.
  - Staff graphs expose accurate official labels (`Animation Work`, `Animation Producer`, `Design Manager`, `Assistant Production Manager`, etc.) directly to Resolution Agents and UIs.
- **Trade-offs**:
  - Very minor ingest-time increase in `name_lookup` rows for Latin `PERSON`/`CHARACTER` names containing long-vowel digraphs (`ou`/`oo`/`uu`).
  - Existing R2 snapshots must be rebuilt (via `Sync Bangumi Archive to R2`) to pick up the corrected *Bocchi* Work root and folded Romaji index rows; query-time latency, Romaji reversal, and official staff position labels take effect immediately on container upgrade.
