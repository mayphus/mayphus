use crate::audio::{cached_tts_wav, play_tts_locally_with_client, stop_local_audio};
use crate::config::tz_offset_secs;
use crate::mesh::{
    broadcast_and_sync, broadcast_state_updated, handle_mesh_ws, sync_profile_to_peers, SyncKind,
};
use crate::node::{
    check_node_gate, constant_time_eq, extract_bearer, is_authorized, now_unix_ms, reload_profile,
    spawn_display_forward, unauthorized_response, AppState,
};
use crate::profile::{save_profile_patch, ProfilePatch};
use crate::store::{MemoryRecord, MessageSyncRecord};
use crate::voice::handle_voice_ws;
use axum::{
    extract::{Path, Query, Request, State},
    http::{header, HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
pub struct TtsRequest {
    pub text: String,
    pub voice: Option<String>,
}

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
pub struct TimerCreateRequest {
    #[serde(default = "default_timer_kind")]
    pub kind: String,
    #[serde(default)]
    pub label: String,
    pub at: Option<String>,
    pub in_seconds: Option<u64>,
    pub in_minutes: Option<f64>,
}

fn default_timer_kind() -> String {
    "timer".into()
}

#[derive(Deserialize)]
pub struct TimerCancelRequest {
    #[serde(default)]
    pub query: String,
}

#[derive(Deserialize)]
pub struct TimerSnoozeRequest {
    #[serde(default)]
    pub query: String,
    #[serde(default = "default_snooze_minutes")]
    pub minutes: u64,
}

fn default_snooze_minutes() -> u64 {
    5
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
pub struct TimerListQuery {
    pub all: Option<u8>,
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
pub struct EnrollRequest {
    #[serde(rename = "nodeId")]
    pub node_id: String,
    pub name: Option<String>,
    #[serde(rename = "deviceKind")]
    pub device_kind: Option<String>,
}

#[derive(Deserialize)]
pub struct BusPublishRequest {
    pub kind: String,
    pub sender: Option<String>,
    pub payload: Value,
}

#[derive(Deserialize)]
pub struct SpeakRequest {
    pub text: String,
    pub voice: Option<String>,
    #[serde(default)]
    pub urgency: Option<String>,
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
    let public = Router::new()
        .route("/", get(crate::web_ui::handle_index))
        .route("/health", get(handle_health))
        .route("/api/nodes", get(handle_nodes))
        .route("/api/auth/status", get(handle_auth_status))
        // SSE authenticates via Bearer header or `?token=` query parameter for browser EventSource.
        .route("/api/display/events", get(crate::web_ui::handle_display_events));

    let protected = Router::new()
        .route("/api/display/card", post(crate::web_ui::handle_display_push))
        .route("/api/display/clear", post(crate::web_ui::handle_display_clear))
        .route(
            "/api/config",
            get(crate::web_ui::handle_config_get).post(crate::web_ui::handle_config_save),
        )
        .route(
            "/api/mcp/config",
            get(crate::web_ui::handle_mcp_config_get).post(crate::web_ui::handle_mcp_config_save),
        )
        .route("/api/auth/enroll", post(handle_enroll))
        .route("/api/profile", get(handle_profile_get).post(handle_profile_save))
        .route("/api/agent", post(handle_agent))
        .route("/api/context/reset", post(handle_context_reset))
        .route(
            "/api/memory",
            get(handle_memory_read)
                .post(handle_memory_write)
                .delete(handle_memory_forget),
        )
        .route("/api/memory/forget", post(handle_memory_forget))
        .route("/api/memory/consolidate", post(handle_memory_consolidate))
        .route("/api/timers", get(handle_timers_list).post(handle_timers_create))
        .route("/api/timers/cancel", post(handle_timers_cancel))
        .route("/api/timers/snooze", post(handle_timers_snooze))
        .route("/api/sync/{kind}", post(handle_sync))
        .route("/api/bus/publish", post(handle_bus_publish))
        .route("/api/bus/tail", get(handle_bus_tail))
        .route("/api/voice/tts", post(handle_tts))
        .route("/speak", post(handle_local_speak))
        .route("/audio/stop", post(handle_audio_stop))
        .route("/api/a2ui/action", post(handle_a2ui_action))
        .route("/api/tools/call", post(handle_tool_call))
        .route("/mesh/ws", get(handle_mesh_ws))
        .route("/voice/stream", get(handle_voice_ws))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth));

    public.merge(protected).with_state(state)
}

async fn handle_health(State(state): State<AppState>) -> Json<Value> {
    let peer_count = state.peers.read().await.len();
    let profile_rev = state.profile.read().await.rev();
    let diag = state.diagnostics.read().await.clone();
    let memories_count = state.store.count_memories().unwrap_or(0);
    let mcp_tools_count = state
        .local_tools
        .iter()
        .filter(|t| {
            t.get("name")
                .and_then(|v| v.as_str())
                .is_some_and(|n| n.starts_with("mcp_"))
        })
        .count();
    Json(json!({
        "ok": true,
        "engine": "mayphus",
        "profile": crate::profile::BUILD_PROFILE,
        "profileRev": profile_rev,
        "nodeId": state.config.node_id,
        "features": state.config.features,
        "voice": state.config.voice,
        "playbackSpeed": state.config.playback_speed,
        "volume": state.config.volume,
        "peers": peer_count,
        "activeVoiceSessions": diag.active_voice_sessions,
        "phoneCallActive": diag.phone_call_active,
        "memoriesCount": memories_count,
        "mcpTools": mcp_tools_count,
    }))
}

async fn handle_profile_get(State(state): State<AppState>) -> impl IntoResponse {
    let profile = state.profile.read().await.clone();
    let patch: Value = std::fs::read_to_string(crate::profile::profile_path(&state.config.data_dir))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}));
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "buildProfile": crate::profile::BUILD_PROFILE,
            "rev": profile.rev(),
            "profile": profile,
            "patch": patch,
        })),
    )
        .into_response()
}

