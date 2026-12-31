# ADR 0009 — Embedded Tantivy Search Engine, Single-Hop Expansion & Parallel Registry Queries

- **Status**: Accepted & Implemented (2026-12-30)
- **Context**: Production latency profiling from Cour iOS & AHS (`iad1`) against OCI-hosted AKS (`aks.thenoirclub.com`) + remote Neon Postgres (`us-east-2`) revealed two bottlenecks:
  1. **Search quality & latency**: SQLite FTS5 `trigram` strictly skips queries shorter than 3 characters (so 2-char CJK substrings like `锯人` missed `链锯人` / `电锯人`), lacked Chinese Pinyin full/initials indexing, lacked typo tolerance (`fulilin` → `芙莉莲`), mixed all 5 media types inside `subjects_fts` before filtering `ANIME`, used flat BM25 scores without popularity/rank boosting, and forced `1 + 7` HTTP hops when clients expanded matched studios/voice actors/characters into anime.
  2. **Serial Neon Postgres round-trips**: Detail, Work, Episodes, and Schedule handlers awaited multiple remote `RegistryStore` queries sequentially (~150–250ms per RTT), pushing cold detail latency to ~1.2–1.3s.

## Decision

### 1. Embed Rust `Tantivy` (`0.22`) + `pinyin` (`0.10`) Inside the Single `aks` Binary
Instead of introducing Elasticsearch (1–2 GB JVM RAM) or an external Meilisearch container, we embed **Tantivy** directly in `src/search/mod.rs`:
- **Zero R2 snapshot format breakage**: `SnapshotManager` keeps the existing `archive.db.zst` R2 distribution untouched. On snapshot load or R2 hot-swap, it opens `/data/snapshots/<version>/tantivy-v1` via `MmapDirectory` in `< 10ms` if `.ready` matches `TANTIVY_SCHEMA_VERSION`, or builds it once in a background `tokio::task::spawn_blocking` task (32 MB writer heap budget, ~48s for 1.08M docs on OCI, zero downtime while falling back to SQLite) and atomically swaps it in.
- **Custom Tokenizers & Fields**:
  - `cjk_ngram`: NFKC + lowercase + CJK 2-grams (and 1-grams for single-char queries) covering Han, Hiragana, Katakana, and Hangul — 2-char substring queries like `锯人` match all relevant anime with zero false positives.
  - `pinyin_raw` & `pinyin_initials`: Offline full pinyin, delimiter/suffix sub-pinyin (`葬送的芙莉莲` → `zangsongdefulilian` + `fulilian` + `fll`; `电锯人` → `dianjuren` + `juren` + `djr`), automatically bridging Traditional ↔ Simplified Chinese (`電鋸人` → `dianjuren`).
  - `latin_text`: NFKC + lowercase + Romaji long-vowel folding with `FuzzyTermQuery` / `FuzzyTermQuery::new_prefix` (Levenshtein distance 1–2 for typo tolerance like `fulilin` / `freiren`).
  - `entity_type` & `media_type` (`STRING`): Filtered directly inside Tantivy's `BooleanQuery`, preventing manga/CD entries from crowding out `ANIME` hits.
  - `popularity` (`FAST f64`): Precomputed from Bangumi `rank`, `score`, `format` (TV/MOVIE/WEB bonus), and anime credit/appearance counts, blended via `TopDocs::tweak_score`: `bm25 * (1.0 + 1.35 * popularity)`.

### 2. Single-Hop Fast Search (`fast: true`, `expandRelatedAnime: true`)
Add backwards-compatible flags to `POST /v1/search`:
- `fast: true`: Skips remote `RegistryStore` batch calls on search lists, serving entirely from local mmap Tantivy + local readonly SQLite (which already has `bgm_id` for cover URLs, scores, air dates, and broadcast metadata).
- `expandRelatedAnime: true`: Resolves top matched `PERSON` (credits + voiced characters) and `CHARACTER` (appearances) into deduplicated `ANIME` `SearchHit`s directly in local SQLite (`< 3ms`) with localized `matchReason` (e.g. `动画制作 · MAPPA`, `声优 · 种崎敦美（芙莉莲）`, `角色 · 芙莉莲（CV: 种崎敦美）`).
- Legacy `fallback: "live"` cache writes (`put_live_subject`, `upsert_external_ref`) are moved to background `tokio::spawn` so Neon writes never block HTTP responses.

### 3. Parallelize Remote `RegistryStore` Calls (`tokio::try_join!`)
Parallelize independent `RegistryStore` queries in `get_subject`, `get_work`, `get_subject_episodes`, and `get_anime_schedule` so cross-region Postgres RTTs overlap instead of stacking sequentially.

## Verified Production Impact (OCI, 1,081,804 Indexed Docs)
- Steady-state container RAM: **122.3 MiB** (same single Docker image).
- Live query latency (`fast: true, expandRelatedAnime: true`): `锯人` **16ms** (23 anime), `dianju` **25ms** (31 anime), `djr` **16ms** (22 anime), `fulilin` **22ms** (46 anime), `mappa` **23ms**, `种崎敦美` **26ms**.
