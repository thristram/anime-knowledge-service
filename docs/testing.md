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
| `known_codes_decode_cleanly` | `src/bangumi/codetables.rs` | Media, platform, relation, strong-relation, episode decoders |
| `parses_multiline_infobox` | `src/bangumi/infobox.rs` | Multiline alias block, zh/en names, air date, eps, website, duration |

### End-to-End Integration Test (`tests/aks_integration.rs`)

`full_m1_m2_end_to_end` builds a synthetic multi-media Bangumi fixture + Fribb mappings JSON, spins up local mock servers for Bangumi, TMDB, Jikan, and Cloudflare R2, and verifies:

1. **Retention rules**: All 6 subjects (anime S1/S2/movie, game, manga, music) kept; 3 anime episodes kept; 1 music CD track skipped; `person-characters` and `community_mappings` loaded.
2. **R2 SigV4 + zstd hot pull**: Builder uploads `.db.zst` + `manifest.json` to mock R2; a fresh second AKS node with `SNAPSHOT_SOURCE=r2` pulls, verifies SHA256, decompresses, smoke-tests, and activates automatically.
3. **Health / Ready / OpenAPI / Auth**: `/health` (`200`), `/ready` (`200`), `/openapi.json` (`3.1.x`), missing bearer token on `/v1/status` (`401`).
4. **Search**: 2-character CJK query (`咒术`) via `name_lookup`, and live fallback (`芙莉莲`) caching into `registry.db` with `meta.freshness = LIVE_PROXY`.
5. **Cross-media person graph**: `GET /v1/people/{id}?include=credits,voicedCharacters` returns both `ANIME` and `GAME` credits and exact voiced character with `capabilities.personCharactersAvailable = true`.
6. **Legacy ID translation**: `legacy_host_subject`, `legacy_host_episode` (bug inversion), and `mal` resolve cleanly.
7. **`MANUAL_PINNED` precedence & redirects**: Pinning TMDB `seasonNumber=2, episodeOffset=24` overrides community mapping; `POST /v1/subjects/batch` follows redirects and reports missing IDs.
8. **Work proposal**: Groups S1 + S2 + Movie 0 (3 anime members) and excludes manga adaptation.
9. **MCP JSON-RPC**: `initialize`, `tools/list` (9 tools), and `tools/call` (`aks_resolve_external_id`).

## Release Verification Checklist

- [ ] `cargo fmt --check` passes.
- [ ] `cargo clippy --all-targets -- -D warnings` passes.
- [ ] `cargo test` passes with zero failures.
- [ ] Container builds cleanly and `/health` reports `ok`.
- [ ] If touching R2 or ingest, run `aks ingest fetch-bangumi --upload-r2` against a test prefix and verify `aks ingest sync-r2` on a clean `AKS_DATA_ROOT`.