async fn handle_profile_save(
    State(state): State<AppState>,
    Json(patch): Json<ProfilePatch>,
) -> impl IntoResponse {
    match save_profile_patch(&state.config.data_dir, &patch) {
        Ok(updated) => {
            let rev = reload_profile(&state).await;
            let st_bg = state.clone();
            let rev_bg = rev.clone();
            tokio::spawn(async move {
                sync_profile_to_peers(&st_bg, &rev_bg).await;
            });
            (
                StatusCode::OK,
                Json(json!({ "ok": true, "rev": rev, "profile": updated })),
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

async fn handle_timers_list(
    State(state): State<AppState>,
    Query(query): Query<TimerListQuery>,
) -> impl IntoResponse {
    let include_finished = query.all.unwrap_or(0) != 0;
    match state.store.list_timers(include_finished) {
        Ok(timers) => (StatusCode::OK, Json(json!({ "ok": true, "timers": timers }))).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

async fn handle_timers_create(
    State(state): State<AppState>,
    Json(req): Json<TimerCreateRequest>,
) -> impl IntoResponse {
    let now = now_unix_ms();
    let (fire_at_ms, duration_ms) = match crate::timers::parse_timer_schedule(
        &req.kind,
        req.at.as_deref(),
        req.in_seconds,
        req.in_minutes,
        now,
        tz_offset_secs(),
    ) {
        Ok(v) => v,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": err })),
            )
                .into_response();
        }
    };
    match state
        .store
        .create_timer(&req.kind, &req.label, fire_at_ms, duration_ms, &state.config.node_id)
    {
        Ok(timer) => {
            let st_bg = state.clone();
            tokio::spawn(async move {
                broadcast_and_sync(st_bg, SyncKind::Timers).await;
            });
            (StatusCode::OK, Json(json!({ "ok": true, "timer": timer }))).into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

async fn handle_timers_cancel(
    State(state): State<AppState>,
    Json(req): Json<TimerCancelRequest>,
) -> impl IntoResponse {
    match state.store.cancel_timers(&req.query) {
        Ok(cancelled) => {
            if !cancelled.is_empty() {
                let st_bg = state.clone();
                tokio::spawn(async move {
                    broadcast_and_sync(st_bg, SyncKind::Timers).await;
                });
            }
            (
                StatusCode::OK,
                Json(json!({ "ok": true, "cancelled": cancelled, "count": cancelled.len() })),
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

async fn handle_timers_snooze(
    State(state): State<AppState>,
    Json(req): Json<TimerSnoozeRequest>,
) -> impl IntoResponse {
    match state.store.snooze_timer(&req.query, req.minutes) {
        Ok(Some(timer)) => {
            let st_bg = state.clone();
            tokio::spawn(async move {
                broadcast_and_sync(st_bg, SyncKind::Timers).await;
            });
            (StatusCode::OK, Json(json!({ "ok": true, "timer": timer }))).into_response()
        }
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "no matching timer to snooze" })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

async fn handle_nodes(State(state): State<AppState>) -> Json<Value> {
    let peers: Vec<Value> = state.peers.read().await.values().cloned().collect();
    let profile_rev = state.profile.read().await.rev();
    let diag = state.diagnostics.read().await.clone();
    Json(json!({
        "ok": true,
        "self": {
            "nodeId": state.config.node_id,
            "features": state.config.features,
            "engine": "mayphus",
            "profileRev": profile_rev,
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

#[derive(Deserialize)]
pub struct A2uiActionRequest {
    pub name: String,
    #[serde(default)]
    pub context: Value,
}

async fn handle_a2ui_action(
    State(state): State<AppState>,
    Json(req): Json<A2uiActionRequest>,
) -> impl IntoResponse {
    let res = crate::a2ui::execute_a2ui_action(&state, &req.name, &req.context).await;
    if res.get("clearCard").and_then(|v| v.as_bool()) == Some(true) {
        spawn_display_forward(&state, "display_clear_card", json!({}));
    } else if let Some(card) = res.get("card").cloned() {
        spawn_display_forward(&state, "display_show_card", card);
    }
    let status = if res.get("ok").and_then(|v| v.as_bool()) == Some(true) {
        StatusCode::OK
    } else {
        StatusCode::BAD_REQUEST
    };
    (status, Json(res)).into_response()
}

async fn handle_bus_publish(
    State(state): State<AppState>,
    Json(req): Json<BusPublishRequest>,
) -> impl IntoResponse {
    let sender = req.sender.as_deref().unwrap_or(&state.config.node_id);
    let payload_str = req.payload.to_string();
    match state.store.publish_bus(&req.kind, sender, &payload_str) {
        Ok(id) => {
            let call_active = if req.kind == "phone_call" {
                match req.payload.get("value") {
                    Some(Value::String(s)) => s.eq_ignore_ascii_case("active"),
                    Some(Value::Bool(b)) => *b,
                    _ => false,
                }
            } else if let Some(pc) = req.payload.get("phone_call") {
                match pc {
                    Value::String(s) => s.eq_ignore_ascii_case("active"),
                    Value::Bool(b) => *b,
                    _ => false,
                }
            } else {
                false
            };
            if req.kind == "phone_call" || req.payload.get("phone_call").is_some() {
                state.diagnostics.write().await.phone_call_active = call_active;
                if call_active {
                    let state_bg = state.clone();
                    tokio::spawn(async move {
                        let _ = state_bg
                            .invoke_tool(None, "media_control", &json!({ "action": "pause" }), None)
                            .await;
                    });
                }
            }
            (StatusCode::OK, Json(json!({ "ok": true, "id": id }))).into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

async fn handle_bus_tail(State(state): State<AppState>) -> impl IntoResponse {
    let frames = state.store.tail_bus(40).unwrap_or_default();
    (StatusCode::OK, Json(json!({ "ok": true, "frames": frames }))).into_response()
}

async fn handle_local_speak(
    State(state): State<AppState>,
    Json(req): Json<SpeakRequest>,
) -> impl IntoResponse {
    let urgency = req.urgency.as_deref().unwrap_or("normal");
    let gate = check_node_gate(&state, "speaker", urgency).await;
    if !gate.allowed {
        if gate.redirect.as_deref() == Some("ui_mosaic") {
            spawn_display_forward(
                &state,
                "display_show_card",
                crate::a2ui::build_notice_surface("notice", "", &req.text, "", "#4E8FD9", 15),
            );
        }
        return (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "gated": true,
                "reason": gate.reason,
                "redirect": gate.redirect,
            })),
        )
            .into_response();
    }
    match play_tts_locally_with_client(&state.http, &state.config, &req.text, req.voice.as_deref())
        .await
    {
        Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

async fn handle_audio_stop() -> impl IntoResponse {
    stop_local_audio().await;
    (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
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
            out["a2uiCard"] = card;
        }
        return (StatusCode::OK, Json(out)).into_response();
    }
    if tool == "memory_write" {
        if !state.profile.read().await.tool_allowed("memory_write") {
            return (
                StatusCode::OK,
                Json(json!({ "ok": false, "error": "tool 'memory_write' is disabled by active policy" })),
            )
                .into_response();
        }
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
    let res = state
        .invoke_tool(req.node_id.as_deref(), tool, &args, None)
        .await;
    (StatusCode::OK, Json(res)).into_response()
}

async fn handle_tts(
    State(state): State<AppState>,
    Json(req): Json<TtsRequest>,
) -> impl IntoResponse {
    match cached_tts_wav(&state.http, &state.config, &req.text, req.voice.as_deref()).await {
        Ok((wav, hit)) => {
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, "audio/wav".parse().unwrap());
            headers.insert("x-mayphus-tts-provider", "gemini".parse().unwrap());
            headers.insert(
                "x-mayphus-tts-cache",
                if hit { "hit" } else { "miss" }.parse().unwrap(),
            );
            (StatusCode::OK, headers, wav).into_response()
        }
        Err(err) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Arc;
    use tokio::sync::{broadcast, RwLock};

    #[tokio::test]
    async fn router_auth_middleware_separates_public_protected_and_sse_routes() {
        let dir = std::env::temp_dir().join(format!("mayphus-auth-mw-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(crate::store::NodeStore::open(&dir).expect("store"));
        let mut cfg = crate::config::NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        cfg.admin_token = "secret-tok".into();

        let state = AppState {
            config: cfg,
            store,
            profile: Arc::new(RwLock::new(crate::profile::AgentProfile::default())),
            http: reqwest::Client::new(),
            peers: Arc::new(RwLock::new(HashMap::new())),
            peer_senders: Arc::new(RwLock::new(HashMap::new())),
            pending_calls: Arc::new(RwLock::new(HashMap::new())),
            diagnostics: Arc::new(RwLock::new(crate::node::NodeDiagnostics::default())),
            local_tools: Arc::new(vec![]),
            tool_executor: None,
            display_tx: broadcast::channel(8).0,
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
        for path in ["/api/profile", "/api/config", "/mesh/ws"] {
            let unauth = client.get(format!("{base}{path}")).send().await.unwrap();
            assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED, "unauth {path}");
        }
        let unauth_reset = client
            .post(format!("{base}/api/context/reset"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth_reset.status(), StatusCode::UNAUTHORIZED);

        for path in ["/api/profile", "/api/config"] {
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

        // SSE route rejects unauthenticated access and accepts `?token=`.
        let sse_unauth = client
            .get(format!("{base}/api/display/events"))
            .send()
            .await
            .unwrap();
        assert_eq!(sse_unauth.status(), StatusCode::UNAUTHORIZED);

        let sse_auth = client
            .get(format!("{base}/api/display/events?token=secret-tok"))
            .send()
            .await
            .unwrap();
        assert_eq!(sse_auth.status(), StatusCode::OK);
        drop(sse_auth);

        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
