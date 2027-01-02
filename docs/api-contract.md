# API & MCP Contract

- **Default base URL**: `http://127.0.0.1:4320`
- **Content type**: `application/json`
- **OpenAPI 3.1 spec**: `GET /openapi.json` (unauthenticated)
- **Postman collection**: [`docs/postman/anime-knowledge-service.postman_collection.json`](postman/anime-knowledge-service.postman_collection.json) (covers all 21 REST & HTTP MCP endpoints with auto-chained ID variables)
- **Auth**: `/health`, `/ready`, `/openapi.json` are public. When `AKS_AUTH_TOKEN` is set, all `/v1/*` routes require `Authorization: Bearer <token>` (mandatory when binding outside loopback).
- **Envelope**: Domain endpoints return:

```json
{
  "meta": {
    "knowledgeVersion": "2026-12-26",
    "freshness": "SNAPSHOT",
    "redirectedFrom": "aks_subj_...",
    "warnings": []
  },
  "data": {}
}
```

`freshness` is one of `SNAPSHOT` | `CACHED_LIVE` | `LIVE_PROXY`.

## Error Format

```json
{
  "error": {
    "code": "NOT_FOUND",
    "message": "Not found: Subject 'aks_subj_...' not found"
  }
}
```

Status codes: `400 BAD_REQUEST`, `401 UNAUTHORIZED`, `404 NOT_FOUND`, `409 CONFLICT`, `502 UPSTREAM_ERROR`, `503 UNAVAILABLE`, `500 INTERNAL_ERROR`.

## Core DTOs

- **`ExternalRef`**: `{ provider, entityType, externalId, url, mappingStatus, confidence, seasonNumber?, episodeOffset?, meta?: { originalName?, startYear? }, source? }`
- **`LocalizedNames`**: `{ original, zh, en, aliases[] }`
- **`ImageSet`**: `{ small?, medium?, large? }`
- **`BroadcastInfo`**: `{ originCountry ("JP"|"CN"|"US"|"KR"|"OTHER"|"UNKNOWN"), airYear?, premiereMonth? ("YYYY-MM"), debutSeason? ("YYYY-01|04|07|10"), endDate?, endSeason?, airingSeasons[], airingSeasonsTruncated, courCount?, runType ("SINGLE_COUR"|"MULTI_COUR"|"LONG_RUNNING"|"UNKNOWN"), airStatus ("UPCOMING"|"AIRING"|"FINISHED"), isOngoing, broadcastWeekday? (1..7), broadcastTime? ("HH:MM"), seasonCutoffDay, scheduleTags[] }` (`originCountry` is strictly derived from Bangumi `meta_tags`/explicit region tags/infobox/JP TV station with untagged entries returning `"UNKNOWN"`; `airStatus` and `isOngoing` are evaluated dynamically at serve time against `Utc::now().date_naive()`; see [ADR 0008](adr/0008-anime-broadcast-schedule-and-live-overlay.md) & [ADR 0012](adr/0012-dynamic-air-status-is-ongoing-and-episode-count-heuristics.md))
- **`SubjectSummary`**: `{ id, workId, mediaType, format, names, airDate, totalEpisodes, score, rank?, images, externalRefs[], broadcast? }` (`airDate` preserves Bangumi partial precision: `YYYY`, `YYYY-MM`, or `YYYY-MM-DD`)
- **`Subject`**: `{ id, workId, mediaType, format, names, airDate, totalEpisodes, mainEpisodeCount?, airedEpisodeCount?, duration, score, rank, nsfw, summary, tags[], images, officialWebsite, externalRefs[], episodes?, relations?, staff?, characters?, work?, workMembers?, broadcast? }`
- **`ScheduleItem`**: `{ subject: SubjectSummary, isContinuing: bool, matchedSeasons: string[] }`
- **`Episode`**: `{ id, subjectId, episodeType, sort, epNumber, names, airDate, durationSec, description, externalRefs[] }`
- **`Person`**: `{ id, kind, names, careers[], summary, images, externalRefs[], credits?: Page<CreditEdge>, workCredits?: Page<PersonWorkCredit>, voicedCharacters?: Page<VoicedCharacterEdge>, capabilities: { personCharactersAvailable } }`
- **`Character`**: `{ id, names, gender, summary, images, externalRefs[], primaryWork?, primaryWorkSource? ("COMPUTED" | "MANUAL_PINNED"), appearances?: Page<CharacterAppearanceEdge>, workAppearances?: Page<CharacterWorkAppearance> }`
- **`CharacterWorkAppearance`**: `{ work: WorkSummary, highestRole, mediaTypes[], animeMemberCount, matchedSubjectIds[], voiceActors[], prominenceScore, isPrimaryWork, relatedWorks: [{ relationCode, workId }] }`
- **`PersonWorkCredit`**: `{ work: WorkSummary, roleCodes[], roleLabels[], matchedSubjectIds[] }`
- **`Work`**: `{ id, names, summary, firstAirYear, images, members: [{ subjectId, mediaType, format, names, airDate, relationToWork, externalRefs[] }] }`

