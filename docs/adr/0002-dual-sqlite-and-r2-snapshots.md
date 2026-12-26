# ADR 0002: Dual SQLite Storage + Cloudflare R2 Snapshot Distribution

- Status: Accepted
- Date: 2026-12-26

## Context

Bangumi Archive contains ~690k subjects, ~1.8M episodes (over half are music CD tracks), ~2.2M staff edges, and ~450k character edges (~4–6 GB uncompressed JSONL). Hosting this directly in MongoDB Atlas (512 MB free tier) or Neon Postgres (1 GB free tier) either overflows free storage or incurs recurring compute charges for weekly rebuilds. Direct HTTP Range reads against SQLite on R2 cause high tail latency across multi-table JOINs and FTS5 queries.

## Decision

Use a **Dual SQLite** architecture with **Cloudflare R2** snapshot distribution:

1. **`archive.db` (read-only snapshot)**: Built offline (locally or weekly in GitHub Actions) with deterministic retention rules (100% subjects across all 5 media types, 100% anime/real episodes, skipping music CD tracks, no raw `infobox` text), indexed with both `name_lookup` B-tree (short 1–2 char CJK) and FTS5 `trigram` (≥ 3 char substring). Compressed with `zstd` and published to R2 alongside `manifest.json` (SHA256-verified).
2. **`registry.db` (read-write WAL)**: Stores only small mutable state (`external_refs`, `MANUAL_PINNED` overrides, `entity_redirects`, confirmed `works`, live proxy cache, `negative_cache`, `ingest_history`) behind an async `RegistryStore` trait so Postgres/Neon can be swapped in later without domain changes.

## Consequences

- **Positive**: $0/month R2 hosting with free egress; 1–5 ms local SQLite query speed; zero-downtime atomic snapshot swaps; stateless cloud containers boot in seconds without paid Network Volumes; dynamic registry stays tiny (< 50 MB).
- **Trade-off**: Multi-replica cloud production writing `MANUAL_PINNED` mappings requires implementing the Postgres `RegistryStore` backend.
