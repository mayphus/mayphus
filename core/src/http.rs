use crate::audio::{
    cached_tts_wav, list_media_library, load_media_progress, mpv_control, mpv_status,
    play_media_target, play_next_media, play_tts_locally_with_client, stop_local_audio,
    stop_local_media,
};
use crate::config::tz_offset_secs;
use crate::devices::{ha_call_service, ha_get_states};
use crate::mesh::{
    broadcast_and_sync_memories, broadcast_and_sync_timers, broadcast_brain_updated,
    broadcast_memory_updated, broadcast_messages_updated, broadcast_timers_updated,
    handle_mesh_ws,
};
use crate::node::{
    check_node_gate, constant_time_eq, extract_bearer, is_authorized, now_unix_ms, reload_brain,
    scm_ctx, unauthorized_response, AppState,
};
use crate::rsi::{evaluate_scm_candidate, rollback_last_evolution, run_reflection_cycle};
use crate::scm::{
    eval_scm_block_with_prog, eval_scm_string_with_prog, save_mayphus_scm, scm_rev_hash, Sexp, Val,
};
use crate::store::{EpisodeRecord, MemoryRecord, MessageSyncRecord};
use crate::voice::{handle_voice_ws, spawn_display_forward};
use axum::{
    extract::{Query, State},
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};
use tracing::warn;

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
#[serde(rename_all = "camelCase")]
pub struct EpisodeSyncRequest {
    #[serde(default)]
    pub records: Vec<EpisodeRecord>,
    #[serde(default)]
    pub since_ms: i64,
    #[serde(default)]
    pub pull: bool,
    #[serde(default)]
    pub limit: usize,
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
pub struct HaServiceRequest {
    pub domain: String,
    pub service: String,
    #[serde(rename = "entityId")]
    pub entity_id: Option<String>,
    pub data: Option<Value>,
}

#[derive(Deserialize)]
pub struct ScmWriteRequest {
    pub content: String,
}

#[derive(Deserialize)]
pub struct RsiEvalRequest {
    pub proposal: String,
}

#[derive(Deserialize)]
pub struct ScmEvalRequest {
    pub code: String,
}

#[derive(Deserialize)]
pub struct SpeakRequest {
    pub text: String,
    pub voice: Option<String>,
    #[serde(default)]
    pub urgency: Option<String>,
}

#[derive(Deserialize)]
pub struct MediaPlayRequest {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub query: String,
}

#[derive(Deserialize)]
pub struct MediaControlRequest {
    pub action: String,
}

pub fn build_router(state: AppState) -> Router {
    let router = Router::new()
        .route("/", get(crate::web_ui::handle_index))
        .route("/health", get(handle_health))
        .route("/api/display/events", get(crate::web_ui::handle_display_events))
        .route("/api/display/card", post(crate::web_ui::handle_display_push))
        .route(
            "/api/config",
            get(crate::web_ui::handle_config_get).post(crate::web_ui::handle_config_save),
        )
        .route(
            "/api/mcp/config",
            get(crate::web_ui::handle_mcp_config_get).post(crate::web_ui::handle_mcp_config_save),
        )
        .route("/api/auth/enroll", post(handle_enroll))
        .route("/api/auth/status", get(handle_auth_status))
        .route("/api/rules", get(handle_rules))
        .route("/api/scm", get(handle_scm_read).post(handle_scm_write))
        .route("/api/scm/eval", post(handle_scm_eval))
        .route("/api/rsi/status", get(handle_rsi_status))
        .route("/api/rsi/eval", post(handle_rsi_eval))
        .route("/api/rsi/reflect", post(handle_rsi_reflect))
        .route("/api/rsi/rollback", post(handle_rsi_rollback))
        .route(
            "/api/memory",
            get(handle_memory_read)
                .post(handle_memory_write)
                .delete(handle_memory_forget),
        )
        .route("/api/memory/forget", post(handle_memory_forget))
        .route("/api/memory/consolidate", post(handle_memory_consolidate))
        .route("/api/memory/sync", post(handle_memory_sync))
        .route("/api/timers", get(handle_timers_list).post(handle_timers_create))
        .route("/api/timers/cancel", post(handle_timers_cancel))
        .route("/api/timers/snooze", post(handle_timers_snooze))
        .route("/api/timers/sync", post(handle_timers_sync))
        .route("/api/messages/sync", post(handle_messages_sync))
        .route("/api/episodes/sync", post(handle_episodes_sync))
        .route("/api/nodes", get(handle_nodes))
        .route("/api/bus/publish", post(handle_bus_publish))
        .route("/api/bus/tail", get(handle_bus_tail))
        .route("/api/ha/states", get(handle_ha_states))
        .route("/api/ha/service", post(handle_ha_service))
        .route("/api/voice/tts", post(handle_tts))
        .route("/speak", post(handle_local_speak))
        .route("/audio/stop", post(handle_audio_stop))
        .route("/media/play", post(handle_media_play))
        .route("/media/stop", post(handle_media_stop))
        .route("/media/control", post(handle_media_control))
        .route("/media/status", get(handle_media_status))
        .route("/media/library", get(handle_media_library))
        .route("/media/next", post(handle_media_next))
        .route("/media/progress", get(handle_media_progress))
        .route("/api/a2ui/action", post(handle_a2ui_action))
        .route("/mesh/ws", get(handle_mesh_ws))
        .route("/ws", get(handle_mesh_ws))
        .route("/voice/stream", get(handle_voice_ws));

    #[cfg(feature = "jobs")]
    let router = router
        .route("/api/jobs", get(handle_jobs_list).post(handle_jobs_enqueue))
        .route("/api/decisions", get(handle_decisions_list))
        .route("/api/decisions/{id}", post(handle_decision_resolve));

    router.with_state(state)
}

#[cfg(feature = "jobs")]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnqueueJobRequest {
    pub title: String,
    #[serde(default = "default_job_kind")]
    pub kind: String,
    #[serde(default)]
    pub payload: Value,
    #[serde(default = "default_max_attempts")]
    pub max_attempts: u32,
}

