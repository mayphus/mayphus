pub use crate::audio::{play_media_url, play_tts_locally, stop_local_audio, stop_local_media};
pub use crate::http::{build_router, spawn_scm_scheduler};
pub use crate::mesh::run_peer_connectors;

use crate::config::NodeConfig;
use crate::scm::{CompiledBrain, ScmRuntimeCtx};
use crate::store::NodeStore;
use axum::{
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};
use std::{collections::HashMap, future::Future, pin::Pin, sync::Arc};
use tokio::sync::{mpsc, oneshot, RwLock};
use tokio_tungstenite::tungstenite::Message as TgMessage;

pub type ToolExecutor = Arc<
    dyn Fn(String, Value) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send>>
        + Send
        + Sync,
>;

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
}

pub fn scm_ctx(state: &AppState, allow_shell: bool) -> ScmRuntimeCtx {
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
