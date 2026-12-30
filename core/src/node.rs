pub use crate::display::{
    forward_display_sync, pick_display_peers_from_map, spawn_display_forward, DisplayHandle,
};
pub use crate::http::auth::{
    constant_time_eq, extract_bearer, is_authorized, is_authorized_with_query,
    unauthorized_response,
};
pub use crate::http::build_router;
pub use crate::mesh::run_peer_connectors;
pub use crate::types::now_unix_ms;

use crate::config::{civil_date_time, tz_offset_secs, NodeConfig};
use crate::mesh::PeerSender;
use crate::prompt::{check_output_gate, GateDecision};
use crate::store::NodeStore;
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
use tokio::sync::{oneshot, RwLock};
use tokio_tungstenite::tungstenite::Message as TgMessage;
use tracing::warn;

pub type ToolExecutor = Arc<
    dyn Fn(String, Value) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send>>
        + Send
        + Sync,
>;

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeDiagnostics {
    pub active_voice_sessions: usize,
    pub phone_call_active: bool,
}

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AtmospherePip {
    pub label: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub meta: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub delta: String,
    #[serde(default)]
    pub show_clock: bool,
}

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AtmosphereState {
    pub title: String,
    pub mood: String,
    pub accent: String,
    pub started_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pip: Option<AtmospherePip>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_src: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_light_state: Option<String>,
}

impl AtmosphereState {
    pub fn prompt_block(&self) -> String {
        let mut out = format!("\n\n[ACTIVE ROOM ATMOSPHERE]\n- Scene: {}\n", self.title);
        if let Some(pip) = self.pip.as_ref() {
            if !pip.value.is_empty() {
                if pip.meta.is_empty() {
                    out.push_str(&format!("- {}: {}\n", pip.label, pip.value));
                } else {
                    out.push_str(&format!("- {}: {} ({})\n", pip.label, pip.value, pip.meta));
                }
            }
        }
        if !self.mood.trim().is_empty() {
            out.push_str(&format!("- Mood / Surroundings: {}\n", self.mood.trim()));
        }
        out.push_str(
            "Stay naturally immersed in this simulated scene/atmosphere while keeping your active persona voice. \
             Describe surroundings, era/place context, and answers as if you and the user are currently there, \
             until the user asks to change scenes or return to normal (call `atmosphere` with `action=\"clear\"`).\n",
        );
        out
    }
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

pub trait Module: Send + Sync {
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
    pub peer_senders: Arc<RwLock<HashMap<String, PeerSender>>>,
    pub active_peer_urls: Arc<RwLock<HashMap<String, String>>>,
    pub peer_reconnects: Arc<RwLock<HashMap<String, u64>>>,
    pub pending_calls: Arc<RwLock<HashMap<String, oneshot::Sender<Value>>>>,
    pub diagnostics: Arc<RwLock<NodeDiagnostics>>,
    pub local_tools: Arc<std::sync::RwLock<Vec<Value>>>,
    pub tool_executor: Option<ToolExecutor>,
    pub display: DisplayHandle,
    pub ui: Arc<dyn UiHooks>,
    pub modules: Vec<Arc<dyn Module>>,
    pub ha_context_cache: Arc<RwLock<Option<(std::time::Instant, String)>>>,
    pub media_library_cache: Arc<RwLock<Option<(std::time::Instant, String)>>>,
    pub atmosphere: Arc<RwLock<Option<AtmosphereState>>>,
    pub shutdown_rx: tokio::sync::watch::Receiver<bool>,
}

impl AppState {
    pub fn new(config: NodeConfig, store: Arc<NodeStore>) -> Self {
        Self {
            config,
            store,
            http: crate::build_http_client(),
            peers: Arc::new(RwLock::new(HashMap::new())),
            peer_senders: Arc::new(RwLock::new(HashMap::new())),
            active_peer_urls: Arc::new(RwLock::new(HashMap::new())),
            peer_reconnects: Arc::new(RwLock::new(HashMap::new())),
            pending_calls: Arc::new(RwLock::new(HashMap::new())),
            diagnostics: Arc::new(RwLock::new(NodeDiagnostics::default())),
            local_tools: Arc::new(std::sync::RwLock::new(Vec::new())),
            tool_executor: None,
            display: DisplayHandle::new(),
            ui: Arc::new(NoopUiHooks),
            modules: Vec::new(),
            ha_context_cache: Arc::new(RwLock::new(None)),
            media_library_cache: Arc::new(RwLock::new(None)),
            atmosphere: Arc::new(RwLock::new(None)),
            shutdown_rx: tokio::sync::watch::channel(false).1,
        }
    }

    pub async fn atmosphere_prompt_block(&self) -> String {
        self.atmosphere
            .read()
            .await
            .as_ref()
            .map(AtmosphereState::prompt_block)
            .unwrap_or_default()
    }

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
        let try_local = target
            .map(|n| n == self.config.node_id)
            .unwrap_or_else(|| self.has_local_tool(tool));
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
                .or_else(|| {
                    crate::persona::resolve_persona(&catalog, crate::persona::DEFAULT_PERSONA_ID)
                })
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
    static PERSONA_LED_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = PERSONA_LED_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    tokio::spawn(async move {
        let mut owners: Vec<String> = Vec::new();
        if state.has_local_tool("led_set") {
            owners.push(state.config.node_id.clone());
        }
        {
            let peers = state.peers.read().await;
            for id in crate::mesh::find_peers_with_tool(&peers, "led_set") {
                if !owners.contains(&id) {
                    owners.push(id);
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
            if PERSONA_LED_SEQ.load(Ordering::Relaxed) != seq {
                return;
            }
        }
        // Always reset the hardware frame back to idle after the persona flash.
        // Any LED peer actively animating a local voice session keeps its local
        // current_led state and refreshes its ring animation within 85ms.
        for owner in &owners {
            let _ = state
                .invoke_tool(Some(owner), "led_set", &json!({ "state": "idle" }), None)
                .await;
        }
    });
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
    let phone_active = state.diagnostics.read().await.phone_call_active;
    check_output_gate(
        organ,
        urgency,
        local_hhmm_mins(tz_offset_secs()),
        phone_active,
    )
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