#[cfg(feature = "jobs")]
fn default_job_kind() -> String {
    "task".into()
}

#[cfg(feature = "jobs")]
fn default_max_attempts() -> u32 {
    3
}

#[cfg(feature = "jobs")]
#[derive(Deserialize)]
pub struct ResolveDecisionRequest {
    pub approved: bool,
    #[serde(default)]
    pub answer: String,
}

#[cfg(feature = "jobs")]
async fn handle_jobs_list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> axum::response::Response {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    match state.jobs.list_jobs(50) {
        Ok(jobs) => (StatusCode::OK, Json(json!({ "ok": true, "jobs": jobs }))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e }))).into_response(),
    }
}

#[cfg(feature = "jobs")]
async fn handle_jobs_enqueue(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<EnqueueJobRequest>,
) -> axum::response::Response {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    let payload_str = req.payload.to_string();
    match state.jobs.enqueue_job(&req.title, &req.kind, &payload_str, req.max_attempts) {
        Ok(id) => (StatusCode::OK, Json(json!({ "ok": true, "id": id }))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e }))).into_response(),
    }
}

#[cfg(feature = "jobs")]
async fn handle_decisions_list(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> axum::response::Response {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    match state.jobs.list_pending_decisions(50) {
        Ok(decisions) => {
            (StatusCode::OK, Json(json!({ "ok": true, "decisions": decisions }))).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e }))).into_response(),
    }
}

#[cfg(feature = "jobs")]
async fn handle_decision_resolve(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<i64>,
    Json(req): Json<ResolveDecisionRequest>,
) -> axum::response::Response {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    match state.jobs.resolve_decision(id, req.approved, &req.answer) {
        Ok(job_id) => {
            (StatusCode::OK, Json(json!({ "ok": true, "jobId": job_id }))).into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "error": e }))).into_response(),
    }
}

