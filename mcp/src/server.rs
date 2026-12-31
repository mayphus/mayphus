use mayphus::store::{filter_memories_by_query, score_and_sort_memories, scored_to_json, normalize_memory_tier, MemoryRecord};
use mayphus::types::now_unix_ms;
use mayphus_stage::a2ui::{build_dynamic_surface, build_picture_surface};
use serde_json::{json, Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const DEFAULT_PROTOCOL_VERSION: &str = "2024-11-05";
const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-03-26", "2024-11-05"];

pub type HubClient = mayphus::client::NodeClient;

pub async fn run_stdio_server(client: &HubClient) -> Result<(), String> {
    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut lines = BufReader::new(stdin).lines();

    while let Some(line) = lines
        .next_line()
        .await
        .map_err(|e| format!("stdin read error: {e}"))?
    {
        if line.trim().is_empty() {
            continue;
        }
        if let Some(resp) = handle_rpc_line(client, &line).await {
            let mut encoded = serde_json::to_string(&resp)
                .map_err(|e| format!("json encode error: {e}"))?;
            encoded.push('\n');
            stdout
                .write_all(encoded.as_bytes())
                .await
                .map_err(|e| format!("stdout write error: {e}"))?;
            stdout
                .flush()
                .await
                .map_err(|e| format!("stdout flush error: {e}"))?;
        }
    }
    Ok(())
}

fn jsonrpc_result(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

fn jsonrpc_error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into()
        }
    })
}

fn negotiate_protocol_version(params: Option<&Value>) -> &'static str {
    let requested = params
        .and_then(|p| p.get("protocolVersion"))
        .and_then(Value::as_str)
        .unwrap_or("");
    for &supported in SUPPORTED_PROTOCOL_VERSIONS {
        if supported == requested {
            return supported;
        }
    }
    DEFAULT_PROTOCOL_VERSION
}

pub async fn handle_rpc_line(client: &HubClient, line: &str) -> Option<Value> {
    let req: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(err) => return Some(jsonrpc_error(Value::Null, -32700, format!("Parse error: {err}"))),
    };

    // Notifications omit `id` and must not receive a response.
    let id = req.get("id").cloned()?;
    let Some(method) = req.get("method").and_then(Value::as_str) else {
        return Some(jsonrpc_error(id, -32600, "Invalid Request: missing method"));
    };
    let params = req.get("params");

    match method {
        "initialize" => {
            let negotiated = negotiate_protocol_version(params);
            Some(jsonrpc_result(
                id,
                json!({
                    "protocolVersion": negotiated,
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "mayphus",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }),
            ))
        }
        "ping" => Some(jsonrpc_result(id, json!({}))),
        "tools/list" => Some(jsonrpc_result(id, json!({ "tools": tool_definitions() }))),
        "tools/call" => {
            let name = params
                .and_then(|p| p.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if name.trim().is_empty() {
                return Some(jsonrpc_error(
                    id,
                    -32602,
                    "Invalid params: tool name is required",
                ));
            }
            let args_val = params
                .and_then(|p| p.get("arguments"))
                .cloned()
                .unwrap_or_else(|| json!({}));
            let empty_map = Map::new();
            let args_obj = args_val.as_object().unwrap_or(&empty_map);

            let result = match dispatch_tool(client, name, args_obj).await {
                Ok(val) => {
                    let text = serde_json::to_string_pretty(&val)
                        .unwrap_or_else(|_| val.to_string());
                    json!({
                        "content": [{ "type": "text", "text": text }],
                        "isError": false
                    })
                }
                Err(msg) => json!({
                    "content": [{ "type": "text", "text": msg }],
                    "isError": true
                }),
            };
            Some(jsonrpc_result(id, result))
        }
        other => Some(jsonrpc_error(
            id,
            -32601,
            format!("Method not found: {other}"),
        )),
    }
}

