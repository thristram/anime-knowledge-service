# ADR 0006 — Optional Shared `PostgresRegistryStore` for Multi-Node AKS

- **Status**: Accepted (Implemented)
- **Date**: 2026-12-27

## Context

AKS separates immutable public catalog data (`archive.db`, distributed via Cloudflare R2 and queried locally in read-only SQLite) from mutable registry data (`external_refs` with `MANUAL_PINNED` overrides, `entity_redirects`, `works`/`work_members`, `character_work_pins`, and short-lived live proxy caches).

Deterministic UUIDv5 IDs keep `archive.db` 100% consistent across Mac, TrueNAS, and cloud replicas. However, a node-local `registry.db` SQLite file cannot share curated mappings (`tmdbId`/`seasonNumber`/`episodeOffset`, `mikananiId`) across multiple AKS instances.

## Decision

1. Implement `PostgresRegistryStore` (`src/db/postgres_registry.rs`) behind the existing `RegistryStore` async trait using pure-Rust `sqlx` (`tls-rustls`, no `libpq`/OpenSSL dependency).
2. Configure `PgConnectOptions::statement_cache_capacity(0)` so Neon / PgBouncer transaction-mode poolers (`-pooler.`) work reliably without prepared-statement collisions.
3. Dispatch backend via `REGISTRY_DB_URL`:
   - `postgres://` / `postgresql://` → `PostgresRegistryStore` (Neon Postgres free tier comfortably fits the small mutable delta layer).
   - `sqlite://` or unset → `SqliteRegistryStore` (`<AKS_DATA_ROOT>/registry.db`).
4. Add `updated_by TEXT` columns on curated tables (`external_refs`, `entity_redirects`, `works`, `character_work_pins`) in both SQLite (idempotent `ALTER TABLE`) and Postgres so BL-7 auth layering can record curator audit trails.
5. Expose `registryBackend` on `GET /v1/status` and add portable CLI migration commands:
   - `aks registry export --output <path> [--from <url>]`
   - `aks registry import --input <path> [--to <url>] [--force]`
   - `aks registry export-http --base-url <url> --ids-file <path> --output <path>` (exports `MANUAL_PINNED` refs from an existing running AKS instance over HTTP without SSH).

## Consequences

- `archive.db` remains zero-DB-cost on R2 + local ephemeral read-only SQLite (sub-15 ms search).
- Multiple stateless AKS replicas share the exact same `MANUAL_PINNED` mappings, redirects, works, and character pins.
- Single-host / local development continues working out of the box with zero Postgres setup.