async fn handle_health(State(state): State<AppState>) -> Json<Value> {
    let peer_count = state.peers.read().await.len();
    let (brain_rev, auto_rules_count, gates_count, reflexes_count) = {
        let brain = state.brain.read().await;
        (
            brain.rev.clone(),
            brain.program.auto_rules.len(),
            brain.program.gates.len(),
            brain.program.reflexes.len(),
        )
    };
    let diag = state.diagnostics.read().await.clone();
    let memories_count = state.store.count_memories().unwrap_or(0);
    let since_24h = now_unix_ms().saturating_sub(86_400_000);
    let (episodes_24h, avg_friction_24h) = state
        .store
        .recent_episode_summary(since_24h)
        .unwrap_or((0, 0.0));
    let mcp_tools_count = state
        .local_tools
        .iter()
        .filter(|t| {
            t.get("name")
                .and_then(|v| v.as_str())
                .is_some_and(|n| n.starts_with("mcp_"))
        })
        .count();
    #[cfg_attr(not(feature = "jobs"), allow(unused_mut))]
    let mut payload = json!({
        "ok": true,
        "engine": "mayphus",
        "profile": crate::scm::BUILD_PROFILE,
        "nodeId": state.config.node_id,
        "features": state.config.features,
        "voice": state.config.voice,
        "playbackSpeed": state.config.playback_speed,
        "volume": state.config.volume,
        "peers": peer_count,
        "brainRev": brain_rev,
        "haWsConnected": diag.ha_ws_connected,
        "haWsLastEventMs": diag.ha_ws_last_event_ms,
        "haWsLastError": diag.ha_ws_last_error,
        "activeVoiceSessions": diag.active_voice_sessions,
        "phoneCallActive": diag.phone_call_active,
        "autoRulesCount": auto_rules_count,
        "gatesCount": gates_count,
        "reflexesCount": reflexes_count,
        "memoriesCount": memories_count,
        "mcpTools": mcp_tools_count,
        "episodes24h": episodes_24h,
        "avgFriction24h": avg_friction_24h,
        "lastAutomationRuns": diag.last_automation_runs,
    });
    #[cfg(feature = "jobs")]
    if let Ok(pending) = state.jobs.count_pending_decisions() {
        payload["pendingDecisions"] = json!(pending);
    }
    Json(payload)
}

async fn handle_rules(State(state): State<AppState>) -> Json<Value> {
    let rules = state.brain.read().await.program.rules.clone();
    Json(json!({ "ok": true, "rules": rules }))
}

async fn handle_scm_read(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    let brain = state.brain.read().await;
    let tools: Vec<String> = brain.program.tools.iter().map(|t| t.name.clone()).collect();
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "rev": brain.rev,
            "content": brain.effective_source,
            "custom": brain.custom_source,
            "tools": tools,
            "memories": brain.program.memories,
        })),
    )
        .into_response()
}

async fn handle_scm_write(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ScmWriteRequest>,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    match save_mayphus_scm(&state.config.data_dir, &req.content) {
        Ok(path) => {
            let _ = state.store.kv_set("scm:last_synced", &req.content);
            let rev = reload_brain(&state).await;
            broadcast_brain_updated(&state, &rev).await;
            (StatusCode::OK, Json(json!({ "ok": true, "path": path, "rev": rev }))).into_response()
        }
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": err }))).into_response(),
    }
}

async fn handle_scm_eval(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ScmEvalRequest>,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    let ctx = scm_ctx(&state, state.config.allow_eval_shell);
    let prog = state.brain.read().await.program.clone();
    match eval_scm_string_with_prog(&prog, &req.code, &ctx).await {
        Ok(val) => (StatusCode::OK, Json(json!({ "ok": true, "result": val }))).into_response(),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": err }))).into_response(),
    }
}

async fn handle_rsi_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    let (rev, policy, self_evolve) = {
        let brain = state.brain.read().await;
        (
            brain.rev.clone(),
            brain.program.rsi.clone(),
            brain
                .program
                .effective_self_evolve(state.config.self_evolve),
        )
    };
    let since_24h = now_unix_ms().saturating_sub(86_400_000);
    let since_48h = now_unix_ms().saturating_sub(2 * 86_400_000);
    let (episodes_24h, avg_friction_24h) = state
        .store
        .recent_episode_summary(since_24h)
        .unwrap_or((0, 0.0));
    let friction_episodes = state
        .store
        .list_friction_episodes(since_48h, 0.20, 10)
        .unwrap_or_default();
    let rev_stats = state.store.brain_rev_stats(&rev).ok();
    let evolutions = state.store.list_evolutions(20).unwrap_or_default();
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "brainRev": rev,
            "selfEvolve": self_evolve,
            "policy": policy,
            "episodes24h": episodes_24h,
            "avgFriction24h": avg_friction_24h,
            "revStats": rev_stats,
            "frictionEpisodes": friction_episodes,
            "evolutions": evolutions,
        })),
    )
        .into_response()
}