## REST Endpoints

### Health & Status

| Method & Path | Description |
| --- | --- |
| `GET /health` | Liveness check (`{ status: "ok", service }`). |
| `GET /ready` | Readiness check (`200` if archive & registry OK, else `503`). |
| `GET /v1/status` | Active snapshot version, source mode, entity counts, capabilities. |
| `GET /v1/admin/ingest/status` | Active version and last 25 ingest records. |
| `POST /v1/admin/ingest/trigger` | Body: `{ target?: "all" \| "r2" \| "drop_folder", force?: bool }`. Spawns async ingest job and returns `{ jobId, status: "STARTED", latestVersion }`. |
| `POST /v1/admin/schedule/sync` | Body: `{ force?: bool }`. Syncs current & next season anime from Bangumi `/calendar` + paginated `/v0/search/subjects` (`meta_tags`) into `live_schedule_overlay`, plus daily (24h-throttled, 48h TTL) `/v0/episodes` refresh into `live_episodes` (Tier 3 Admin). Returns `{ skipped, calendarCount, searchWindowCount, upserted, episodesRefreshed, windowStart, windowEnd, syncedAt }`. |
| `POST /v1/admin/registry/sync` | Tier 3 Admin. Triggers an immediate full Neon Postgres → local SQLite mirror sync (`MirroredRegistryStore`). Returns `{ backend, synced, stats: MirrorSyncStats? }`. |

### Search & Entities

