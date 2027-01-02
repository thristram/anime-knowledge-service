use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::body::{to_bytes, Body};
use axum::extract::{Path as AxumPath, State};
use axum::http::{header, Request, StatusCode};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

use anime_knowledge_service::api::build_router;
use anime_knowledge_service::config::{
    AppConfig, AuthConfig, ProviderConfig, R2Config, SnapshotSourceMode,
};
use anime_knowledge_service::db::registry::{RegistryStore, SqliteRegistryStore};
use anime_knowledge_service::identity::{
    aks_character_id_from_bgm, aks_episode_id_from_bgm, aks_person_id_from_bgm,
    aks_subject_id_from_bgm, decode_legacy_bgm_id, encode_legacy_bgm_id,
};
use anime_knowledge_service::mcp::{handle_mcp_request, McpRequest};
use anime_knowledge_service::service::AksService;
use anime_knowledge_service::snapshot::manager::SnapshotManager;

fn write_fixture_archive(dir: &Path) -> std::path::PathBuf {
    fs::create_dir_all(dir).unwrap();
    let subjects = [
        json!({
            "id": 294993, "type": 2, "platform": 1, "name": "呪術廻戦", "name_cn": "咒术回战",
            "date": "2020-10-03", "eps": 24, "score": 7.8, "rank": 500, "nsfw": false,
            "summary": "高中生虎杖悠仁吞下两面宿傩手指。",
            "tags": [{"name": "热血", "count": 1000}, {"name": "MAPPA", "count": 800}],
            "infobox": "{{Infobox animanga/TVAnime\n|中文名= 咒术回战\n|英文名= Jujutsu Kaisen\n|别名={\n[JJK]\n[JJK S1]\n}\n|官方网站= https://jujutsukaisen.jp/\n|片长= 24分钟\n}}"
        }),
        json!({
            "id": 369304, "type": 2, "platform": 1, "name": "呪術廻戦 第2期", "name_cn": "咒术回战 第二季",
            "date": "2023-07-06", "eps": 23, "score": 8.1, "rank": 300, "nsfw": false,
            "summary": "怀玉・玉折与涩谷事变。",
            "tags": [{"name": "热血", "count": 900}],
            "infobox": "{{Infobox animanga/TVAnime\n|英文名= Jujutsu Kaisen Season 2\n}}"
        }),
        json!({
            "id": 331752, "type": 2, "platform": 3, "name": "劇場版 呪術廻戦 0", "name_cn": "剧场版 咒术回战 0",
            "date": "2021-12-24", "eps": 1, "score": 7.6, "nsfw": false,
            "summary": "乙骨忧太的故事。",
            "infobox": "{{Infobox animanga/Movie\n|英文名= Jujutsu Kaisen 0\n}}"
        }),
        json!({
            "id": 900001, "type": 4, "platform": 4001, "name": "Jujutsu Kaisen Cursed Clash", "name_cn": "咒术回战 双华乱舞",
            "date": "2024-02-01", "score": 5.5, "nsfw": false,
            "summary": "Action game adaptation."
        }),
        json!({
            "id": 900002, "type": 1, "platform": 1001, "name": "呪術廻戦", "name_cn": "咒术回战 漫画",
            "date": "2018-03-05", "score": 7.5, "nsfw": false,
            "summary": "Manga original."
        }),
        json!({
            "id": 900003, "type": 3, "platform": 0, "name": "廻廻奇譚", "name_cn": "回回奇谭",
            "date": "2020-12-23", "score": 8.5, "nsfw": false,
            "summary": "Opening theme album."
        }),
    ];
    fs::write(
        dir.join("subject.jsonlines"),
        subjects
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();

    let episodes = [
        json!({"id": 1001, "subject_id": 294993, "type": 0, "sort": 1, "ep": 1, "name": "両面宿儺", "name_cn": "两面宿傩", "airdate": "2020-10-03", "duration": "00:24:00"}),
        json!({"id": 1002, "subject_id": 294993, "type": 1, "sort": 1, "name": "特別編", "name_cn": "特别篇", "airdate": "2020-11-01", "duration": "24分钟"}),
        json!({"id": 2001, "subject_id": 369304, "type": 0, "sort": 25, "ep": 1, "name": "懐玉", "name_cn": "怀玉", "airdate": "2023-07-06", "duration": "24分钟"}),
        // Music CD track — MUST be skipped by ingest!
        json!({"id": 9901, "subject_id": 900003, "type": 0, "sort": 1, "name": "Track 1 廻廻奇譚", "duration": "03:40"}),
    ];
    fs::write(
        dir.join("episode.jsonlines"),
        episodes
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();

    let persons = [
        json!({"id": 5001, "type": 1, "name": "榎木淳弥", "career": ["seiyu"], "infobox": "|中文名= 榎木淳弥\n"}),
        json!({"id": 5002, "type": 2, "name": "MAPPA", "career": ["producer"], "infobox": "|中文名= MAPPA\n"}),
    ];
    fs::write(
        dir.join("person.jsonlines"),
        persons
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();

    let characters =
        [json!({"id": 7001, "role": 1, "name": "虎杖悠仁", "infobox": "|中文名= 虎杖悠仁\n"})];
    fs::write(
        dir.join("character.jsonlines"),
        characters
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();

    let subject_relations = [
        json!({"subject_id": 294993, "related_subject_id": 369304, "relation_type": 3}), // SEQUEL
        json!({"subject_id": 369304, "related_subject_id": 294993, "relation_type": 2}), // PREQUEL
        json!({"subject_id": 294993, "related_subject_id": 331752, "relation_type": 6}), // SIDE_STORY
        json!({"subject_id": 294993, "related_subject_id": 900002, "relation_type": 1}), // ADAPTATION (manga, must NOT join work)
    ];
    fs::write(
        dir.join("subject-relations.jsonlines"),
        subject_relations
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();

    let subject_persons = [
        json!({"subject_id": 294993, "person_id": 5002, "position": 67}), // ANIMATION_WORK
        json!({"subject_id": 294993, "person_id": 5001, "position": 54}), // PRODUCER
        json!({"subject_id": 900001, "person_id": 5001, "position": 1001}), // DEVELOPER (game)
    ];
    fs::write(
        dir.join("subject-persons.jsonlines"),
        subject_persons
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();

    let subject_characters = [json!({"subject_id": 294993, "character_id": 7001, "type": 1})];
    fs::write(
        dir.join("subject-characters.jsonlines"),
        subject_characters
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();

    let person_characters =
        [json!({"person_id": 5001, "subject_id": 294993, "character_id": 7001, "summary": "Main"})];
    fs::write(
        dir.join("person-characters.jsonlines"),
        person_characters
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();

    let mappings_path = dir.join("anime-list-full.json");
    fs::write(
        &mappings_path,
        json!([
            {"bangumi_id": 294993, "mal_id": 40748, "anilist_id": 113415, "anidb_id": 15275, "themoviedb_id": 95479, "type": "TV"},
            {"bangumi_id": 331752, "mal_id": 48561, "themoviedb_id": 810693, "type": "MOVIE"}
        ])
        .to_string(),
    )
    .unwrap();
    mappings_path
}

async fn spawn_mock_providers() -> (String, String, String) {
    let app = Router::new()
        .route(
            "/v0/subjects/{id}",
            get(|AxumPath(id): AxumPath<i64>| async move {
                if id == 400602 {
                    Json(json!({
                        "id": 400602, "type": 2, "platform": "TV",
                        "name": "葬送のフリーレン", "name_cn": "葬送的芙莉莲",
                        "date": "2023-09-29", "total_episodes": 28,
                        "rating": {"score": 8.9, "rank": 10},
                        "images": {"small": "https://img/s.jpg", "common": "https://img/m.jpg", "large": "https://img/l.jpg"}
                    }))
                } else {
                    Json(json!({
                        "id": id, "type": 2, "platform": "TV",
                        "name": "呪術廻戦", "name_cn": "咒术回战",
                        "images": {"large": "https://img/jjk.jpg"}
                    }))
                }
            }),
        )
        .route(
            "/subjects/{id}",
            get(|AxumPath(_id): AxumPath<i64>| async move {
                Json(json!({ "images": { "large": "https://img/jjk-next.jpg" } }))
            }),
        )
        .route(
            "/v0/search/subjects",
            post(|| async {
                Json(json!({
                    "data": [{
                        "id": 400602, "type": 2, "platform": "TV",
                        "name": "葬送のフリーレン", "name_cn": "葬送的芙莉莲",
                        "date": "2023-09-29", "total_episodes": 28,
                        "rating": {"score": 8.9},
                        "images": {"large": "https://img/frieren.jpg"}
                    }]
                }))
            }),
        )
        .route(
            "/v0/episodes",
            get(|| async {
                Json(json!({
                    "data": [{
                        "id": 555001, "type": 0, "sort": 1, "ep": 1,
                        "name": "冒険の終わり", "name_cn": "冒险的终点",
                        "airdate": "2023-09-29", "duration_seconds": 1680
                    }]
                }))
            }),
        )
        .route(
            "/search/tv",
            get(|| async {
                Json(json!({
                    "results": [{
                        "id": 95479, "original_name": "呪術廻戦", "name": "JUJUTSU KAISEN",
                        "first_air_date": "2020-10-03"
                    }]
                }))
            }),
        )
        .route(
            "/tv/{id}",
            get(|AxumPath(id): AxumPath<i64>| async move {
                Json(json!({
                    "id": id, "original_name": "JUJUTSU KAISEN", "name": "JUJUTSU KAISEN",
                    "first_air_date": "2020-10-03"
                }))
            }),
        )
        .route(
            "/anime",
            get(|| async {
                Json(json!({
                    "data": [{
                        "mal_id": 51009, "title": "Jujutsu Kaisen 2nd Season",
                        "title_japanese": "呪術廻戦 第2期",
                        "aired": {"from": "2023-07-06T00:00:00+00:00"}
                    }]
                }))
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let base = format!("http://{addr}");
    (base.clone(), base.clone(), base)
}

type R2Store = Arc<Mutex<HashMap<String, Vec<u8>>>>;

async fn spawn_mock_r2() -> String {
    let store: R2Store = Arc::new(Mutex::new(HashMap::new()));
    let app = Router::new()
        .route(
            "/{bucket}/{*key}",
            put(|State(s): State<R2Store>, AxumPath((b, k)): AxumPath<(String, String)>, body: Body| async move {
                let bytes = to_bytes(body, 50 * 1024 * 1024).await.unwrap().to_vec();
                s.lock().unwrap().insert(format!("{b}/{k}"), bytes);
                StatusCode::OK
            })
            .get(|State(s): State<R2Store>, AxumPath((b, k)): AxumPath<(String, String)>| async move {
                match s.lock().unwrap().get(&format!("{b}/{k}")).cloned() {
                    Some(bytes) => (StatusCode::OK, bytes),
                    None => (StatusCode::NOT_FOUND, Vec::new()),
                }
            }),
        )
        .with_state(store);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn make_config(
    data_root: &Path,
    bgm_base: String,
    tmdb_base: String,
    jikan_base: String,
    r2: Option<R2Config>,
    auth: Option<String>,
    mode: SnapshotSourceMode,
) -> AppConfig {
    AppConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        auth_token: auth.clone(),
        auth: AuthConfig {
            legacy_auth_token: auth,
            ..Default::default()
        },
        data_root: data_root.to_path_buf(),
        registry_db_url: None,
        registry_mirror_enabled: false,
        registry_mirror_sync_seconds: 0,
        max_body_bytes: 2 * 1024 * 1024,
        snapshot_source: mode,
        snapshot_poll_seconds: 0,
        season_cutoff_day: 10,
        schedule_sync_interval_seconds: 0,
        bangumi_archive_release_url: String::new(),
        fribb_anime_lists_url: String::new(),
        r2,
        providers: ProviderConfig {
            bgm_api_base: bgm_base.clone(),
            bgm_next_api_base: bgm_base,
            bgm_access_token: None,
            bgm_user_agent: "aks-test/0.1".to_string(),
            tmdb_api_base: tmdb_base,
            tmdb_access_token: Some("test-tmdb-token".to_string()),
            jikan_api_base: jikan_base,
            timeout_ms: 5000,
            negative_cache_ttl_secs: 60,
            live_cache_ttl_secs: 3600,
            failure_threshold: 5,
            open_seconds: 30,
        },
    }
}

async fn send_json(app: &Router, req: Request<Body>) -> (StatusCode, Value) {
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 10 * 1024 * 1024).await.unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

#[tokio::test]
async fn full_m1_m2_end_to_end() {
    let tmp = TempDir::new().unwrap();
    let archive_dir = tmp.path().join("fixture-archive");
    let mappings_path = write_fixture_archive(&archive_dir);
    let (bgm_base, tmdb_base, jikan_base) = spawn_mock_providers().await;
    let r2_endpoint = spawn_mock_r2().await;

    let r2_cfg = R2Config {
        endpoint: r2_endpoint,
        bucket: "aks-bucket".to_string(),
        access_key_id: "test-ak".to_string(),
        secret_access_key: "test-sk".to_string(),
        prefix: "aks".to_string(),
        region: "auto".to_string(),
    };

    let builder_root = tmp.path().join("builder-data");
    let auth_token = "super-secret-test-token-32-chars-ok!".to_string();
    let cfg = make_config(
        &builder_root,
        bgm_base.clone(),
        tmdb_base.clone(),
        jikan_base.clone(),
        Some(r2_cfg.clone()),
        Some(auth_token.clone()),
        SnapshotSourceMode::Local,
    );

    let registry = Arc::new(SqliteRegistryStore::open(&cfg.registry_db_path()).unwrap());
    let snaps = Arc::new(SnapshotManager::new(cfg.clone(), registry.clone()).unwrap());
    snaps.initialize().await.unwrap();

    // 1. Build snapshot and upload to mock R2
    let (db, manifest) = snaps
        .build_and_activate_local(&archive_dir, "2026-12-26", Some(&mappings_path), true)
        .await
        .unwrap();
    assert_eq!(db.counts.subjects, 6);
    // 3 anime episodes kept, 1 music CD track skipped!
    assert_eq!(db.counts.episodes, 3);
    assert_eq!(db.counts.persons, 2);
    assert_eq!(db.counts.characters, 1);
    assert!(db.person_characters_available);
    assert_eq!(db.counts.community_mappings, 2);
    assert!(manifest.is_some());

    // 2. Boot a second fresh AKS node with SNAPSHOT_SOURCE=r2 and confirm hot pull
    let r2_node_root = tmp.path().join("r2-node-data");
    let r2_node_cfg = make_config(
        &r2_node_root,
        bgm_base,
        tmdb_base,
        jikan_base,
        Some(r2_cfg),
        Some(auth_token.clone()),
        SnapshotSourceMode::R2,
    );
    let r2_reg = Arc::new(SqliteRegistryStore::open(&r2_node_cfg.registry_db_path()).unwrap());
    let r2_snaps = Arc::new(SnapshotManager::new(r2_node_cfg.clone(), r2_reg.clone()).unwrap());
    r2_snaps.initialize().await.unwrap();
    assert_eq!(
        r2_snaps.active_version().await.as_deref(),
        Some("2026-12-26")
    );

    let service = Arc::new(AksService::new(r2_node_cfg, r2_snaps, r2_reg.clone()));
    let app = build_router(service.clone());
    let auth_hdr = format!("Bearer {auth_token}");

    // 3. Health / Ready / OpenAPI / Auth enforcement
    let (st, _) = send_json(
        &app,
        Request::builder()
            .uri("/health")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, ready_val) = send_json(
        &app,
        Request::builder()
            .uri("/ready")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ready_val["ready"], true);
    let (st, oapi) = send_json(
        &app,
        Request::builder()
            .uri("/openapi.json")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(oapi["openapi"].as_str().unwrap().starts_with("3.1"));
    let (st, _) = send_json(
        &app,
        Request::builder()
            .uri("/v1/status")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 4. Short 2-char CJK search ("咒术") + >=3-char FTS5 search ("jujutsu") + live fallback ("Frieren")
    let (st, s_short) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/v1/search")
            .header(header::AUTHORIZATION, &auth_hdr)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"query": "咒术", "entityTypes": ["SUBJECT"], "mediaTypes": ["ANIME"]})
                    .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!s_short["data"]["results"].as_array().unwrap().is_empty());

    let (st, s_live) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/v1/search")
            .header(header::AUTHORIZATION, &auth_hdr)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"query": "芙莉莲", "entityTypes": ["SUBJECT"], "fallback": "live"})
                    .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(s_live["meta"]["freshness"], "LIVE_PROXY");
    assert_eq!(
        s_live["data"]["results"][0]["id"],
        aks_subject_id_from_bgm(400602)
    );

    // 5. Person cross-media credits (ANIME + GAME) & voiced characters
    let enoki_id = aks_person_id_from_bgm(5001);
    let (st, p_val) = send_json(
        &app,
        Request::builder()
            .uri(format!(
                "/v1/people/{enoki_id}?include=credits,voicedCharacters"
            ))
            .header(header::AUTHORIZATION, &auth_hdr)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        p_val["data"]["capabilities"]["personCharactersAvailable"],
        true
    );
    let media_types: Vec<&str> = p_val["data"]["credits"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["subject"]["mediaType"].as_str().unwrap())
        .collect();
    assert!(media_types.contains(&"ANIME"));
    assert!(media_types.contains(&"GAME"));
    assert_eq!(p_val["data"]["voicedCharacters"]["total"], 1);
    assert_eq!(
        p_val["data"]["voicedCharacters"]["items"][0]["character"]["id"],
        aks_character_id_from_bgm(7001)
    );

    // 6. Legacy ID translation: Subject (decode) + Episode (encode inversion!)
    let s1_legacy = encode_legacy_bgm_id(294993).unwrap();
    let ep1_legacy_bugged = decode_legacy_bgm_id(1001).unwrap();
    let (st, res_val) = send_json(
        &app,
        Request::builder().method("POST").uri("/v1/resolve/external")
            .header(header::AUTHORIZATION, &auth_hdr)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({
                "refs": [
                    {"provider": "legacy_host_subject", "externalId": s1_legacy.to_string()},
                    {"provider": "legacy_host_episode", "externalId": ep1_legacy_bugged.to_string()},
                    {"provider": "mal", "externalId": "40748"}
                ]
            }).to_string())).unwrap(),
    ).await;
    assert_eq!(st, StatusCode::OK);
    let resolved = res_val["data"]["resolved"].as_array().unwrap();
    assert_eq!(resolved[0]["aksId"], aks_subject_id_from_bgm(294993));
    assert_eq!(resolved[1]["aksId"], aks_episode_id_from_bgm(1001));
    assert_eq!(resolved[2]["aksId"], aks_subject_id_from_bgm(294993));

    // 7. MANUAL_PINNED precedence over community mapping + redirects in batch
    let s2_id = aks_subject_id_from_bgm(369304);
    let (st, pin_val) = send_json(
        &app,
        Request::builder()
            .method("PUT")
            .uri(format!("/v1/subjects/{s2_id}/mappings"))
            .header(header::AUTHORIZATION, &auth_hdr)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "provider": "tmdb", "entityType": "tv", "externalId": "95479",
                    "seasonNumber": 2, "episodeOffset": 24, "status": "MANUAL_PINNED"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let tmdb_ref = pin_val["data"]["externalRefs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["provider"] == "tmdb")
        .unwrap();
    assert_eq!(tmdb_ref["mappingStatus"], "MANUAL_PINNED");
    assert_eq!(tmdb_ref["seasonNumber"], 2);
    assert_eq!(tmdb_ref["episodeOffset"], 24);

    // Redirect test
    r2_reg
        .add_redirect("aks_subj_oldredirecttest0000000", &s2_id, "merged")
        .await
        .unwrap();
    let (st, batch_val) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/v1/subjects/batch")
            .header(header::AUTHORIZATION, &auth_hdr)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "ids": ["aks_subj_oldredirecttest0000000", "aks_subj_doesnotexist00000000"],
                    "include": ["episodes"]
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(batch_val["data"]["items"][&s2_id].is_object());
    assert_eq!(
        batch_val["data"]["redirects"]["aks_subj_oldredirecttest0000000"],
        s2_id
    );
    assert_eq!(
        batch_val["data"]["missing"][0],
        "aks_subj_doesnotexist00000000"
    );

    // 8. Work proposal keeps ANIME members and excludes manga adaptation
    let s1_id = aks_subject_id_from_bgm(294993);
    let (st, wp) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/v1/works/propose")
            .header(header::AUTHORIZATION, &auth_hdr)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"subjectIds": [s1_id], "maxDepth": 2}).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let members = wp["data"]["proposals"][0]["members"].as_array().unwrap();
    assert_eq!(members.len(), 3); // S1, S2, Movie 0 (NO manga 900002)

    // 9. MCP JSON-RPC protocol checks
    let init = handle_mcp_request(
        &service,
        McpRequest {
            jsonrpc: Some("2.0".into()),
            id: Some(json!(1)),
            method: "initialize".into(),
            params: json!({}),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        init.result.unwrap()["serverInfo"]["name"],
        "anime-knowledge-service"
    );

    let tools = handle_mcp_request(
        &service,
        McpRequest {
            jsonrpc: Some("2.0".into()),
            id: Some(json!(2)),
            method: "tools/list".into(),
            params: json!({}),
        },
    )
    .await
    .unwrap();
    assert_eq!(tools.result.unwrap()["tools"].as_array().unwrap().len(), 10);

    let call = handle_mcp_request(&service, McpRequest {
        jsonrpc: Some("2.0".into()), id: Some(json!(3)), method: "tools/call".into(),
        params: json!({"name": "aks_resolve_external_id", "arguments": {"provider": "bangumi", "externalId": "294993"}})
    }).await.unwrap();
    let structured = call.result.unwrap()["structuredContent"].clone();
    assert_eq!(structured["found"], true);
    assert_eq!(structured["aksId"], aks_subject_id_from_bgm(294993));
}

#[tokio::test]
async fn bl2_work_materialization_and_character_attribution() {
    use anime_knowledge_service::identity::aks_work_id;

    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("railgun-archive");
    fs::create_dir_all(&dir).unwrap();

    // Railgun S1/S/T/OVA (strong relations), Index S1/S2 (SPINOFF from Railgun),
    // Accelerator (CAMEO), Railgun Manga (ADAPTATION, excluded).
    let subjects = [
        json!({"id": 2585, "type": 2, "platform": 1, "name": "とある科学の超電磁砲", "name_cn": "某科学的超电磁炮", "date": "2009-10-03", "eps": 24, "infobox": "|英文名= A Certain Scientific Railgun"}),
        json!({"id": 51928, "type": 2, "platform": 1, "name": "とある科学の超電磁砲S", "name_cn": "某科学的超电磁炮S", "date": "2013-04-12", "eps": 24}),
        json!({"id": 262940, "type": 2, "platform": 1, "name": "とある科学の超電磁砲T", "name_cn": "某科学的超电磁炮T", "date": "2020-01-10", "eps": 25}),
        json!({"id": 9956, "type": 2, "platform": 2, "name": "とある科学の超電磁砲 OVA", "name_cn": "某科学的超电磁炮 OVA", "date": "2010-10-29", "eps": 1}),
        json!({"id": 1014, "type": 2, "platform": 1, "name": "とある魔術の禁書目録", "name_cn": "魔法禁书目录", "date": "2008-10-05", "eps": 24}),
        json!({"id": 7843, "type": 2, "platform": 1, "name": "とある魔術の禁書目録II", "name_cn": "魔法禁书目录 第二季", "date": "2010-10-08", "eps": 24}),
        json!({"id": 262939, "type": 2, "platform": 1, "name": "とある科学の一方通行", "name_cn": "某科学的一方通行", "date": "2019-07-12", "eps": 12}),
        json!({"id": 70001, "type": 1, "platform": 1001, "name": "とある科学の超電磁砲 漫画", "name_cn": "某科学的超电磁炮 漫画", "date": "2007-02-27"}),
    ];
    fs::write(
        dir.join("subject.jsonlines"),
        subjects
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();

    let relations = [
        // Railgun internal strong links
        json!({"subject_id": 2585, "related_subject_id": 51928, "relation_type": 3}), // SEQUEL
        json!({"subject_id": 51928, "related_subject_id": 2585, "relation_type": 2}), // PREQUEL
        json!({"subject_id": 51928, "related_subject_id": 262940, "relation_type": 3}), // SEQUEL
        json!({"subject_id": 2585, "related_subject_id": 9956, "relation_type": 6}),  // SIDE_STORY
        // Index internal strong link
        json!({"subject_id": 1014, "related_subject_id": 7843, "relation_type": 3}), // SEQUEL
        // Cross-work SPINOFF (MUST NOT merge)
        json!({"subject_id": 2585, "related_subject_id": 1014, "relation_type": 11}), // SPINOFF
        json!({"subject_id": 1014, "related_subject_id": 2585, "relation_type": 11}), // SPINOFF
        // Accelerator SPINOFF
        json!({"subject_id": 1014, "related_subject_id": 262939, "relation_type": 11}),
        // Manga ADAPTATION (excluded)
        json!({"subject_id": 2585, "related_subject_id": 70001, "relation_type": 1}),
    ];
    fs::write(
        dir.join("subject-relations.jsonlines"),
        relations
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();

    let characters = [
        json!({"id": 3575, "role": 1, "name": "御坂美琴", "infobox": "|中文名= 御坂美琴\n|别名={\n[炮姐]\n}"}),
    ];
    fs::write(
        dir.join("character.jsonlines"),
        characters
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();

    let persons = [
        json!({"id": 4670, "type": 1, "name": "佐藤利奈", "career": ["seiyu"]}),
        json!({"id": 390, "type": 2, "name": "J.C.STAFF", "career": ["producer"]}),
    ];
    fs::write(
        dir.join("person.jsonlines"),
        persons
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();

    let subject_persons = [
        json!({"subject_id": 2585, "person_id": 390, "position": 67}),
        json!({"subject_id": 51928, "person_id": 390, "position": 67}),
        json!({"subject_id": 262940, "person_id": 390, "position": 67}),
        json!({"subject_id": 9956, "person_id": 390, "position": 67}),
    ];
    fs::write(
        dir.join("subject-persons.jsonlines"),
        subject_persons
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();

    let subject_characters = [
        // MAIN in all 4 Railgun anime entries
        json!({"subject_id": 2585, "character_id": 3575, "type": 1}),
        json!({"subject_id": 51928, "character_id": 3575, "type": 1}),
        json!({"subject_id": 262940, "character_id": 3575, "type": 1}),
        json!({"subject_id": 9956, "character_id": 3575, "type": 1}),
        // MAIN in 2 Index anime entries (lower member count -> Railgun ranks #1!)
        json!({"subject_id": 1014, "character_id": 3575, "type": 1}),
        json!({"subject_id": 7843, "character_id": 3575, "type": 1}),
        // CAMEO in Accelerator
        json!({"subject_id": 262939, "character_id": 3575, "type": 3}),
        // Manga (non-anime)
        json!({"subject_id": 70001, "character_id": 3575, "type": 1}),
    ];
    fs::write(
        dir.join("subject-characters.jsonlines"),
        subject_characters
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();

    let person_characters = [
        json!({"person_id": 4670, "subject_id": 2585, "character_id": 3575, "summary": "Main"}),
        json!({"person_id": 4670, "subject_id": 1014, "character_id": 3575, "summary": "Main"}),
    ];
    fs::write(
        dir.join("person-characters.jsonlines"),
        person_characters
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();

    let data_root = tmp.path().join("data");
    let cfg = make_config(
        &data_root,
        "http://127.0.0.1:9".to_string(),
        "http://127.0.0.1:9".to_string(),
        "http://127.0.0.1:9".to_string(),
        None,
        None,
        SnapshotSourceMode::Local,
    );
    let registry = Arc::new(SqliteRegistryStore::open(&cfg.registry_db_path()).unwrap());
    let snaps = Arc::new(SnapshotManager::new(cfg.clone(), registry.clone()).unwrap());
    snaps.initialize().await.unwrap();
    let (db, _) = snaps
        .build_and_activate_local(&dir, "bl2-test", None, false)
        .await
        .unwrap();
    // 3 anime Works: Railgun, Index, Accelerator (manga excluded)
    assert_eq!(db.counts.works, 3);

    let service = Arc::new(AksService::new(cfg, snaps, registry));
    let app = build_router(service.clone());

    let railgun_work_id = aks_work_id("bgm:2585");
    let index_work_id = aks_work_id("bgm:1014");
    let misaka_id = aks_character_id_from_bgm(3575);
    let railgun_s_id = aks_subject_id_from_bgm(51928);
    let jc_staff_id = aks_person_id_from_bgm(390);

    // 1. Search WORK by season title ("超电磁炮S") returns canonical Railgun Work
    let (st, wsearch) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/v1/search")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"query": "超电磁炮S", "entityTypes": ["WORK"]}).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(wsearch["data"]["results"][0]["id"], railgun_work_id);
    assert_eq!(wsearch["data"]["results"][0]["work"]["firstAirYear"], 2009);

    // 2. GET subject populates workId & work summary from materialized archive_works
    let (st, s_val) = send_json(
        &app,
        Request::builder()
            .uri(format!(
                "/v1/subjects/{railgun_s_id}?include=work&refresh=none"
            ))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(s_val["data"]["workId"], railgun_work_id);
    assert_eq!(s_val["data"]["work"]["names"]["zh"], "某科学的超电磁炮");

    // 3. GET character with workAppearances + ANIME + MAIN,SUPPORTING filters out CAMEO & manga
    let (st, c_val) = send_json(
        &app,
        Request::builder()
            .uri(format!("/v1/characters/{misaka_id}?include=workAppearances&mediaTypes=ANIME&roles=MAIN,SUPPORTING"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(c_val["data"]["primaryWorkSource"], "COMPUTED");
    assert_eq!(c_val["data"]["primaryWork"]["id"], railgun_work_id);
    let was = c_val["data"]["workAppearances"]["items"]
        .as_array()
        .unwrap();
    assert_eq!(was.len(), 2); // Railgun & Index (no Accelerator CAMEO, no manga)
    assert_eq!(was[0]["work"]["id"], railgun_work_id);
    assert_eq!(was[0]["animeMemberCount"], 4);
    assert_eq!(was[0]["isPrimaryWork"], true);
    assert_eq!(was[0]["voiceActors"][0]["id"], aks_person_id_from_bgm(4670));
    assert!(was[0]["relatedWorks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["relationCode"] == "SPINOFF" && r["workId"] == index_work_id));

    // 4. Pin Index as primaryWork via PUT -> MANUAL_PINNED wins while keeping Railgun appearance
    let (st, pin_resp) = send_json(
        &app,
        Request::builder()
            .method("PUT")
            .uri(format!("/v1/characters/{misaka_id}/primary-work"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"workId": index_work_id, "status": "MANUAL_PINNED"}).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(pin_resp["data"]["primaryWorkSource"], "MANUAL_PINNED");
    assert_eq!(pin_resp["data"]["primaryWork"]["id"], index_work_id);

    let (st, c_after) = send_json(
        &app,
        Request::builder()
            .uri(format!("/v1/characters/{misaka_id}?include=workAppearances&mediaTypes=ANIME&roles=MAIN,SUPPORTING"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(c_after["data"]["primaryWorkSource"], "MANUAL_PINNED");
    assert_eq!(c_after["data"]["primaryWork"]["id"], index_work_id);
    let was_after = c_after["data"]["workAppearances"]["items"]
        .as_array()
        .unwrap();
    assert_eq!(was_after.len(), 2);
    assert!(was_after
        .iter()
        .any(|w| w["work"]["id"] == index_work_id && w["isPrimaryWork"] == true));
    assert!(was_after
        .iter()
        .any(|w| w["work"]["id"] == railgun_work_id && w["isPrimaryWork"] == false));

    // 5. PUT /v1/works/{work_id} manual override beats archive default
    let (st, uw) = send_json(
        &app,
        Request::builder()
            .method("PUT")
            .uri(format!("/v1/works/{railgun_work_id}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "names": {"original": "超電磁砲 (Pinned)", "zh": "超电磁炮 (人工)", "en": "Railgun", "aliases": []},
                    "memberSubjectIds": [aks_subject_id_from_bgm(2585), railgun_s_id],
                    "canonicalRootSubjectId": aks_subject_id_from_bgm(2585),
                    "status": "MANUAL_PINNED"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(uw["data"]["names"]["zh"], "超电磁炮 (人工)");
    assert_eq!(uw["data"]["members"].as_array().unwrap().len(), 2);

    let (st, gw) = send_json(
        &app,
        Request::builder()
            .uri(format!("/v1/works/{railgun_work_id}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(gw["data"]["names"]["zh"], "超电磁炮 (人工)");

    // 6. Person workCredits collapses 4 Railgun seasons into 1 Work credit
    let (st, p_wc) = send_json(
        &app,
        Request::builder()
            .uri(format!("/v1/people/{jc_staff_id}?include=workCredits"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let wc_items = p_wc["data"]["workCredits"]["items"].as_array().unwrap();
    assert_eq!(wc_items.len(), 1);
    assert_eq!(
        wc_items[0]["matchedSubjectIds"].as_array().unwrap().len(),
        4
    );

    // 7. MCP aks_get_character defaults to groupByWork=true returning primaryWork + workAppearances
    let mcp_call = handle_mcp_request(
        &service,
        McpRequest {
            jsonrpc: Some("2.0".into()),
            id: Some(json!(42)),
            method: "tools/call".into(),
            params: json!({
                "name": "aks_get_character",
                "arguments": {
                    "characterId": misaka_id,
                    "mediaTypes": ["ANIME"],
                    "roles": ["MAIN", "SUPPORTING"]
                }
            }),
        },
    )
    .await
    .unwrap();
    let ch = &mcp_call.result.unwrap()["structuredContent"]["character"];
    assert_eq!(ch["primaryWork"]["id"], index_work_id);
    assert_eq!(ch["workAppearances"]["total"], 2);
}

#[tokio::test]
async fn bl9_search_romaji_codetables_and_work_root_selection() {
    let tmp = TempDir::new().unwrap();
    let archive_dir = tmp.path().join("archive");
    fs::create_dir_all(&archive_dir).unwrap();

    // Bocchi the Rock! fixture mimicking real Bangumi relations:
    // TV S1 (2022) has a future prequel movie (2027), recap movie Re: (2024), and TV S2 (no date).
    let subjects = [
        json!({"id": 328609, "type": 2, "platform": 1, "name": "ぼっち・ざ・ろっく！", "name_cn": "孤独摇滚！", "date": "2022-10-08", "eps": 12, "score": 8.4}),
        json!({"id": 438319, "type": 2, "platform": 3, "name": "劇場総集編ぼっち・ざ・ろっく！ Re:", "name_cn": "剧场总集篇孤独摇滚！ Re:", "date": "2024-06-07", "eps": 1}),
        json!({"id": 500001, "type": 2, "platform": 3, "name": "映画ぼっち・ざ・ろっく！前日譚", "name_cn": "电影 孤独摇滚！前日谈", "date": "2027-01-01", "eps": 1}),
        json!({"id": 500002, "type": 2, "platform": 1, "name": "ぼっち・ざ・ろっく！ 第2期", "name_cn": "孤独摇滚！第二季"}),
    ];
    fs::write(
        archive_dir.join("subject.jsonlines"),
        subjects
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();

    let relations = [
        json!({"subject_id": 328609, "related_subject_id": 438319, "relation_type": 4}), // SUMMARY
        json!({"subject_id": 438319, "related_subject_id": 328609, "relation_type": 5}), // FULL_STORY
        json!({"subject_id": 328609, "related_subject_id": 500001, "relation_type": 2}), // PREQUEL (future!)
        json!({"subject_id": 328609, "related_subject_id": 500002, "relation_type": 3}), // SEQUEL
    ];
    fs::write(
        archive_dir.join("subject-relations.jsonlines"),
        relations
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();

    let persons = [
        json!({"id": 32356, "type": 2, "name": "CloverWorks", "career": ["producer"]}),
        json!({"id": 10001, "type": 1, "name": "辻俊一", "infobox": "|别名={\n[Tsuji shunichi]\n}\n"}),
        json!({"id": 10002, "type": 1, "name": "加藤穂乃伽", "infobox": "|别名={\n[Katou Honoka]\n}\n"}),
    ];
    fs::write(
        archive_dir.join("person.jsonlines"),
        persons
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();

    let subject_persons = [
        json!({"subject_id": 328609, "person_id": 32356, "position": 67}), // Animation Work
        json!({"subject_id": 328609, "person_id": 10001, "position": 87}), // Animation Producer
        json!({"subject_id": 328609, "person_id": 10002, "position": 84}), // Design Manager
        json!({"subject_id": 328609, "person_id": 10002, "position": 3}),  // Script/Screenplay
    ];
    fs::write(
        archive_dir.join("subject-persons.jsonlines"),
        subject_persons
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();

    let characters = [
        json!({"id": 60001, "role": 1, "name": "桜島麻衣", "infobox": "|别名={\n[Sakurajima Mai]\n}\n"}),
        json!({"id": 60002, "role": 1, "name": "梓川咲太", "infobox": "|别名={\n[Azusagawa Sakuta]\n}\n"}),
    ];
    fs::write(
        archive_dir.join("character.jsonlines"),
        characters
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();

    let data_root = tmp.path().join("data");
    let config = AppConfig {
        host: "127.0.0.1".into(),
        port: 0,
        auth_token: None,
        auth: AuthConfig::default(),
        data_root: data_root.clone(),
        registry_db_url: None,
        registry_mirror_enabled: false,
        registry_mirror_sync_seconds: 0,
        max_body_bytes: 2 * 1024 * 1024,
        snapshot_source: SnapshotSourceMode::Local,
        snapshot_poll_seconds: 0,
        season_cutoff_day: 10,
        schedule_sync_interval_seconds: 0,
        bangumi_archive_release_url: String::new(),
        fribb_anime_lists_url: String::new(),
        r2: None,
        providers: ProviderConfig {
            bgm_api_base: "http://127.0.0.1:9".into(),
            bgm_next_api_base: "http://127.0.0.1:9".into(),
            bgm_access_token: None,
            bgm_user_agent: "aks-test".into(),
            tmdb_api_base: "http://127.0.0.1:9".into(),
            tmdb_access_token: None,
            jikan_api_base: "http://127.0.0.1:9".into(),
            timeout_ms: 500,
            negative_cache_ttl_secs: 60,
            live_cache_ttl_secs: 60,
            failure_threshold: 5,
            open_seconds: 60,
        },
    };
    let registry = Arc::new(SqliteRegistryStore::open(&config.registry_db_path()).unwrap());
    let snapshots = Arc::new(SnapshotManager::new(config.clone(), registry.clone()).unwrap());
    snapshots.initialize().await.unwrap();
    snapshots
        .build_and_activate_local(&archive_dir, "bl9-test", None, false)
        .await
        .unwrap();
    let service = Arc::new(AksService::new(config, snapshots, registry));
    let app = build_router(service);

    // 1. Bocchi TV S1 (328609) must be elected as Work root instead of recap movie Re: (438319) or future movie (500001)
    let bocchi_s1 = aks_subject_id_from_bgm(328609);
    let (st, subj) = send_json(
        &app,
        Request::builder()
            .uri(format!("/v1/subjects/{bocchi_s1}?include=work"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(subj["data"]["work"]["names"]["zh"], "孤独摇滚！");

    // 2. Western-order English Romaji names hit Japanese-order & long-vowel Bangumi aliases
    for (query, etype, expected_name) in [
        ("Mai Sakurajima", "CHARACTER", "桜島麻衣"),
        ("Sakuta Azusagawa", "CHARACTER", "梓川咲太"),
        ("Honoka Kato", "PERSON", "加藤穂乃伽"),
    ] {
        let (st, res) = send_json(
            &app,
            Request::builder()
                .method("POST")
                .uri("/v1/search")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "query": query,
                        "entityTypes": [etype],
                        "limit": 3
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let hits = res["data"]["results"].as_array().unwrap();
        assert!(
            !hits.is_empty(),
            "Expected Romaji hit for '{query}' ({etype})"
        );
        let first = &hits[0];
        let got_name = if etype == "CHARACTER" {
            first["character"]["names"]["original"].as_str().unwrap()
        } else {
            first["person"]["names"]["original"].as_str().unwrap()
        };
        assert_eq!(got_name, expected_name);
    }

    // 3. Official Bangumi staff position labels (no Unknown (67/87/84))
    let cw_id = aks_person_id_from_bgm(32356);
    let (_, cw) = send_json(
        &app,
        Request::builder()
            .uri(format!("/v1/people/{cw_id}?include=workCredits"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(
        cw["data"]["workCredits"]["items"][0]["roleLabels"][0],
        "Animation Work"
    );

    let tsuji_id = aks_person_id_from_bgm(10001);
    let (_, tsuji) = send_json(
        &app,
        Request::builder()
            .uri(format!("/v1/people/{tsuji_id}?include=workCredits"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(
        tsuji["data"]["workCredits"]["items"][0]["roleLabels"][0],
        "Animation Producer"
    );

    let kato_id = aks_person_id_from_bgm(10002);
    let (_, kato) = send_json(
        &app,
        Request::builder()
            .uri(format!("/v1/people/{kato_id}?include=workCredits"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    let labels: Vec<&str> = kato["data"]["workCredits"]["items"][0]["roleLabels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(labels.contains(&"Design Manager"));
    assert!(labels.contains(&"Script/Screenplay"));
}

#[tokio::test]
async fn bl7_three_tier_auth_oidc_jwks_and_mcp_protection() {
    use data_encoding::BASE64URL_NOPAD;
    use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    // 1. Generate ephemeral Ed25519 keypair + serve mock OIDC discovery + JWKS
    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
    let x_b64 = BASE64URL_NOPAD.encode(pair.public_key().as_ref());
    let kid = "test-ed25519-1";
    let encoding_key = EncodingKey::from_ed_der(pkcs8.as_ref());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let issuer = format!("http://{addr}");
    let jwks_url = format!("{issuer}/jwks.json");
    let issuer_for_server = issuer.clone();
    let jwks_url_for_server = jwks_url.clone();
    let x_for_server = x_b64.clone();

    let oidc_app = Router::new()
        .route(
            "/.well-known/openid-configuration",
            axum::routing::get(move || {
                let iss = issuer_for_server.clone();
                let jwks = jwks_url_for_server.clone();
                async move { Json(json!({ "issuer": iss, "jwks_uri": jwks })) }
            }),
        )
        .route(
            "/jwks.json",
            axum::routing::get(move || {
                let x = x_for_server.clone();
                async move {
                    Json(json!({
                        "keys": [{
                            "kty": "OKP",
                            "crv": "Ed25519",
                            "alg": "EdDSA",
                            "use": "sig",
                            "kid": kid,
                            "x": x
                        }]
                    }))
                }
            }),
        );
    let _oidc_task = tokio::spawn(async move {
        let _ = axum::serve(listener, oidc_app).await;
    });

    let sign_jwt = |iss: &str, sub: &str, aud: &str, exp_offset_secs: i64| {
        let mut header = Header::new(Algorithm::EdDSA);
        header.kid = Some(kid.to_string());
        let exp = (chrono::Utc::now().timestamp() + exp_offset_secs) as usize;
        encode(
            &header,
            &json!({ "iss": iss, "sub": sub, "aud": aud, "exp": exp }),
            &encoding_key,
        )
        .unwrap()
    };

    // 2. Build minimal AKS snapshot + 3-tier AuthConfig
    let tmp = TempDir::new().unwrap();
    let archive_dir = tmp.path().join("archive");
    std::fs::create_dir_all(&archive_dir).unwrap();
    write_fixture_archive(&archive_dir);
    let data_root = tmp.path().join("data");
    std::fs::create_dir_all(&data_root).unwrap();

    let mut cfg = make_config(
        &data_root,
        "http://127.0.0.1:9".to_string(),
        "http://127.0.0.1:9".to_string(),
        "http://127.0.0.1:9".to_string(),
        None,
        None,
        SnapshotSourceMode::Local,
    );
    cfg.auth = AuthConfig {
        legacy_auth_token: None,
        read_token: Some("r".repeat(32)),
        write_token: Some("w".repeat(32)),
        admin_token: Some("a".repeat(32)),
        oidc_issuer: Some(issuer.clone()),
        oidc_jwks_uri: None,
        oidc_audience: Some("aks-api".to_string()),
        curator_identities: vec!["user-curator".to_string()],
        admin_identities: vec!["user-admin".to_string()],
    };

    let registry = Arc::new(SqliteRegistryStore::open_in_memory().unwrap());
    let snapshots = Arc::new(SnapshotManager::new(cfg.clone(), registry.clone()).unwrap());
    snapshots.initialize().await.unwrap();
    snapshots
        .build_and_activate_local(&archive_dir, "2026-12-27-auth", None, false)
        .await
        .unwrap();
    let service = Arc::new(AksService::new(cfg, snapshots, registry.clone()));
    let app = build_router(service);

    // Unauthenticated requests -> 401 (including /mcp!)
    let (st, _) = send_json(
        &app,
        Request::builder()
            .uri("/v1/status")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let (st, _) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/mcp")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // Static read token -> 200 on status & /mcp, 403 on write & admin
    let read_tok = "r".repeat(32);
    let (st, _) = send_json(
        &app,
        Request::builder()
            .uri("/v1/status")
            .header("authorization", format!("Bearer {read_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/mcp")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {read_tok}"))
            .body(Body::from(
                json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let subj_id = aks_subject_id_from_bgm(369304);
    let pin_body = json!({
        "provider": "mikanani",
        "entityType": "bangumi",
        "externalId": "2278",
        "status": "MANUAL_PINNED"
    })
    .to_string();
    let (st, _) = send_json(
        &app,
        Request::builder()
            .method("PUT")
            .uri(format!("/v1/subjects/{subj_id}/mappings"))
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {read_tok}"))
            .body(Body::from(pin_body.clone()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Normal OIDC user -> 200 read, live fallback clamped with warning, 403 write
    let viewer_jwt = sign_jwt(&issuer, "user-viewer", "aks-api", 300);
    let (st, search_res) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/v1/search")
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {viewer_jwt}"))
            .body(Body::from(
                json!({ "query": "咒术", "fallback": "live" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let warnings = search_res["meta"]["warnings"].as_array().unwrap();
    assert!(!warnings.is_empty());

    let (st, _) = send_json(
        &app,
        Request::builder()
            .method("PUT")
            .uri(format!("/v1/subjects/{subj_id}/mappings"))
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {viewer_jwt}"))
            .body(Body::from(pin_body.clone()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Expired / wrong-issuer / wrong-audience JWTs -> 401
    for bad in [
        sign_jwt(&issuer, "user-viewer", "aks-api", -600),
        sign_jwt("http://wrong.issuer", "user-viewer", "aks-api", 300),
        sign_jwt(&issuer, "user-viewer", "wrong-aud", 300),
    ] {
        let (st, _) = send_json(
            &app,
            Request::builder()
                .uri("/v1/status")
                .header("authorization", format!("Bearer {bad}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
    }

    // Curator OIDC user -> 200 write with updated_by audit trail, 403 admin
    let curator_jwt = sign_jwt(&issuer, "user-curator", "aks-api", 300);
    let (st, _) = send_json(
        &app,
        Request::builder()
            .method("PUT")
            .uri(format!("/v1/subjects/{subj_id}/mappings"))
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {curator_jwt}"))
            .body(Body::from(pin_body))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let exported = registry.export_curated().await.unwrap();
    let expected_actor = format!("oidc:{issuer}|user-curator");
    assert_eq!(
        exported.external_refs[0].updated_by.as_deref(),
        Some(expected_actor.as_str())
    );

    let (st, _) = send_json(
        &app,
        Request::builder()
            .uri("/v1/admin/ingest/status")
            .header("authorization", format!("Bearer {curator_jwt}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Admin static token -> 200 admin
    let admin_tok = "a".repeat(32);
    let (st, _) = send_json(
        &app,
        Request::builder()
            .uri("/v1/admin/ingest/status")
            .header("authorization", format!("Bearer {admin_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
}

#[tokio::test]
async fn schedule_api_broadcast_tags_and_live_overlay() {
    let tmp = TempDir::new().unwrap();
    let archive_dir = tmp.path().join("archive");
    std::fs::create_dir_all(&archive_dir).unwrap();

    // Fixture covering:
    // 50001: 12-ep JP TV premiering 2026-06-21 -> 2026-07 (cutoff=10)
    // 50002: 24-ep JP TV premiering 2026-07-05 -> MULTI_COUR (2026-07 + 2026-10)
    // 50003: Ongoing JP TV long-running (1996-01-08) -> LONG_RUNNING + ONGOING
    // 50004: CN donghua TV (2026-07-02) -> originCountry CN (filtered out by default)
    // 50005: JP MOVIE (2026-07-10) -> format MOVIE (filtered out by default)
    let subjects = [
        json!({
            "id": 50001, "type": 2, "platform": 1, "name": "夏のテストアニメ", "name_cn": "夏日测试动画",
            "date": "2026-06-21", "eps": 12, "score": 8.0, "nsfw": false,
            "infobox": "{{Infobox animanga/TVAnime\n|放送开始= 2026年6月21日\n|放送星期= 星期日\n|放送时间= 23:30\n|电视台= TOKYO MX\n}}",
            "tags": [{"name": "日本动画", "count": 50}]
        }),
        json!({
            "id": 50002, "type": 2, "platform": 1, "name": "二期クールテスト", "name_cn": "半年番测试",
            "date": "2026-07-05", "eps": 24, "score": 8.5, "nsfw": false,
            "infobox": "{{Infobox animanga/TVAnime\n|放送星期= 星期三\n|放送时间= 22:00\n}}",
            "meta_tags": ["TV", "日本"],
            "tags": [{"name": "TV", "count": 20}]
        }),
        json!({
            "id": 50003, "type": 2, "platform": 1, "name": "名探偵テスト", "name_cn": "超长篇测试",
            "date": "1996-01-08", "nsfw": false,
            "infobox": "{{Infobox animanga/TVAnime\n|放送星期= 星期六\n}}",
            "tags": [{"name": "日本动画", "count": 100}]
        }),
        json!({
            "id": 50004, "type": 2, "platform": 1, "name": "修仙测试", "name_cn": "修仙测试",
            "date": "2026-07-02", "eps": 12, "score": 7.5, "nsfw": false,
            "tags": [{"name": "国漫", "count": 100}]
        }),
        json!({
            "id": 50005, "type": 2, "platform": 2, "name": "劇場版テスト", "name_cn": "剧场版测试",
            "date": "2026-07-10", "eps": 1, "score": 8.8, "nsfw": false,
            "tags": [{"name": "日本动画", "count": 80}]
        }),
    ];
    let subject_lines = subjects
        .iter()
        .map(|s| s.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(archive_dir.join("subject.jsonlines"), subject_lines).unwrap();
    let ongoing_ep = json!({
        "id": 950003, "subject_id": 50003, "type": 0, "sort": 1200.0, "ep": 1200,
        "name": "第1200話", "name_cn": "", "airdate": "2099-01-01"
    });
    std::fs::write(
        archive_dir.join("episode.jsonlines"),
        ongoing_ep.to_string(),
    )
    .unwrap();
    std::fs::write(archive_dir.join("person.jsonlines"), "").unwrap();
    std::fs::write(archive_dir.join("character.jsonlines"), "").unwrap();

    // Mock Bangumi /calendar & /v0/search/subjects returning brand-new anime 59999 not in snapshot
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_base = format!("http://{}", listener.local_addr().unwrap());
    let bgm_mock = Router::new()
        .route(
            "/calendar",
            axum::routing::get(|| async {
                Json(json!([{
                    "weekday": { "id": 5 },
                    "items": [{
                        "id": 59999,
                        "type": 2,
                        "name": "新作ライブアニメ",
                        "name_cn": "最新未入库新番",
                        "air_date": "2026-07-03",
                        "rating": { "score": 7.9 },
                        "images": { "common": "https://img.example/59999.jpg" }
                    }]
                }]))
            }),
        )
        .route(
            "/v0/search/subjects",
            axum::routing::post(|| async { Json(json!({ "total": 0, "data": [] })) }),
        )
        .route(
            "/v0/subjects/59999",
            axum::routing::get(|| async {
                Json(json!({
                    "id": 59999,
                    "type": 2,
                    "platform": "TV",
                    "name": "新作ライブアニメ",
                    "name_cn": "最新未入库新番",
                    "date": "2026-07-03",
                    "total_episodes": 2,
                    "meta_tags": ["TV", "日本"],
                    "tags": []
                }))
            }),
        )
        .route(
            "/v0/episodes",
            axum::routing::get(|| async {
                Json(json!({
                    "total": 2,
                    "data": [
                        { "id": 999001, "type": 0, "sort": 1.0, "ep": 1, "name": "Ep 1", "name_cn": "第1集", "airdate": "2026-07-03" },
                        { "id": 999002, "type": 0, "sort": 2.0, "ep": 2, "name": "Ep 2", "name_cn": "第2集", "airdate": "2026-07-03" }
                    ]
                }))
            }),
        );
    let _mock_task = tokio::spawn(async move {
        let _ = axum::serve(listener, bgm_mock).await;
    });

    let data_root = tmp.path().join("data");
    std::fs::create_dir_all(&data_root).unwrap();
    let cfg = make_config(
        &data_root,
        mock_base,
        "http://127.0.0.1:9".to_string(),
        "http://127.0.0.1:9".to_string(),
        None,
        None,
        SnapshotSourceMode::Local,
    );
    let registry = Arc::new(SqliteRegistryStore::open_in_memory().unwrap());
    let snapshots = Arc::new(SnapshotManager::new(cfg.clone(), registry.clone()).unwrap());
    snapshots.initialize().await.unwrap();
    snapshots
        .build_and_activate_local(&archive_dir, "2026-12-27-sched", None, false)
        .await
        .unwrap();
    let service = Arc::new(AksService::new(cfg, snapshots, registry));
    let app = build_router(service);

    // 1. /v1/subjects/:id includes broadcast object & scheduleTags
    let s1_id = aks_subject_id_from_bgm(50001);
    let (st, s1) = send_json(
        &app,
        Request::builder()
            .uri(format!("/v1/subjects/{s1_id}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(s1["data"]["broadcast"]["debutSeason"], "2026-07");
    assert_eq!(s1["data"]["broadcast"]["premiereMonth"], "2026-06");
    assert_eq!(s1["data"]["broadcast"]["broadcastWeekday"], 7);
    assert_eq!(s1["data"]["broadcast"]["broadcastTime"], "23:30");
    assert_eq!(s1["data"]["broadcast"]["originCountry"], "JP");
    assert_eq!(s1["data"]["broadcast"]["runType"], "SINGLE_COUR");

    // 2. 2026-07 default TV JP schedule excludes CN, MOVIE, LONG_RUNNING
    let (st, july) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/v1/anime/schedule")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "seasons": ["2026-07"], "groupBy": "WEEKDAY" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(july["data"]["total"], 2);
    assert_eq!(july["data"]["seasonCutoffDay"], 10);
    assert_eq!(july["data"]["byWeekday"]["7"].as_array().unwrap().len(), 1);
    assert_eq!(july["data"]["byWeekday"]["3"].as_array().unwrap().len(), 1);

    // 3. 2026-10 AIRING includes 24-ep show with isContinuing=true; DEBUT excludes it
    let (st, oct_air) = send_json(
        &app,
        Request::builder()
            .uri("/v1/anime/schedule?seasons=2026-10&seasonMode=AIRING")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(oct_air["data"]["total"], 1);
    assert_eq!(oct_air["data"]["items"][0]["isContinuing"], true);

    let (st, oct_debut) = send_json(
        &app,
        Request::builder()
            .uri("/v1/anime/schedule?seasons=2026-10&seasonMode=DEBUT")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(oct_debut["data"]["total"], 0);

    // 4. includeLongRunning=true adds 50003
    let (st, oct_lr) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/v1/anime/schedule")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "seasons": ["2026-10"], "includeLongRunning": true }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(oct_lr["data"]["total"], 2);

    // 5. premiereMonths=["2026-06"] hits 50001
    let (st, june) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/v1/anime/schedule")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "premiereMonths": ["2026-06"] }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(june["data"]["total"], 1);

    // 6. Sync live_schedule_overlay -> brand-new 59999 appears immediately in schedule query
    let (st, sync_res) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/v1/admin/schedule/sync")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "force": true }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(sync_res["upserted"], 1);
    assert_eq!(sync_res["episodesRefreshed"], 1);

    // 6b. Brand-new overlay subject 59999 hydrates directly via GET /v1/subjects/{id}?include=episodes&refresh=snapshot
    let s59999_id = aks_subject_id_from_bgm(59999);
    let (st, s59999) = send_json(
        &app,
        Request::builder()
            .uri(format!(
                "/v1/subjects/{s59999_id}?include=episodes&refresh=snapshot"
            ))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(s59999["data"]["totalEpisodes"], 2);
    assert_eq!(s59999["data"]["mainEpisodeCount"], 2);
    assert_eq!(s59999["data"]["episodes"].as_array().unwrap().len(), 2);

    let (st, july_after) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/v1/anime/schedule")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "seasons": ["2026-07"] }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(july_after["data"]["total"], 3);
    assert!(july_after["data"]["overlaySyncedAt"].is_string());

    // 7. MCP tool aks_get_anime_schedule works
    let (st, mcp_res) = send_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/mcp")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "jsonrpc": "2.0",
                    "id": 9,
                    "method": "tools/call",
                    "params": {
                        "name": "aks_get_anime_schedule",
                        "arguments": { "seasons": ["2026-07"] }
                    }
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        mcp_res["result"]["structuredContent"]["schedule"]["total"],
        3
    );
}
