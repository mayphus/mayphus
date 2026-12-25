mod config;

use crate::mesh::{broadcast_and_sync, broadcast_state_updated, handle_mesh_ws, SyncKind};
use crate::node::{
    constant_time_eq, extract_bearer, is_authorized, spawn_display_forward,
    unauthorized_response, AppState,
};
use crate::store::{MemoryRecord, MessageSyncRecord};
use axum::{
    extract::{Path, Query, Request, State},
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
pub struct MemoryWriteRequest {
    pub note: String,
    #[serde(default)]
    pub tier: Option<String>,
}

#[derive(Deserialize)]
pub struct MemoryConsolidateRequest {
    #[serde(default)]
    pub apply: bool,
}

#[derive(Deserialize)]
pub struct MemoryForgetRequest {
    pub query: String,
}

#[derive(Deserialize)]
pub struct MemoryQuery {
    pub since: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimerSyncRequest {
    #[serde(default)]
    pub since_ms: i64,
    #[serde(default)]
    pub records: Vec<crate::store::TimerRecord>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemorySyncRequest {
    #[serde(default)]
    pub records: Vec<MemoryRecord>,
    #[serde(default)]
    pub since_ms: i64,
}

fn default_general_thread() -> String {
    "general".into()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageSyncRequest {
    #[serde(default)]
    pub records: Vec<MessageSyncRecord>,
    #[serde(default = "default_general_thread")]
    pub thread_id: String,
    #[serde(default)]
    pub max_age_ms: i64,
    #[serde(default)]
    pub limit: usize,
}

#[derive(Deserialize)]
pub struct AgentRequest {
    pub task: String,
}

#[derive(Deserialize)]
pub struct PersonaUpdateRequest {
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub params: Option<std::collections::BTreeMap<String, Value>>,
    #[serde(default)]
    pub reset: bool,
}

#[derive(Deserialize)]
pub struct PhoneCallStateRequest {
    pub active: bool,
}

#[derive(Deserialize)]
pub struct EnrollRequest {
    #[serde(rename = "nodeId")]
    pub node_id: String,
    pub name: Option<String>,
    #[serde(rename = "deviceKind")]
    pub device_kind: Option<String>,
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

async fn require_auth(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    if !is_authorized(&state, req.headers()) {
        return unauthorized_response();
    }
    next.run(req).await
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
        .route("/api/auth/status", get(handle_auth_status))
        .merge(state.ui.public_routes());
    for extra in extra_public {
        public = public.merge(extra);
    }

    let mut protected = Router::new()
        .route(
            "/api/config",
            get(config::handle_config_get).post(config::handle_config_save),
        )
        .route("/api/auth/enroll", post(handle_enroll))
        .route("/api/agent", post(handle_agent))
        .route(
            "/api/persona",
            get(handle_persona_get).post(handle_persona_set),
        )
        .route("/api/diagnostics/phone-call", post(handle_phone_call_state))
        .route("/api/context/reset", post(handle_context_reset))
        .route(
            "/api/memory",
            get(handle_memory_read)
                .post(handle_memory_write)
                .delete(handle_memory_forget),
        )
        .route("/api/memory/forget", post(handle_memory_forget))
        .route("/api/memory/consolidate", post(handle_memory_consolidate))
        .route("/api/sync/{kind}", post(handle_sync))
        .route("/api/tools/call", post(handle_tool_call))
        .route("/mesh/ws", get(handle_mesh_ws))
        .merge(state.ui.protected_routes());
    for skill in &state.skills {
        protected = protected.merge(skill.routes());
    }
    for extra in extra_protected {
        protected = protected.merge(extra);
    }
    let protected = protected.route_layer(middleware::from_fn_with_state(state.clone(), require_auth));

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

async fn handle_persona_get(State(state): State<AppState>) -> Json<Value> {
    let catalog = state.persona_catalog();
    let (spec, active) = state.active_persona();
    let voice = crate::persona::effective_voice(
        &spec,
        state.config.uses_qwen_voice(),
        &state.config.voice,
    );
    let eff_params = crate::persona::effective_params(&spec, &active);
    let personas: Vec<Value> = catalog
        .iter()
        .map(|p| {
            json!({
                "id": p.id,
                "name": p.name,
                "aliases": p.aliases,
                "accent": p.accent,
                "voice": crate::persona::effective_voice(
                    p,
                    state.config.uses_qwen_voice(),
                    &state.config.voice,
                ),
                "defaultParams": p.default_params,
            })
        })
        .collect();
    Json(json!({
        "ok": true,
        "active": {
            "id": spec.id,
            "name": spec.name,
            "voice": voice,
            "accent": spec.accent,
            "params": eff_params,
            "updatedAtMs": active.updated_at_ms,
        },
        "personas": personas,
    }))
}

async fn handle_persona_set(
    State(state): State<AppState>,
    Json(req): Json<PersonaUpdateRequest>,
) -> Response {
    let role = req.role.as_deref().or(req.id.as_deref());
    let mut param_map = std::collections::BTreeMap::new();
    if let Some(map) = req.params {
        for (k, v) in map {
            let val_str = match v {
                Value::String(s) => s,
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => b.to_string(),
                _ => continue,
            };
            param_map.insert(k, val_str);
        }
    }
    let patch_opt = if param_map.is_empty() {
        None
    } else {
        Some(&param_map)
    };
    match state.apply_persona_update(role, patch_opt, req.reset).await {
        Ok((spec, active, changed)) => {
            let voice = crate::persona::effective_voice(
                &spec,
                state.config.uses_qwen_voice(),
                &state.config.voice,
            );
            let eff_params = crate::persona::effective_params(&spec, &active);
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "changed": changed,
                    "active": {
                        "id": spec.id,
                        "name": spec.name,
                        "voice": voice,
                        "accent": spec.accent,
                        "params": eff_params,
                        "updatedAtMs": active.updated_at_ms,
                    },
                    "greeting": spec.greeting,
                })),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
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
        if let Some(ref card) = res.a2ui_card {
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

async fn handle_memory_read(
    State(state): State<AppState>,
    Query(query): Query<MemoryQuery>,
) -> impl IntoResponse {
    let since_ms = query.since.unwrap_or(0);
    let records = state.store.list_memory_records(since_ms, 500).unwrap_or_default();
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "content": state.store.read_memory(),
            "records": records
        })),
    )
        .into_response()
}

async fn handle_memory_write(
    State(state): State<AppState>,
    Json(req): Json<MemoryWriteRequest>,
) -> impl IntoResponse {
    let add_res = state.store.append_message("memory", "system", &req.note).and_then(|_| {
        if let Some(ref tier) = req.tier {
            state.store.add_memory_tiered(&req.note, "api", tier)
        } else {
            state.store.add_memory(&req.note, "api")
        }
    });
    match add_res {
        Ok(inserted) => {
            if inserted {
                let st_bg = state.clone();
                tokio::spawn(async move {
                    broadcast_and_sync(st_bg, SyncKind::Memories).await;
                });
            }
            (StatusCode::OK, Json(json!({ "ok": true, "inserted": inserted }))).into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

async fn handle_memory_consolidate(
    State(state): State<AppState>,
    body: Option<Json<MemoryConsolidateRequest>>,
) -> impl IntoResponse {
    let apply = body.map(|b| b.apply).unwrap_or(false);
    let records = match state.store.list_memory_records(0, 200) {
        Ok(r) => r,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": err })),
            )
                .into_response();
        }
    };
    let known_context = state.known_context().await;
    let llm = state.config.text_llm_config();
    if !llm.is_configured() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "no LLM API key configured for memory consolidation" })),
        )
            .into_response();
    }
    let actions = match crate::llm::propose_memory_consolidation(
        &state.http,
        llm,
        &records,
        &known_context,
    )
    .await
    {
        Ok(a) => a,
        Err(err) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "error": err })),
            )
                .into_response();
        }
    };
    let report = if apply && !actions.is_empty() {
        match crate::llm::apply_consolidation_actions(&state.store, &actions) {
            Ok(r) => {
                let st_bg = state.clone();
                tokio::spawn(async move {
                    broadcast_and_sync(st_bg, SyncKind::Memories).await;
                });
                Some(r)
            }
            Err(err) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "ok": false, "error": err })),
                )
                    .into_response();
            }
        }
    } else {
        None
    };
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "applied": apply,
            "actions": actions,
            "report": report
        })),
    )
        .into_response()
}