| Method & Path | Input | Output (`data`) |
| --- | --- | --- |
| `POST /v1/search` | `{ query, entityTypes?: ["SUBJECT"\|"PERSON"\|"CHARACTER"\|"WORK"], mediaTypes?: ["ANIME"\|"GAME"\|"BOOK"\|"MUSIC"\|"REAL"], fallback?: "local"\|"live", limit?: 1..50, fast?: bool, expandRelatedAnime?: bool }` | `{ results: [{ entityType, id, score, source ("tantivy"\|"tantivy_expanded"\|"local"\|"live_proxy"), matchReason?, subject?, person?, character?, work? }] }` |
| `GET /v1/works/{workId}` | Path `workId` | `Work` (checks `registry` manual override first, then precomputed `archive_works`) |
| `PUT /v1/works/{workId}` | `{ names?, summary?, firstAirYear?, memberSubjectIds[], canonicalRootSubjectId?, status }` | `Work` (`MANUAL_PINNED` override saved in `registry`) |
| `POST /v1/works/propose` | `{ subjectIds: string[] (<=20), maxDepth?: 1..2 }` | `{ proposals: [{ provisionalKey, members[], conflicts[], reviewRequired }] }` |
| `GET /v1/subjects/{subjectId}` | Query `include?` (`episodes,relations,staff,characters,work,workMembers` or `*`), `refresh?` (`auto`\|`live`\|`none`\|`snapshot`) | `Subject` (merges unexpired local `live_schedule_overlay` and `live_episodes` even on `refresh=snapshot`; populates `workId`, `work`, and inline `workMembers` with `externalRefs` when requested) |
| `POST /v1/subjects/batch` | `{ ids: string[] (<=200), include?: string[], refresh?: "auto"\|"live"\|"none" }` | `{ items: Record<aksId, Subject>, missing: string[], redirects: Record<oldId, newId> }` (merges unexpired local `live_schedule_overlay` and `live_episodes`) |
| `GET /v1/subjects/{subjectId}/episodes` | Query `types?` (`MAIN,SP,OP,ED,PV,MAD,OTHER`), `refresh?` (`auto`\|`live`\|`none`) | `{ subjectId, total, episodes: Episode[] }` |
| `GET /v1/episodes/{episodeId}` | Path `episodeId` | `Episode` |
| `POST /v1/anime/schedule` | `{ years?: int[], seasons?: string[], premiereMonths?: string[], seasonMode?: "AIRING"\|"DEBUT", includeLongRunning?: bool, formats?: string[] (default ["TV"]), originCountries?: string[] (default ["JP"]), weekdays?: int[], includeNsfw?: bool, groupBy?: "NONE"\|"WEEKDAY"\|"SEASON", sortBy?: "AIR_DATE_ASC"\|"AIR_DATE_DESC"\|"SCORE_DESC"\|"RANK_ASC", limit?: 1..500, offset?: int }` (time filters are OR'd; empty defaults to current season; `seasons` queries automatically exclude legacy `YYYY-01-01` year-only TBA placeholders) | `{ seasonCutoffDay, overlaySyncedAt?, appliedFilters, total, items: ScheduleItem[], byWeekday?, bySeason? }` |
| `GET /v1/anime/schedule` | Equivalent comma-separated query params (`years`, `seasons`, `premiereMonths`, `seasonMode`, `includeLongRunning`, `formats`, `originCountries`, `weekdays`, `includeNsfw`, `groupBy`, `sortBy`, `limit`, `offset`) | Same as `POST /v1/anime/schedule` |
| `GET /v1/people/{personId}` | Query `include?` (`credits,workCredits,voicedCharacters`), `mediaTypes?`, `roles?`, `limit?` (1..50), `cursor?` | `Person` |
| `GET /v1/characters/{characterId}` | Query `include?` (`appearances,workAppearances`), `mediaTypes?`, `roles?`, `limit?` (1..50), `cursor?` | `Character` (always includes `primaryWork` & `primaryWorkSource`) |
| `PUT /v1/characters/{characterId}/primary-work` | `{ workId, status: "MANUAL_PINNED" \| "REJECTED" }` | `{ characterId, primaryWork, primaryWorkSource }` |

### Cross-Source ID Resolution & Mapping Calibration

| Method & Path | Input | Output (`data`) |
| --- | --- | --- |
| `POST /v1/resolve/external` | `{ refs: [{ provider, entityType?, externalId }], fallback?: "local"\|"live", autoCreate?: bool }` | `{ resolved: [{ input, aksId, entityType, matchStatus, summary? }] }` |
| `PUT /v1/subjects/{subjectId}/mappings` | `{ provider, entityType, externalId, seasonNumber?, episodeOffset?, meta?, status: "MANUAL_PINNED"\|"REJECTED"\|"AUTO_VERIFIED"\|"CANDIDATE" }` | `{ subjectId, externalRefs: ExternalRef[] }` |
| `POST /v1/subjects/{subjectId}/sync` | `{ providers?: string[], forceImages?: bool, forceEpisodes?: bool, rematchExternal?: bool }` | `{ subject: Subject, updatedProviders: string[] }` |

Supported `provider` values on `resolve/external`: `bangumi`, `tmdb`, `mal`, `anilist`, `anidb`, `mikanani`, `legacy_host_subject`, `legacy_host_episode`.

## Read-Only MCP Server

Available via stdio (`aks mcp`, JSON-RPC 2.0 newline-delimited) and HTTP (`POST /mcp`). Protocol methods: `initialize`, `ping`, `tools/list`, `tools/call`.

| Tool | Required Args | Optional Args | Returns |
| --- | --- | --- | --- |
| `aks_search` | `query` | `entityTypes`, `mediaTypes`, `allowLiveFallback`, `limit` (1..20) | `{ knowledgeVersion, results }` |
| `aks_get_work` | `workId` | — | `{ knowledgeVersion, work }` |
| `aks_get_subject` | `subjectId` | `include` (`episodes,relations,staff,characters,work`) | `{ knowledgeVersion, subject }` |
| `aks_get_episodes` | `subjectId` | `types`, `limit` (1..100), `offset` | `{ knowledgeVersion, subjectId, total, episodes }` |
| `aks_get_person` | `personId` | `mediaTypes`, `roles`, `includeVoicedCharacters`, `groupByWork`, `limit` (1..50), `cursor` | `{ knowledgeVersion, person }` |
| `aks_get_character` | `characterId` | `mediaTypes`, `roles`, `groupByWork` (default `true`), `limit` (1..50) | `{ knowledgeVersion, character }` |
| `aks_resolve_external_id` | `provider`, `externalId` | `entityType`, `allowLiveFallback` | `{ knowledgeVersion, found, aksId?, entityType?, matchStatus?, summary? }` |
| `aks_propose_work` | `subjectIds` | `maxDepth` (1..2) | `{ knowledgeVersion, proposals }` |
| `aks_get_status` | — | — | `StatusResponse` |
| `aks_get_anime_schedule` | — | `years`, `seasons`, `premiereMonths`, `seasonMode`, `includeLongRunning`, `formats`, `originCountries`, `weekdays`, `groupBy`, `limit` | `{ knowledgeVersion, freshness, schedule }` |
