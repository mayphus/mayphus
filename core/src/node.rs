pub use crate::http::build_router;
pub use crate::mesh::run_peer_connectors;

use crate::config::{civil_date_time, tz_offset_secs, NodeConfig};
use crate::prompt::{check_output_gate, GateDecision};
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
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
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

type CachedDisplayCard = Option<(Value, Option<std::time::Instant>)>;

#[derive(Clone)]
pub struct DisplayHandle {
    tx: broadcast::Sender<Value>,
    latest: Arc<std::sync::RwLock<CachedDisplayCard>>,
    generation: Arc<AtomicU64>,
}

impl DisplayHandle {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(32);
        Self {
            tx,
            latest: Arc::new(std::sync::RwLock::new(None)),
            generation: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn from_sender(tx: broadcast::Sender<Value>) -> Self {
        Self {
            tx,
            latest: Arc::new(std::sync::RwLock::new(None)),
            generation: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    pub fn bump_generation(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::SeqCst).wrapping_add(1)
    }

    pub fn sender(&self) -> broadcast::Sender<Value> {
        self.tx.clone()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Value> {
        self.tx.subscribe()
    }

    pub fn subscriber_count(&self) -> usize {
        self.tx.receiver_count()
    }

    pub fn show_card(&self, mut card: Value) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        if let Some(obj) = card.as_object_mut() {
            obj.entry("type".to_string())
                .or_insert_with(|| json!("show_card"));
        }
        let sticky = card.get("sticky").and_then(Value::as_bool) == Some(true);
        let expiry = if sticky {
            None
        } else {
            let ttl_secs = card
                .get("ttlSecs")
                .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f as u64)))
                .unwrap_or(30)
                .clamp(3, 3600);
            Some(std::time::Instant::now() + Duration::from_secs(ttl_secs))
        };
        if let Ok(mut guard) = self.latest.write() {
            *guard = Some((card.clone(), expiry));
        }
        let _ = self.tx.send(card);
    }

    pub fn clear_card(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut guard) = self.latest.write() {
            *guard = None;
        }
        let _ = self.tx.send(json!({ "type": "clear_card" }));
    }

    pub fn active_card(&self) -> Option<Value> {
        let mut guard = self.latest.write().ok()?;
        let (card, expiry) = guard.as_ref()?;
        if let Some(exp) = expiry {
            if std::time::Instant::now() >= *exp {
                *guard = None;
                return None;
            }
        }
        Some(card.clone())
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

pub trait UiHooks: Send + Sync {
    fn build_timer_card(
        &self,
        _rec: &crate::types::TimerRecord,
        _now_ms: i64,
        _tz_offset_secs: i64,
        _fired: bool,
    ) -> Option<Value> {
        None
    }

    fn build_tool_card(&self, _name: &str, res: &Value) -> Option<Value> {
        res.get("a2uiCard").filter(|c| c.is_object()).cloned()
    }

    fn render_ui_show(
        &self,
        _state: &AppState,
        _args: &Value,
    ) -> Pin<Box<dyn Future<Output = Value> + Send>> {
        Box::pin(async {
            json!({ "ok": false, "error": "UI surface rendering is disabled on this node" })
        })
    }

    fn execute_a2ui_action(
        &self,
        _state: &AppState,
        _name: &str,
        _context: &Value,
    ) -> Pin<Box<dyn Future<Output = Value> + Send>> {
        Box::pin(async {
            json!({ "ok": false, "error": "A2UI actions are disabled on this node" })
        })
    }

    fn looks_like_weather_query(&self, _user_text: &str) -> bool {
        false
    }

    fn spawn_visual_director(
        &self,
        _state: AppState,
        _user_text: String,
        _assistant_text: String,
        _expected_gen: u64,
        _emitted_flag: Option<Arc<AtomicBool>>,
    ) {
    }

    fn public_routes(&self) -> axum::Router<AppState> {
        axum::Router::new()
    }

    fn protected_routes(&self) -> axum::Router<AppState> {
        axum::Router::new()
    }
}

pub struct NoopUiHooks;

impl UiHooks for NoopUiHooks {}

pub trait Skill: Send + Sync {
    fn tool_decls(&self) -> Vec<Value>;
    fn handles(&self, tool_name: &str) -> bool;
    fn execute(
        &self,
        state: &AppState,
        tool_name: &str,
        args: &Value,
    ) -> Pin<Box<dyn Future<Output = Value> + Send>>;
    fn routes(&self) -> axum::Router<AppState> {
        axum::Router::new()
    }
    fn on_start(&self, _state: AppState) {}
}

#[derive(Clone)]
pub struct AppState {
    pub config: NodeConfig,
    pub store: Arc<NodeStore>,
    pub http: reqwest::Client,
    pub peers: Arc<RwLock<HashMap<String, Value>>>,
    pub peer_senders: Arc<RwLock<HashMap<String, mpsc::UnboundedSender<String>>>>,
    pub pending_calls: Arc<RwLock<HashMap<String, oneshot::Sender<Value>>>>,
    pub diagnostics: Arc<RwLock<NodeDiagnostics>>,
    pub local_tools: Arc<std::sync::RwLock<Vec<Value>>>,
    pub tool_executor: Option<ToolExecutor>,
    pub display: DisplayHandle,
    pub ui: Arc<dyn UiHooks>,
    pub skills: Vec<Arc<dyn Skill>>,
    pub shutdown_rx: tokio::sync::watch::Receiver<bool>,
}

impl AppState {
    pub fn local_tools_snapshot(&self) -> Vec<Value> {
        self.local_tools
            .read()
            .map(|v| v.clone())
            .unwrap_or_default()
    }

    pub fn add_local_tools(&self, new_tools: Vec<Value>) -> usize {
        if new_tools.is_empty() {
            return 0;
        }
        let Ok(mut guard) = self.local_tools.write() else {
            return 0;
        };
        let mut added = 0usize;
        for t in new_tools {
            let Some(name) = t.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            if guard
                .iter()
                .any(|existing| existing.get("name").and_then(|v| v.as_str()) == Some(name))
            {
                continue;
            }
            guard.push(t);
            added += 1;
        }
        added
    }

    pub fn has_local_tool(&self, tool: &str) -> bool {
        self.local_tools
            .read()
            .map(|v| {
                v.iter()
                    .any(|t| t.get("name").and_then(|v| v.as_str()) == Some(tool))
            })
            .unwrap_or(false)
    }

    pub async fn known_context(&self) -> Vec<String> {
        let mut ctx = Vec::new();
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
        collect_mcp(&self.local_tools_snapshot(), &mut mcp_servers);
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

    /// Unified local-or-peer tool invocation.
    pub async fn invoke_tool(
        &self,
        target_node: Option<&str>,
        tool: &str,
        args: &Value,
        timeout: Option<Duration>,
    ) -> Value {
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
            spawn_display_forward(self, "display_show_card", c);
        }
        let gate = check_node_gate(self, "speaker", urgency).await;
        if !gate.allowed {
            tracing::info!("announcement speech gated ({:?}): {spoken_text}", gate.reason);
            return;
        }
        let res = self
            .invoke_tool(None, "speaker_speak", &json!({ "text": spoken_text }), None)
            .await;
        if res.get("ok").and_then(Value::as_bool) != Some(true) {
            warn!("announcement had no speaker available ({res}): {spoken_text}");
        }
    }

    pub fn persona_catalog(&self) -> Vec<crate::persona::PersonaSpec> {
        crate::persona::load_persona_catalog()
    }

    pub fn active_persona(&self) -> (crate::persona::PersonaSpec, crate::persona::ActivePersona) {
        let catalog = self.persona_catalog();
        let active = self.store.active_persona();
        let spec = crate::persona::resolve_persona(&catalog, &active.id)
            .or_else(|| crate::persona::resolve_persona(&catalog, crate::persona::DEFAULT_PERSONA_ID))
            .cloned()
            .unwrap_or_else(|| crate::persona::builtin_personas().remove(0));
        (spec, active)
    }

    pub fn active_voice_name(&self) -> String {
        let (spec, _) = self.active_persona();
        crate::persona::effective_voice(&spec, self.config.uses_qwen_voice(), &self.config.voice)
    }

    pub async fn apply_persona_update(
        &self,
        role: Option<&str>,
        params: Option<&std::collections::BTreeMap<String, String>>,
        reset_params: bool,
    ) -> Result<(crate::persona::PersonaSpec, crate::persona::ActivePersona, bool), String> {
        let catalog = self.persona_catalog();
        let cur = self.store.active_persona();
        let target_spec = match role.map(str::trim).filter(|s| !s.is_empty()) {
            Some(q) => crate::persona::resolve_persona(&catalog, q)
                .cloned()
                .ok_or_else(|| {
                    let ids: Vec<&str> = catalog.iter().map(|p| p.id.as_str()).collect();
                    format!("unknown persona '{q}' (available: {})", ids.join(", "))
                })?,
            None => crate::persona::resolve_persona(&catalog, &cur.id)
                .or_else(|| crate::persona::resolve_persona(&catalog, crate::persona::DEFAULT_PERSONA_ID))
                .cloned()
                .unwrap_or_else(|| crate::persona::builtin_personas().remove(0)),
        };

        let switching_role = target_spec.id != cur.id;
        let mut next_params = if switching_role || reset_params {
            target_spec.default_params.clone()
        } else {
            crate::persona::effective_params(&target_spec, &cur)
        };
        if let Some(patch) = params {
            for (k, v) in crate::persona::sanitize_params(patch) {
                next_params.insert(k, v);
            }
        }
        next_params = crate::persona::sanitize_params(&next_params);

        let same_role = !switching_role;
        let same_params = next_params == crate::persona::effective_params(&target_spec, &cur);
        if same_role && same_params && !reset_params {
            return Ok((target_spec, cur, false));
        }

        let next = crate::persona::ActivePersona {
            id: target_spec.id.clone(),
            params: next_params,
            updated_at_ms: now_unix_ms().max(cur.updated_at_ms.saturating_add(1)),
        };
        let changed = self.store.set_active_persona(next.clone())?;
        if changed {
            crate::mesh::broadcast_persona_updated(self, &next, None).await;
            spawn_persona_led_feedback(self.clone(), target_spec.led_rgb.clone());
        }
        Ok((target_spec, next, changed))
    }
}

pub fn spawn_persona_led_feedback(state: AppState, led_rgb: Option<String>) {
    tokio::spawn(async move {
        let mut owners: Vec<String> = Vec::new();
        if state.has_local_tool("led_set") {
            owners.push(state.config.node_id.clone());
        }
        {
            let peers = state.peers.read().await;
            for (id, meta) in peers.iter() {
                let has_led = meta
                    .get("tools")
                    .and_then(Value::as_array)
                    .is_some_and(|arr| {
                        arr.iter()
                            .any(|t| t.get("name").and_then(Value::as_str) == Some("led_set"))
                    });
                if has_led && !owners.contains(id) {
                    owners.push(id.clone());
                }
            }
        }
        if owners.is_empty() {
            return;
        }
        let rgb = led_rgb
            .map(|s| s.trim().to_string())
            .filter(|s| s.len() == 6 && s.bytes().all(|b| b.is_ascii_hexdigit()));
        if let Some(hex6) = rgb {
            let frame = hex6.repeat(12);
            for owner in &owners {
                let _ = state
                    .invoke_tool(Some(owner), "led_set", &json!({ "frame": frame }), None)
                    .await;
            }
            tokio::time::sleep(Duration::from_millis(2500)).await;
        }
        if state.diagnostics.read().await.active_voice_sessions == 0 {
            for owner in &owners {
                let _ = state
                    .invoke_tool(Some(owner), "led_set", &json!({ "state": "idle" }), None)
                    .await;
            }
        }
    });
}

pub fn pick_display_peers_from_map(
    peers: &HashMap<String, Value>,
    preferred: Option<&str>,
) -> Vec<String> {
    if let Some(pref) = preferred.map(str::trim).filter(|s| !s.is_empty()) {
        if peers.contains_key(pref) {
            return vec![pref.to_string()];
        }
    }
    let mut display_peers: Vec<String> = peers
        .iter()
        .filter(|(_, meta)| {
            meta.get("features")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().any(|f| f.as_str() == Some("display")))
                .unwrap_or(false)
        })
        .map(|(id, _)| id.clone())
        .collect();
    display_peers.sort();
    display_peers
}

