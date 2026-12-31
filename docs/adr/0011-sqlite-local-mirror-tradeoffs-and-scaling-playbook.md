# ADR 0011 — Local SQLite Read-Replica Mirror Trade-offs, Bottlenecks & High-TPS Scaling Playbook

- **Status**: Accepted (Reference Architecture & Capacity Plan, 2026-12-31)
- **Related ADRs**:
  - [ADR 0002](0002-dual-sqlite-and-r2-snapshots.md) — Dual SQLite + Cloudflare R2 Snapshots
  - [ADR 0006](0006-postgres-registry-store.md) — Optional Shared `PostgresRegistryStore` on Neon Postgres
  - [ADR 0009](0009-embedded-tantivy-search-and-parallel-registry-queries.md) — Embedded Tantivy Search
  - [ADR 0010](0010-local-sqlite-registry-mirror-and-single-hop-work-members.md) — `MirroredRegistryStore` & Single-Hop `workMembers`

---

## 1. Context & Verified Production Baseline

Following ADR 0010, AKS serves production traffic from a single Rust binary inside one Docker container on OCI (`oci-aks`, 11.65 GiB RAM VM) using a **hybrid storage topology**:

1. **Static Knowledge Catalog (`archive_<ver>.db`)**: Read-only SQLite snapshot distributed via Cloudflare R2 (`724,319` subjects, `674,109` episodes, `106,671` persons, `229,393` characters, `21,421` works).
2. **Embedded Search Engine (Tantivy `0.22`)**: Memory-mapped local full-text index (`1,081,804` docs) built/cached alongside `archive.db` (`5ms` warm startup open).
3. **Dynamic Curated & Live Overlay Registry (`MirroredRegistryStore`)**: Authoritative writes stored in Neon Postgres (`us-east-2`), mirrored into local SQLite WAL (`/data/registry_mirror.db`, currently `663` `external_refs`, `134` `live_schedule_overlay`, `38` `live_subjects`, `< 1 MB`).

### Measured Production Impact (Live OCI + Vercel AHS + Cour iOS)

| Workload | Before (`PostgresRegistryStore` over WAN) | After (`MirroredRegistryStore` + Tantivy + Single-Hop) |
| --- | --- | --- |
| Single-hop full subject detail (`episodes + characters + staff + workMembers`) | `902–1,348 ms` (warm Neon) / `2,150–2,778 ms` (cold Neon 5-min scale-to-zero wake-up) | **`12–17 ms`** on OCI (`~100–200 ms` end-to-end from iOS via Vercel AHS) |
| Search (`锯人`, `dianju`, `djr`, `fulilin`, `mappa`, `种崎敦美`) | `200–600+ ms` (SQLite FTS5 + sequential Postgres lookups) | **`16–26 ms`** on OCI |
| Steady-state container RAM | `~45 MiB` | **`71.5 MiB`** (`122 MiB` peak during initial Tantivy index build) |
| Neon active compute wake-ups | Every read request & health probe | **0 from reads** (only periodic 10-min mirror sync & rare curated writes) |

This ADR documents the **architectural trade-offs (pros/cons)** of the local SQLite mirror pattern, **exact quantitative thresholds where it will hit bottlenecks**, and the **staged playbook to scale for high QPS/TPS**.

---

## 2. Pros & Cons Evaluation

### Pros

1. **Zero-WAN Read Latency (`< 0.3 ms` DB queries)**: Eliminates cross-region network RTTs (`~170 ms` per query from OCI to Neon `us-east-2`) and eliminates query-count amplification (N+1 joins across subjects, episodes, work members, and external refs cost microseconds instead of hundreds of milliseconds).
2. **Complete Immunity to Serverless DB Cold Starts**: Neon's scale-to-zero (`1.6–1.8 s` cold wake-up after 5 minutes idle) never impacts consumer read latency or `/ready` health checks.
3. **Dramatic Infrastructure Cost Reduction**:
   - Neon remains suspended ~99% of the day (free/minimal compute tier).
   - Zero separate Redis, Elasticsearch/Meilisearch, or PgBouncer clusters to run, secure, or pay for.
