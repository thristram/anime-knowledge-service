use std::sync::Arc;

use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::middleware;
use axum::response::IntoResponse;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use tower_http::cors::CorsLayer;
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::trace::TraceLayer;
use utoipa::OpenApi;

use crate::auth::{require_tier, AuthPrincipal, AuthTier, AuthVerifier};
use crate::config::SnapshotSourceMode;
use crate::db::registry::MirrorSyncStats;
use crate::error::AksResult;
use crate::mcp::{handle_mcp_http, McpRequest};
use crate::models::{
    AnimeScheduleRequest, AnimeScheduleResponse, ApiEnvelope, BatchSubjectsRequest,
    BatchSubjectsResponse, Character, Episode, EpisodesResponse, HealthResponse,
    IngestStatusResponse, IngestTriggerRequest, IngestTriggerResponse, Person,
    PinCharacterPrimaryWorkRequest, PinCharacterPrimaryWorkResponse, ProposeWorksRequest,
    ProposeWorksResponse, ReadyResponse, ResolveExternalRequest, ResolveExternalResponse,
    ScheduleSyncRequest, ScheduleSyncResponse, SearchRequest, SearchResponse, StatusResponse,
    Subject, SyncSubjectRequest, SyncSubjectResponse, UpsertMappingRequest, UpsertMappingResponse,
    UpsertWorkRequest, Work,
};
use crate::service::AksService;

#[derive(OpenApi)]
#[openapi(
    info(
        title = "Anime Knowledge Service API",
        version = "0.1.0",
        description = "Standalone deterministic anime knowledge base, cross-source ID mapper, and provider proxy."
    ),
    paths(
        health,
        ready,
        status,
        search,
        get_work,
        upsert_work,
        propose_works,
        get_subject,
        batch_subjects,
        get_subject_episodes,
        upsert_subject_mapping,
        sync_subject,
        get_episode,
        get_person,
        get_character,
        pin_character_primary_work,
        resolve_external,
        get_anime_schedule_post,
        get_anime_schedule_get,
        ingest_status,
        ingest_trigger,
        schedule_sync,
        registry_sync,
    )
)]
pub struct ApiDoc;

pub fn build_router(service: Arc<AksService>) -> Router {
    let verifier = Arc::new(AuthVerifier::new(service.config.auth.clone()));
    let max_body = service.config.max_body_bytes;

    let read_routes = Router::new()
        .route("/status", get(status))
        .route("/search", post(search))
        .route("/works/{work_id}", get(get_work))
        .route("/works/propose", post(propose_works))
        .route("/subjects/batch", post(batch_subjects))
        .route("/subjects/{subject_id}", get(get_subject))
        .route("/subjects/{subject_id}/episodes", get(get_subject_episodes))
        .route("/episodes/{episode_id}", get(get_episode))
        .route("/people/{person_id}", get(get_person))
        .route("/characters/{character_id}", get(get_character))
        .route("/resolve/external", post(resolve_external))
        .route(
            "/anime/schedule",
            get(get_anime_schedule_get).post(get_anime_schedule_post),
        )
        .layer(middleware::from_fn_with_state(
            (verifier.clone(), AuthTier::Read),
            require_tier,
        ));

    let write_routes = Router::new()
        .route("/works/{work_id}", put(upsert_work))
        .route(
            "/subjects/{subject_id}/mappings",
            put(upsert_subject_mapping),
        )
        .route("/subjects/{subject_id}/sync", post(sync_subject))
        .route(
            "/characters/{character_id}/primary-work",
            put(pin_character_primary_work),
        )
        .layer(middleware::from_fn_with_state(
            (verifier.clone(), AuthTier::Write),
            require_tier,
        ));

    let admin_routes = Router::new()
        .route("/admin/ingest/status", get(ingest_status))
        .route("/admin/ingest/trigger", post(ingest_trigger))
        .route("/admin/schedule/sync", post(schedule_sync))
        .route("/admin/registry/sync", post(registry_sync))
        .layer(middleware::from_fn_with_state(
            (verifier.clone(), AuthTier::Admin),
            require_tier,
        ));

    let mcp_route =
        Router::new()
            .route("/mcp", post(mcp_http_handler))
            .layer(middleware::from_fn_with_state(
                (verifier, AuthTier::Read),
                require_tier,
            ));

    let v1_routes = read_routes.merge(write_routes).merge(admin_routes);

    Router::new()
        .route("/health", get(health))
        .route("/ready", get(ready))
        .route("/openapi.json", get(openapi_json))
        .merge(mcp_route)
        .nest("/v1", v1_routes)
        .layer(RequestBodyLimitLayer::new(max_body))
        .layer(CorsLayer::permissive())
        .layer(TraceLayer::new_for_http())
        .with_state(service)
}

