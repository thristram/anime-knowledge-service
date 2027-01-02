# Setup & Automation Guide

AKS is designed so that **weekly Bangumi Archive builds run automatically on GitHub Actions**, push compressed snapshots to Cloudflare R2, and **both your NAS and cloud containers simply pull the verified binary snapshot** with zero build load.

## 1. Automated Weekly Sync (GitHub Actions)

Workflow file: [`.github/workflows/sync-bangumi-r2.yml`](../.github/workflows/sync-bangumi-r2.yml)

- **Schedule**: Every Wednesday at `02:00 UTC` (`cron: "0 2 * * 3"`), ~5 hours after Bangumi Archive's weekly Tuesday `~21:04 UTC` dump release.
- **Manual run**: **Actions → Sync Bangumi Archive to R2 → Run workflow**.
- **What it does**:
  1. Validates `R2_ENDPOINT`, `R2_BUCKET`, `R2_ACCESS_KEY_ID`, and `R2_SECRET_ACCESS_KEY` secrets.
  2. Builds the cached release binary (`cargo build --release --locked`).
  3. Runs `./target/release/aks ingest fetch-bangumi --upload-r2` with `GITHUB_TOKEN: ${{ secrets.GITHUB_TOKEN }}` to avoid GitHub API rate limits when querying `bangumi/Archive` releases.
  4. Downloads the latest `bangumi/Archive` zip + `Fribb/anime-lists` JSON, builds and smoke-tests `archive.db`, compresses with `zstd`, uploads `archive.db.zst` + `manifest.json` to R2, and prints the summary to the GitHub Actions run page.

> Complete [Cloudflare R2 Setup](r2-setup.md) first so the workflow secrets are populated.

### Local Alternative (Without GitHub Actions)

If you ever want to build manually without R2:

```bash
# Fetch from GitHub directly and activate locally
./target/release/aks ingest fetch-bangumi

# Or build from a local unzipped Bangumi Archive folder
./target/release/aks ingest build \
  --input /path/to/bangumi-archive \
  --mappings /path/to/anime-list-full.json \
  --version 2026-12-26
```

## 2. Automated CI & Multi-Arch Container Builds

Workflow file: [`.github/workflows/ci-and-docker.yml`](../.github/workflows/ci-and-docker.yml)

- On every `push` to `main`, `pull_request`, `release`, or manual dispatch: runs `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test`.
- On `push` to `main`, `release`, or manual dispatch: builds and pushes a multi-arch (`linux/amd64`, `linux/arm64`) image to GitHub Container Registry:
  - `ghcr.io/thristram/anime-knowledge-service:latest`
  - `ghcr.io/thristram/anime-knowledge-service:sha-<commit>`
  - Semver tags on published GitHub releases.

If the GitHub repository is private, either make the GHCR package public under **Packages → Package settings** or authenticate your NAS with `docker login ghcr.io` using a PAT with `read:packages`.

## 3. Deploying on a NAS (Docker Compose)

> **Quick copy-paste option**: If you use Synology Container Manager, Portainer, or Dockge without a separate `.env` file, copy [`docker-compose.example.yml`](../docker-compose.example.yml) directly and replace the inline placeholder values.

1. Create a folder on your NAS (e.g., `/volume1/docker/aks`) and copy `docker-compose.yml` and `.env.example` → `.env`.
2. Fill in `.env`:

```dotenv
AKS_HOST=0.0.0.0
AKS_PORT=4320
AKS_AUTH_TOKEN=<generate-with: openssl rand -hex 32>
AKS_DATA_ROOT=/data

SNAPSHOT_SOURCE=r2
SNAPSHOT_POLL_SECONDS=3600

R2_ENDPOINT=https://<ACCOUNT_ID>.r2.cloudflarestorage.com
R2_BUCKET=aks-snapshots
R2_ACCESS_KEY_ID=<access-key>
R2_SECRET_ACCESS_KEY=<secret-key>
R2_PREFIX=aks
R2_REGION=auto

TMDB_ACCESS_TOKEN=<your-tmdb-v3-read-token>
BGM_ACCESS_TOKEN=<optional-bangumi-token>
```

3. Pull and start:

```bash
docker compose pull
docker compose up -d
```

4. Verify:

```bash
curl -fsS http://127.0.0.1:4320/ready
```

`/data` holds `active.json`, the active `archive.db`, and your persistent `registry.db` (containing `MANUAL_PINNED` overrides and live caches). Back up `data/registry.db` if you store manual TMDB/Mikanani pins.

### Updating the Container

```bash
docker compose pull && docker compose up -d
```

## 4. Deploying as a Stateless Cloud Container (Fly.io / Cloud Run / Render)

For Render Blueprint deployments, see [`deploy/render.example.yaml`](../deploy/render.example.yaml).

Because `SNAPSHOT_SOURCE=r2` pulls the pre-built `.db.zst` into local ephemeral disk in a few seconds, **no paid Network Volume is required** for the archive snapshot:

- Use image `ghcr.io/thristram/anime-knowledge-service:latest` (port `4320`).
- Set `AKS_HOST=0.0.0.0`, `AKS_AUTH_TOKEN` (≥ 32 chars), `SNAPSHOT_SOURCE=r2`, `SNAPSHOT_POLL_SECONDS=3600`, and your `R2_*` + `TMDB_ACCESS_TOKEN` secrets.
- Configure health checks against `GET /health` (liveness) and `GET /ready` (readiness).
- **Important for persistent manual mappings on multi-instance cloud**: Right now `registry.db` uses local SQLite. When scaling to ephemeral/multi-replica cloud production (M4), swap in a Postgres implementation of the `RegistryStore` trait backed by Neon Postgres (free 1 GB tier fits easily since only deltas/overrides live there).

## 5. Connecting Local MCP Clients (Codex / Claude)

Add a stdio server entry pointing to the compiled binary:

```json
{
  "mcpServers": {
    "anime-knowledge-service": {
      "command": "/Users/thristram/Developer/anime-knowledge-service/target/release/aks",
      "args": ["mcp"],
      "env": {
        "AKS_DATA_ROOT": "/Users/thristram/Developer/anime-knowledge-service/data"
      }
    }
  }
}
```