4. **Read Resilience During Upstream Outages**: Because both `archive.db` and `registry_mirror.db` reside on local disk, **read traffic stays 100% available** even if Neon Postgres or WAN connectivity experiences transient downtime.
5. **Single-Binary Operational Simplicity**: One container, `~71.5 MiB` steady-state RAM, deterministic startup, trivial backups (Neon remains the durable primary; local SQLite mirror is completely disposable and rebuildable on boot).

### Cons

1. **Eventual Consistency Across Multiple Nodes**:
   - On the *writing* node, synchronous Write-Through provides instant read-your-writes consistency.
   - On *other* nodes (if scaled to ≥ 2 replicas), writes made directly to Neon or via another node are not visible until the next periodic sync (`REGISTRY_MIRROR_SYNC_SECONDS`, default `600s`) unless push invalidation (`POST /v1/admin/registry/sync`) is triggered.
2. **Requires Stateful Disk + Long-Lived Compute**:
   - Incompatible with stateless, ephemeral Serverless Functions (Vercel Functions, AWS Lambda, Cloudflare Workers) that have no persistent local disk and short lifetimes. Requires a VM, persistent Docker Volume, or stateful container host (OCI, Fly.io, Render Disk, NAS).
3. **Single-Writer Serialization (SQLite WAL Limit)**:
   - SQLite WAL supports concurrent readers alongside a single writer, but **cannot execute concurrent writes in parallel**. Under heavy write contention, writers serialize and eventually hit `SQLITE_BUSY` timeouts.
4. **Full-Table Snapshot Replacement Overhead**:
   - Current sync (`export_full_mirror` → `replace_mirror_snapshot`) exports every mirrored table from Postgres and replaces them inside one SQLite write transaction. This is instantaneous at `< 1,000` rows (`< 1 MB`), but degrades linearly as mirrored row count grows.
5. **Single-Connection Read Mutex in Current Implementation**:
   - `SqliteRegistryStore` currently wraps a single `Mutex<rusqlite::Connection>`, serializing concurrent queries within the process until upgraded to a read connection pool.
6. **Dual-Store Schema Maintenance & Async Cache Durability**:
   - Schema changes to mirrored registry tables must be applied cleanly to both Postgres and SQLite.
   - Ephemeral write-behind caches (`live_subjects`, `negative_cache`, `live_schedule_overlay`) return immediately after local SQLite write and persist asynchronously to Neon; an abrupt process crash in that millisecond window can drop an un-flushed cache entry (acceptable for caches, strictly prohibited for curated data).

---

## 3. Bottleneck Matrix — When Will This Architecture Break?

| Dimension | Current Production Load | Safe Operating Ceiling (As-Is) | Exact Bottleneck Symptom | Root Cause |
| --- | --- | --- | --- | --- |
| **Read QPS (current `Mutex<Connection>`)** | `< 5 QPS` | **`~200–300 QPS`** | `p95/p99` tail latency climbs from `15ms` to `100–500ms+` while CPU remains mostly idle | All concurrent Axum worker threads queue on a single `Mutex<Connection>` |
| **Read QPS (with SQLite Read Pool)** | — | **`~3,000–5,000 QPS`** per 4-core node | CPU saturation (JSON serialization / Tantivy scoring) or NIC bandwidth ceiling | Single-VM compute / memory-bandwidth limit |
| **Mirrored Registry Size** | `~835` rows (`< 1 MB`) | **`~50,000–100,000` rows** (`~20–50 MB`) | Periodic sync takes `> 2–5s`, spikes Neon egress/CPU, blocks local SQLite writers during `replace_mirror_snapshot`, bloats WAL | Full-table dump + full `DELETE/INSERT` swap instead of incremental delta sync |
| **Authoritative Write TPS** | `< 1 write/min` | **`~20–50 write TPS`** (burst) / **`~100 write TPS`** (local WAL max with Write-Through) | `SQLITE_BUSY` errors, Neon connection pool exhaustion, write latency spikes to seconds | Write-Through waits on WAN Neon RTT + SQLite serializes 1 writer at a time |
| **Multi-Node Freshness SLA** | 1 OCI node (`0ms` write-through) | **1 node** (strong) or **N nodes with 10-min eventual consistency** | User/admin updates an entity on Node A, refreshes via Node B, and sees stale data for up to `600s` | Pull-only polling without push invalidation across replicas |
| **Tantivy Search Index Scale** | `1.08M` docs (`~71 MiB` RSS) | **`~5M–10M` docs** on single 12 GB VM | Slow cold index rebuilds, high RAM pressure for mmap page cache, complex faceted aggregations slow down | Single-node embedded search without horizontal sharding |
| **Complex Real-Time OLTP / User State** | `0` (kept out of AKS, stored in AHS MongoDB) | **Never appropriate** | Lock contention, data loss risk on crash, broken multi-row transactional isolation across nodes | Architectural mismatch: SQLite mirror is a read-optimized catalog replica, not a multi-writer OLTP database |

