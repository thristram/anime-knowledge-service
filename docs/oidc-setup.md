# Generic OIDC Setup Guide (`thristram-auth` & Future Providers)

This guide covers configuring authentication across the three services that share one standard OIDC identity provider (starting with `thristram-auth`, and later swappable to a dedicated KitaCon OIDC provider without code changes or rewriting `anime_collection_status` history).

See [ADR 0007](adr/0007-three-tier-auth-and-generic-oidc.md) for the security architecture.

---

## Overview

| Service | OIDC Role | Client ID / Secret Required? |
| --- | --- | --- |
| **`AnimeReactDownloadHelper`** | Confidential OIDC Web Client (Next.js BFF) | **Yes** (register 1 client) |
| **`AnimeHostService` (AHS)** | Resource Server (verifies Bearer JWT via JWKS) | No |
| **`anime-knowledge-service` (AKS)** | Resource Server (verifies Bearer JWT via JWKS) | No |

---

## Step 1 — Register 1 Client in `thristram-auth`

Open `thristram-auth` Admin (`/admin/oauth`) and register a client for `AnimeReactDownloadHelper`:

- **Type**: `Server-rendered web app` (confidential OIDC client)
- **Redirect URI**:
  - Local dev: `http://localhost:3000/api/auth/callback`
  - Production: `https://<your-domain>/api/auth/callback`
- **Scopes**: `openid`, `profile`, `email`
- Copy and save:
  - **`Client ID`** and **`Client Secret`** (secret is shown only once).
  - Open `<your-thristram-auth-url>/api/auth/.well-known/openid-configuration` and copy the exact **`issuer`** string (do not guess it).

> Future native iOS/macOS apps should register a separate **Public Client (PKCE, no secret)** in `thristram-auth`.

---

## Step 2 — Configure `AnimeReactDownloadHelper` (`.env.local`)

```dotenv
OIDC_ISSUER=<exact issuer from discovery>
OIDC_CLIENT_ID=<client_id>
OIDC_CLIENT_SECRET=<client_secret>
# Must match the client's token_endpoint_auth_method in thristram-auth /admin/oauth.
# New web/local clients created in /admin/oauth default to client_secret_basic;
# only set client_secret_post if you explicitly switched the client to POST.
OIDC_TOKEN_AUTH_METHOD=client_secret_basic
OIDC_SCOPE=openid profile email
APP_URL=http://localhost:3000
# Generate with: openssl rand -hex 32
SESSION_SECRET=<random 32+ char string>
```

> Leave these empty to stay in Local Dev Mode (uses `DEV_CUSTOMER_ID=60000215` server-side).

---

## Step 3 — Discover Your Exact `sub`

Start DownloadHelper, sign in via `Sign in` (`/api/auth/sign-in`), then visit:

```text
http://localhost:3000/api/auth/me
```

Copy `user.subject` from the JSON response.

---

## Step 4 — Configure `AnimeHostService` (`.env` / Cloud Env)

```dotenv
OIDC_ISSUER=<same exact issuer>
# Leave blank initially if your OIDC provider issues opaque access tokens
# and DownloadHelper falls back to forwarding signed id_tokens.
OIDC_AUDIENCE=
# Binds your OIDC subject to existing numeric collection history (60000215) with zero DB rewrite
OIDC_BOOTSTRAP_LINKS=<your_sub>=60000215
```

For multiple providers later (e.g. migrating from `thristram-auth` to KitaCon OIDC), use `<issuer>|<sub>=<customerId>` or add a new document in MongoDB's `identity_links` collection pointing to the existing `customerId`.

---

## Step 5 — Configure `anime-knowledge-service` (TrueNAS / Cloud Env)

```yaml
# Keep AKS_AUTH_TOKEN temporarily for legacy scripts/Postman, or migrate to 3-tier static tokens.
OIDC_ISSUER: "<same exact issuer>"
OIDC_AUDIENCE: ""
AKS_CURATOR_SUBS: "<your_sub>"
AKS_ADMIN_SUBS: "<your_sub>"
# Optional static tokens for non-human services (min 32 chars each):
# AKS_READ_TOKEN: "<for kita-platform / resolution-agent>"
# AKS_WRITE_TOKEN: "<optional curator automation>"
# AKS_ADMIN_TOKEN: "<for admin ingest triggers>"
```

### Permission Tiers Summary

| Tier | Access | Allowed Auth |
| --- | --- | --- |
| **Read (Tier 1)** | Catalog reads, `/v1/resolve/external`, **`POST /mcp`** (`live` fallback clamped to snapshot) | `AKS_READ_TOKEN` or any valid OIDC JWT |
| **Write / Curator (Tier 2)** | `PUT /v1/subjects/{id}/mappings`, `POST /v1/subjects/{id}/sync`, `PUT /v1/works/{id}`, `PUT /v1/characters/{id}/primary-work` (records `updated_by`) | `AKS_WRITE_TOKEN` or OIDC JWT in `AKS_CURATOR_SUBS` (`scope: aks:write`) |
| **Admin (Tier 3)** | `GET/POST /v1/admin/*` | `AKS_ADMIN_TOKEN`, legacy `AKS_AUTH_TOKEN`, or OIDC JWT in `AKS_ADMIN_SUBS` (`role: admin`) |

---

## Troubleshooting Tips

- **`OIDC_AUDIENCE`**: Better Auth OIDC providers sometimes return opaque `access_token`s; DownloadHelper automatically falls back to forwarding the signed `id_token` (whose `aud` equals `client_id`). Leave `OIDC_AUDIENCE` blank on AHS/AKS until you configure JWT access tokens with a dedicated resource audience — JWKS signature, `iss`, `exp`, and `sub` are still strictly enforced.
- **No test backdoors**: Automated tests across all three repos spin up ephemeral local Ed25519 Mock OIDC discovery/JWKS servers; never add test bypasses to production `thristram-auth`.