pub fn spawn_display_forward(state: &AppState, tool: &'static str, args: Value) {
    if tool == "display_clear_card" {
        state.display.clear_card();
    } else {
        state.display.show_card(args.clone());
    }
    let state = state.clone();
    tokio::spawn(async move {
        let preferred = std::env::var("MAYPHUS_DISPLAY_PEER").ok();
        let owners = {
            let peers = state.peers.read().await;
            pick_display_peers_from_map(&peers, preferred.as_deref())
        };
        if owners.is_empty() {
            return;
        }
        let futs = owners.into_iter().map(|owner| {
            let st = state.clone();
            let args_c = args.clone();
            async move {
                let res = crate::mesh::call_peer_tool(&st, &owner, tool, &args_c).await;
                if res.get("ok").and_then(Value::as_bool) != Some(true) {
                    warn!("display forward {tool} -> {owner} failed: {res}");
                }
            }
        });
        futures_util::future::join_all(futs).await;
    });
}

pub async fn forward_display_sync(state: &AppState, tool: &'static str, args: Value) -> Value {
    if tool == "display_clear_card" {
        state.display.clear_card();
    } else {
        state.display.show_card(args.clone());
    }
    let local_subscribers = state.display.subscriber_count();
    let preferred = std::env::var("MAYPHUS_DISPLAY_PEER").ok();
    let owners = {
        let peers = state.peers.read().await;
        pick_display_peers_from_map(&peers, preferred.as_deref())
    };

    let futs = owners.into_iter().map(|owner| {
        let st = state.clone();
        let args_c = args.clone();
        async move {
            let res = crate::mesh::call_peer_tool(&st, &owner, tool, &args_c).await;
            let peer_ok = res.get("ok").and_then(Value::as_bool) == Some(true);
            let inner = res.get("result");
            let subscribers = inner.and_then(|r| r.get("subscribers")).and_then(Value::as_u64);
            let media_playing = inner
                .and_then(|r| r.get("mediaPlaying"))
                .and_then(Value::as_bool);
            let visible = inner
                .and_then(|r| r.get("visible"))
                .and_then(Value::as_bool)
                .unwrap_or(peer_ok);
            let err_msg = res
                .get("error")
                .and_then(Value::as_str)
                .map(String::from);

            let mut target_warnings = Vec::new();
            if !peer_ok {
                let reason = err_msg.clone().unwrap_or_else(|| "unknown error".into());
                warn!("display forward {tool} -> {owner} failed: {reason}");
                target_warnings.push(format!("{owner}: {reason}"));
            } else {
                if subscribers == Some(0) {
                    target_warnings.push(format!(
                        "{owner}: no active display canvas subscribed to /api/display/events"
                    ));
                }
                if media_playing == Some(true) && !visible {
                    target_warnings.push(format!(
                        "{owner}: media is currently playing fullscreen and may cover the card"
                    ));
                }
            }

            let mut entry = json!({
                "nodeId": owner,
                "ok": peer_ok,
                "visible": visible,
            });
            if let Some(s) = subscribers {
                entry["subscribers"] = json!(s);
            }
            if let Some(mp) = media_playing {
                entry["mediaPlaying"] = json!(mp);
            }
            if let Some(e) = err_msg {
                entry["error"] = json!(e);
            }
            (entry, peer_ok, visible, target_warnings)
        }
    });

    let results = futures_util::future::join_all(futs).await;
    let mut targets = Vec::with_capacity(results.len());
    let mut warnings = Vec::new();
    let mut any_peer_ok = false;
    let mut any_peer_visible = false;
    for (entry, peer_ok, peer_visible, mut tw) in results {
        any_peer_ok |= peer_ok;
        any_peer_visible |= peer_visible;
        targets.push(entry);
        warnings.append(&mut tw);
    }

    let delivered = local_subscribers > 0 || any_peer_ok;
    let visible = local_subscribers > 0 || any_peer_visible;
    let mut report = json!({
        "ok": delivered,
        "visible": visible,
        "localSubscribers": local_subscribers,
        "targets": targets,
        "warnings": warnings,
    });
    if !delivered {
        report["error"] = json!("no active display subscribers or reachable display peers");
    }
    report
}