### Hard Architectural Invariant

> **Never route high-TPS mutable user state (watch progress, bookmarks, likes, sessions, user-generated content, payments, or inventory locking) through AKS or a local SQLite mirror.**
> Keep the boundary strict: **AKS = Read-Heavy Canonical Reference Data (99.9%+ reads)**; **AHS / Consumer Backends = Mutable User OLTP State (MongoDB / Postgres)**.

---

## 4. High-TPS & High-Scale Evolution Playbook

This architecture was deliberately chosen because it scales **incrementally with zero early rewrite** by upgrading one bottleneck at a time only when trigger metrics fire:

```mermaid
flowchart LR
  S0["Stage 0 (Now)\n1 Node + Mutex SQLite\n< 300 QPS"]
  S1["Stage 1\nSQLite Read Pool + CDN Edge Cache\n300 – 5,000+ QPS"]
  S2["Stage 2\nIncremental Delta Sync + Push Webhook\n50k+ Registry Rows / < 1s Freshness"]
  S3["Stage 3\nMulti-Region Read Replicas + Dedicated Writer\n5,000 – 50,000+ QPS"]
  S4["Stage 4\nSplit Hot OLTP vs Static Catalog\n> 500 Write TPS"]

  S0 -->|"p95 > 50ms or QPS > 250"| S1
  S1 -->|"Mirror > 20 MB or Sync > 2s or Nodes >= 2"| S2
  S2 -->|"Single Node CPU > 70% or Global Latency"| S3
  S3 -->|"Write TPS > 100 or User OLTP Needed"| S4
```

### Stage 0 — Current Baseline (`< 300 QPS`, `< 10k` registry rows, 1 OCI node)
- Single `Mutex<Connection>` for `registry_mirror.db` and `archive.db`.
- Full-snapshot mirror sync every `600s` + manual `POST /v1/admin/registry/sync`.
- Write-Through for curated writes; async write-behind for ephemeral caches.
- **Cost**: `$0/mo` (OCI Always Free VM + Neon Free Tier + R2 Free Tier).

### Stage 1 — Concurrency & Edge Absorber (`300 – 5,000+ QPS`, 1–2 days work)
**Trigger**: Sustained `> 250 QPS` or `p95` OCI response latency `> 50ms` due to lock wait.
1. **Add SQLite Read Connection Pool**:
   - Replace `Mutex<Connection>` in `SqliteRegistryStore` and `ArchiveDb` with `deadpool-sqlite` or `r2d2_sqlite` (pool size `8–16` read-only connections configured with `PRAGMA query_only = ON`, `PRAGMA temp_store = MEMORY`, `PRAGMA mmap_size = 268435456`).
   - Keep **1 dedicated writer connection** for `registry_mirror.db` WAL writes.
   - Because SQLite WAL allows fully parallel readers without blocking each other (or the single writer), a single 4-core OCI node jumps from `~300 QPS` to **`~3,000–5,000 QPS`**.
2. **Place CDN / Edge Caching in Front of Read Endpoints**:
   - Put Cloudflare CDN (or Fastly) in front of AKS read endpoints (`GET /v1/subjects/:id`, `GET /v1/works/:id`, `GET /v1/schedule/*`, `GET /v1/search`) with `Cache-Control: public, s-maxage=60, stale-while-revalidate=300` (and longer TTLs for historical seasons).
   - For anime catalogs (high Zipfian skew: top 5% seasonal/popular titles absorb > 80% of traffic), CDN caching offloads **80–95% of read QPS** before requests ever reach OCI.