async fn handle_rsi_eval(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RsiEvalRequest>,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    let custom = state.brain.read().await.custom_source.clone();
    let since_48h = now_unix_ms().saturating_sub(2 * 86_400_000);
    let recent_eps = state.store.list_episodes(since_48h, 100).unwrap_or_default();
    let report = evaluate_scm_candidate(&custom, &req.proposal, &recent_eps);
    (StatusCode::OK, Json(json!({ "ok": true, "eval": report }))).into_response()
}

async fn handle_rsi_reflect(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    match run_reflection_cycle(&state, true).await {
        Ok(val) => (StatusCode::OK, Json(val)).into_response(),
        Err(err) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": err }))).into_response(),
    }
}

async fn handle_rsi_rollback(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    match rollback_last_evolution(&state).await {
        Ok(val) => (StatusCode::OK, Json(val)).into_response(),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": err }))).into_response(),
    }
}

async fn handle_memory_read(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<MemoryQuery>,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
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
    headers: HeaderMap,
    Json(req): Json<MemoryWriteRequest>,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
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
                    broadcast_and_sync_memories(st_bg).await;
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
    headers: HeaderMap,
    body: Option<Json<MemoryConsolidateRequest>>,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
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
    let known_context: Vec<String> = {
        let brain = state.brain.read().await;
        let mut ctx: Vec<String> = brain
            .program
            .facts
            .iter()
            .map(|(k, v)| format!("fact {k} = {v}"))
            .collect();
        for r in &brain.program.auto_rules {
            ctx.push(format!("automation rule {} ({:?})", r.id, r.trigger));
        }
        ctx
    };
    let llm = crate::gemini::TextLlmConfig {
        deepinfra_api_key: &state.config.deepinfra_api_key,
        deepinfra_base_url: &state.config.deepinfra_base_url,
        deepinfra_model: &state.config.deepinfra_model,
        gemini_api_key: &state.config.gemini_api_key,
        gemini_model: &state.config.gemini_memory_model,
    };
    if !llm.is_configured() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "no LLM API key configured for memory consolidation" })),
        )
            .into_response();
    }
    let actions = match crate::gemini::propose_memory_consolidation(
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
        match crate::gemini::apply_consolidation_actions(&state.store, &actions) {
            Ok(r) => {
                let st_bg = state.clone();
                tokio::spawn(async move {
                    broadcast_and_sync_memories(st_bg).await;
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
    headers: HeaderMap,
    Json(req): Json<MemoryForgetRequest>,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    match state.store.forget_memory(&req.query) {
        Ok(forgotten) => {
            if !forgotten.is_empty() {
                let st_bg = state.clone();
                tokio::spawn(async move {
                    broadcast_and_sync_memories(st_bg).await;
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

async fn handle_memory_sync(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<MemorySyncRequest>,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    match state.store.merge_memories(&req.records) {
        Ok(merged) => {
            if merged > 0 {
                let st_bg = state.clone();
                tokio::spawn(async move {
                    broadcast_memory_updated(&st_bg).await;
                });
            }
            let local_records = state
                .store
                .list_memory_records_for_sync(req.since_ms, 500)
                .unwrap_or_default();
            (
                StatusCode::OK,
                Json(json!({ "ok": true, "merged": merged, "records": local_records })),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

async fn handle_timers_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<TimerListQuery>,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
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
    headers: HeaderMap,
    Json(req): Json<TimerCreateRequest>,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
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
                broadcast_and_sync_timers(st_bg).await;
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
    headers: HeaderMap,
    Json(req): Json<TimerCancelRequest>,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    match state.store.cancel_timers(&req.query) {
        Ok(cancelled) => {
            if !cancelled.is_empty() {
                let st_bg = state.clone();
                tokio::spawn(async move {
                    broadcast_and_sync_timers(st_bg).await;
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
    headers: HeaderMap,
    Json(req): Json<TimerSnoozeRequest>,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    match state.store.snooze_timer(&req.query, req.minutes) {
        Ok(Some(timer)) => {
            let st_bg = state.clone();
            tokio::spawn(async move {
                broadcast_and_sync_timers(st_bg).await;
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

async fn handle_timers_sync(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<TimerSyncRequest>,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    match state.store.merge_timers(&req.records) {
        Ok(merged) => {
            if merged > 0 {
                let st_bg = state.clone();
                tokio::spawn(async move {
                    broadcast_timers_updated(&st_bg).await;
                });
            }
            let local_records = state
                .store
                .list_timers_for_sync(req.since_ms, 500)
                .unwrap_or_default();
            (
                StatusCode::OK,
                Json(json!({ "ok": true, "merged": merged, "records": local_records })),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

async fn handle_messages_sync(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<MessageSyncRequest>,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    match state.store.merge_messages(&req.records) {
        Ok(merged) => {
            if merged > 0 {
                let st_bg = state.clone();
                tokio::spawn(async move {
                    broadcast_messages_updated(&st_bg).await;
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
            let local_records = state
                .store
                .list_recent_message_records(thread_id, max_age_ms, limit)
                .unwrap_or_default();
            (
                StatusCode::OK,
                Json(json!({ "ok": true, "merged": merged, "records": local_records })),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

async fn handle_episodes_sync(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<EpisodeSyncRequest>,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    match state.store.merge_episodes(&req.records) {
        Ok(merged) => {
            let records = if req.pull {
                let since_ms = if req.since_ms <= 0 {
                    now_unix_ms().saturating_sub(2 * 86_400_000)
                } else {
                    req.since_ms
                };
                let limit = if req.limit == 0 {
                    100
                } else {
                    req.limit.clamp(1, 200)
                };
                state.store.list_episodes(since_ms, limit).unwrap_or_default()
            } else {
                Vec::new()
            };
            (
                StatusCode::OK,
                Json(json!({ "ok": true, "merged": merged, "records": records })),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

async fn handle_nodes(State(state): State<AppState>) -> Json<Value> {
    let peers: Vec<Value> = state.peers.read().await.values().cloned().collect();
    let brain_rev = state.brain.read().await.rev.clone();
    let diag = state.diagnostics.read().await.clone();
    Json(json!({
        "ok": true,
        "self": {
            "nodeId": state.config.node_id,
            "features": state.config.features,
            "engine": "mayphus",
            "brainRev": brain_rev,
            "listenAddr": state.config.listen_addr,
            "haWsConnected": diag.ha_ws_connected,
            "activeVoiceSessions": diag.active_voice_sessions,
        },
        "peers": peers
    }))
}

async fn handle_enroll(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<EnrollRequest>,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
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
    headers: HeaderMap,
    Json(req): Json<A2uiActionRequest>,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    let res = crate::a2ui::execute_a2ui_action(&state, &req.name, &req.context).await;
    if res.get("clearCard").and_then(|v| v.as_bool()) == Some(true) {
        spawn_display_forward(&state, "tv_clear_card", json!({}));
    } else if let Some(card) = res.get("card").cloned() {
        spawn_display_forward(&state, "tv_show_card", card);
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
    headers: HeaderMap,
    Json(req): Json<BusPublishRequest>,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    let sender = req.sender.as_deref().unwrap_or(&state.config.node_id);
    let payload_str = req.payload.to_string();
    match state.store.publish_bus(&req.kind, sender, &payload_str) {
        Ok(id) => {
            if req.kind == "phone_call" {
                let active = match req.payload.get("value") {
                    Some(Value::String(s)) => s.eq_ignore_ascii_case("active"),
                    Some(Value::Bool(b)) => *b,
                    _ => false,
                };
                state.diagnostics.write().await.phone_call_active = active;
            } else if let Some(pc) = req.payload.get("phone_call") {
                let active = match pc {
                    Value::String(s) => s.eq_ignore_ascii_case("active"),
                    Value::Bool(b) => *b,
                    _ => false,
                };
                state.diagnostics.write().await.phone_call_active = active;
            }
            let state_bg = state.clone();
            let event_name = format!("bus:{}", req.kind);
            let payload_val = req.payload.clone();
            tokio::spawn(async move {
                trigger_scm_hooks(&state_bg, &event_name, payload_val).await;
            });
            (StatusCode::OK, Json(json!({ "ok": true, "id": id }))).into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

async fn trigger_scm_hooks(state: &AppState, event_name: &str, payload: Value) {
    let prog = state.brain.read().await.program.clone();
    let ctx = scm_ctx(state, state.config.allow_eval_shell);
    for hook in &prog.hooks {
        if hook.event == event_name || hook.event == "*" {
            let ev_val = Val::from_json(&payload);
            if let Err(err) =
                eval_scm_block_with_prog(&prog, &hook.body, &[("event", ev_val)], &ctx).await
            {
                warn!("scm hook '{}' failed: {err}", hook.event);
            }
        }
    }
}

fn schedule_key(interval_secs: u64, body: &[Sexp]) -> String {
    scm_rev_hash(&format!("{interval_secs}:{body:?}"))
}

pub fn spawn_scm_scheduler(state: AppState) {
    tokio::spawn(async move {
        let mut last_run: HashMap<String, tokio::time::Instant> = HashMap::new();
        let started_at = tokio::time::Instant::now();
        loop {
            tokio::time::sleep(Duration::from_secs(10)).await;
            let prog = state.brain.read().await.program.clone();
            if prog.schedules.is_empty() {
                last_run.clear();
                continue;
            }
            let now = tokio::time::Instant::now();
            let mut active_keys = HashSet::with_capacity(prog.schedules.len());
            let ctx = scm_ctx(&state, state.config.allow_eval_shell);
            for sched in &prog.schedules {
                let key = schedule_key(sched.interval_secs, &sched.body);
                active_keys.insert(key.clone());
                let prev = last_run.get(&key).copied().unwrap_or(started_at);
                if now.saturating_duration_since(prev) >= Duration::from_secs(sched.interval_secs) {
                    last_run.insert(key, now);
                    if let Err(err) = eval_scm_block_with_prog(&prog, &sched.body, &[], &ctx).await
                    {
                        warn!("scm schedule ({}s) failed: {err}", sched.interval_secs);
                    }
                }
            }
            last_run.retain(|k, _| active_keys.contains(k));
        }
    });
}

async fn handle_bus_tail(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    let frames = state.store.tail_bus(40).unwrap_or_default();
    (StatusCode::OK, Json(json!({ "ok": true, "frames": frames }))).into_response()
}

async fn handle_ha_states(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    match ha_get_states(&state.http, &state.config.ha_url, &state.config.ha_token, None).await {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

async fn handle_ha_service(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<HaServiceRequest>,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    match ha_call_service(
        &state.http,
        &state.config.ha_url,
        &state.config.ha_token,
        &req.domain,
        &req.service,
        req.entity_id.as_deref(),
        req.data.as_ref(),
    )
    .await
    {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

async fn handle_local_speak(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SpeakRequest>,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    let urgency = req.urgency.as_deref().unwrap_or("normal");
    let gate = check_node_gate(&state, "speaker", urgency).await;
    if !gate.allowed {
        if gate.redirect.as_deref() == Some("ui_mosaic") {
            spawn_display_forward(
                &state,
                "tv_show_card",
                crate::a2ui::build_notice_surface("notice", "MAYPHUS", "Mayphus", &req.text, "#4E8FD9", 15),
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

async fn handle_audio_stop(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    stop_local_audio().await;
    (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
}

async fn handle_media_play(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<MediaPlayRequest>,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    match play_media_target(&req.url, &req.query).await {
        Ok(val) => (StatusCode::OK, Json(val)).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

async fn handle_media_library(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    (StatusCode::OK, Json(list_media_library())).into_response()
}

async fn handle_media_next(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    match play_next_media().await {
        Ok(val) => (StatusCode::OK, Json(val)).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

async fn handle_media_progress(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    (StatusCode::OK, Json(load_media_progress())).into_response()
}

async fn handle_media_stop(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    stop_local_media().await;
    (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
}

async fn handle_media_control(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<MediaControlRequest>,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    match mpv_control(&req.action).await {
        Ok(val) => (StatusCode::OK, Json(val)).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

async fn handle_media_status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    (StatusCode::OK, Json(mpv_status().await)).into_response()
}

async fn handle_tts(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<TtsRequest>,
) -> impl IntoResponse {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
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