pub use crate::types::now_unix_ms;

pub fn local_hhmm_mins(tz_offset_secs: i64) -> u16 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (_, _, _, hour, minute, _) = civil_date_time(secs, tz_offset_secs);
    (hour as u16) * 60 + (minute as u16)
}

pub async fn check_node_gate(state: &AppState, organ: &str, urgency: &str) -> GateDecision {
    let phone_active = state.diagnostics.read().await.phone_call_active;
    check_output_gate(
        organ,
        urgency,
        local_hhmm_mins(tz_offset_secs()),
        phone_active,
    )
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
            http: reqwest::Client::new(),
            peers: Arc::new(RwLock::new(HashMap::new())),
            peer_senders: Arc::new(RwLock::new(HashMap::new())),
            pending_calls: Arc::new(RwLock::new(HashMap::new())),
            diagnostics: Arc::new(RwLock::new(NodeDiagnostics::default())),
            local_tools: Arc::new(std::sync::RwLock::new(vec![])),
            tool_executor: None,
            display: DisplayHandle::new(),
            ui: Arc::new(NoopUiHooks),
            skills: vec![],
            shutdown_rx: tokio::sync::watch::channel(false).1,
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

    #[test]
    fn picks_all_display_peers_or_preferred_override() {
        let mut peers = HashMap::new();
        peers.insert(
            "pi4".into(),
            json!({ "features": ["display", "media", "speaker"] }),
        );
        peers.insert(
            "mi8".into(),
            json!({ "features": ["display", "voice"] }),
        );
        peers.insert(
            "echo-dot".into(),
            json!({ "features": ["voice", "speaker"] }),
        );
        assert_eq!(
            pick_display_peers_from_map(&peers, None),
            vec!["mi8".to_string(), "pi4".to_string()]
        );
        assert_eq!(
            pick_display_peers_from_map(&peers, Some("pi4")),
            vec!["pi4".to_string()]
        );
        assert_eq!(
            pick_display_peers_from_map(&peers, Some("offline")),
            vec!["mi8".to_string(), "pi4".to_string()]
        );
    }
}
