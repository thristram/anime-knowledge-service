# Requirements

## Functional Requirements

### FR-1 — Opaque Deterministic Identity & Legacy Translation
- Issue prefix-typed, URL-safe, opaque base32 IDs derived via UUIDv5 with a fixed namespace: `aks_work_*`, `aks_subj_*`, `aks_ep_*`, `aks_person_*`, `aks_char_*`.
- Never expose raw provider integers as primary keys.
- Provide `POST /v1/resolve/external` supporting `bangumi`, `tmdb`, `mal`, `anilist`, `anidb`, `mikanani`, `legacy_host_subject` (decode legacy obfuscation), and `legacy_host_episode` (invert historical Host `reverseNumericId` bug via encode).
- Support `entity_redirects` so merged IDs transparently resolve to the surviving canonical ID with `meta.redirectedFrom` and `redirects` in batch responses.

### FR-2 — Bangumi Archive Ingestion & Retention Policy
- Ingest from either a local drop-folder (`imports/<version>/READY`), explicit CLI `--input`, or automatic download of the latest `bangumi/Archive` GitHub Release zip (using `GITHUB_TOKEN` when present) plus `Fribb/anime-lists`.
- Retain **100%** of `subjects` across all 5 media types (`BOOK`, `ANIME`, `MUSIC`, `GAME`, `REAL`), normalized metadata, top 20 user tags **plus Bangumi official `meta_tags`** (preserving region taxonomy `日本`/`中国`/`欧美`/`韩国`), parsed infobox fields/aliases, and summary capped at 2,000 chars. Do not store raw `infobox` wiki text or `score_details`.
- Retain **100%** of `episodes` belonging to `ANIME` (`type=2`) and `REAL` (`type=6`); skip `MUSIC` (`type=3`) CD tracks and book chapters.
- Retain **100%** of `persons`, `characters`, and all available relation edge tables (`subject_relations`, `subject_persons`, `subject_characters`, and optional `person_characters`) with bidirectional indexes.
- Decode Bangumi numeric codes using deterministic code tables; represent unknown codes as `UNKNOWN_<code>`.

### FR-3 — Dual SQLite Storage & Multi-Language Search
- Store immutable archive data in `archive.db` (read-only, `PRAGMA query_only = ON`, `mmap_size`, `quick_check` smoke test before activation).
- Store mutable state in `registry.db` (WAL mode) behind the async `RegistryStore` trait so Postgres can be swapped in without domain changes.
- Support normalized multi-language search across original, Chinese, English titles, aliases, and Romaji/Pinyin via an embedded **Tantivy** mmap index (`tantivy-v1`, persisted alongside `archive.db` with automatic SQLite `name_lookup` + FTS5 fallback):
  - CJK 2-gram + 1-gram tokenization so 1–2 char CJK substring queries (e.g., `锯人`) match reliably.
  - Chinese Pinyin full/sub-segment/initials (`dianju`, `djr`, `fll`), Traditional↔Simplified bridging (`電鋸人` ↔ `电锯人`), and Levenshtein typo tolerance (`fulilin`, `freiren`).
  - Native `entityType` / `mediaType` filtering, popularity/rank-weighted BM25 scoring, optional `fast: true` (skipping remote `RegistryStore` round-trips), and `expandRelatedAnime: true` (single-hop local SQLite expansion of matched studios/voice actors/characters into anime with `matchReason`).

### FR-4 — Snapshot Distribution (Local + Cloudflare R2)
- Build into a staging path, verify integrity and non-empty FTS5 index, then atomically replace `active.json` via rename and swap the in-memory `Arc<RwLock<Option<Arc<ArchiveDb>>>>`.
- Support Cloudflare R2 (`SNAPSHOT_SOURCE=r2` or `--upload-r2`) via AWS SigV4 (`PUT`, `GET`, `HEAD`): compress with `zstd`, publish SHA256-verified `snapshots/<version>/archive.db.zst` and `manifest.json`.
- Reject corrupt downloads on SHA256 mismatch without interrupting the active snapshot.

### FR-5 — Live Provider Proxies & 3-Tier Cross-Source Matcher
- Support Bangumi API (`v0` + `next.bgm.tv/p1` image fallback), TMDB API v3, and Jikan v4 (MAL) with per-provider rate limiting, request timeouts, negative caching, and circuit breakers.
- On `fallback=live` or `refresh=auto|live`, cache live images/episodes/subjects into `registry.db` and assign deterministic `aks_*` IDs immediately.
- Match external IDs via 3 tiers: (1) `community_mappings` (`Fribb/anime-lists`), (2) API scoring + Bangumi `PREQUEL` chain traversal for TMDB `seasonNumber`/`episodeOffset`, (3) `MANUAL_PINNED` overrides.
- Enforce merge precedence: `MANUAL_PINNED` > `REJECTED` > `AUTO_VERIFIED` > `CANDIDATE`. Never overwrite `MANUAL_PINNED` or re-add `REJECTED` auto-matches.

### FR-6 — Standardized REST API & OpenAPI 3.1
- Wrap domain responses in `ApiEnvelope<T> { meta: { knowledgeVersion, freshness, redirectedFrom?, warnings[] }, data: T }`.
- Expose full CRUD-read/search/batch/episodes/people/characters/resolve/mapping/sync/work-propose/ingest routes plus `/health`, `/ready`, and `/openapi.json` (OpenAPI 3.1).
- Cap `POST /v1/subjects/batch` at 200 IDs and paginate person credits, voiced characters, and character appearances.