pub(crate) fn tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "mayphus_ask",
            "description": "Run a natural-language request or task through Mayphus's Personal Agent (smart home control, TV media playback, weather, web search, and cross-device orchestration; automatically updates displays when helpful).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task": {
                        "type": "string",
                        "description": "Natural-language instruction or question for Mayphus."
                    }
                },
                "required": ["task"]
            }
        }),
        json!({
            "name": "mayphus_memory",
            "description": "Read, search, add, or forget entries in Mayphus's synced living memory shared across all devices (Echo Dot, Mi 8, TV, hub).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["list", "search", "add", "forget"],
                        "description": "Memory operation to perform."
                    },
                    "query": {
                        "type": "string",
                        "description": "Search or forget query (required for 'search' and 'forget')."
                    },
                    "note": {
                        "type": "string",
                        "description": "Fact or preference to save (required for 'add')."
                    },
                    "tier": {
                        "type": "string",
                        "enum": ["preference", "profile", "working"],
                        "description": "Optional memory tier when adding a note."
                    },
                    "all": {
                        "type": "boolean",
                        "description": "Include fading memories when listing."
                    }
                },
                "required": ["action"]
            }
        }),
        json!({
            "name": "mayphus_timers",
            "description": "List, set, cancel, or snooze synced timers, alarms, and reminders across Mayphus devices.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["list", "set", "cancel", "snooze"],
                        "description": "Timer operation to perform."
                    },
                    "kind": {
                        "type": "string",
                        "enum": ["timer", "alarm", "reminder"],
                        "description": "Kind when setting a timer (default 'timer')."
                    },
                    "label": {
                        "type": "string",
                        "description": "Human-readable label when setting a timer."
                    },
                    "in_seconds": {
                        "type": "integer",
                        "description": "Relative delay in seconds when setting a timer."
                    },
                    "in_minutes": {
                        "type": "number",
                        "description": "Relative delay in minutes when setting a timer."
                    },
                    "at": {
                        "type": "string",
                        "description": "Local wall-clock time in HH:MM format when setting an alarm or reminder."
                    },
                    "query": {
                        "type": "string",
                        "description": "Label substring filter for 'cancel' or 'snooze'."
                    },
                    "minutes": {
                        "type": "integer",
                        "description": "Snooze duration in minutes (default 5)."
                    },
                    "all": {
                        "type": "boolean",
                        "description": "Include finished/cancelled timers when listing."
                    }
                },
                "required": ["action"]
            }
        }),
        json!({
            "name": "mayphus_display",
            "description": "Show a minimal A2UI visual card or image on Mayphus displays (TV / phone) or clear them back to #000000.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["show", "clear"],
                        "description": "Display action to perform."
                    },
                    "title": {
                        "type": "string",
                        "description": "Card heading text."
                    },
                    "subtitle": {
                        "type": "string",
                        "description": "Secondary line under title."
                    },
                    "body": {
                        "type": "string",
                        "description": "Body paragraph text."
                    },
                    "hero": {
                        "type": "string",
                        "description": "Large focal stat or headline (e.g. '22°C')."
                    },
                    "image_url": {
                        "type": "string",
                        "description": "HTTP(S) or data:image/ URL to display."
                    },
                    "accent": {
                        "type": "string",
                        "description": "Optional #RRGGBB accent color (default '#3B82F6')."
                    },
                    "ttl_secs": {
                        "type": "integer",
                        "description": "Display duration in seconds (10-90, default 30)."
                    }
                },
                "required": ["action"]
            }
        }),
        json!({
            "name": "mayphus_nodes",
            "description": "Inspect Mayphus hub health and all connected mesh devices (pb62, pi4, mi8, echo-dot, features, MCP tool count, active voice sessions).",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }),
        json!({
            "name": "mayphus_persona",
            "description": "List, inspect, switch, tune, or reset the shared fleet-wide Mayphus AI persona across all devices.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["list", "get", "set", "tune", "reset"],
                        "description": "Persona operation to perform."
                    },
                    "role": {
                        "type": "string",
                        "description": "Persona id or alias when switching (required for 'set')."
                    },
                    "params": {
                        "type": "object",
                        "description": "Optional role parameter overrides (e.g. {\"humor\":\"40\"})."
                    },
                    "reset": {
                        "type": "boolean",
                        "description": "Reset role parameters to defaults."
                    }
                },
                "required": ["action"]
            }
        }),
        json!({
            "name": "mayphus_tool_call",
            "description": "Directly invoke a specific tool on the Mayphus mesh (e.g. Home Assistant mcp_* tools, weather, media_play), optionally targeting a specific node_id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tool": {
                        "type": "string",
                        "description": "Tool name to invoke on the Mayphus mesh."
                    },
                    "args": {
                        "type": "object",
                        "description": "JSON arguments object for the target tool."
                    },
                    "node_id": {
                        "type": "string",
                        "description": "Optional target nodeId when invoking a device-specific tool."
                    }
                },
                "required": ["tool"]
            }
        }),
    ]
}