async fn openapi_json() -> Json<utoipa::openapi::OpenApi> {
    Json(ApiDoc::openapi())
}

async fn mcp_http_handler(
    State(service): State<Arc<AksService>>,
    Json(req): Json<McpRequest>,
) -> impl IntoResponse {
    let resp = handle_mcp_http(&service, req).await;
    match resp {
        Some(value) => (StatusCode::OK, Json(value)).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

#[utoipa::path(get, path = "/health", responses((status = 200, body = HealthResponse)))]
async fn health() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".to_string(),
        service: "anime-knowledge-service".to_string(),
    })
}

#[utoipa::path(get, path = "/ready", responses((status = 200, body = ReadyResponse), (status = 503, body = ReadyResponse)))]
async fn ready(State(service): State<Arc<AksService>>) -> (StatusCode, Json<ReadyResponse>) {
    let r = service.ready().await;
    let code = if r.ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (code, Json(r))
}

#[utoipa::path(get, path = "/v1/status", responses((status = 200, body = StatusResponse)))]
async fn status(State(service): State<Arc<AksService>>) -> AksResult<Json<StatusResponse>> {
    Ok(Json(service.status().await?))
}

fn clamp_fallback(req_fallback: &str, allow_live: bool) -> (String, Option<String>) {
    if !allow_live && req_fallback.eq_ignore_ascii_case("live") {
        (
            "local".to_string(),
            Some(
                "Live upstream fallback restricted to curator/write tier; served from snapshot"
                    .to_string(),
            ),
        )
    } else {
        (req_fallback.to_string(), None)
    }
}

fn clamp_refresh(req_refresh: &str, allow_live: bool) -> (String, Option<String>) {
    if !allow_live
        && (req_refresh.eq_ignore_ascii_case("live") || req_refresh.eq_ignore_ascii_case("auto"))
    {
        let warn = if req_refresh.eq_ignore_ascii_case("live") {
            Some(
                "Live upstream refresh restricted to curator/write tier; served from snapshot"
                    .to_string(),
            )
        } else {
            None
        };
        ("snapshot".to_string(), warn)
    } else {
        (req_refresh.to_string(), None)
    }
}

#[utoipa::path(post, path = "/v1/search", request_body = SearchRequest, responses((status = 200, body = ApiEnvelope<SearchResponse>)))]
async fn search(
    State(service): State<Arc<AksService>>,
    principal: Option<Extension<AuthPrincipal>>,
    Json(mut req): Json<SearchRequest>,
) -> AksResult<Json<ApiEnvelope<SearchResponse>>> {
    let allow_live = principal.map(|p| p.allow_live_upstream).unwrap_or(true);
    let (fb, warn) = clamp_fallback(&req.fallback, allow_live);
    req.fallback = fb;
    let (mut meta, data) = service.search(&req).await?;
    if let Some(w) = warn {
        meta.warnings.push(w);
    }
    Ok(Json(ApiEnvelope::new(meta, data)))
}

