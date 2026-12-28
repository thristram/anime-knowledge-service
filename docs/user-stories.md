# User Stories

AKS serves four distinct consumer personas while keeping personal state, UI workflows, and LLM reasoning outside the knowledge service boundary.

## Persona 1: Personal Anime Tracker & Downloader (`AnimeHostService` + `AnimeReactDownloadHelper`)

- **US-1.1 — Multi-language search without copying image URLs**: As a user adding a new anime in DownloadHelper, I want to search by Chinese title, Japanese title, English title, or alias (including short 2-character queries like `咒术`) and select the exact season or movie, without manually pasting a Bangumi cover URL.
- **US-1.2 — Stable tracking independent of TMDB**: As a user tracking a brand-new episode that just aired on Bangumi, I want to mark it watched or downloaded immediately using its `aks_ep_*` ID even if TMDB has not yet indexed that episode or matched the series.
- **US-1.3 — Safe mapping calibration**: As a user who discovers a wrong TMDB `seasonNumber`, `episodeOffset`, or Mikanani Bangumi ID, I want to pin the corrected mapping as `MANUAL_PINNED` in AKS without losing or rewriting any of my existing collections, episode statuses, keywords, or download tasks in Host.
- **US-1.4 — Live image & episode fallback**: As a user opening an airing anime not yet in the weekly Bangumi Archive dump (or missing cover images), I want AKS to fetch the live data from Bangumi API, cache it, and assign a stable `aks_subj_*` ID seamlessly.
- **US-1.5 — Lossless historical migration**: As the operator of `AnimeHostService`, I want to translate legacy encoded subject IDs and legacy reverse-encoded episode IDs into canonical AKS IDs via a single dry-run-capable migration script, preserving all existing TMDB/Mikanani manual overrides.
- **US-1.6 — Seasonal anime timetable ("新番课程表")**: As a user browsing upcoming and airing Japanese TV anime in DownloadHelper or future mobile apps, I want to query by one or more years, anime seasons (with early premieres like June 21 counted in the July season using a configurable cutoff day, default `10`), or exact premiere months, grouped by broadcast weekday (`1..7`), excluding non-JP donghua/movies/long-running evergreens by default (with toggles to include them).
- **US-1.7 — Cross-season & long-running visibility**: As a user checking the October timetable, I want 24-episode July shows continuing into October clearly tagged (`MULTI_COUR`, `CROSS_SEASON`, contextual `isContinuing: true`), and multi-year ongoing shows clearly tagged (`LONG_RUNNING`, `ONGOING`) without bloated season arrays.
- **US-1.8 — Fresh upcoming season data with zero wait**: As a user checking next season right before premiere week (when the weekly Bangumi Archive snapshot lags by up to 7 days and TMDB has no entry yet), I want the schedule API to return newly announced shows instantly from the pre-synced `live_schedule_overlay` (~100 ms) without waiting for live Bangumi or TMDB lookups.

### Walkthrough: 《咒术回战》 (Jujutsu Kaisen)

1. **Search**: Querying `咒术` or `Jujutsu Kaisen` returns exact `aks_subj_*` entries for Season 1 (`bangumi:294993`), Season 2 (`bangumi:369304`), and Movie 0 (`bangumi:331752`), each with decoded `format` (`TV` / `MOVIE`), `airDate`, cover images, and `externalRefs`.
2. **Episode recording**: The user collects Season 2 and marks episode 1 (`sort=25`, `epNumber=1`) watched. Host stores only `refId = aks_subj_<s2>`, `contentId = aks_ep_<s2_e1>`. Even if TMDB has no entry yet, watching progress works immediately.
3. **Correction**: If auto-matching initially assigned `episodeOffset=0`, the user updates the mapping via `PUT /v1/subjects/{aks_subj_s2}/mappings` with `seasonNumber=2, episodeOffset=24, status=MANUAL_PINNED`. Host's collection and episode IDs remain unchanged; filename templates immediately render `S02E01`.

## Persona 2: KitaCon Event & Anime Catalog Display (`kita-platform`)

- **US-2.1 — Work-level grouping for event cards**: As a convention attendee browsing KitaCon events, I want Season 1, Season 2, and Movie 0 grouped under a single Work proposal (`POST /v1/works/propose`) so an event card doesn't spam duplicate series entries, while preserving the exact `aks_subj_*` reference for movie-specific premieres.
- **US-2.2 — Conservative grouping boundary**: As an editor reviewing Work proposals, I want cross-media adaptations (manga, games, music) and unrelated spinoffs excluded from automatic anime Work grouping so bad transitive merges never pollute the catalog.
- **US-2.3 — Cross-media staff & character discovery**: As a KitaCon catalog builder, I want to look up a voice actor, director, studio, or character and list paginated credits across **both anime and games** (`mediaTypes=ANIME,GAME`) with decoded role enums (`DIRECTOR`, `ANIMATION_STUDIO`, etc.), or grouped by canonical Work (`include=workCredits` / `include=workAppearances`).
- **US-2.4 — Character→Work attribution without hiding context (e.g., 御坂美琴)**: As a KitaCon UI or Resolution Agent querying Mikoto Misaka, I want seasons/OVAs (*Railgun*, *Railgun S*, *Railgun T*, *OVA*) folded into one `某科学的超电磁炮` Work while keeping sibling series (*Index*) separate with `SPINOFF` links, `prominenceScore`, `primaryWork`, and optional `roles=MAIN,SUPPORTING` filtering to hide manga spinoffs and cameos. During an *Index*-themed event panel, the Resolution Agent still sees *Index* and attributes contextually; context-free UIs use `primaryWork`.

## Persona 3: Resolution Agent & External AI Agents (MCP)

- **US-3.1 — Read-only knowledge access**: As an AI agent (KitaCon Resolution Agent or Codex/Claude via stdio MCP), I want bounded, read-only tools (`aks_search`, `aks_get_subject`, `aks_get_episodes`, `aks_get_person`, `aks_get_character`, `aks_resolve_external_id`, `aks_propose_work`, `aks_get_status`) that always include `knowledgeVersion` and explicit capability flags (e.g., `personCharactersAvailable`).
- **US-3.2 — Zero hallucinated relations**: As a Resolution Agent, I want unknown Bangumi numeric codes surfaced as `UNKNOWN_<code>` rather than guessed labels, and missing `person-characters` data surfaced explicitly via `capabilities.personCharactersAvailable: false`.
- **US-3.3 — External ID grounding**: As an agent reading a convention page referencing a MAL or AniList ID, I want `aks_resolve_external_id` to map it deterministically to the canonical AKS ID.

## Persona 4: Self-Hosted & Cloud Operator

- **US-4.1 — Automated weekly archive pipeline**: As the maintainer, I want a scheduled GitHub Actions workflow to fetch the latest `bangumi/Archive` release + `Fribb/anime-lists`, build and smoke-test `archive.db`, compress it with `zstd`, and publish it to Cloudflare R2 automatically.
- **US-4.2 — Turnkey NAS deployment**: As a NAS owner, I want a multi-arch (`linux/amd64`, `linux/arm64`) Docker image on GHCR and a `docker-compose.yml` that auto-pulls new R2 snapshots without downtime.
- **US-4.3 — Zero-volume stateless cloud deployment**: As a cloud deployer, I want small stateless containers to boot in seconds by downloading the verified `.db.zst` snapshot from R2 into local ephemeral disk, avoiding paid network volumes and OOM build failures.
- **US-4.4 — Safe rollback**: As an operator, I want a broken import or corrupt download to fail smoke tests/SHA256 verification before touching `active.json`, keeping the previous snapshot serving uninterrupted.