fn opt_str<'a>(args: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

async fn dispatch_tool(
    client: &HubClient,
    name: &str,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    match name {
        "mayphus_ask" => {
            let task = opt_str(args, "task")
                .ok_or_else(|| "mayphus_ask requires a non-empty 'task' string".to_string())?;
            client
                .post_json("/api/agent", Some(&json!({ "task": task })))
                .await
        }
        "mayphus_memory" => {
            let action = opt_str(args, "action")
                .ok_or_else(|| "mayphus_memory requires 'action'".to_string())?;
            match action {
                "list" => {
                    let show_all = args.get("all").and_then(Value::as_bool).unwrap_or(false);
                    let resp = client.get_json("/api/memory").await?;
                    let records: Vec<MemoryRecord> = resp
                        .get("records")
                        .cloned()
                        .map(serde_json::from_value)
                        .transpose()
                        .map_err(|e| format!("invalid memory records JSON: {e}"))?
                        .unwrap_or_default();
                    let total = records.len();
                    let mut scored = score_and_sort_memories(&records, now_unix_ms());
                    if !show_all {
                        scored.retain(|m| !m.fading);
                    }
                    Ok(json!({
                        "ok": true,
                        "memories": scored_to_json(&scored),
                        "total": total
                    }))
                }
                "search" => {
                    let query = opt_str(args, "query")
                        .ok_or_else(|| "mayphus_memory search requires 'query'".to_string())?;
                    let resp = client.get_json("/api/memory").await?;
                    let records: Vec<MemoryRecord> = resp
                        .get("records")
                        .cloned()
                        .map(serde_json::from_value)
                        .transpose()
                        .map_err(|e| format!("invalid memory records JSON: {e}"))?
                        .unwrap_or_default();
                    let scored = filter_memories_by_query(
                        score_and_sort_memories(&records, now_unix_ms()),
                        query,
                    );
                    Ok(json!({
                        "ok": true,
                        "query": query,
                        "memories": scored_to_json(&scored)
                    }))
                }
                "add" => {
                    let note = opt_str(args, "note")
                        .ok_or_else(|| "mayphus_memory add requires 'note'".to_string())?;
                    let mut payload = json!({ "note": note });
                    if let Some(tier) = opt_str(args, "tier") {
                        payload["tier"] = json!(normalize_memory_tier(tier));
                    }
                    client.post_json("/api/memory", Some(&payload)).await
                }
                "forget" => {
                    let query = opt_str(args, "query")
                        .ok_or_else(|| "mayphus_memory forget requires 'query'".to_string())?;
                    client
                        .post_json("/api/memory/forget", Some(&json!({ "query": query })))
                        .await
                }
                other => Err(format!(
                    "unknown mayphus_memory action '{other}' (expected list|search|add|forget)"
                )),
            }
        }
        "mayphus_timers" => {
            let action = opt_str(args, "action")
                .ok_or_else(|| "mayphus_timers requires 'action'".to_string())?;
            match action {
                "list" => {
                    let show_all = args.get("all").and_then(Value::as_bool).unwrap_or(false);
                    let path = if show_all {
                        "/api/timers?all=1"
                    } else {
                        "/api/timers"
                    };
                    client.get_json(path).await
                }
                "set" => {
                    let mut payload = json!({
                        "kind": opt_str(args, "kind").unwrap_or("timer"),
                        "label": opt_str(args, "label").unwrap_or("")
                    });
                    if let Some(secs) = args.get("in_seconds").and_then(Value::as_u64) {
                        payload["inSeconds"] = json!(secs);
                    }
                    if let Some(mins) = args.get("in_minutes").and_then(Value::as_f64) {
                        payload["inMinutes"] = json!(mins);
                    }
                    if let Some(at) = opt_str(args, "at") {
                        payload["at"] = json!(at);
                    }
                    client.post_json("/api/timers", Some(&payload)).await
                }
                "cancel" => {
                    let query = opt_str(args, "query").unwrap_or("");
                    client
                        .post_json("/api/timers/cancel", Some(&json!({ "query": query })))
                        .await
                }
                "snooze" => {
                    let query = opt_str(args, "query").unwrap_or("");
                    let minutes = args.get("minutes").and_then(Value::as_u64).unwrap_or(5);
                    client
                        .post_json(
                            "/api/timers/snooze",
                            Some(&json!({ "query": query, "minutes": minutes })),
                        )
                        .await
                }
                other => Err(format!(
                    "unknown mayphus_timers action '{other}' (expected list|set|cancel|snooze)"
                )),
            }
        }
        "mayphus_display" => {
            let action = opt_str(args, "action")
                .ok_or_else(|| "mayphus_display requires 'action'".to_string())?;
            match action {
                "clear" => client.post_json("/api/display/clear", None).await,
                "show" => {
                    let title = opt_str(args, "title").unwrap_or("");
                    let subtitle = opt_str(args, "subtitle").unwrap_or("");
                    let body = opt_str(args, "body").unwrap_or("");
                    let hero = opt_str(args, "hero").unwrap_or("");
                    let image_url = opt_str(args, "image_url");
                    let accent = opt_str(args, "accent").unwrap_or("#3B82F6");
                    let ttl_secs = args
                        .get("ttl_secs")
                        .and_then(|v| {
                            v.as_u64()
                                .or_else(|| v.as_f64().map(|f| f.round().max(0.0) as u64))
                        })
                        .unwrap_or(30)
                        .clamp(10, 90);

                    if title.is_empty()
                        && subtitle.is_empty()
                        && body.is_empty()
                        && hero.is_empty()
                        && image_url.is_none()
                    {
                        return Err(
                            "mayphus_display show requires at least one of title, subtitle, body, hero, or image_url"
                                .to_string(),
                        );
                    }

                    let card = if let Some(img) = image_url.filter(|_| body.is_empty() && hero.is_empty()) {
                        build_picture_surface(title, subtitle, Some(img), title, accent, ttl_secs, None)
                    } else {
                        let mut dyn_args = json!({
                            "title": title,
                            "subtitle": subtitle,
                            "body": body,
                            "hero": hero,
                            "accent": accent,
                            "ttlSecs": ttl_secs
                        });
                        if let Some(img) = image_url {
                            dyn_args["imageUrl"] = json!(img);
                        }
                        build_dynamic_surface(&dyn_args)?
                    };
                    client.post_json("/api/display/card", Some(&card)).await
                }
                other => Err(format!(
                    "unknown mayphus_display action '{other}' (expected show|clear)"
                )),
            }
        }
        "mayphus_nodes" => {
            let (health_res, nodes_res) =
                tokio::join!(client.get_json("/health"), client.get_json("/api/nodes"));
            Ok(json!({
                "ok": true,
                "hubUrl": client.base_url,
                "health": health_res?,
                "nodes": nodes_res?
            }))
        }
        "mayphus_persona" => {
            let action = opt_str(args, "action")
                .ok_or_else(|| "mayphus_persona requires 'action'".to_string())?;
            match action {
                "list" | "get" => client.get_json("/api/persona").await,
                "set" | "tune" | "reset" => {
                    let mut payload = Map::new();
                    if action == "reset" {
                        payload.insert("role".into(), json!("default"));
                        payload.insert("reset".into(), json!(true));
                    } else if let Some(role) = opt_str(args, "role") {
                        payload.insert("role".into(), json!(role));
                    } else if action == "set" {
                        return Err("mayphus_persona set requires 'role'".to_string());
                    }
                    if let Some(params) = args.get("params").filter(|v| v.is_object()) {
                        payload.insert("params".into(), params.clone());
                    } else if action == "tune" && args.get("reset").and_then(Value::as_bool) != Some(true) {
                        return Err("mayphus_persona tune requires 'params' object".to_string());
                    }
                    if args.get("reset").and_then(Value::as_bool) == Some(true) {
                        payload.insert("reset".into(), json!(true));
                    }
                    client
                        .post_json("/api/persona", Some(&Value::Object(payload)))
                        .await
                }
                other => Err(format!(
                    "unknown mayphus_persona action '{other}' (expected list|get|set|tune|reset)"
                )),
            }
        }
        "mayphus_tool_call" => {
            let tool = opt_str(args, "tool")
                .ok_or_else(|| "mayphus_tool_call requires a non-empty 'tool' string".to_string())?;
            let tool_args = args
                .get("args")
                .filter(|v| v.is_object())
                .cloned()
                .unwrap_or_else(|| json!({}));
            let mut payload = json!({
                "tool": tool,
                "args": tool_args
            });
            if let Some(node_id) = opt_str(args, "node_id") {
                payload["nodeId"] = json!(node_id);
            }
            client.post_json("/api/tools/call", Some(&payload)).await
        }
        other => Err(format!("unknown tool: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        routing::{get, post},
        Json, Router,
    };
    use tokio::net::TcpListener;

    fn dummy_client(base_url: &str) -> HubClient {
        HubClient::new(base_url.to_string(), String::new(), 5).unwrap()
    }

    async fn spawn_mock_hub() -> String {
        let now = now_unix_ms();
        let app = Router::new()
            .route(
                "/health",
                get(|| async {
                    Json(json!({ "ok": true, "nodeId": "pb62", "mcpTools": 14 }))
                }),
            )
            .route(
                "/api/nodes",
                get(|| async {
                    Json(json!({
                        "ok": true,
                        "self": { "nodeId": "pb62" },
                        "peers": [{ "nodeId": "pi4" }, { "nodeId": "mi8" }]
                    }))
                }),
            )
            .route(
                "/api/agent",
                post(|Json(body): Json<Value>| async move {
                    Json(json!({
                        "ok": true,
                        "reply": format!("handled: {}", body["task"].as_str().unwrap_or(""))
                    }))
                }),
            )
            .route(
                "/api/memory",
                get(move || async move {
                    Json(json!({
                        "ok": true,
                        "records": [
                            {
                                "note": "Likes pour-over coffee",
                                "normKey": "likes pour over coffee",
                                "source": "voice",
                                "tier": "preference",
                                "hits": 3,
                                "strength": 2.0,
                                "createdAtMs": now,
                                "lastSeenMs": now
                            },
                            {
                                "note": "Temp errand",
                                "normKey": "temp errand",
                                "source": "api",
                                "tier": "working",
                                "hits": 1,
                                "strength": 0.1,
                                "createdAtMs": now - 90 * 86_400_000,
                                "lastSeenMs": now - 90 * 86_400_000
                            }
                        ]
                    }))
                })
                .post(|Json(body): Json<Value>| async move {
                    Json(json!({ "ok": true, "inserted": true, "note": body["note"], "tier": body["tier"] }))
                }),
            )
            .route(
                "/api/memory/forget",
                post(|Json(body): Json<Value>| async move {
                    Json(json!({ "ok": true, "forgotten": [body["query"]], "count": 1 }))
                }),
            )
            .route(
                "/api/timers",
                get(|| async { Json(json!({ "ok": true, "timers": [] })) })
                    .post(|Json(body): Json<Value>| async move {
                        Json(json!({ "ok": true, "timer": body }))
                    }),
            )
            .route(
                "/api/timers/cancel",
                post(|Json(body): Json<Value>| async move {
                    Json(json!({ "ok": true, "count": 1, "query": body["query"] }))
                }),
            )
            .route(
                "/api/timers/snooze",
                post(|Json(body): Json<Value>| async move {
                    Json(json!({ "ok": true, "minutes": body["minutes"], "query": body["query"] }))
                }),
            )
            .route(
                "/api/display/card",
                post(|Json(body): Json<Value>| async move {
                    let has_components = mayphus_stage::a2ui::a2ui_components(&body).is_some();
                    Json(json!({ "ok": has_components, "kind": body["kind"] }))
                }),
            )
            .route(
                "/api/persona",
                get(|| async {
                    Json(json!({
                        "ok": true,
                        "active": { "id": "default", "name": "Mayphus", "voice": "Charon", "params": {} },
                        "personas": [{ "id": "default" }, { "id": "tars" }]
                    }))
                })
                .post(|Json(body): Json<Value>| async move {
                    Json(json!({
                        "ok": true,
                        "changed": true,
                        "active": {
                            "id": body.get("role").and_then(Value::as_str).unwrap_or("default"),
                            "params": body.get("params").cloned().unwrap_or_else(|| json!({})),
                            "reset": body.get("reset").and_then(Value::as_bool).unwrap_or(false)
                        }
                    }))
                }),
            )
            .route(
                "/api/display/clear",
                post(|| async { Json(json!({ "ok": true, "cleared": true })) }),
            )
            .route(
                "/api/tools/call",
                post(|Json(body): Json<Value>| async move {
                    Json(json!({
                        "ok": true,
                        "tool": body["tool"],
                        "args": body["args"],
                        "nodeId": body["nodeId"]
                    }))
                }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn rpc_lifecycle_and_errors() {
        let client = dummy_client("http://127.0.0.1:1");

        // Negotiates 2025-03-26 and 2024-11-05, falls back to 2024-11-05
        let init_new = handle_rpc_line(
            &client,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#,
        )
        .await
        .unwrap();
        assert_eq!(init_new["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(init_new["result"]["serverInfo"]["name"], "mayphus");

        let init_old = handle_rpc_line(
            &client,
            r#"{"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":"2099-01-01"}}"#,
        )
        .await
        .unwrap();
        assert_eq!(init_old["result"]["protocolVersion"], "2024-11-05");

        // Notification must produce no response
        assert!(
            handle_rpc_line(
                &client,
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            )
            .await
            .is_none()
        );

        // Ping
        let ping = handle_rpc_line(&client, r#"{"jsonrpc":"2.0","id":3,"method":"ping"}"#)
            .await
            .unwrap();
        assert_eq!(ping["result"], json!({}));

        // Tools list has 7 valid tools
        let list = handle_rpc_line(
            &client,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/list"}"#,
        )
        .await
        .unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 7);
        for t in tools {
            assert_eq!(t["inputSchema"]["type"], "object");
            assert!(t["name"].as_str().unwrap().starts_with("mayphus_"));
        }

        // Unknown method -> -32601
        let unknown_m = handle_rpc_line(
            &client,
            r#"{"jsonrpc":"2.0","id":5,"method":"resources/list"}"#,
        )
        .await
        .unwrap();
        assert_eq!(unknown_m["error"]["code"], -32601);

        // Parse error -> -32700
        let parse_err = handle_rpc_line(&client, "{not-json").await.unwrap();
        assert_eq!(parse_err["error"]["code"], -32700);
        assert!(parse_err["id"].is_null());

        // Unknown tool -> isError: true
        let unknown_t = handle_rpc_line(
            &client,
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"nope","arguments":{}}}"#,
        )
        .await
        .unwrap();
        assert_eq!(unknown_t["result"]["isError"], true);
    }

    async fn call_tool(client: &HubClient, name: &str, args: Value) -> (bool, Value) {
        let req = json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": { "name": name, "arguments": args }
        });
        let resp = handle_rpc_line(client, &req.to_string()).await.unwrap();
        let is_err = resp["result"]["isError"].as_bool().unwrap();
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        let parsed = serde_json::from_str::<Value>(text).unwrap_or_else(|_| json!(text));
        (is_err, parsed)
    }

    #[tokio::test]
    async fn tools_work_end_to_end_against_mock_hub() {
        let base = spawn_mock_hub().await;
        let client = dummy_client(&base);

        // mayphus_nodes
        let (is_err, nodes) = call_tool(&client, "mayphus_nodes", json!({})).await;
        assert!(!is_err, "mayphus_nodes failed: {nodes}");
        assert_eq!(nodes["health"]["nodeId"], "pb62");
        assert_eq!(nodes["nodes"]["peers"].as_array().unwrap().len(), 2);

        // mayphus_ask
        let (is_err, ask) = call_tool(&client, "mayphus_ask", json!({ "task": "turn on lamp" })).await;
        assert!(!is_err, "mayphus_ask failed: {ask}");
        assert_eq!(ask["reply"], "handled: turn on lamp");

        // mayphus_memory list (hides fading by default), list all, search, add, forget
        let (is_err, mem_active) =
            call_tool(&client, "mayphus_memory", json!({ "action": "list" })).await;
        assert!(!is_err, "mayphus_memory list failed: {mem_active}");
        assert_eq!(mem_active["memories"].as_array().unwrap().len(), 1);
        assert_eq!(mem_active["total"], 2);

        let (is_err, mem_all) =
            call_tool(&client, "mayphus_memory", json!({ "action": "list", "all": true })).await;
        assert!(!is_err);
        assert_eq!(mem_all["memories"].as_array().unwrap().len(), 2);

        let (is_err, mem_search) = call_tool(
            &client,
            "mayphus_memory",
            json!({ "action": "search", "query": "coffee" }),
        )
        .await;
        assert!(!is_err);
        assert_eq!(mem_search["memories"].as_array().unwrap().len(), 1);

        let (is_err, mem_add) = call_tool(
            &client,
            "mayphus_memory",
            json!({ "action": "add", "note": "Tea at 4pm", "tier": "pref" }),
        )
        .await;
        assert!(!is_err);
        assert_eq!(mem_add["tier"], "preference");

        let (is_err, mem_forget) = call_tool(
            &client,
            "mayphus_memory",
            json!({ "action": "forget", "query": "Tea" }),
        )
        .await;
        assert!(!is_err);
        assert_eq!(mem_forget["count"], 1);

        // mayphus_timers
        let (is_err, t_list) =
            call_tool(&client, "mayphus_timers", json!({ "action": "list" })).await;
        assert!(!is_err);
        assert_eq!(t_list["ok"], true);

        let (is_err, t_set) = call_tool(
            &client,
            "mayphus_timers",
            json!({ "action": "set", "kind": "timer", "label": "tea", "in_seconds": 180 }),
        )
        .await;
        assert!(!is_err);
        assert_eq!(t_set["timer"]["inSeconds"], 180);

        let (is_err, t_cancel) = call_tool(
            &client,
            "mayphus_timers",
            json!({ "action": "cancel", "query": "tea" }),
        )
        .await;
        assert!(!is_err);
        assert_eq!(t_cancel["count"], 1);

        let (is_err, t_snooze) = call_tool(
            &client,
            "mayphus_timers",
            json!({ "action": "snooze", "query": "tea", "minutes": 10 }),
        )
        .await;
        assert!(!is_err);
        assert_eq!(t_snooze["minutes"], 10);

        // mayphus_display picture surface, dynamic surface, clear
        let (is_err, d_pic) = call_tool(
            &client,
            "mayphus_display",
            json!({
                "action": "show",
                "title": "Cat",
                "image_url": "https://example.com/cat.jpg"
            }),
        )
        .await;
        assert!(!is_err);
        assert_eq!(d_pic["ok"], true);
        assert_eq!(d_pic["kind"], "picture");

        let (is_err, d_dyn) = call_tool(
            &client,
            "mayphus_display",
            json!({
                "action": "show",
                "title": "Hangzhou",
                "hero": "22°C",
                "body": "Sunny"
            }),
        )
        .await;
        assert!(!is_err);
        assert_eq!(d_dyn["ok"], true);

        let (is_err, d_clr) =
            call_tool(&client, "mayphus_display", json!({ "action": "clear" })).await;
        assert!(!is_err);
        assert_eq!(d_clr["cleared"], true);

        // mayphus_persona
        let (is_err, p_list) =
            call_tool(&client, "mayphus_persona", json!({ "action": "list" })).await;
        assert!(!is_err);
        assert_eq!(p_list["active"]["id"], "default");

        let (is_err, p_set) = call_tool(
            &client,
            "mayphus_persona",
            json!({ "action": "set", "role": "tars", "params": { "humor": "40" } }),
        )
        .await;
        assert!(!is_err);
        assert_eq!(p_set["active"]["id"], "tars");
        assert_eq!(p_set["active"]["params"]["humor"], "40");

        let (is_err, p_reset) =
            call_tool(&client, "mayphus_persona", json!({ "action": "reset" })).await;
        assert!(!is_err);
        assert_eq!(p_reset["active"]["id"], "default");
        assert_eq!(p_reset["active"]["reset"], true);

        // mayphus_tool_call
        let (is_err, tc) = call_tool(
            &client,
            "mayphus_tool_call",
            json!({
                "tool": "weather",
                "args": { "city": "Hangzhou" },
                "node_id": "pb62"
            }),
        )
        .await;
        assert!(!is_err);
        assert_eq!(tc["tool"], "weather");
        assert_eq!(tc["nodeId"], "pb62");
    }
}