#[utoipa::path(get, path = "/v1/works/{work_id}", responses((status = 200, body = ApiEnvelope<Work>)))]
async fn get_work(
    State(service): State<Arc<AksService>>,
    Path(work_id): Path<String>,
) -> AksResult<Json<ApiEnvelope<Work>>> {
    let (meta, data) = service.get_work(&work_id).await?;
    Ok(Json(ApiEnvelope::new(meta, data)))
}

#[utoipa::path(post, path = "/v1/works/propose", request_body = ProposeWorksRequest, responses((status = 200, body = ApiEnvelope<ProposeWorksResponse>)))]
async fn propose_works(
    State(service): State<Arc<AksService>>,
    Json(req): Json<ProposeWorksRequest>,
) -> AksResult<Json<ApiEnvelope<ProposeWorksResponse>>> {
    let (meta, data) = service.propose_works(&req).await?;
    Ok(Json(ApiEnvelope::new(meta, data)))
}

#[derive(Debug, Default, Deserialize)]
struct SubjectQuery {
    include: Option<String>,
    refresh: Option<String>,
}

#[utoipa::path(get, path = "/v1/subjects/{subject_id}", responses((status = 200, body = ApiEnvelope<Subject>)))]
async fn get_subject(
    State(service): State<Arc<AksService>>,
    principal: Option<Extension<AuthPrincipal>>,
    Path(subject_id): Path<String>,
    Query(q): Query<SubjectQuery>,
) -> AksResult<Json<ApiEnvelope<Subject>>> {
    let allow_live = principal.map(|p| p.allow_live_upstream).unwrap_or(true);
    let includes = split_csv(q.include.as_deref());
    let (refresh, warn) = clamp_refresh(q.refresh.as_deref().unwrap_or("auto"), allow_live);
    let (mut meta, data) = service
        .get_subject(&subject_id, &includes, &refresh)
        .await?;
    if let Some(w) = warn {
        meta.warnings.push(w);
    }
    Ok(Json(ApiEnvelope::new(meta, data)))
}

#[utoipa::path(post, path = "/v1/subjects/batch", request_body = BatchSubjectsRequest, responses((status = 200, body = ApiEnvelope<BatchSubjectsResponse>)))]
async fn batch_subjects(
    State(service): State<Arc<AksService>>,
    principal: Option<Extension<AuthPrincipal>>,
    Json(mut req): Json<BatchSubjectsRequest>,
) -> AksResult<Json<ApiEnvelope<BatchSubjectsResponse>>> {
    let allow_live = principal.map(|p| p.allow_live_upstream).unwrap_or(true);
    let (refresh, warn) = clamp_refresh(&req.refresh, allow_live);
    req.refresh = refresh;
    let (mut meta, data) = service.batch_subjects(&req).await?;
    if let Some(w) = warn {
        meta.warnings.push(w);
    }
    Ok(Json(ApiEnvelope::new(meta, data)))
}

#[derive(Debug, Default, Deserialize)]
struct EpisodesQuery {
    types: Option<String>,
    refresh: Option<String>,
}

#[utoipa::path(get, path = "/v1/subjects/{subject_id}/episodes", responses((status = 200, body = ApiEnvelope<EpisodesResponse>)))]
async fn get_subject_episodes(
    State(service): State<Arc<AksService>>,
    principal: Option<Extension<AuthPrincipal>>,
    Path(subject_id): Path<String>,
    Query(q): Query<EpisodesQuery>,
) -> AksResult<Json<ApiEnvelope<EpisodesResponse>>> {
    let allow_live = principal.map(|p| p.allow_live_upstream).unwrap_or(true);
    let types = split_csv(q.types.as_deref());
    let (refresh, warn) = clamp_refresh(q.refresh.as_deref().unwrap_or("auto"), allow_live);
    let (mut meta, data) = service
        .get_subject_episodes(&subject_id, &types, &refresh)
        .await?;
    if let Some(w) = warn {
        meta.warnings.push(w);
    }
    Ok(Json(ApiEnvelope::new(meta, data)))
}