async fn handle_memory_forget(
    State(state): State<AppState>,
    Json(req): Json<MemoryForgetRequest>,
) -> impl IntoResponse {
    match state.store.forget_memory(&req.query) {
        Ok(forgotten) => {
            if !forgotten.is_empty() {
                let st_bg = state.clone();
                tokio::spawn(async move {
                    broadcast_and_sync(st_bg, SyncKind::Memories).await;
                });
            }
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "forgotten": forgotten,
                    "count": forgotten.len()
                })),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

async fn handle_sync(
    State(state): State<AppState>,
    Path(kind_str): Path<String>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let Ok(kind) = kind_str.parse::<SyncKind>() else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": format!("unknown sync kind: {kind_str}") })),
        )
            .into_response();
    };
    match kind {
        SyncKind::Memories => {
            let Ok(req) = serde_json::from_value::<MemorySyncRequest>(body) else {
                return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "invalid memories sync payload" }))).into_response();
            };
            match state.store.merge_memories(&req.records) {
                Ok(merged) => {
                    if merged > 0 {
                        let st_bg = state.clone();
                        tokio::spawn(async move {
                            broadcast_state_updated(&st_bg, SyncKind::Memories).await;
                        });
                    }
                    let records = state
                        .store
                        .list_memory_records_for_sync(req.since_ms, 500)
                        .unwrap_or_default();
                    (StatusCode::OK, Json(json!({ "ok": true, "merged": merged, "records": records }))).into_response()
                }
                Err(err) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": err }))).into_response(),
            }
        }
        SyncKind::Timers => {
            let Ok(req) = serde_json::from_value::<TimerSyncRequest>(body) else {
                return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "invalid timers sync payload" }))).into_response();
            };
            match state.store.merge_timers(&req.records) {
                Ok(merged) => {
                    if merged > 0 {
                        let st_bg = state.clone();
                        tokio::spawn(async move {
                            broadcast_state_updated(&st_bg, SyncKind::Timers).await;
                        });
                    }
                    let records = state
                        .store
                        .list_timers_for_sync(req.since_ms, 500)
                        .unwrap_or_default();
                    (StatusCode::OK, Json(json!({ "ok": true, "merged": merged, "records": records }))).into_response()
                }
                Err(err) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": err }))).into_response(),
            }
        }
        SyncKind::Messages => {
            let Ok(req) = serde_json::from_value::<MessageSyncRequest>(body) else {
                return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "invalid messages sync payload" }))).into_response();
            };
            match state.store.merge_messages(&req.records) {
                Ok(merged) => {
                    if merged > 0 {
                        let st_bg = state.clone();
                        tokio::spawn(async move {
                            broadcast_state_updated(&st_bg, SyncKind::Messages).await;
                        });
                    }
                    let thread_id = if req.thread_id.trim().is_empty() {
                        "general"
                    } else {
                        req.thread_id.trim()
                    };
                    let max_age_ms = if req.max_age_ms <= 0 {
                        4 * 3_600_000
                    } else {
                        req.max_age_ms.clamp(60_000, 24 * 3_600_000)
                    };
                    let limit = if req.limit == 0 {
                        20
                    } else {
                        req.limit.clamp(1, 50)
                    };
                    let records = state
                        .store
                        .list_recent_message_records(thread_id, max_age_ms, limit)
                        .unwrap_or_default();
                    (StatusCode::OK, Json(json!({ "ok": true, "merged": merged, "records": records }))).into_response()
                }
                Err(err) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": err }))).into_response(),
            }
        }
    }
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

