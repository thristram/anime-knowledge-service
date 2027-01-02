use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Freshness {
    Snapshot,
    CachedLive,
    LiveProxy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MappingStatus {
    AutoVerified,
    Candidate,
    ManualPinned,
    Rejected,
}

impl MappingStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::AutoVerified => "AUTO_VERIFIED",
            Self::Candidate => "CANDIDATE",
            Self::ManualPinned => "MANUAL_PINNED",
            Self::Rejected => "REJECTED",
        }
    }

    pub fn parse_lossy(s: &str) -> Self {
        match s.trim().to_ascii_uppercase().as_str() {
            "MANUAL_PINNED" => Self::ManualPinned,
            "AUTO_VERIFIED" => Self::AutoVerified,
            "REJECTED" => Self::Rejected,
            _ => Self::Candidate,
        }
    }

    /// Higher numeric rank wins when merging external refs.
    pub fn precedence(&self) -> u8 {
        match self {
            Self::ManualPinned => 100,
            Self::Rejected => 95,
            Self::AutoVerified => 60,
            Self::Candidate => 30,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ResponseMeta {
    pub knowledge_version: Option<String>,
    pub freshness: Freshness,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redirected_from: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ApiEnvelope<T> {
    pub meta: ResponseMeta,
    pub data: T,
}

impl<T> ApiEnvelope<T> {
    pub fn new(meta: ResponseMeta, data: T) -> Self {
        Self { meta, data }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExternalRefMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_year: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExternalRef {
    pub provider: String,
    pub entity_type: String,
    pub external_id: String,
    pub url: Option<String>,
    pub mapping_status: MappingStatus,
    pub confidence: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub season_number: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode_offset: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meta: Option<ExternalRefMeta>,
    /// Source provenance: ARCHIVE_SNAPSHOT | COMMUNITY_MAPPING | LIVE_PROXY | MANUAL_PINNED
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

pub fn build_external_url(provider: &str, entity_type: &str, external_id: &str) -> Option<String> {
    let id = external_id.trim();
    if id.is_empty() {
        return None;
    }
    match (provider, entity_type) {
        ("bangumi", "subject") => Some(format!("https://bgm.tv/subject/{id}")),
        ("bangumi", "episode") => Some(format!("https://bgm.tv/ep/{id}")),
        ("bangumi", "person") => Some(format!("https://bgm.tv/person/{id}")),
        ("bangumi", "character") => Some(format!("https://bgm.tv/character/{id}")),
        ("tmdb", "movie") => Some(format!("https://www.themoviedb.org/movie/{id}")),
        ("tmdb", "tv") | ("tmdb", "tv_season") => {
            Some(format!("https://www.themoviedb.org/tv/{id}"))
        }
        ("mal", "subject") | ("mal", "anime") => {
            Some(format!("https://myanimelist.net/anime/{id}"))
        }
        ("anilist", "subject") | ("anilist", "anime") => {
            Some(format!("https://anilist.co/anime/{id}"))
        }
        ("anidb", "subject") | ("anidb", "anime") => Some(format!("https://anidb.net/anime/{id}")),
        ("mikanani", _) => Some(format!("https://mikanani.me/Home/Bangumi/{id}")),
        _ => None,
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct LocalizedNames {
    pub original: String,
    pub zh: Option<String>,
    pub en: Option<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
}

impl LocalizedNames {
    pub fn display_name(&self) -> &str {
        self.zh
            .as_deref()
            .filter(|s| !s.is_empty())
            .or(self.en.as_deref().filter(|s| !s.is_empty()))
            .unwrap_or(&self.original)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImageSet {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub small: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub medium: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub large: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TagCount {
    pub name: String,
    pub count: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BroadcastInfo {
    pub origin_country: String,
    pub air_year: Option<i32>,
    pub premiere_month: Option<String>,
    pub debut_season: Option<String>,
    pub end_date: Option<String>,
    pub end_season: Option<String>,
    #[serde(default)]
    pub airing_seasons: Vec<String>,
    pub airing_seasons_truncated: bool,
    pub cour_count: Option<i64>,
    pub run_type: String,
    pub is_ongoing: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub air_status: Option<String>,
    pub broadcast_weekday: Option<u8>,
    pub broadcast_time: Option<String>,
    pub season_cutoff_day: u32,
    #[serde(default)]
    pub schedule_tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SubjectSummary {
    pub id: String,
    pub work_id: Option<String>,
    pub media_type: String,
    pub format: String,
    pub names: LocalizedNames,
    pub air_date: Option<String>,
    pub total_episodes: Option<i64>,
    pub score: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rank: Option<i64>,
    pub images: Option<ImageSet>,
    #[serde(default)]
    pub external_refs: Vec<ExternalRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub broadcast: Option<BroadcastInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PersonSummary {
    pub id: String,
    pub kind: String,
    pub names: LocalizedNames,
    #[serde(default)]
    pub careers: Vec<String>,
    pub images: Option<ImageSet>,
    #[serde(default)]
    pub external_refs: Vec<ExternalRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CharacterSummary {
    pub id: String,
    pub names: LocalizedNames,
    pub gender: Option<String>,
    pub images: Option<ImageSet>,
    #[serde(default)]
    pub external_refs: Vec<ExternalRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkSummary {
    pub id: String,
    pub names: LocalizedNames,
    pub first_air_year: Option<i64>,
    pub images: Option<ImageSet>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkMember {
    pub subject_id: String,
    pub media_type: String,
    pub format: String,
    pub names: LocalizedNames,
    pub air_date: Option<String>,
    pub relation_to_work: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub external_refs: Vec<ExternalRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Work {
    pub id: String,
    pub names: LocalizedNames,
    pub summary: Option<String>,
    pub first_air_year: Option<i64>,
    pub images: Option<ImageSet>,
    pub members: Vec<WorkMember>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Episode {
    pub id: String,
    pub subject_id: String,
    pub episode_type: String,
    pub sort: f64,
    pub ep_number: Option<i64>,
    pub names: LocalizedNames,
    pub air_date: Option<String>,
    pub duration_sec: Option<i64>,
    pub description: Option<String>,
    #[serde(default)]
    pub external_refs: Vec<ExternalRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RelationEdge {
    pub relation_code: String,
    pub subject: SubjectSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct StaffEdge {
    pub role_code: String,
    pub role_label: String,
    pub person: PersonSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SubjectCharacterEdge {
    pub role_type: String,
    pub character: CharacterSummary,
    #[serde(default)]
    pub voice_actors: Vec<PersonSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Subject {
    pub id: String,
    pub work_id: Option<String>,
    pub media_type: String,
    pub format: String,
    pub names: LocalizedNames,
    pub air_date: Option<String>,
    pub total_episodes: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_episode_count: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aired_episode_count: Option<i64>,
    pub duration: Option<String>,
    pub score: Option<f64>,
    pub rank: Option<i64>,
    pub nsfw: bool,
    pub summary: Option<String>,
    #[serde(default)]
    pub tags: Vec<TagCount>,
    pub images: Option<ImageSet>,
    pub official_website: Option<String>,
    #[serde(default)]
    pub external_refs: Vec<ExternalRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episodes: Option<Vec<Episode>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relations: Option<Vec<RelationEdge>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub staff: Option<Vec<StaffEdge>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub characters: Option<Vec<SubjectCharacterEdge>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work: Option<WorkSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_members: Option<Vec<WorkMember>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub broadcast: Option<BroadcastInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Page<T> {
    pub items: Vec<T>,
    pub total: i64,
    pub limit: usize,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreditEdge {
    pub role_code: String,
    pub role_label: String,
    pub subject: SubjectSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct VoicedCharacterEdge {
    pub character: CharacterSummary,
    pub subject: SubjectSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Person {
    pub id: String,
    pub kind: String,
    pub names: LocalizedNames,
    #[serde(default)]
    pub careers: Vec<String>,
    pub summary: Option<String>,
    pub images: Option<ImageSet>,
    #[serde(default)]
    pub external_refs: Vec<ExternalRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credits: Option<Page<CreditEdge>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_credits: Option<Page<PersonWorkCredit>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voiced_characters: Option<Page<VoicedCharacterEdge>>,
    pub capabilities: PersonCapabilities,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkRelationSummary {
    pub relation_code: String,
    pub work_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PersonWorkCredit {
    pub work: WorkSummary,
    #[serde(default)]
    pub role_codes: Vec<String>,
    #[serde(default)]
    pub role_labels: Vec<String>,
    #[serde(default)]
    pub matched_subject_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CharacterWorkAppearance {
    pub work: WorkSummary,
    pub highest_role: String,
    #[serde(default)]
    pub media_types: Vec<String>,
    pub anime_member_count: i64,
    #[serde(default)]
    pub matched_subject_ids: Vec<String>,
    #[serde(default)]
    pub voice_actors: Vec<PersonSummary>,
    pub prominence_score: f64,
    pub is_primary_work: bool,
    #[serde(default)]
    pub related_works: Vec<WorkRelationSummary>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PersonCapabilities {
    pub person_characters_available: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct CharacterAppearanceEdge {
    pub role_type: String,
    pub subject: SubjectSummary,
    #[serde(default)]
    pub voice_actors: Vec<PersonSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Character {
    pub id: String,
    pub names: LocalizedNames,
    pub gender: Option<String>,
    pub summary: Option<String>,
    pub images: Option<ImageSet>,
    #[serde(default)]
    pub external_refs: Vec<ExternalRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub primary_work: Option<WorkSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub primary_work_source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub appearances: Option<Page<CharacterAppearanceEdge>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_appearances: Option<Page<CharacterWorkAppearance>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SearchRequest {
    pub query: String,
    #[serde(default)]
    pub entity_types: Vec<String>,
    #[serde(default)]
    pub media_types: Vec<String>,
    #[serde(default = "default_fallback_local")]
    pub fallback: String,
    #[serde(default = "default_search_limit")]
    pub limit: usize,
    /// When true, skip remote RegistryStore enrichment for sub-15ms snapshot-only responses.
    #[serde(default)]
    pub fast: bool,
    /// When true, expand top PERSON/CHARACTER hits into their linked ANIME subjects in a single hop.
    #[serde(default)]
    pub expand_related_anime: bool,
}

fn default_fallback_local() -> String {
    "local".to_string()
}

fn default_search_limit() -> usize {
    10
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub entity_type: String,
    pub id: String,
    pub score: f64,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub match_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<SubjectSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub person: Option<PersonSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub character: Option<CharacterSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work: Option<WorkSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SearchResponse {
    pub results: Vec<SearchHit>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BatchSubjectsRequest {
    pub ids: Vec<String>,
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default = "default_refresh_auto")]
    pub refresh: String,
}

fn default_refresh_auto() -> String {
    "auto".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct BatchSubjectsResponse {
    pub items: std::collections::HashMap<String, Subject>,
    pub missing: Vec<String>,
    pub redirects: std::collections::HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct EpisodesResponse {
    pub subject_id: String,
    pub total: usize,
    pub episodes: Vec<Episode>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ResolveExternalRefInput {
    pub provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity_type: Option<String>,
    pub external_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ResolveExternalRequest {
    pub refs: Vec<ResolveExternalRefInput>,
    #[serde(default = "default_fallback_local")]
    pub fallback: String,
    #[serde(default)]
    pub auto_create: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedExternalItem {
    pub input: ResolveExternalRefInput,
    pub aks_id: Option<String>,
    pub entity_type: Option<String>,
    pub match_status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ResolveExternalResponse {
    pub resolved: Vec<ResolvedExternalItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpsertMappingRequest {
    pub provider: String,
    pub entity_type: String,
    pub external_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub season_number: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode_offset: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meta: Option<ExternalRefMeta>,
    pub status: MappingStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpsertMappingResponse {
    pub subject_id: String,
    pub external_refs: Vec<ExternalRef>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SyncSubjectRequest {
    #[serde(default)]
    pub providers: Vec<String>,
    #[serde(default)]
    pub force_images: bool,
    #[serde(default)]
    pub force_episodes: bool,
    #[serde(default)]
    pub rematch_external: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SyncSubjectResponse {
    pub subject: Subject,
    pub updated_providers: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpsertWorkRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub names: Option<LocalizedNames>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_air_year: Option<i64>,
    pub member_subject_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub canonical_root_subject_id: Option<String>,
    pub status: MappingStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PinCharacterPrimaryWorkRequest {
    pub work_id: String,
    pub status: MappingStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PinCharacterPrimaryWorkResponse {
    pub character_id: String,
    pub primary_work: Option<WorkSummary>,
    pub primary_work_source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProposeWorksRequest {
    pub subject_ids: Vec<String>,
    #[serde(default = "default_max_depth")]
    pub max_depth: usize,
}

fn default_max_depth() -> usize {
    2
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkProposalMember {
    pub subject_id: String,
    pub media_type: String,
    pub format: String,
    pub names: LocalizedNames,
    pub reason_path: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkProposal {
    pub provisional_key: String,
    pub members: Vec<WorkProposalMember>,
    pub conflicts: Vec<String>,
    pub review_required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProposeWorksResponse {
    pub proposals: Vec<WorkProposal>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct EntityCounts {
    pub works: i64,
    pub subjects: i64,
    pub episodes: i64,
    pub persons: i64,
    pub characters: i64,
    pub subject_relations: i64,
    pub subject_persons: i64,
    pub subject_characters: i64,
    pub person_characters: i64,
    pub community_mappings: i64,
    pub external_refs: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    pub person_characters_available: bool,
    pub live_bangumi_enabled: bool,
    pub live_tmdb_enabled: bool,
    pub live_jikan_enabled: bool,
    pub r2_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct StatusResponse {
    pub service: String,
    pub active_version: Option<String>,
    pub snapshot_source: String,
    pub registry_backend: String,
    pub counts: EntityCounts,
    pub last_archive_sync_at: Option<String>,
    pub capabilities: Capabilities,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct IngestRecord {
    pub version: String,
    pub source: String,
    pub status: String,
    pub started_at: String,
    pub completed_at: Option<String>,
    pub counts: Option<serde_json::Value>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct IngestStatusResponse {
    pub active_version: Option<String>,
    pub history: Vec<IngestRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct IngestTriggerRequest {
    #[serde(default = "default_ingest_target")]
    pub target: String,
    #[serde(default)]
    pub force: bool,
}

fn default_ingest_target() -> String {
    "all".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct IngestTriggerResponse {
    pub job_id: String,
    pub status: String,
    pub latest_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct HealthResponse {
    pub status: String,
    pub service: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReadyResponse {
    pub ready: bool,
    pub active_version: Option<String>,
    pub archive_ok: bool,
    pub registry_ok: bool,
    pub providers_configured: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AnimeScheduleRequest {
    #[serde(default)]
    pub years: Vec<i32>,
    #[serde(default)]
    pub seasons: Vec<String>,
    #[serde(default)]
    pub premiere_months: Vec<String>,
    #[serde(default = "default_season_mode")]
    pub season_mode: String,
    #[serde(default)]
    pub include_long_running: bool,
    #[serde(default)]
    pub formats: Vec<String>,
    #[serde(default)]
    pub origin_countries: Vec<String>,
    #[serde(default)]
    pub weekdays: Vec<u8>,
    #[serde(default)]
    pub include_nsfw: bool,
    #[serde(default = "default_group_by")]
    pub group_by: String,
    #[serde(default = "default_sort_by")]
    pub sort_by: String,
    #[serde(default = "default_schedule_limit")]
    pub limit: usize,
    #[serde(default)]
    pub offset: usize,
}

fn default_season_mode() -> String {
    "AIRING".to_string()
}

fn default_group_by() -> String {
    "NONE".to_string()
}

fn default_sort_by() -> String {
    "AIR_DATE_ASC".to_string()
}

fn default_schedule_limit() -> usize {
    100
}

impl Default for AnimeScheduleRequest {
    fn default() -> Self {
        Self {
            years: Vec::new(),
            seasons: Vec::new(),
            premiere_months: Vec::new(),
            season_mode: default_season_mode(),
            include_long_running: false,
            formats: Vec::new(),
            origin_countries: Vec::new(),
            weekdays: Vec::new(),
            include_nsfw: false,
            group_by: default_group_by(),
            sort_by: default_sort_by(),
            limit: default_schedule_limit(),
            offset: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AppliedScheduleFilters {
    pub years: Vec<i32>,
    pub seasons: Vec<String>,
    pub premiere_months: Vec<String>,
    pub season_mode: String,
    pub include_long_running: bool,
    pub formats: Vec<String>,
    pub origin_countries: Vec<String>,
    pub weekdays: Vec<u8>,
    pub include_nsfw: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleItem {
    pub subject: SubjectSummary,
    pub is_continuing: bool,
    pub matched_seasons: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AnimeScheduleResponse {
    pub season_cutoff_day: u32,
    pub overlay_synced_at: Option<String>,
    pub applied_filters: AppliedScheduleFilters,
    pub total: usize,
    pub items: Vec<ScheduleItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by_weekday: Option<std::collections::BTreeMap<String, Vec<ScheduleItem>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by_season: Option<std::collections::BTreeMap<String, Vec<ScheduleItem>>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleSyncRequest {
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleSyncResponse {
    pub skipped: bool,
    pub calendar_count: usize,
    pub search_window_count: usize,
    pub upserted: usize,
    #[serde(default)]
    pub episodes_refreshed: usize,
    pub window_start: String,
    pub window_end: String,
    pub synced_at: String,
}
