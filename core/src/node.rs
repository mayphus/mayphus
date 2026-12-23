pub use crate::audio::{play_tts_locally, stop_local_audio};
pub use crate::http::build_router;
pub use crate::mesh::run_peer_connectors;
pub use crate::scm::spawn_scm_scheduler;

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
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{broadcast, mpsc, oneshot, RwLock};
use tokio_tungstenite::tungstenite::Message as TgMessage;
use tracing::warn;

pub type ToolExecutor = Arc<
    dyn Fn(String, Value) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send>>
        + Send
        + Sync,
>;

#[derive(Clone)]
pub struct DisplayHandle(broadcast::Sender<Value>);

impl DisplayHandle {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(32);
        Self(tx)
    }

    pub fn from_sender(tx: broadcast::Sender<Value>) -> Self {
        Self(tx)
    }

    pub fn sender(&self) -> broadcast::Sender<Value> {
        self.0.clone()
    }

    pub fn show_card(&self, mut card: Value) {
        if let Some(obj) = card.as_object_mut() {
            obj.entry("type".to_string())
                .or_insert_with(|| json!("show_card"));
        }
        let _ = self.0.send(card);
    }

    pub fn clear_card(&self) {
        let _ = self.0.send(json!({ "type": "clear_card" }));
    }
}

impl Default for DisplayHandle {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeDiagnostics {
    pub active_voice_sessions: usize,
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

impl AppState {
    pub fn has_local_tool(&self, tool: &str) -> bool {
        self.local_tools
            .iter()
            .any(|t| t.get("name").and_then(|v| v.as_str()) == Some(tool))
    }

    pub async fn known_context(&self) -> Vec<String> {
        let mut ctx = self.brain.read().await.program.known_context();
        let mut mcp_servers = std::collections::BTreeSet::new();
        let collect_mcp = |tools: &[Value], out: &mut std::collections::BTreeSet<String>| {
            for t in tools {
                if let Some(name) = t.get("name").and_then(|v| v.as_str()) {
                    if let Some(rest) = name.strip_prefix("mcp_") {
                        if let Some((srv, _)) = rest.split_once('_') {
                            if !srv.is_empty() {
                                out.insert(srv.to_string());
                            }
                        }
                    }
                }
            }
        };
        collect_mcp(&self.local_tools, &mut mcp_servers);
        {
            let peers = self.peers.read().await;
            for meta in peers.values() {
                if let Some(tools) = meta.get("tools").and_then(|v| v.as_array()) {
                    collect_mcp(tools, &mut mcp_servers);
                }
            }
        }
        for srv in mcp_servers {
            ctx.push(format!("configured MCP integration: {srv}"));
        }
        ctx
    }

    /// Unified local-or-peer tool invocation with active `.scm` policy enforcement.
    pub async fn invoke_tool(
        &self,
        target_node: Option<&str>,
        tool: &str,
        args: &Value,
        timeout: Option<Duration>,
    ) -> Value {
        if !self.brain.read().await.program.tool_allowed(tool) {
            return json!({
                "ok": false,
                "error": format!("tool '{tool}' is disabled by active policy")
            });
        }
        let target = target_node.map(str::trim).filter(|s| !s.is_empty());
        let try_local = target.map(|n| n == self.config.node_id).unwrap_or_else(|| self.has_local_tool(tool));
        if try_local {
            if let Some(ref exec) = self.tool_executor {
                return match exec(tool.to_string(), args.clone()).await {
                    Ok(mut v) => {
                        if let Some(obj) = v.as_object_mut() {
                            obj.entry("ok").or_insert_with(|| json!(true));
                        }
                        v
                    }
                    Err(e) => json!({ "ok": false, "error": e }),
                };
            }
            if target == Some(self.config.node_id.as_str()) {
                return json!({ "ok": false, "error": "local tool executor unavailable" });
            }
        }
        let owner = match target {
            Some(n) => Some(n.to_string()),
            None => crate::mesh::find_tool_owner(self, tool).await,
        };
        let Some(owner) = owner else {
            return json!({ "ok": false, "error": format!("no peer advertising tool '{tool}'") });
        };
        if owner == self.config.node_id {
            return json!({ "ok": false, "error": format!("tool '{tool}' not available locally") });
        }
        let eff_timeout = timeout.unwrap_or_else(|| crate::mesh::peer_tool_timeout(tool));
        crate::mesh::call_peer_tool_with_timeout(self, &owner, tool, args, eff_timeout).await
    }

    /// Show an optional A2UI surface and speak aloud if output gates allow.
    pub async fn announce_or_display(&self, urgency: &str, spoken_text: &str, card: Option<Value>) {
        if let Some(c) = card {
            spawn_display_forward(self, "tv_show_card", c);
        }
        let gate = check_node_gate(self, "speaker", urgency).await;
        if !gate.allowed {
            tracing::info!("announcement speech gated ({:?}): {spoken_text}", gate.reason);
            return;
        }
        let local_ok = crate::audio::play_tts_locally_with_client(
            &self.http,
            &self.config,
            spoken_text,
            None,
        )
        .await
        .is_ok();
        if !local_ok {
            if let Some(owner) = crate::mesh::find_tool_owner(self, "tv_speak").await {
                let _ = crate::mesh::call_peer_tool(
                    self,
                    &owner,
                    "tv_speak",
                    &json!({ "text": spoken_text }),
                )
                .await;
            } else {
                warn!("announcement had no speaker available: {spoken_text}");
            }
        }
    }
}

fn pick_display_peer_from_map(
    peers: &HashMap<String, Value>,
    preferred: Option<&str>,
) -> Option<String> {
    if let Some(pref) = preferred.map(str::trim).filter(|s| !s.is_empty()) {
        if peers.contains_key(pref) {
            return Some(pref.to_string());
        }
    }
    let mut display_peers: Vec<&str> = peers
        .iter()
        .filter(|(_, meta)| {
            meta.get("features")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().any(|f| f.as_str() == Some("display")))
                .unwrap_or(false)
        })
        .map(|(id, _)| id.as_str())
        .collect();
    display_peers.sort();
    display_peers.first().map(|s| (*s).to_string())
}

pub fn spawn_display_forward(state: &AppState, tool: &'static str, args: Value) {
    let event = if tool == "tv_clear_card" {
        json!({ "type": "clear_card" })
    } else {
        args.clone()
    };
    let _ = state.display_tx.send(event);
    let state = state.clone();
    tokio::spawn(async move {
        let preferred = std::env::var("MAYPHUS_DISPLAY_PEER").ok();
        let owner = {
            let peers = state.peers.read().await;
            pick_display_peer_from_map(&peers, preferred.as_deref())
        };
        if let Some(owner) = owner {
            let _ = crate::mesh::call_peer_tool(&state, &owner, tool, &args).await;
        }
    });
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

pub fn scm_ctx(state: &AppState, allow_shell: bool) -> ScmRuntimeCtx {
    let state_for_peer = state.clone();
    let peer_caller: PeerToolCaller = Arc::new(move |node_opt, tool, args| {
        let st = state_for_peer.clone();
        Box::pin(async move {
            let res = st
                .invoke_tool(node_opt.as_deref(), &tool, &args, None)
                .await;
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
            crate::mesh::broadcast_and_sync(st, crate::mesh::SyncKind::Memories).await;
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
