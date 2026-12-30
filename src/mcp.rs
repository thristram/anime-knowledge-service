use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::models::{
    AnimeScheduleRequest, ProposeWorksRequest, ResolveExternalRefInput, ResolveExternalRequest,
    SearchRequest,
};
use crate::service::AksService;

#[derive(Debug, Deserialize)]
pub struct McpRequest {
    pub jsonrpc: Option<String>,
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Serialize)]
pub struct McpResponse {
    pub jsonrpc: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<McpError>,
}

#[derive(Debug, Serialize)]
pub struct McpError {
    pub code: i64,
    pub message: String,
}

pub fn list_tools() -> Value {
    json!({
        "tools": [
            {
                "name": "aks_search",
                "description": "Search canonical anime, manga, game, music, real subjects, people, or characters in AKS (read-only).",
                "inputSchema": {
                    "type": "object",
                    "required": ["query"],
                    "properties": {
                        "query": { "type": "string" },
                        "entityTypes": { "type": "array", "items": { "type": "string", "enum": ["WORK", "SUBJECT", "PERSON", "CHARACTER"] } },
                        "mediaTypes": { "type": "array", "items": { "type": "string", "enum": ["ANIME", "GAME", "BOOK", "MUSIC", "REAL"] } },
                        "allowLiveFallback": { "type": "boolean" },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 20 }
                    }
                }
            },
            {
                "name": "aks_get_work",
                "description": "Fetch a canonical Work grouping by aks_work_* ID.",
                "inputSchema": {
                    "type": "object",
                    "required": ["workId"],
                    "properties": { "workId": { "type": "string" } }
                }
            },
            {
                "name": "aks_get_subject",
                "description": "Fetch a canonical Subject by aks_subj_* ID with optional bounded includes.",
                "inputSchema": {
                    "type": "object",
                    "required": ["subjectId"],
                    "properties": {
                        "subjectId": { "type": "string" },
                        "include": { "type": "array", "items": { "type": "string", "enum": ["episodes", "relations", "staff", "characters", "work"] } }
                    }
                }
            },
            {
                "name": "aks_get_episodes",
                "description": "List episodes for a canonical Subject ID.",
                "inputSchema": {
                    "type": "object",
                    "required": ["subjectId"],
                    "properties": {
                        "subjectId": { "type": "string" },
                        "types": { "type": "array", "items": { "type": "string", "enum": ["MAIN", "SP", "OP", "ED", "PV", "MAD", "OTHER"] } },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                        "offset": { "type": "integer", "minimum": 0 }
                    }
                }
            },
            {
                "name": "aks_get_person",
                "description": "Fetch a Person/Company/Group by aks_person_* ID with paginated cross-media credits and voiced characters.",
                "inputSchema": {
                    "type": "object",
                    "required": ["personId"],
                    "properties": {
                        "personId": { "type": "string" },
                        "mediaTypes": { "type": "array", "items": { "type": "string" } },
                        "roles": { "type": "array", "items": { "type": "string" } },
                        "includeVoicedCharacters": { "type": "boolean" },
                        "groupByWork": { "type": "boolean" },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 50 },
                        "cursor": { "type": "string" }
                    }
                }
            },
            {
                "name": "aks_get_character",
                "description": "Fetch a Character by aks_char_* ID with primaryWork and Work-grouped appearances (or raw subject appearances when groupByWork=false).",
                "inputSchema": {
                    "type": "object",
                    "required": ["characterId"],
                    "properties": {
                        "characterId": { "type": "string" },
                        "mediaTypes": { "type": "array", "items": { "type": "string" } },
                        "roles": { "type": "array", "items": { "type": "string", "enum": ["MAIN", "SUPPORTING", "CAMEO", "OTHER"] } },
                        "groupByWork": { "type": "boolean", "default": true },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 50 }
                    }
                }
            },
            {
                "name": "aks_resolve_external_id",
                "description": "Resolve an external provider ID (bangumi, tmdb, mal, anilist, anidb, mikanani) to a canonical AKS ID.",
                "inputSchema": {
                    "type": "object",
                    "required": ["provider", "externalId"],
                    "properties": {
                        "provider": { "type": "string" },
                        "externalId": { "type": "string" },
                        "entityType": { "type": "string" },
                        "allowLiveFallback": { "type": "boolean" }
                    }
                }
            },
            {
                "name": "aks_propose_work",
                "description": "Propose conservative Anime Work groupings from exact aks_subj_* IDs (read-only).",
                "inputSchema": {
                    "type": "object",
                    "required": ["subjectIds"],
                    "properties": {
                        "subjectIds": { "type": "array", "items": { "type": "string" } },
                        "maxDepth": { "type": "integer", "minimum": 1, "maximum": 2 }
                    }
                }
            },
            {
                "name": "aks_get_status",
                "description": "Return active AKS knowledge snapshot version, entity counts, and capabilities.",
                "inputSchema": { "type": "object", "properties": {} }
            },
            {
                "name": "aks_get_anime_schedule",
                "description": "Query seasonal/yearly Japanese TV anime broadcast schedule with multi-cour/long-running tags and live overlay freshness.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "years": { "type": "array", "items": { "type": "integer" } },
                        "seasons": { "type": "array", "items": { "type": "string" } },
                        "premiereMonths": { "type": "array", "items": { "type": "string" } },
                        "seasonMode": { "type": "string", "enum": ["AIRING", "DEBUT"] },
                        "includeLongRunning": { "type": "boolean" },
                        "formats": { "type": "array", "items": { "type": "string" } },
                        "originCountries": { "type": "array", "items": { "type": "string" } },
                        "weekdays": { "type": "array", "items": { "type": "integer" } },
                        "groupBy": { "type": "string", "enum": ["NONE", "WEEKDAY", "SEASON"] },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 200 }
                    }
                }
            }
        ]
    })
}

