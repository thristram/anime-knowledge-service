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

### End-to-End Integration Tests (`tests/aks_integration.rs`)

1. **`full_m1_m2_end_to_end`** builds a synthetic multi-media Bangumi fixture + Fribb mappings JSON, spins up local mock servers for Bangumi, TMDB, Jikan, and Cloudflare R2, and verifies retention rules, R2 SigV4+zstd hot pull, health/ready/OpenAPI/auth, short CJK & live fallback search, cross-media person graph, legacy ID translation, `MANUAL_PINNED` precedence & redirects, Work proposals, and MCP JSON-RPC.
2. **`bl2_work_materialization_and_character_attribution`** builds the *Railgun / Index / Accelerator / Manga* fixture with *Mikoto Misaka*, *Rina Sato*, and *J.C.STAFF*, and verifies offline Work materialization (`works_fts` search by season title `超电磁炮S`), `subject.workId`/`work`, Character `workAppearances` filtering (`ANIME` + `MAIN,SUPPORTING`), `SPINOFF` cross-work link, `MANUAL_PINNED` primary-work override, `PUT /v1/works/{work_id}` override, Person `workCredits` deduplication, and MCP `aks_get_character` `groupByWork=true` default.

## Release Verification Checklist

- [ ] `cargo fmt --check` passes.
- [ ] `cargo clippy --all-targets -- -D warnings` passes.
- [ ] `cargo test` passes with zero failures.
- [ ] Container builds cleanly and `/health` reports `ok`.
- [ ] If touching R2 or ingest, run `aks ingest fetch-bangumi --upload-r2` against a test prefix and verify `aks ingest sync-r2` on a clean `AKS_DATA_ROOT`.
