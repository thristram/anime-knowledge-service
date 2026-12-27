# ADR 0004: Offline Work Materialization & Character→Work Attribution

- Status: Accepted
- Date: 2026-12-26

## Context

Bangumi models every season, movie, and OVA as an independent subject (e.g., *A Certain Scientific Railgun*, *Railgun S*, *Railgun T*, and OVA), and characters also appear across manga spinoffs and sibling series (*A Certain Magical Index*, *Accelerator* cameo).

Downstream consumers (`kita-platform` UI cards and Resolution Agent via MCP) need:
1. Canonical Work-level groupings so multi-season series collapse cleanly instead of spamming individual seasons.
2. Context-appropriate character attribution without hiding objective appearances (e.g., Mikoto Misaka defaults to *Railgun*, yet legitimately belongs to *Index* during an *Index*-themed panel).
3. Zero runtime graph-traversal CPU cost on small stateless cloud containers and consistent default groupings across all AKS instances.

## Decision

1. **Offline precomputation during snapshot build (`ARCHIVE_SCHEMA_VERSION = 2`)**:
   - In `ingest/bangumi.rs`, compute connected components strictly over `ANIME` subjects using strong relation edges (`PREQUEL`, `SEQUEL`, `SUMMARY`, `FULL_STORY`, `SIDE_STORY`, `MAIN_STORY`, `ALTERNATIVE_VERSION`), bounded at 50 members. Never merge `SPINOFF`, `SAME_SETTING`, `ADAPTATION`, or non-anime media.
   - Choose canonical root deterministically (no internal `PREQUEL` → `TV` format → earliest `air_date` → smallest `bgm_id`) and generate `aks_work_<base32(UUIDv5(NS, "work:bgm:{root_bgm_id}"))>`.
   - Persist `archive_works`, `archive_work_members`, `archive_work_relations`, `archive_character_works` (with `highest_role`, `anime_member_count`, `matched_subject_ids`, `prominence_score`, `is_default_primary`), and `works_fts` inside `archive.db`.
2. **Objective signals + lightweight manual overrides**:
   - AKS never hides legitimate cross-Work appearances. Instead it exposes `workAppearances` sorted by deterministic `prominenceScore`, cross-Work relations (`SPINOFF`), and `primaryWork`.
   - `registry.db` stores rare manual overrides (`works`/`work_members` via `PUT /v1/works/{workId}` and `character_work_pins` via `PUT /v1/characters/{characterId}/primary-work`) with `MANUAL_PINNED` precedence so weekly snapshot rebuilds never revert human corrections.
   - Downstream `kita-platform` Resolution Agent combines these objective signals with event context for final attribution; context-free UIs fall back to `primaryWork`.

## Consequences

- **Positive**: Sub-millisecond Work & character-attribution queries at runtime; zero heavy graph computation on small cloud containers; 100% consistent default Work IDs across nodes; MCP responses stay compact (`groupByWork: true` default).
- **Trade-off**: Slightly longer offline snapshot build time (handled by weekly GitHub Actions). Manual Work/primary-work pins live in `registry.db` until `PostgresRegistryStore` (BL-1) is deployed for multi-replica prod.
