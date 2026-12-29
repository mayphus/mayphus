pub mod auth;
mod config;
mod memory;
mod persona;
mod sync;

use crate::mesh::{broadcast_and_sync, handle_mesh_ws, SyncKind};
use crate::node::{spawn_display_forward, AppState};
use axum::{
    extract::State,
    http::StatusCode,
    middleware,
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
pub struct AgentRequest {
    pub task: String,
}

#[derive(Deserialize)]
pub struct PhoneCallStateRequest {
    pub active: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallRequest {
    pub tool: String,
    #[serde(default)]
    pub args: Value,
    #[serde(default)]
    pub node_id: Option<String>,
}

pub fn build_router(state: AppState) -> Router {
    build_router_with_routes(state, vec![], vec![])
}

pub fn build_router_with_routes(
    state: AppState,
    extra_public: Vec<Router<AppState>>,
    extra_protected: Vec<Router<AppState>>,
) -> Router {
    let mut public = Router::new()
        .route("/health", get(handle_health))
        .route("/api/nodes", get(handle_nodes))
        .route("/api/auth/status", get(auth::handle_auth_status))
        .merge(state.ui.public_routes());
    for extra in extra_public {
        public = public.merge(extra);
    }

    let mut protected = Router::new()
        .route(
            "/api/config",
            get(config::handle_config_get).post(config::handle_config_save),
        )
        .route("/api/auth/enroll", post(auth::handle_enroll))
        .route("/api/agent", post(handle_agent))
        .route(
            "/api/persona",
            get(persona::handle_persona_get).post(persona::handle_persona_set),
        )
        .route("/api/diagnostics/phone-call", post(handle_phone_call_state))
        .route("/api/context/reset", post(handle_context_reset))
        .route(
            "/api/memory",
            get(memory::handle_memory_read)
                .post(memory::handle_memory_write)
                .delete(memory::handle_memory_forget),
        )
        .route("/api/memory/forget", post(memory::handle_memory_forget))
        .route(
            "/api/memory/consolidate",
            post(memory::handle_memory_consolidate),
        )
        .route("/api/sync/{kind}", post(sync::handle_sync))
        .route("/api/tools/call", post(handle_tool_call))
        .route("/mesh/ws", get(handle_mesh_ws))
        .merge(state.ui.protected_routes());
    for module in &state.modules {
        protected = protected.merge(module.routes());
    }
    for extra in extra_protected {
        protected = protected.merge(extra);
    }
    let protected =
        protected.route_layer(middleware::from_fn_with_state(state.clone(), auth::require_auth));

    public.merge(protected).with_state(state)
}

async fn handle_health(State(state): State<AppState>) -> Json<Value> {
    let peer_count = state.peers.read().await.len();
    let diag = state.diagnostics.read().await.clone();
    let memories_count = state.store.count_memories().unwrap_or(0);
    let mcp_tools_count = state
        .local_tools_snapshot()
        .iter()
        .filter(|t| {
            t.get("name")
                .and_then(|v| v.as_str())
                .is_some_and(|n| n.starts_with("mcp_"))
        })
        .count();
    let (persona_spec, _) = state.active_persona();
    let active_voice = state.active_voice_name();
    Json(json!({
        "ok": true,
        "engine": "mayphus",
        "nodeId": state.config.node_id,
        "features": state.config.features,
        "persona": persona_spec.id,
        "voice": active_voice,
        "volume": state.config.volume,
        "peers": peer_count,
        "activeVoiceSessions": diag.active_voice_sessions,
        "phoneCallActive": diag.phone_call_active,
        "memoriesCount": memories_count,
        "mcpTools": mcp_tools_count,
        "displaySubscribers": state.display.subscriber_count(),
    }))
}

async fn handle_phone_call_state(
    State(state): State<AppState>,
    Json(req): Json<PhoneCallStateRequest>,
) -> Json<Value> {
    state.diagnostics.write().await.phone_call_active = req.active;
    Json(json!({ "ok": true, "phoneCallActive": req.active }))
}

async fn handle_context_reset(State(state): State<AppState>) -> impl IntoResponse {
    match state.store.reset_conversation_context() {
        Ok(ts) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "resetAtMs": ts })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

async fn handle_agent(
    State(state): State<AppState>,
    Json(req): Json<AgentRequest>,
) -> impl IntoResponse {
    let task = req.task.trim();
    if task.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "task is required" })),
        )
            .into_response();
    }
    let res = crate::agent::run_agent_turn(&state, task).await;
    if res.ok {
        if res.clear_card {
            spawn_display_forward(&state, "display_clear_card", json!({}));
        } else if let Some(ref card) = res.a2ui_card {
            spawn_display_forward(&state, "display_show_card", card.clone());
        }
        let _ = state.store.append_message("general", "user", task);
        let _ = state.store.append_message("general", "assistant", &res.reply);
        let st_bg = state.clone();
        tokio::spawn(async move {
            broadcast_and_sync(st_bg, SyncKind::Messages).await;
        });
    }
    let status = if res.ok {
        StatusCode::OK
    } else {
        StatusCode::BAD_GATEWAY
    };
    (status, Json(res)).into_response()
}

async fn handle_nodes(State(state): State<AppState>) -> Json<Value> {
    let peers: Vec<Value> = state.peers.read().await.values().cloned().collect();
    let diag = state.diagnostics.read().await.clone();
    Json(json!({
        "ok": true,
        "self": {
            "nodeId": state.config.node_id,
            "features": state.config.features,
            "engine": "mayphus",
            "listenAddr": state.config.listen_addr,
            "activeVoiceSessions": diag.active_voice_sessions,
        },
        "peers": peers
    }))
}

