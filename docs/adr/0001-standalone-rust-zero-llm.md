# ADR 0001: Standalone Rust Service with Zero LLM Dependency

- Status: Accepted
- Date: 2026-12-26

## Context

The original TypeScript `@kita/anime-knowledge-service` lived inside `kita-platform` and bundled two unrelated concerns:

1. Deterministic anime catalog lookup & entity resolution (needed by `AnimeHostService`, `AnimeReactDownloadHelper`, KitaCon web display, and external agents).
2. KitaCon-specific event enrichment (`POST /v1/resolve/event`) and filename guessing (`POST /v1/resolve/filename`) backed by local Ollama.

Because `/ready` required Ollama to be online, the entire knowledge service returned `503` whenever no LLM was running. Meanwhile, linear full-array scans over ~690k subjects in Node.js hurt memory and latency.

## Decision

1. Extract AKS into a standalone Rust repository (`anime-knowledge-service`) using `axum`, `rusqlite` (bundled SQLite + FTS5), `reqwest`, `zstd`, and `utoipa`.
2. Remove **all LLM dependencies** from AKS. Event LLM enrichment moves back to `kita-platform/packages/resolution-agent`, and personal torrent/filename matching stays inside `AnimeHostService`.
3. AKS owns all external provider connectors (Bangumi Archive, Bangumi API, TMDB, Jikan/MAL, Fribb community lists) and exposes deterministic REST + read-only MCP contracts.

## Consequences

- **Positive**: 24×7 availability independent of Ollama/GPU state; single static binary for macOS, Linux NAS (`amd64`/`arm64`), and cloud containers; low memory footprint and millisecond query latency; zero coupling to `@kita/contracts`.
- **Trade-off**: Separate repository and release cycle; KitaCon event LLM resolution must be maintained in `kita-platform`.