#[utoipa::path(put, path = "/v1/subjects/{subject_id}/mappings", request_body = UpsertMappingRequest, responses((status = 200, body = ApiEnvelope<UpsertMappingResponse>)))]
async fn upsert_subject_mapping(
    State(service): State<Arc<AksService>>,
    principal: Option<Extension<AuthPrincipal>>,
    Path(subject_id): Path<String>,
    Json(req): Json<UpsertMappingRequest>,
) -> AksResult<Json<ApiEnvelope<UpsertMappingResponse>>> {
    let actor = principal.as_ref().map(|p| p.actor.as_str());
    let (meta, data) = service
        .upsert_subject_mapping_as(&subject_id, &req, actor)
        .await?;
    Ok(Json(ApiEnvelope::new(meta, data)))
}

#[utoipa::path(post, path = "/v1/subjects/{subject_id}/sync", request_body = SyncSubjectRequest, responses((status = 200, body = ApiEnvelope<SyncSubjectResponse>)))]
async fn sync_subject(
    State(service): State<Arc<AksService>>,
    Path(subject_id): Path<String>,
    body: Option<Json<SyncSubjectRequest>>,
) -> AksResult<Json<ApiEnvelope<SyncSubjectResponse>>> {
    let req = body.map(|b| b.0).unwrap_or_default();
    let (meta, data) = service.sync_subject(&subject_id, &req).await?;
    Ok(Json(ApiEnvelope::new(meta, data)))
}

