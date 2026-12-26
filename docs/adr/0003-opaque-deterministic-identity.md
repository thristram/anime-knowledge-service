# ADR 0003: Opaque Deterministic Identity & Legacy Host ID Translation

- Status: Accepted
- Date: 2026-12-26

## Context

Previously, `AnimeHostService` and `AnimeReactDownloadHelper` coupled personal collections, download tasks, and URLs directly to Bangumi numeric IDs obfuscated with `uniqueIdHelper.js`. Worse, `AnimeEpisode.js` mistakenly called `reverseNumericId(episode.id)` instead of `generateNumericIdBaseOnId(episode.id)`, inverting stored episode IDs relative to subject IDs.

Consumers also need stable IDs across snapshot rebuilds, missing TMDB entries, and post-hoc mapping corrections without pre-populating 690k rows in a mutable registry database.

## Decision

1. Issue opaque, typed base32 IDs derived via UUIDv5 with a fixed namespace (`aks_subj_*`, `aks_ep_*`, `aks_person_*`, `aks_char_*`, `aks_work_*`). Because they are deterministic, cold archive entries require zero rows in `registry.db`, yet never leak raw provider IDs.
2. Support `entity_redirects` for future entity merges so previously issued IDs transparently resolve to surviving canonical IDs.
3. Expose explicit legacy translators in `POST /v1/resolve/external`:
   - `legacy_host_subject`: applies `decode_legacy_bgm_id` to recover raw Bangumi subject ID.
   - `legacy_host_episode`: applies `encode_legacy_bgm_id` to invert Host's historical `reverseNumericId` bug and recover raw Bangumi episode ID.

## Consequences

- **Positive**: All downstream consumers (`AnimeHostService`, `AnimeReactDownloadHelper`, `kita-platform`) become provider-neutral; correcting TMDB/Mikanani mappings never breaks watch history or downloads; historical migration is lossless and unit-tested.
- **Trade-off**: `AKS_NAMESPACE` must never be changed once IDs are persisted by consumers.
