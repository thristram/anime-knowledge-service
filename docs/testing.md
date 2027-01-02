# Testing

## Commands

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release --locked
```

CI (`.github/workflows/ci-and-docker.yml`) runs formatting, strict Clippy, and all unit + integration tests before building the multi-arch Docker image.

## Test Inventory

### Unit Tests (`src/`)

| Test | File | Verifies |
| --- | --- | --- |
| `deterministic_aks_ids_are_opaque_and_valid` | `src/identity.rs` | Determinism, entity-type separation, base32 format validation |
| `legacy_host_subject_and_episode_roundtrip` | `src/identity.rs` | Legacy Host subject decode and episode encode inversion |
| `legacy_known_vectors` | `src/identity.rs` | Exact numeric parity with `uniqueIdHelper.js` |
| `unknown_codes_are_never_fabricated` | `src/bangumi/codetables.rs` | Unknown codes return `UNKNOWN_<code>` |
| `known_codes_decode_cleanly` | `src/bangumi/codetables.rs` | Media, platform, relation, strong-relation, episode, and official staff position decoders |
| `parses_multiline_infobox` | `src/bangumi/infobox.rs` | Multiline alias block, zh/en names, air date, eps, website, duration |
| `parses_broadcast_fields_from_infobox` | `src/bangumi/infobox.rs` | Broadcast weekday, time, TV station, and origin country hint extraction |
| `test_prefix_upper_bound_and_romaji_variants` | `src/db/mod.rs` | Unicode prefix upper bounds, long-vowel folding, and 2-word Romaji order reversal/expansion |
| `test_normalize_r2_endpoint_strips_bucket_suffix` | `src/config.rs` | Strips accidental trailing `/{bucket}` from `R2_ENDPOINT` |
| `test_select_latest_bangumi_asset_*` / `test_extract_fribb_*` | `src/ingest/bangumi.rs` | Latest non-partial Bangumi dump selection and Fribb object/scalar TMDB parsing |
| `test_season_cutoff_day_10_rules` / `test_multi_cour_and_long_running_classification` / `test_origin_country_and_hybrid_or_query` / `test_dynamic_air_status_and_is_ongoing_heuristics` / `test_legacy_year_only_tba_filter` / `test_chinese_original_title_not_classified_as_jp` / `test_unbounded_new_premiere_not_marked_ongoing_or_long_running` | `src/schedule.rs` | Configurable season cutoff (`10`), cross-season/long-running cour tagging, dynamic serve-time `airStatus`/`isOngoing` heuristics, legacy `YYYY-01-01` TBA exclusion, `CN` vs `JP` origin inference, and `>= 365 day` long-running gate |
| `parses_partial_bangumi_dates_without_fabricating_day` | `src/bangumi/infobox.rs` | Preserves `YYYY`, `YYYY-MM`, and `YYYY-MM-DD` date precision without fabricating `-01` |
| `test_tantivy_cjk_2gram_pinyin_initials_typo_and_media_filter` | `src/search/mod.rs` | Embedded Tantivy index build/reload, 2-char CJK substring (`锯人`), Traditional↔Simplified (`電鋸人`), Pinyin full/prefix/initials (`dianju`, `djr`, `fll`), typo tolerance (`fulilin`, `freiren`), `ANIME` media filtering, and person/character matching |
| `test_mirrored_registry_sync_and_write_through` | `src/db/mirrored_registry.rs` | Full primary→local SQLite mirror sync, local-only read serving, and synchronous Write-Through durability for curated `external_refs` |

### End-to-End Integration Tests (`tests/aks_integration.rs`)

1. **`full_m1_m2_end_to_end`** builds a synthetic multi-media Bangumi fixture + Fribb mappings JSON, spins up local mock servers for Bangumi, TMDB, Jikan, and Cloudflare R2, and verifies retention rules, R2 SigV4+zstd hot pull, health/ready/OpenAPI/auth, short CJK & live fallback search, cross-media person graph, legacy ID translation, `MANUAL_PINNED` precedence & redirects, Work proposals, and MCP JSON-RPC.
2. **`bl2_work_materialization_and_character_attribution`** builds the *Railgun / Index / Accelerator / Manga* fixture with *Mikoto Misaka*, *Rina Sato*, and *J.C.STAFF*, and verifies offline Work materialization (`works_fts` search by season title `超电磁炮S`), `subject.workId`/`work`, Character `workAppearances` filtering (`ANIME` + `MAIN,SUPPORTING`), `SPINOFF` cross-work link, `MANUAL_PINNED` primary-work override, `PUT /v1/works/{work_id}` override, Person `workCredits` deduplication, and MCP `aks_get_character` `groupByWork=true` default.
3. **`bl9_search_romaji_codetables_and_work_root_selection`** verifies *Bocchi the Rock!* elects TV S1 over recap movie `Re:` and a future prequel movie, Western-order English Romaji names (`Mai Sakurajima`, `Sakuta Azusagawa`, `Honoka Kato`) match Bangumi aliases, and official Bangumi staff position codes (`67`, `87`, `84`, `3`) decode to real labels.
4. **`bl7_three_tier_auth_oidc_jwks_and_mcp_protection`** verifies 3-tier auth (`Read` / `Write` / `Admin`), Ed25519 Mock OIDC JWKS verification, `updated_by` audit tracking, and `POST /mcp` protection.
5. **`schedule_api_broadcast_tags_and_live_overlay`** verifies Schema v3 `anime_schedule_meta`, `Subject.broadcast` tags (`SINGLE_COUR`, `CROSS_SEASON`, `LONG_RUNNING`), configurable `AKS_SEASON_CUTOFF_DAY=10`, `POST`/`GET /v1/anime/schedule` (`AIRING` vs `DEBUT`, `premiereMonths`, `includeLongRunning`, `groupBy: WEEKDAY`), and out-of-band `POST /v1/admin/schedule/sync` populating `live_schedule_overlay`.

## Release Verification Checklist

- [ ] `cargo fmt --check` passes.
- [ ] `cargo clippy --all-targets -- -D warnings` passes.
- [ ] `cargo test` passes with zero failures.
- [ ] Container builds cleanly and `/health` reports `ok`.
- [ ] If touching R2 or ingest, run `aks ingest fetch-bangumi --upload-r2` against a test prefix and verify `aks ingest sync-r2` on a clean `AKS_DATA_ROOT`.
