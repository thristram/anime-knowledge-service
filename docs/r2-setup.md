# Cloudflare R2 Setup Guide

AKS uses Cloudflare R2 to store `zstd`-compressed, SHA256-verified `archive.db.zst` snapshots plus a lightweight `manifest.json` pointer. With R2's free tier (10 GB storage, 10M Class B reads/month, **$0 egress**), storing 10+ weekly snapshots and syncing them to your NAS or cloud containers costs $0/month.

## 1. Create an R2 Bucket

1. Log in to the [Cloudflare Dashboard](https://dash.cloudflare.com/) and open **R2 Object Storage**.
2. Click **Create bucket**.
3. Name it (for example: `aks-snapshots`), pick the default location (or a region close to your GitHub Actions/cloud hosts), and create it.
4. Keep public access **disabled** — AKS authenticates with AWS SigV4 using scoped credentials.

## 2. Create a Scoped R2 API Token

1. In **R2 Object Storage**, click **Manage R2 API Tokens** → **Create API token**.
2. Settings:
   - **Token name**: `aks-snapshot-sync`
   - **Permissions**: **Object Read & Write**
   - **Specify bucket(s)**: Apply to specific buckets only → select `aks-snapshots`
   - **TTL**: Forever (or rotate on your preferred schedule)
3. Click **Create API Token** and save these values immediately (the Secret is shown only once):
   - **Access Key ID** → `R2_ACCESS_KEY_ID`
   - **Secret Access Key** → `R2_SECRET_ACCESS_KEY`
   - **S3 API Endpoint** → `https://<ACCOUNT_ID>.r2.cloudflarestorage.com` → `R2_ENDPOINT` *(do **not** include the bucket name at the end)*

## 3. Environment Variables Reference

| Variable | Example | Required | Notes |
| --- | --- | --- | --- |
| `R2_ENDPOINT` | `https://abc123def456.r2.cloudflarestorage.com` | Yes | Account-level S3 endpoint without trailing slash or bucket |
| `R2_BUCKET` | `aks-snapshots` | Yes | Bucket name |
| `R2_ACCESS_KEY_ID` | `<access-key>` | Yes | Scoped R2 API token key ID |
| `R2_SECRET_ACCESS_KEY` | `<secret-key>` | Yes | Scoped R2 API token secret |
| `R2_PREFIX` | `aks` | No (default `aks`) | Path prefix inside the bucket |
| `R2_REGION` | `auto` | No (default `auto`) | SigV4 region required by R2 |

Object layout written by AKS:

```text
<R2_BUCKET>/
└── <R2_PREFIX>/
    ├── manifest.json
    └── snapshots/
        └── <version>/
            └── archive.db.zst
```

## 4. Configure GitHub Actions Secrets

In your GitHub repository: **Settings → Secrets and variables → Actions**

Add these **Repository secrets**:
- `R2_ENDPOINT`
- `R2_BUCKET`
- `R2_ACCESS_KEY_ID`
- `R2_SECRET_ACCESS_KEY`

Optionally add **Repository variables** if overriding defaults:
- `R2_PREFIX` (default: `aks`)
- `R2_REGION` (default: `auto`)

## 5. Configure AKS Runtime to Pull from R2

In `.env` (for local, NAS, or cloud containers):

```dotenv
SNAPSHOT_SOURCE=r2
SNAPSHOT_POLL_SECONDS=3600

R2_ENDPOINT=https://<ACCOUNT_ID>.r2.cloudflarestorage.com
R2_BUCKET=aks-snapshots
R2_ACCESS_KEY_ID=<access-key>
R2_SECRET_ACCESS_KEY=<secret-key>
R2_PREFIX=aks
R2_REGION=auto
```

- On startup, if no active snapshot exists locally, AKS immediately pulls `manifest.json`, downloads `archive.db.zst`, verifies SHA256, decompresses, runs `PRAGMA quick_check`, and atomically swaps `active.json`.
- Every `SNAPSHOT_POLL_SECONDS`, AKS checks `manifest.json` and hot-swaps if a newer version is published.

## 6. First Upload & Verification

You can upload the first snapshot either from GitHub Actions (**Actions → Sync Bangumi Archive to R2 → Run workflow**) or from your machine:

```bash
cd /Users/thristram/Developer/anime-knowledge-service
./target/release/aks ingest fetch-bangumi --upload-r2
```

Verify from a clean data directory:

```bash
AKS_DATA_ROOT=/tmp/aks-verify SNAPSHOT_SOURCE=r2 ./target/release/aks ingest sync-r2
AKS_DATA_ROOT=/tmp/aks-verify ./target/release/aks doctor
```

## 7. Manual Rollback

Every uploaded snapshot remains immutable under `<R2_PREFIX>/snapshots/<version>/archive.db.zst`. To roll back all R2-backed nodes:

1. Download the previous `archive.db.zst`, compute its SHA256 and uncompressed/compressed byte sizes (or save previous `manifest.json` versions before overwriting).
2. Upload the previous `manifest.json` back to `<R2_PREFIX>/manifest.json`.
3. Trigger `POST /v1/admin/ingest/trigger` with `{"target": "r2"}` (or wait for the next `SNAPSHOT_POLL_SECONDS` tick).

> **Tip**: Consider setting an R2 Object Lifecycle Rule on prefix `aks/snapshots/` (e.g., expire objects older than 90 days) so your bucket stays well inside the 10 GB free tier automatically.