pub async fn handle_mcp_http(service: &Arc<AksService>, req: McpRequest) -> Option<Value> {
    let resp = handle_mcp_request(service, req).await?;
    serde_json::to_value(resp).ok()
}

pub async fn handle_mcp_request(service: &Arc<AksService>, req: McpRequest) -> Option<McpResponse> {
    // Notifications have no id and require no response.
    if req.id.is_none() || req.method.starts_with("notifications/") {
        return None;
    }
    let id = req.id.clone();

    let result = match req.method.as_str() {
        "initialize" => Ok(json!({
            "protocolVersion": "2024-11-05",
            "capabilities": { "tools": {} },
            "serverInfo": {
                "name": "anime-knowledge-service",
                "version": env!("CARGO_PKG_VERSION")
            }
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(list_tools()),
        "tools/call" => {
            let name = req
                .params
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let args = req
                .params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match call_tool(service, name, args).await {
                Ok(payload) => Ok(json!({
                    "content": [{ "type": "text", "text": serde_json::to_string(&payload).unwrap_or_default() }],
                    "structuredContent": payload,
                    "isError": false
                })),
                Err(msg) => Ok(json!({
                    "content": [{ "type": "text", "text": msg }],
                    "isError": true
                })),
            }
        }
        other => Err(McpError {
            code: -32601,
            message: format!("Method not found: {other}"),
        }),
    };

    match result {
        Ok(val) => Some(McpResponse {
            jsonrpc: "2.0",
            id,
            result: Some(val),
            error: None,
        }),
        Err(err) => Some(McpResponse {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(err),
        }),
    }
}

async fn call_tool(service: &Arc<AksService>, name: &str, args: Value) -> Result<Value, String> {
    match name {
        "aks_search" => {
            let query = args
                .get("query")
                .and_then(|v| v.as_str())
                .ok_or("query is required")?
                .to_string();
            let entity_types = string_array(&args, "entityTypes");
            let media_types = string_array(&args, "mediaTypes");
            let fallback = if args
                .get("allowLiveFallback")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                "live"
            } else {
                "local"
            };
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .unwrap_or(8)
                .clamp(1, 20) as usize;
            let (meta, data) = service
                .search(&SearchRequest {
                    query,
                    entity_types,
                    media_types,
                    fallback: fallback.to_string(),
                    limit,
                    fast: false,
                    expand_related_anime: false,
                })
                .await
                .map_err(|e| e.to_string())?;
            Ok(json!({ "knowledgeVersion": meta.knowledge_version, "results": data.results }))
        }
        "aks_get_work" => {
            let work_id = args
                .get("workId")
                .and_then(|v| v.as_str())
                .ok_or("workId is required")?;
            let (meta, work) = service.get_work(work_id).await.map_err(|e| e.to_string())?;
            Ok(json!({ "knowledgeVersion": meta.knowledge_version, "work": work }))
        }
        "aks_get_subject" => {
            let subject_id = args
                .get("subjectId")
                .and_then(|v| v.as_str())
                .ok_or("subjectId is required")?;
            let include = string_array(&args, "include");
            let (meta, subject) = service
                .get_subject(subject_id, &include, "none")
                .await
                .map_err(|e| e.to_string())?;
            Ok(json!({ "knowledgeVersion": meta.knowledge_version, "subject": subject }))
        }
        "aks_get_episodes" => {
            let subject_id = args
                .get("subjectId")
                .and_then(|v| v.as_str())
                .ok_or("subjectId is required")?;
            let types = string_array(&args, "types");
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .unwrap_or(50)
                .clamp(1, 100) as usize;
            let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let (meta, resp) = service
                .get_subject_episodes(subject_id, &types, "none")
                .await
                .map_err(|e| e.to_string())?;
            let page: Vec<_> = resp.episodes.into_iter().skip(offset).take(limit).collect();
            Ok(json!({
                "knowledgeVersion": meta.knowledge_version,
                "subjectId": resp.subject_id,
                "total": resp.total,
                "episodes": page
            }))
        }
        "aks_get_person" => {
            let person_id = args
                .get("personId")
                .and_then(|v| v.as_str())
                .ok_or("personId is required")?;
            let media_types = string_array(&args, "mediaTypes");
            let roles = string_array(&args, "roles");
            let mut includes = vec!["credits".to_string()];
            if args
                .get("includeVoicedCharacters")
                .and_then(|v| v.as_bool())
                .unwrap_or(true)
            {
                includes.push("voicedCharacters".to_string());
            }
            if args
                .get("groupByWork")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                includes.push("workCredits".to_string());
            }
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .unwrap_or(20)
                .clamp(1, 50) as usize;
            let cursor = args.get("cursor").and_then(|v| v.as_str());
            let (meta, person) = service
                .get_person(person_id, &includes, &media_types, &roles, limit, cursor)
                .await
                .map_err(|e| e.to_string())?;
            Ok(json!({ "knowledgeVersion": meta.knowledge_version, "person": person }))
        }
        "aks_get_character" => {
            let character_id = args
                .get("characterId")
                .and_then(|v| v.as_str())
                .ok_or("characterId is required")?;
            let media_types = string_array(&args, "mediaTypes");
            let roles = string_array(&args, "roles");
            let group_by_work = args
                .get("groupByWork")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let includes = if group_by_work {
                vec!["workAppearances".to_string()]
            } else {
                vec!["appearances".to_string()]
            };
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .unwrap_or(20)
                .clamp(1, 50) as usize;
            let (meta, character) = service
                .get_character(character_id, &includes, &media_types, &roles, limit, None)
                .await
                .map_err(|e| e.to_string())?;
            Ok(json!({ "knowledgeVersion": meta.knowledge_version, "character": character }))
        }
        "aks_resolve_external_id" => {
            let provider = args
                .get("provider")
                .and_then(|v| v.as_str())
                .ok_or("provider is required")?
                .to_string();
            let external_id = args
                .get("externalId")
                .and_then(|v| v.as_str())
                .ok_or("externalId is required")?
                .to_string();
            let entity_type = args
                .get("entityType")
                .and_then(|v| v.as_str())
                .map(String::from);
            let fallback = if args
                .get("allowLiveFallback")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                "live"
            } else {
                "local"
            };
            let (meta, resp) = service
                .resolve_external(&ResolveExternalRequest {
                    refs: vec![ResolveExternalRefInput {
                        provider,
                        entity_type,
                        external_id,
                    }],
                    fallback: fallback.to_string(),
                    auto_create: false,
                })
                .await
                .map_err(|e| e.to_string())?;
            let item = resp.resolved.into_iter().next();
            match item {
                Some(it) if it.aks_id.is_some() => Ok(json!({
                    "knowledgeVersion": meta.knowledge_version,
                    "found": true,
                    "aksId": it.aks_id,
                    "entityType": it.entity_type,
                    "matchStatus": it.match_status,
                    "summary": it.summary
                })),
                _ => Ok(json!({
                    "knowledgeVersion": meta.knowledge_version,
                    "found": false
                })),
            }
        }
        "aks_propose_work" => {
            let subject_ids = string_array(&args, "subjectIds");
            if subject_ids.is_empty() {
                return Err("subjectIds is required".to_string());
            }
            let max_depth = args
                .get("maxDepth")
                .and_then(|v| v.as_u64())
                .unwrap_or(2)
                .clamp(1, 2) as usize;
            let (meta, resp) = service
                .propose_works(&ProposeWorksRequest {
                    subject_ids,
                    max_depth,
                })
                .await
                .map_err(|e| e.to_string())?;
            Ok(json!({ "knowledgeVersion": meta.knowledge_version, "proposals": resp.proposals }))
        }
        "aks_get_status" => {
            let status = service.status().await.map_err(|e| e.to_string())?;
            serde_json::to_value(status).map_err(|e| e.to_string())
        }
        "aks_get_anime_schedule" => {
            let req: AnimeScheduleRequest =
                serde_json::from_value(args).map_err(|e| format!("Invalid schedule args: {e}"))?;
            let (meta, resp) = service
                .get_anime_schedule(&req)
                .await
                .map_err(|e| e.to_string())?;
            Ok(json!({
                "knowledgeVersion": meta.knowledge_version,
                "freshness": meta.freshness,
                "schedule": resp
            }))
        }
        other => Err(format!("Unknown tool: {other}")),
    }
}

fn string_array(args: &Value, key: &str) -> Vec<String> {
    args.get(key)
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|i| i.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

pub async fn run_stdio_mcp(service: Arc<AksService>) -> anyhow::Result<()> {
    let stdin = BufReader::new(tokio::io::stdin());
    let mut lines = stdin.lines();
    let mut stdout = tokio::io::stdout();

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: McpRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(err) => {
                let resp = McpResponse {
                    jsonrpc: "2.0",
                    id: None,
                    result: None,
                    error: Some(McpError {
                        code: -32700,
                        message: format!("Parse error: {err}"),
                    }),
                };
                let encoded = serde_json::to_string(&resp)? + "\n";
                stdout.write_all(encoded.as_bytes()).await?;
                stdout.flush().await?;
                continue;
            }
        };
        if let Some(resp) = handle_mcp_request(&service, req).await {
            let encoded = serde_json::to_string(&resp)? + "\n";
            stdout.write_all(encoded.as_bytes()).await?;
            stdout.flush().await?;
        }
    }
    Ok(())
}