### FR-7 — Read-Only MCP Server
- Expose 9 strictly read-only tools over both stdio JSON-RPC 2.0 (`aks mcp`) and HTTP (`POST /mcp`).
- Never expose write/admin endpoints, external API keys, or raw filesystem paths through MCP.
- Always include `knowledgeVersion` and explicit `personCharactersAvailable` capability flags.

### FR-8 — Offline Work Materialization & Attribution
- During snapshot build (`ARCHIVE_SCHEMA_VERSION = 2`), materialize default Anime `Work` groupings (`archive_works`, `archive_work_members`, `works_fts`) via bounded (≤ 50 members) strong-relation connected components (`PREQUEL`, `SEQUEL`, `SUMMARY`, `FULL_STORY`, `SIDE_STORY`, `MAIN_STORY`, `ALTERNATIVE_VERSION`), excluding non-anime media, `ADAPTATION`, `SAME_SETTING`, and `SPINOFF`.
- Persist cross-Work edges in `archive_work_relations` and precompute Character→Work prominence (`archive_character_works`: `highest_role`, `anime_member_count`, `matched_subject_ids`, `prominence_score`, `is_default_primary`).
- Allow manual overrides in `registry.db` (`PUT /v1/works/{workId}` and `PUT /v1/characters/{characterId}/primary-work`) that survive snapshot rebuilds without hiding objective appearances.
- Retain `POST /v1/works/propose` for on-demand proposal inspection (always `reviewRequired: true`).

### FR-9 — Anime Broadcast Schedule, Multi-Cour Tags & Live Overlay
- Compute and expose first-class `broadcast` metadata (`BroadcastInfo`) on `Subject` and `SubjectSummary` (`originCountry`, `airYear`, `premiereMonth`, `debutSeason`, `endDate`, `endSeason`, `airingSeasons`, `airingSeasonsTruncated`, `courCount`, `runType`, `isOngoing`, `broadcastWeekday`, `broadcastTime`, `seasonCutoffDay`, `scheduleTags`).
- Use a configurable early-premiere cutoff day (`AKS_SEASON_CUTOFF_DAY`, default `10`) so e.g. June 21 premieres map to the July (`YYYY-07`) cour while December ≥ 10 premieres roll into `(year+1)-01`.
- Persist precomputed `anime_schedule_meta` in Archive Schema v3 (with automatic on-the-fly fallback for v2 snapshots).
- Provide `POST /v1/anime/schedule`, `GET /v1/anime/schedule`, and read-only MCP `aks_get_anime_schedule` supporting union (OR) queries across `years[]`, `seasons[]`, and `premiereMonths[]`, intersected with `formats` (default `["TV"]`), `originCountries` (default `["JP"]`), `weekdays`, `includeNsfw` (`false`), and `includeLongRunning` (`false`).
- Support `seasonMode` (`"AIRING"` default returning cross-season continuations with contextual `isContinuing: true`, or `"DEBUT"`), and `groupBy` (`"NONE"`, `"WEEKDAY"`, `"SEASON"`).
- Maintain a lightweight `live_schedule_overlay` table in `RegistryStore` (SQLite + Neon Postgres, mirrored locally) synced out-of-band from Bangumi `/calendar` + paginated `/v0/search/subjects` (`sort=match`, with official `meta_tags`) via `POST /v1/admin/schedule/sync`, `aks schedule sync`, or `SCHEDULE_SYNC_INTERVAL_SECONDS`, plus daily (24h-throttled, 48h TTL) background `live_episodes` sync for hot current/upcoming season anime.
- Merge unexpired local `live_schedule_overlay` and non-empty `live_episodes` into `GET /v1/subjects/{id}`, `POST /v1/subjects/batch`, and `GET /v1/subjects/{id}/episodes` (including downward episode-count corrections such as `12 -> 2` even on `refresh=snapshot`). User read queries MUST never block on live Bangumi or TMDB calls.
- Classify `originCountry` strictly from explicit metadata (`infobox` country hint, Bangumi `meta_tags`/region `tags`, or explicit Japanese TV station); untagged entries return `"UNKNOWN"` rather than being guessed as `"JP"`.
- Align weekly GitHub Actions R2 snapshot builds to Wednesday `02:00 UTC` (`0 2 * * 3`), shortly after Bangumi Archive's Tuesday `~21:04 UTC` dump release.

## Non-Functional Requirements

- **Zero LLM dependency**: No local model runtime, Ollama, or LLM API calls required for startup, `/ready`, or any endpoint.
- **Portability**: Single Rust binary (`x86_64` and `arm64`) with bundled SQLite + FTS5.
- **Security**: All provider secrets come from environment variables. Binding outside loopback requires `AKS_AUTH_TOKEN` (≥ 32 chars) checked with constant-time comparison on all `/v1/*` routes. Container runs as non-root user `aks` (`uid 1000`).
- **Performance & footprint**: Read queries target low single-digit millisecond latency against local SQLite with OS page cache; container memory stays minimal without keeping full JSONL datasets in RAM.
- **Resilience**: Upstream outages fail open to local snapshot data with warnings. Failed ingests record `FAILED` in `ingest_history` and leave the active snapshot untouched.
- **Observability**: Structured `tracing` logs (stderr in `mcp` mode to keep stdio framing clean), `/health`, `/ready`, `/v1/status`, and `/v1/admin/ingest/status`.