async fn handle_enroll(
    State(state): State<AppState>,
    Json(req): Json<EnrollRequest>,
) -> impl IntoResponse {
    let name = req.name.as_deref().unwrap_or(&req.node_id);
    let kind = req.device_kind.as_deref().unwrap_or("device");
    match state.store.enroll_device(&req.node_id, name, kind) {
        Ok(token) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "token": token,
                "device": { "id": req.node_id, "name": name, "deviceKind": kind }
            })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

async fn handle_auth_status(State(state): State<AppState>, headers: HeaderMap) -> Json<Value> {
    let token = extract_bearer(&headers);
    if !state.config.admin_token.is_empty() {
        if let Some(tok) = token {
            if constant_time_eq(tok, &state.config.admin_token) {
                return Json(json!({
                    "authenticated": true,
                    "role": "admin",
                    "deviceId": Value::Null,
                }));
            }
        }
    }
    let device_id = token.and_then(|tok| state.store.verify_token(tok));
    Json(json!({
        "authenticated": device_id.is_some(),
        "role": if device_id.is_some() { "device" } else { "public" },
        "deviceId": device_id,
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
        if let Some(card) = res.a2ui_card {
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
        if let Some(skill) = state.skills.iter().find(|s| s.handles(tool)) {
            skill.execute(&state, tool, &args).await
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
        if let Some(card) = state.ui.build_tool_card(tool, &res) {
            spawn_display_forward(&state, "display_show_card", card);
        }
    }
    (StatusCode::OK, Json(res)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Arc;
    use tokio::sync::RwLock;

    #[tokio::test]
    async fn router_auth_middleware_separates_public_and_protected_routes() {
        let dir = std::env::temp_dir().join(format!("mayphus-auth-mw-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(crate::store::NodeStore::open(&dir).expect("store"));
        let mut cfg = crate::config::NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        cfg.admin_token = "secret-tok".into();

        let state = AppState {
            config: cfg,
            store,
            http: reqwest::Client::new(),
            peers: Arc::new(RwLock::new(HashMap::new())),
            peer_senders: Arc::new(RwLock::new(HashMap::new())),
            pending_calls: Arc::new(RwLock::new(HashMap::new())),
            diagnostics: Arc::new(RwLock::new(crate::node::NodeDiagnostics::default())),
            local_tools: Arc::new(std::sync::RwLock::new(vec![])),
            tool_executor: None,
            display: crate::node::DisplayHandle::new(),
            ui: Arc::new(crate::node::NoopUiHooks),
            skills: vec![],
            shutdown_rx: tokio::sync::watch::channel(false).1,
        };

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