#[utoipa::path(get, path = "/v1/episodes/{episode_id}", responses((status = 200, body = ApiEnvelope<Episode>)))]
async fn get_episode(
    State(service): State<Arc<AksService>>,
    Path(episode_id): Path<String>,
) -> AksResult<Json<ApiEnvelope<Episode>>> {
    let (meta, data) = service.get_episode(&episode_id).await?;
    Ok(Json(ApiEnvelope::new(meta, data)))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersonQuery {
    include: Option<String>,
    media_types: Option<String>,
    roles: Option<String>,
    limit: Option<usize>,
    cursor: Option<String>,
}

#[utoipa::path(get, path = "/v1/people/{person_id}", responses((status = 200, body = ApiEnvelope<Person>)))]
async fn get_person(
    State(service): State<Arc<AksService>>,
    Path(person_id): Path<String>,
    Query(q): Query<PersonQuery>,
) -> AksResult<Json<ApiEnvelope<Person>>> {
    let includes = split_csv(q.include.as_deref());
    let media_types = split_csv(q.media_types.as_deref());
    let roles = split_csv(q.roles.as_deref());
    let (meta, data) = service
        .get_person(
            &person_id,
            &includes,
            &media_types,
            &roles,
            q.limit.unwrap_or(20),
            q.cursor.as_deref(),
        )
        .await?;
    Ok(Json(ApiEnvelope::new(meta, data)))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CharacterQuery {
    include: Option<String>,
    media_types: Option<String>,
    roles: Option<String>,
    limit: Option<usize>,
    cursor: Option<String>,
}

#[utoipa::path(get, path = "/v1/characters/{character_id}", responses((status = 200, body = ApiEnvelope<Character>)))]
async fn get_character(
    State(service): State<Arc<AksService>>,
    Path(character_id): Path<String>,
    Query(q): Query<CharacterQuery>,
) -> AksResult<Json<ApiEnvelope<Character>>> {
    let includes = split_csv(q.include.as_deref());
    let media_types = split_csv(q.media_types.as_deref());
    let roles = split_csv(q.roles.as_deref());
    let (meta, data) = service
        .get_character(
            &character_id,
            &includes,
            &media_types,
            &roles,
            q.limit.unwrap_or(20),
            q.cursor.as_deref(),
        )
        .await?;
    Ok(Json(ApiEnvelope::new(meta, data)))
}

#[utoipa::path(put, path = "/v1/works/{work_id}", request_body = UpsertWorkRequest, responses((status = 200, body = ApiEnvelope<Work>)))]
async fn upsert_work(
    State(service): State<Arc<AksService>>,
    principal: Option<Extension<AuthPrincipal>>,
    Path(work_id): Path<String>,
    Json(req): Json<UpsertWorkRequest>,
) -> AksResult<Json<ApiEnvelope<Work>>> {
    let actor = principal.as_ref().map(|p| p.actor.as_str());
    let (meta, data) = service.upsert_work_as(&work_id, &req, actor).await?;
    Ok(Json(ApiEnvelope::new(meta, data)))
}

#[utoipa::path(put, path = "/v1/characters/{character_id}/primary-work", request_body = PinCharacterPrimaryWorkRequest, responses((status = 200, body = ApiEnvelope<PinCharacterPrimaryWorkResponse>)))]
async fn pin_character_primary_work(
    State(service): State<Arc<AksService>>,
    principal: Option<Extension<AuthPrincipal>>,
    Path(character_id): Path<String>,
    Json(req): Json<PinCharacterPrimaryWorkRequest>,
) -> AksResult<Json<ApiEnvelope<PinCharacterPrimaryWorkResponse>>> {
    let actor = principal.as_ref().map(|p| p.actor.as_str());
    let (meta, data) = service
        .pin_character_primary_work_as(&character_id, &req, actor)
        .await?;
    Ok(Json(ApiEnvelope::new(meta, data)))
}

#[utoipa::path(post, path = "/v1/resolve/external", request_body = ResolveExternalRequest, responses((status = 200, body = ApiEnvelope<ResolveExternalResponse>)))]
async fn resolve_external(
    State(service): State<Arc<AksService>>,
    principal: Option<Extension<AuthPrincipal>>,
    Json(mut req): Json<ResolveExternalRequest>,
) -> AksResult<Json<ApiEnvelope<ResolveExternalResponse>>> {
    let allow_live = principal.map(|p| p.allow_live_upstream).unwrap_or(true);
    let (fb, warn) = clamp_fallback(&req.fallback, allow_live);
    req.fallback = fb;
    let (mut meta, data) = service.resolve_external(&req).await?;
    if let Some(w) = warn {
        meta.warnings.push(w);
    }
    Ok(Json(ApiEnvelope::new(meta, data)))
}

#[utoipa::path(post, path = "/v1/anime/schedule", request_body = AnimeScheduleRequest, responses((status = 200, body = ApiEnvelope<AnimeScheduleResponse>)))]
async fn get_anime_schedule_post(
    State(service): State<Arc<AksService>>,
    Json(req): Json<AnimeScheduleRequest>,
) -> AksResult<Json<ApiEnvelope<AnimeScheduleResponse>>> {
    let (meta, data) = service.get_anime_schedule(&req).await?;
    Ok(Json(ApiEnvelope::new(meta, data)))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScheduleQueryParams {
    years: Option<String>,
    seasons: Option<String>,
    premiere_months: Option<String>,
    season_mode: Option<String>,
    include_long_running: Option<bool>,
    formats: Option<String>,
    origin_countries: Option<String>,
    weekdays: Option<String>,
    include_nsfw: Option<bool>,
    group_by: Option<String>,
    sort_by: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
}

#[utoipa::path(get, path = "/v1/anime/schedule", responses((status = 200, body = ApiEnvelope<AnimeScheduleResponse>)))]
async fn get_anime_schedule_get(
    State(service): State<Arc<AksService>>,
    Query(q): Query<ScheduleQueryParams>,
) -> AksResult<Json<ApiEnvelope<AnimeScheduleResponse>>> {
    let req = AnimeScheduleRequest {
        years: split_csv(q.years.as_deref())
            .into_iter()
            .filter_map(|s| s.parse::<i32>().ok())
            .collect(),
        seasons: split_csv(q.seasons.as_deref()),
        premiere_months: split_csv(q.premiere_months.as_deref()),
        season_mode: q.season_mode.unwrap_or_else(|| "AIRING".to_string()),
        include_long_running: q.include_long_running.unwrap_or(false),
        formats: split_csv(q.formats.as_deref()),
        origin_countries: split_csv(q.origin_countries.as_deref()),
        weekdays: split_csv(q.weekdays.as_deref())
            .into_iter()
            .filter_map(|s| s.parse::<u8>().ok())
            .collect(),
        include_nsfw: q.include_nsfw.unwrap_or(false),
        group_by: q.group_by.unwrap_or_else(|| "NONE".to_string()),
        sort_by: q.sort_by.unwrap_or_else(|| "AIR_DATE_ASC".to_string()),
        limit: q.limit.unwrap_or(100),
        offset: q.offset.unwrap_or(0),
    };
    let (meta, data) = service.get_anime_schedule(&req).await?;
    Ok(Json(ApiEnvelope::new(meta, data)))
}

#[utoipa::path(post, path = "/v1/admin/schedule/sync", request_body = ScheduleSyncRequest, responses((status = 200, body = ScheduleSyncResponse)))]
async fn schedule_sync(
    State(service): State<Arc<AksService>>,
    body: Option<Json<ScheduleSyncRequest>>,
) -> AksResult<Json<ScheduleSyncResponse>> {
    let force = body.map(|b| b.force).unwrap_or(false);
    Ok(Json(service.sync_schedule_overlay(force).await?))
}

#[utoipa::path(get, path = "/v1/admin/ingest/status", responses((status = 200, body = IngestStatusResponse)))]
async fn ingest_status(
    State(service): State<Arc<AksService>>,
) -> AksResult<Json<IngestStatusResponse>> {
    Ok(Json(service.ingest_status().await?))
}

#[utoipa::path(post, path = "/v1/admin/ingest/trigger", request_body = IngestTriggerRequest, responses((status = 200, body = IngestTriggerResponse)))]
async fn ingest_trigger(
    State(service): State<Arc<AksService>>,
    body: Option<Json<IngestTriggerRequest>>,
) -> AksResult<Json<IngestTriggerResponse>> {
    let req = body.map(|b| b.0).unwrap_or(IngestTriggerRequest {
        target: "all".to_string(),
        force: false,
    });
    let job_id = uuid::Uuid::new_v4().to_string();
    let snaps = service.snapshots.clone();
    let upload_r2 = snaps.r2.is_some() && snaps.config.snapshot_source == SnapshotSourceMode::Local;
    let target = req.target.clone();
    let current_ver = snaps.active_version().await;

    tokio::spawn(async move {
        let res = match target.as_str() {
            "r2" => snaps.sync_from_r2().await.map(|v| v.unwrap_or_default()),
            "drop_folder" => snaps
                .scan_drop_folder()
                .await
                .map(|v| v.unwrap_or_default()),
            _ => {
                if snaps.config.snapshot_source == SnapshotSourceMode::R2 {
                    snaps.sync_from_r2().await.map(|v| v.unwrap_or_default())
                } else {
                    snaps
                        .fetch_bangumi_and_activate(upload_r2)
                        .await
                        .map(|(db, _)| db.version.clone())
                }
            }
        };
        if let Err(err) = res {
            tracing::error!(job_id = %job_id, "Triggered ingest failed: {err}");
        }
    });

    Ok(Json(IngestTriggerResponse {
        job_id: uuid::Uuid::new_v4().to_string(),
        status: "STARTED".to_string(),
        latest_version: current_ver,
    }))
}

#[utoipa::path(post, path = "/v1/admin/registry/sync", responses((status = 200, body = Option<MirrorSyncStats>)))]
async fn registry_sync(
    State(service): State<Arc<AksService>>,
) -> AksResult<Json<serde_json::Value>> {
    let stats = service.registry.sync_mirror().await?;
    Ok(Json(serde_json::json!({
        "backend": service.registry.backend_name(),
        "synced": stats.is_some(),
        "stats": stats,
    })))
}

fn split_csv(val: Option<&str>) -> Vec<String> {
    val.map(|s| {
        s.split(',')
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .map(String::from)
            .collect()
    })
    .unwrap_or_default()
}
