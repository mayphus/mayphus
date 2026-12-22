pub use crate::audio::{
    list_media_library, load_media_progress, play_media_target, play_media_url, play_next_media,
    play_tts_locally, resume_last_media, stop_local_audio, stop_local_media,
};
pub use crate::http::{build_router, spawn_scm_scheduler};
pub use crate::mesh::run_peer_connectors;

use crate::config::{civil_date_time, tz_offset_secs, NodeConfig};
use crate::scm::{
    check_output_gate, CompiledBrain, GateChecker, GateDecision, MemorySyncNotifier,
    PeerToolCaller, ScmRuntimeCtx,
};
use crate::store::NodeStore;
use axum::{
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::{broadcast, mpsc, oneshot, RwLock};
use tokio_tungstenite::tungstenite::Message as TgMessage;

pub type ToolExecutor = Arc<
    dyn Fn(String, Value) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send>>
        + Send
        + Sync,
>;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutomationRunRecord {
    pub rule_id: String,
    pub reason: String,
    pub ok: bool,
    pub error: Option<String>,
    pub ts_ms: i64,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeDiagnostics {
    pub ha_ws_connected: bool,
    pub ha_ws_last_event_ms: Option<i64>,
    pub ha_ws_last_error: Option<String>,
    pub active_voice_sessions: usize,
    pub last_automation_runs: Vec<AutomationRunRecord>,
    pub phone_call_active: bool,
}

#[derive(Clone)]
pub struct AppState {
    pub config: NodeConfig,
    pub store: Arc<NodeStore>,
    #[cfg(feature = "jobs")]
    pub jobs: Arc<crate::jobs::JobStore>,
    pub brain: Arc<RwLock<CompiledBrain>>,
    pub http: reqwest::Client,
    pub peers: Arc<RwLock<HashMap<String, Value>>>,
    pub peer_senders: Arc<RwLock<HashMap<String, mpsc::UnboundedSender<String>>>>,
    pub pending_calls: Arc<RwLock<HashMap<String, oneshot::Sender<Value>>>>,
    pub diagnostics: Arc<RwLock<NodeDiagnostics>>,
    pub local_tools: Arc<Vec<Value>>,
    pub tool_executor: Option<ToolExecutor>,
    pub display_tx: broadcast::Sender<Value>,
}

pub fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn local_hhmm_mins(tz_offset_secs: i64) -> u16 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (_, _, _, hour, minute, _) = civil_date_time(secs, tz_offset_secs);
    (hour as u16) * 60 + (minute as u16)
}

pub async fn check_node_gate(state: &AppState, organ: &str, urgency: &str) -> GateDecision {
    let prog = state.brain.read().await.program.clone();
    let phone_active = state.diagnostics.read().await.phone_call_active;
    check_output_gate(&prog, organ, urgency, local_hhmm_mins(tz_offset_secs()), phone_active)
}

pub async fn record_automation_run(
    state: &AppState,
    rule_id: &str,
    reason: &str,
    ok: bool,
    error: Option<String>,
) {
    let mut diag = state.diagnostics.write().await;
    diag.last_automation_runs.push(AutomationRunRecord {
        rule_id: rule_id.to_string(),
        reason: reason.to_string(),
        ok,
        error,
        ts_ms: now_unix_ms(),
    });
    if diag.last_automation_runs.len() > 20 {
        let drop_n = diag.last_automation_runs.len() - 20;
        diag.last_automation_runs.drain(0..drop_n);
    }
}

pub fn scm_ctx(state: &AppState, allow_shell: bool) -> ScmRuntimeCtx {
    let state_for_peer = state.clone();
    let peer_caller: PeerToolCaller = Arc::new(move |node_opt, tool, args| {
        let st = state_for_peer.clone();
        Box::pin(async move {
            if !st.brain.read().await.program.tool_allowed(&tool) {
                return Err(format!("tool '{tool}' is disabled by active policy"));
            }
            let target = match node_opt.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(n) => n.to_string(),
                None => crate::mesh::find_tool_owner(&st, &tool)
                    .await
                    .ok_or_else(|| format!("no peer advertising tool '{tool}'"))?,
            };
            if target == st.config.node_id {
                if let Some(ref exec) = st.tool_executor {
                    return exec(tool, args).await;
                }
            }
            let res = crate::mesh::call_peer_tool(&st, &target, &tool, &args).await;
            if res.get("ok").and_then(|v| v.as_bool()) == Some(false) {
                let err = res
                    .get("error")
                    .and_then(|v| v.as_str())
                    .unwrap_or("peer tool failed");
                return Err(err.to_string());
            }
            Ok(res)
        })
    });

    let brain_for_gate = state.brain.clone();
    let diag_for_gate = state.diagnostics.clone();
    let gate_checker: GateChecker = Arc::new(move |organ, urgency| {
        let Ok(brain) = brain_for_gate.try_read() else {
            return GateDecision {
                allowed: true,
                reason: None,
                redirect: None,
            };
        };
        let phone_active = diag_for_gate
            .try_read()
            .map(|d| d.phone_call_active)
            .unwrap_or(false);
        check_output_gate(
            &brain.program,
            organ,
            urgency,
            local_hhmm_mins(tz_offset_secs()),
            phone_active,
        )
    });

    let state_for_mem = state.clone();
    let memory_notifier: MemorySyncNotifier = Arc::new(move || {
        let st = state_for_mem.clone();
        tokio::spawn(async move {
            crate::mesh::broadcast_and_sync_memories(st).await;
        });
    });

    ScmRuntimeCtx {
        data_dir: state.config.data_dir.clone(),
        node_id: state.config.node_id.clone(),
        gemini_api_key: state.config.gemini_api_key.clone(),
        gemini_memory_model: state.config.gemini_memory_model.clone(),
        deepinfra_api_key: state.config.deepinfra_api_key.clone(),
        deepinfra_base_url: state.config.deepinfra_base_url.clone(),
        deepinfra_model: state.config.deepinfra_model.clone(),
        ha_url: state.config.ha_url.clone(),
        ha_token: state.config.ha_token.clone(),
        tv_url: state.config.tv_url.clone(),
        admin_token: state.config.admin_token.clone(),
        allow_shell,
        http: state.http.clone(),
        store: state.store.clone(),
        peer_caller: Some(peer_caller),
        gate_checker: Some(gate_checker),
        memory_notifier: Some(memory_notifier),
    }
}

pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let max_len = ab.len().max(bb.len());
    let mut diff: u8 = if ab.len() == bb.len() { 0 } else { 1 };
    for i in 0..max_len {
        let x = ab.get(i).copied().unwrap_or(0);
        let y = bb.get(i).copied().unwrap_or(0);
        diff |= x ^ y;
    }
    diff == 0
}

pub fn extract_bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub fn is_authorized(state: &AppState, headers: &HeaderMap) -> bool {
    if state.config.admin_token.is_empty() {
        return true;
    }
    let Some(tok) = extract_bearer(headers) else {
        return false;
    };
    constant_time_eq(tok, &state.config.admin_token) || state.store.verify_token(tok).is_some()
}

pub fn unauthorized_response() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({ "ok": false, "error": "unauthorized" })),
    )
        .into_response()
}

pub async fn reload_brain(state: &AppState) -> String {
    let compiled = CompiledBrain::load(&state.config.data_dir);
    let rev = compiled.rev.clone();
    *state.brain.write().await = compiled;
    rev
}

pub fn ws_msg_to_json(msg: &TgMessage) -> Option<Value> {
    match msg {
        TgMessage::Text(txt) => serde_json::from_str::<Value>(txt).ok(),
        TgMessage::Binary(bytes) => {
            let txt = std::str::from_utf8(bytes).ok()?;
            serde_json::from_str::<Value>(txt).ok()
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_respects_admin_and_device_tokens() {
        let dir = std::env::temp_dir().join(format!("mayphus-auth-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(NodeStore::open(&dir).expect("store"));
        let dev_tok = store.enroll_device("mi8", "Mi 8", "android").expect("enroll");
        let mut cfg = NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        cfg.admin_token = String::new();

        let state = AppState {
            config: cfg.clone(),
            store: store.clone(),
            #[cfg(feature = "jobs")]
            jobs: Arc::new(crate::jobs::JobStore::open(&dir).expect("jobs")),
            brain: Arc::new(RwLock::new(CompiledBrain::load(&dir))),
            http: reqwest::Client::new(),
            peers: Arc::new(RwLock::new(HashMap::new())),
            peer_senders: Arc::new(RwLock::new(HashMap::new())),
            pending_calls: Arc::new(RwLock::new(HashMap::new())),
            diagnostics: Arc::new(RwLock::new(NodeDiagnostics::default())),
            local_tools: Arc::new(vec![]),
            tool_executor: None,
            display_tx: broadcast::channel(16).0,
        };
        let empty = HeaderMap::new();
        assert!(is_authorized(&state, &empty));

        let mut locked = state.clone();
        locked.config.admin_token = "secret-admin".into();
        assert!(!is_authorized(&locked, &empty));

        let mut bad = HeaderMap::new();
        bad.insert(header::AUTHORIZATION, "Bearer wrong".parse().unwrap());
        assert!(!is_authorized(&locked, &bad));

        let mut admin = HeaderMap::new();
        admin.insert(header::AUTHORIZATION, "Bearer secret-admin".parse().unwrap());
        assert!(is_authorized(&locked, &admin));

        let mut dev = HeaderMap::new();
        dev.insert(header::AUTHORIZATION, format!("Bearer {dev_tok}").parse().unwrap());
        assert!(is_authorized(&locked, &dev));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
