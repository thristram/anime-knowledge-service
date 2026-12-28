# ADR 0007 — 3-Tier Auth & Generic OIDC Across AKS, AHS, and DownloadHelper

- **Status**: Accepted (Implemented)
- **Date**: 2026-12-27

## Context

With AKS using a shared Neon Postgres `registry` (ADR 0006) and AHS decoupled from local disk and AKS runtime calls, both services are ready to run in the cloud for Web (`AnimeReactDownloadHelper`), `kita-platform`, and future iOS/macOS clients. However:

1. AKS previously used a single static `AKS_AUTH_TOKEN` for read, write, and admin routes, and left `POST /mcp` unauthenticated.
2. AHS previously trusted raw `customer-id` headers and had no container deployment configuration.
3. DownloadHelper previously hardcoded `Customer-Id: 60000215` and called AHS directly from the browser.
4. `thristram-auth` is an interim generic OIDC provider; future deployments (e.g. KitaCon) will swap to a dedicated OIDC provider.

## Decision

1. **Standard open-source libraries, no custom cross-repo npm auth package**:
   - Rust (AKS): `jsonwebtoken` (pure-Rust `ring` backend, `EdDSA`/`RS256`/`ES256`, JWKS caching + key-rotation refresh).
   - Node API (AHS): `jose` (`createRemoteJWKSet` + `jwtVerify`).
   - Next.js BFF (DownloadHelper): `openid-client` v6 (PKCE + `client_secret_post` compatibility for `thristram-auth` 1.6.x) + `jose` encrypted HttpOnly JWE session cookies.
   - Unified env convention across all services: `OIDC_ISSUER`, `OIDC_JWKS_URI`, `OIDC_AUDIENCE`, `OIDC_CLIENT_ID`, `OIDC_CLIENT_SECRET`, `OIDC_TOKEN_AUTH_METHOD`.
2. **AKS 3-tier authorization (`src/auth.rs`, `src/api.rs`)**:
   - **Tier 1 (`Read`)**: `GET /v1/*`, `POST /v1/search`, `POST /v1/subjects/batch`, `POST /v1/resolve/external`, `POST /v1/works/propose`, and **`POST /mcp`**. Allows `AKS_READ_TOKEN` or any valid OIDC JWT. Live upstream fallback/refresh is clamped to snapshot for Read-tier callers.
   - **Tier 2 (`Write` / Curator)**: `PUT /v1/subjects/{id}/mappings`, `POST /v1/subjects/{id}/sync`, `PUT /v1/works/{id}`, `PUT /v1/characters/{id}/primary-work`. Allows `AKS_WRITE_TOKEN` or OIDC JWT matching `AKS_CURATOR_SUBS` (or `scope: aks:write`). Persists `updated_by` in `registry`.
   - **Tier 3 (`Admin`)**: `GET/POST /v1/admin/*`. Allows `AKS_ADMIN_TOKEN`, legacy `AKS_AUTH_TOKEN`, or OIDC JWT matching `AKS_ADMIN_SUBS` (or `admin` / `aks:admin` role).
3. **AHS `(issuer, sub) -> customerId` indirection (`identity_links`)**:
   - Switching OIDC providers later only requires adding a link row pointing to the existing `customerId`; `anime_collection_status` history requires zero migration.
   - `OIDC_BOOTSTRAP_LINKS` maps the initial owner identity to legacy `60000215` automatically on first login.
4. **Testing without production backdoors**:
   - All three repositories test OIDC verification and tier enforcement using ephemeral in-process Ed25519 keys + local `127.0.0.1` Mock discovery/JWKS servers. No test backdoors are ever added to production `thristram-auth`.