### Stage 2 — Incremental Sync & Sub-Second Multi-Node Freshness (`> 50k` rows or `≥ 2` nodes)
**Trigger**: `registry_mirror.db` exceeds `20 MB` / `50k` rows, full sync exceeds `2s`, or multi-node deployment requires `< 5s` cross-node visibility.
1. **Cursor-Based Incremental Mirror Sync (or libSQL/Turso Embedded Replicas)**:
   - Add monotonic `updated_at` / `seq_id` watermark columns plus a lightweight `registry_tombstones(table_name, entity_key, deleted_at)` table in Postgres.
   - Replace full `export_full_mirror` with `WHERE updated_at > $last_cursor` delta pulls (keep full rebuild only as a daily/recovery fallback).
   - *Alternative*: Swap `MirroredRegistryStore` backend to **Turso / libSQL Embedded Replicas** (native WAL frame replication over HTTP into local SQLite file).
2. **Event-Driven Push Invalidation**:
   - On curated write commit in Postgres, emit a lightweight notification (Postgres `LISTEN/NOTIFY`, webhook fan-out to `POST /v1/admin/registry/sync`, or NATS/Redis pub-sub) so all read replicas pull the delta within **`< 1s`**.

### Stage 3 — Horizontal Multi-Region Read Scale-Out (`5,000 – 50,000+ QPS`)
**Trigger**: Single VM CPU `> 70%` sustained, regional availability SLA (HA failover), or global users needing `< 50ms` RTT across US/EU/APAC.
1. **Dedicated Writer + Stateless-From-R2 Read Replicas**:
   - Route Tier-3 Admin / write endpoints to a single designated **Coordinator / Writer** instance (or directly via Neon API).
   - Deploy `N` independent **Read Replica** containers across regions behind Cloudflare Load Balancer / GeoDNS.
   - Each replica boots from the same R2 `archive.db.zst` + incremental registry mirror. Because replicas share **zero runtime read locks**, total read throughput scales **linearly (`N × 5,000 QPS` + CDN)**.
2. **Pre-Built Tantivy Index Snapshots in R2**:
   - Upload the compiled Tantivy index tarball alongside `archive.db.zst` in GitHub Actions so newly autoscaled replicas become ready in seconds without spending CPU rebuilding `1.08M` docs on startup.

### Stage 4 — High Write TPS & Dedicated OLTP Separation (`> 100–500 write TPS`)
**Trigger**: Write throughput exceeds SQLite single-writer capacity or strict distributed serializable writes are required.
1. **Never force high-TPS writes into SQLite**:
   - Keep **reference/catalog/search** on the Stage 3 Read Replica + CDN tier.
   - Route all high-frequency mutable writes directly to a dedicated **regional Primary Postgres cluster** (always-on, no scale-to-zero, PgBouncer transaction pooling, read replicas) or horizontally partitioned NoSQL/NewSQL (MongoDB / DynamoDB / CockroachDB), fronted by Redis for hot mutable reads.

---

## 5. Observability & Upgrade Trigger Checklist

Monitor these five metrics before investing engineering time in the next stage:

| Metric | Healthy Target (Stage 0) | Upgrade Action Trigger |
| --- | --- | --- |
| OCI `GET /v1/subjects/:id` `p95` | `< 25 ms` | `> 50 ms` sustained → Execute **Stage 1** (Read Pool + CDN) |
| Sustained AKS QPS | `< 100 QPS` | `> 250 QPS` sustained → Execute **Stage 1** |
| `registry_mirror.db` size / sync duration | `< 5 MB` / `< 500 ms` | `> 20 MB` or sync `> 2s` → Execute **Stage 2** (Incremental Sync) |
| `SQLITE_BUSY` error count | `0` | Any non-zero rate → Audit write concurrency; split OLTP if user-driven |
| Neon active compute hours / month | `< 15 hrs` (periodic sync only) | Rapid spike → Verify no read path bypassed `MirroredRegistryStore` |

---

## 6. Summary Decision

The **Postgres Primary + Local SQLite Read-Replica Mirror + Embedded Tantivy** pattern is the optimal architecture for AKS today and through ~`5,000+ QPS` (and `50,000+ QPS` with CDN + horizontal read replicas), provided we uphold one rule: **use it strictly for read-heavy, slowly mutating reference/catalog data, and never for high-TPS mutable user OLTP writes**.