async fn handle_tool_call(
    State(state): State<AppState>,
    Json(req): Json<ToolCallRequest>,
) -> impl IntoResponse {
    let tool = req.tool.trim();
    if tool.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "tool is required" })),
        )
            .into_response();
    }
    let args = if req.args.is_object() {
        req.args
    } else {
        json!({})
    };
    if tool == "delegate" {
        let task = args.get("task").and_then(Value::as_str).unwrap_or("");
        let res = crate::agent::run_agent_turn(&state, task).await;
        let mut out = if res.ok {
            json!({
                "ok": true,
                "summary": res.reply,
                "steps": res.steps,
            })
        } else {
            json!({
                "ok": false,
                "error": res.error.unwrap_or_else(|| "agent failed".into()),
                "steps": res.steps,
            })
        };
        if res.clear_card {
            spawn_display_forward(&state, "display_clear_card", json!({}));
            out["clearCard"] = json!(true);
        } else if let Some(card) = res.a2ui_card {
            spawn_display_forward(&state, "display_show_card", card.clone());
            out["a2uiCard"] = card;
        }
        return (StatusCode::OK, Json(out)).into_response();
    }
    if tool == "memory_write" {
        let note = args.get("note").and_then(Value::as_str).unwrap_or("").trim();
        if note.is_empty() {
            return (
                StatusCode::OK,
                Json(json!({ "ok": false, "error": "empty note" })),
            )
                .into_response();
        }
        let saved = match args.get("tier").and_then(Value::as_str) {
            Some(tier) => state.store.add_memory_tiered(note, "api", tier),
            None => state.store.add_memory(note, "api"),
        };
        return match saved {
            Ok(changed) => {
                if changed {
                    let st_bg = state.clone();
                    tokio::spawn(async move {
                        broadcast_and_sync(st_bg, SyncKind::Memories).await;
                    });
                }
                (
                    StatusCode::OK,
                    Json(json!({ "ok": true, "saved": note, "changed": changed })),
                )
                    .into_response()
            }
            Err(err) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": err })),
            )
                .into_response(),
        };
    }
    let is_local_target = req
        .node_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none_or(|n| n == state.config.node_id);
    let res = if is_local_target {
        if let Some(module) = state.modules.iter().find(|m| m.handles(tool)) {
            module.execute(&state, tool, &args).await
        } else {
            state
                .invoke_tool(req.node_id.as_deref(), tool, &args, None)
                .await
        }
    } else {
        state
            .invoke_tool(req.node_id.as_deref(), tool, &args, None)
            .await
    };
    if res.get("ok").and_then(Value::as_bool) == Some(true) {
        if res.get("clearCard").and_then(Value::as_bool) == Some(true) {
            spawn_display_forward(&state, "display_clear_card", json!({}));
        } else if let Some(card) = state.ui.build_tool_card(tool, &res) {
            spawn_display_forward(&state, "display_show_card", card);
        }
    }
    (StatusCode::OK, Json(res)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[tokio::test]
    async fn router_auth_middleware_separates_public_and_protected_routes() {
        let dir = std::env::temp_dir().join(format!("mayphus-auth-mw-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(crate::store::NodeStore::open(&dir).expect("store"));
        let mut cfg = crate::config::NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        cfg.admin_token = "secret-tok".into();

        let state = AppState::new(cfg, store);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind router");
        let addr = listener.local_addr().expect("addr");
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, build_router(state)).await;
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // Public routes allow anonymous access.
        for path in ["/health", "/api/nodes", "/api/auth/status"] {
            let resp = client.get(format!("{base}{path}")).send().await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK, "public {path}");
        }

        // Protected routes reject anonymous requests and accept valid Bearer tokens.
        for path in ["/api/config", "/mesh/ws"] {
            let unauth = client.get(format!("{base}{path}")).send().await.unwrap();
            assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED, "unauth {path}");
        }
        let unauth_reset = client
            .post(format!("{base}/api/context/reset"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth_reset.status(), StatusCode::UNAUTHORIZED);

        for path in ["/api/config"] {
            let auth = client
                .get(format!("{base}{path}"))
                .bearer_auth("secret-tok")
                .send()
                .await
                .unwrap();
            assert_eq!(auth.status(), StatusCode::OK, "auth {path}");
        }
        let auth_reset = client
            .post(format!("{base}/api/context/reset"))
            .bearer_auth("secret-tok")
            .send()
            .await
            .unwrap();
        assert_eq!(auth_reset.status(), StatusCode::OK);

        // Phone call diagnostics endpoint enforces auth and updates /health.
        let unauth_call = client
            .post(format!("{base}/api/diagnostics/phone-call"))
            .json(&json!({ "active": true }))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth_call.status(), StatusCode::UNAUTHORIZED);

        let call_on = client
            .post(format!("{base}/api/diagnostics/phone-call"))
            .bearer_auth("secret-tok")
            .json(&json!({ "active": true }))
            .send()
            .await
            .unwrap();
        assert_eq!(call_on.status(), StatusCode::OK);
        let health_on: Value = client
            .get(format!("{base}/health"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(health_on.get("phoneCallActive").and_then(Value::as_bool), Some(true));

        let call_off = client
            .post(format!("{base}/api/diagnostics/phone-call"))
            .bearer_auth("secret-tok")
            .json(&json!({ "active": false }))
            .send()
            .await
            .unwrap();
        assert_eq!(call_off.status(), StatusCode::OK);
        let health_off: Value = client
            .get(format!("{base}/health"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(health_off.get("phoneCallActive").and_then(Value::as_bool), Some(false));

        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
