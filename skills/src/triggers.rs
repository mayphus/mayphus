//! Layered sensor/event trigger engine (`L0 Reflex` zero-LLM + `L1 Agent` contextual triage).
//!
//! Subscribes to Home Assistant `state_changed` events over WebSocket on `automation_leader` nodes
//! and exposes `/api/events` + `/api/triggers*` routes. Rules live in plain JSON at
//! `{data_dir}/triggers.json`. Adds zero voice tools to keep the live voice toolset lean.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;

fn default_true() -> bool {
    true
}

fn default_source() -> String {
    "ha".to_string()
}

fn default_cooldown() -> u64 {
    300
}

fn default_urgency() -> String {
    "normal".to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerLayer {
    Reflex,
    Agent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StateCondition {
    pub entity: String,
    #[serde(default)]
    pub equals: Option<String>,
    #[serde(default)]
    pub not_equals: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ReflexAction {
    HaService {
        domain: String,
        service: String,
        #[serde(default)]
        data: Value,
    },
    Tool {
        tool: String,
        #[serde(default)]
        args: Value,
        #[serde(default)]
        node_id: Option<String>,
    },
    Announce {
        #[serde(default = "default_urgency")]
        urgency: String,
        text: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TriggerRule {
    pub id: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub layer: TriggerLayer,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_source")]
    pub source: String,
    pub entity: String,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub for_secs: u64,
    #[serde(default = "default_cooldown")]
    pub cooldown_secs: u64,
    #[serde(default)]
    pub when: Vec<StateCondition>,
    #[serde(default)]
    pub allow_call: bool,
    #[serde(default)]
    pub allow_quiet_hours: bool,
    #[serde(default)]
    pub action: Option<ReflexAction>,
    #[serde(default)]
    pub prompt: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TriggerFile {
    #[serde(default)]
    pub triggers: Vec<TriggerRule>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IncomingEvent {
    #[serde(default = "default_source")]
    pub source: String,
    pub entity: String,
    #[serde(default)]
    pub from: Option<String>,
    pub to: String,
    #[serde(default)]
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FireRecord {
    pub trigger_id: String,
    pub layer: TriggerLayer,
    pub entity: String,
    pub transition: String,
    pub at_ms: i64,
    pub outcome: String,
    pub summary: String,
}

pub fn ha_ws_url(ha_http_url: &str) -> Option<String> {
    let trimmed = ha_http_url.trim().trim_end_matches('/');
    if let Some(rest) = trimmed.strip_prefix("https://") {
        if rest.is_empty() {
            return None;
        }
        Some(format!("wss://{rest}/api/websocket"))
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        if rest.is_empty() {
            return None;
        }
        Some(format!("ws://{rest}/api/websocket"))
    } else {
        None
    }
}

pub fn matches_rule_transition(rule: &TriggerRule, ev: &IncomingEvent) -> bool {
    if !rule.enabled {
        return false;
    }
    if !rule.source.trim().eq_ignore_ascii_case(ev.source.trim()) {
        return false;
    }
    if rule.entity.trim() != ev.entity.trim() {
        return false;
    }
    let to_norm = ev.to.trim();
    if let Some(from_val) = ev.from.as_deref() {
        if from_val.trim().eq_ignore_ascii_case(to_norm) {
            return false;
        }
    }
    if let Some(ref req_from) = rule.from {
        let Some(actual_from) = ev.from.as_deref() else {
            return false;
        };
        if !actual_from.trim().eq_ignore_ascii_case(req_from.trim()) {
            return false;
        }
    }
    if let Some(ref req_to) = rule.to {
        if !to_norm.eq_ignore_ascii_case(req_to.trim()) {
            return false;
        }
    }
    true
}

pub fn conditions_hold(when: &[StateCondition], states: &HashMap<String, String>) -> bool {
    for cond in when {
        let cur = states
            .get(cond.entity.trim())
            .map(|s| s.trim())
            .unwrap_or("");
        if let Some(ref eq) = cond.equals {
            if !cur.eq_ignore_ascii_case(eq.trim()) {
                return false;
            }
        }
        if let Some(ref neq) = cond.not_equals {
            if cur.eq_ignore_ascii_case(neq.trim()) {
                return false;
            }
        }
    }
    true
}

pub fn is_quiet_hours_now(now_unix_secs: i64, tz_offset_secs: i64) -> bool {
    let (_, _, _, hour, _, _) = mayphus::config::civil_date_time(now_unix_secs, tz_offset_secs);
    !(6..23).contains(&hour)
}

pub fn build_agent_triage_prompt(
    rule: &TriggerRule,
    ev: &IncomingEvent,
    states: &HashMap<String, String>,
    local_time: &str,
    quiet: bool,
) -> String {
    let from_str = ev.from.as_deref().unwrap_or("unknown");
    let mut lines = Vec::new();
    lines.push(format!("[Sensor Event Trigger: {}]", rule.id));
    if !rule.description.trim().is_empty() {
        lines.push(format!("Rule description: {}", rule.description.trim()));
    }
    lines.push(format!("Source: {}", ev.source));
    lines.push(format!(
        "Entity transition: {} ({} -> {})",
        ev.entity, from_str, ev.to
    ));
    lines.push(format!("Local time: {local_time} (quiet_hours={quiet})"));

    let mut snap_keys: Vec<String> = Vec::new();
    for k in ["person.mayphus", "device_tracker.mayphuss_iphone"] {
        if states.contains_key(k) {
            snap_keys.push(k.to_string());
        }
    }
    for cond in &rule.when {
        if !snap_keys.contains(&cond.entity) && states.contains_key(&cond.entity) {
            snap_keys.push(cond.entity.clone());
        }
    }
    if !snap_keys.is_empty() {
        lines.push("Relevant context snapshot:".to_string());
        for k in snap_keys {
            if let Some(v) = states.get(&k) {
                lines.push(format!("- {k} = {v}"));
            }
        }
    }
    if !ev.payload.is_null() && ev.payload != json!({}) {
        lines.push(format!("Payload: {}", ev.payload));
    }

    if let Some(ref p) = rule.prompt {
        if !p.trim().is_empty() {
            lines.push(format!("\nInstructions:\n{}", p.trim()));
        }
    }

    if rule.allow_call {
        lines.push(
            "\nNotification policy: Calls (phone_call / desk_phone_call) ARE permitted ONLY if genuinely urgent and warranted."
                .to_string(),
        );
    } else {
        lines.push(
            "\nNotification policy: DO NOT call phone_call or desk_phone_call for this trigger. Use at most speaker_speak, display card, sms_send (concise <=60 chars), or NOOP."
                .to_string(),
        );
    }
    lines.push(
        "CRITICAL: Staying silent is preferred over false alarms. If no action or notification is needed right now, respond with exactly `NOOP`."
            .to_string(),
    );
    lines.join("\n")
}

#[cfg(feature = "server")]
mod server {
    use super::*;
    use axum::{
        extract::State,
        http::StatusCode,
        response::IntoResponse,
        routing::{get, post},
        Json, Router,
    };
    use futures_util::{SinkExt, StreamExt};
    use mayphus::config::{civil_date_time, tz_offset_secs};
    use mayphus::node::{now_unix_ms, AppState, Skill};
    use std::collections::{HashSet, VecDeque};
    use std::future::Future;
    use std::path::Path;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, OnceLock};
    use std::time::{Duration, Instant};
    use tokio::sync::{Mutex, RwLock};
    use tokio_tungstenite::{connect_async, tungstenite::Message as TgMessage};
    use tracing::{info, warn};

    const MAX_RECENT_FIRES: usize = 50;

    pub(crate) fn format_now_local(now_secs: i64, tz_off: i64) -> String {
        let (y, m, d, h, min, _) = civil_date_time(now_secs, tz_off);
        format!("{y:04}-{m:02}-{d:02} {h:02}:{min:02}")
    }

    pub struct TriggerEngine {
        rules: RwLock<Vec<TriggerRule>>,
        states: RwLock<HashMap<String, String>>,
        last_fired: RwLock<HashMap<String, Instant>>,
        pending_timers: Mutex<HashMap<String, tokio::task::JoinHandle<()>>>,
        recent_fires: RwLock<VecDeque<FireRecord>>,
        ha_connected: AtomicBool,
        ha_url: OnceLock<String>,
        ha_token: OnceLock<String>,
    }

    impl Default for TriggerEngine {
        fn default() -> Self {
            Self::new()
        }
    }

    impl TriggerEngine {
        pub fn new() -> Self {
            Self {
                rules: RwLock::new(Vec::new()),
                states: RwLock::new(HashMap::new()),
                last_fired: RwLock::new(HashMap::new()),
                pending_timers: Mutex::new(HashMap::new()),
                recent_fires: RwLock::new(VecDeque::new()),
                ha_connected: AtomicBool::new(false),
                ha_url: OnceLock::new(),
                ha_token: OnceLock::new(),
            }
        }

        pub fn configure_ha(&self, url: String, token: String) {
            if !url.trim().is_empty() {
                let _ = self.ha_url.set(url.trim().trim_end_matches('/').to_string());
            }
            if !token.trim().is_empty() {
                let _ = self.ha_token.set(token.trim().to_string());
            }
        }

        pub async fn set_rules(&self, rules: Vec<TriggerRule>) {
            *self.rules.write().await = rules;
        }

        pub async fn load_rules_from_disk(&self, data_dir: &Path) -> Result<usize, String> {
            let path = data_dir.join("triggers.json");
            if !path.is_file() {
                self.set_rules(Vec::new()).await;
                info!("no triggers.json found at {}; loaded 0 rules", path.display());
                return Ok(0);
            }
            let raw = std::fs::read_to_string(&path)
                .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
            let parsed: TriggerFile = serde_json::from_str(&raw)
                .map_err(|e| format!("invalid triggers.json: {e}"))?;
            let count = parsed.triggers.len();
            self.set_rules(parsed.triggers).await;
            info!("loaded {count} trigger rule(s) from {}", path.display());
            Ok(count)
        }

        pub async fn set_entity_state(&self, entity: String, state_val: String) {
            self.states.write().await.insert(entity, state_val);
        }

        pub async fn recent_fires_snapshot(&self) -> Vec<FireRecord> {
            self.recent_fires.read().await.iter().cloned().collect()
        }

        async fn record_fire(&self, rec: FireRecord) {
            let mut q = self.recent_fires.write().await;
            while q.len() >= MAX_RECENT_FIRES {
                q.pop_front();
            }
            q.push_back(rec);
        }

        async fn is_cooling_down(&self, rule: &TriggerRule) -> bool {
            if rule.cooldown_secs == 0 {
                return false;
            }
            let map = self.last_fired.read().await;
            map.get(&rule.id)
                .is_some_and(|t| t.elapsed() < Duration::from_secs(rule.cooldown_secs))
        }

        async fn mark_fired(&self, rule_id: &str) {
            self.last_fired
                .write()
                .await
                .insert(rule_id.to_string(), Instant::now());
        }

        pub async fn process_event(
            self: &Arc<Self>,
            state: &AppState,
            ev: IncomingEvent,
        ) {
            let states_snapshot = {
                let mut g = self.states.write().await;
                g.insert(ev.entity.trim().to_string(), ev.to.trim().to_string());
                g.clone()
            };

            let rules = self.rules.read().await.clone();

            // Cancel any pending debounce timer whose target entity or `when` condition stopped holding.
            {
                let mut pending = self.pending_timers.lock().await;
                for rule in &rules {
                    if !pending.contains_key(&rule.id) {
                        continue;
                    }
                    let entity_changed_away = rule.entity.trim() == ev.entity.trim()
                        && rule
                            .to
                            .as_deref()
                            .is_some_and(|want| !ev.to.trim().eq_ignore_ascii_case(want.trim()));
                    let cond_broken = rule
                        .when
                        .iter()
                        .any(|c| c.entity.trim() == ev.entity.trim())
                        && !conditions_hold(&rule.when, &states_snapshot);
                    if entity_changed_away || cond_broken {
                        if let Some(h) = pending.remove(&rule.id) {
                            h.abort();
                            info!("trigger debounce cancelled: id={} entity={}", rule.id, ev.entity);
                        }
                    }
                }
            }

            let now_secs = now_unix_ms() / 1000;
            let quiet = is_quiet_hours_now(now_secs, tz_offset_secs());

            for rule in rules {
                if !matches_rule_transition(&rule, &ev) {
                    continue;
                }
                if !conditions_hold(&rule.when, &states_snapshot) {
                    continue;
                }
                if self.is_cooling_down(&rule).await {
                    continue;
                }
                if quiet && !rule.allow_quiet_hours {
                    info!("trigger suppressed during quiet hours: id={}", rule.id);
                    continue;
                }

                if rule.for_secs == 0 {
                    self.mark_fired(&rule.id).await;
                    let eng = self.clone();
                    let st = state.clone();
                    let ev_c = ev.clone();
                    let r_c = rule.clone();
                    tokio::spawn(async move {
                        eng.execute_trigger(&st, r_c, ev_c).await;
                    });
                } else {
                    let mut pending = self.pending_timers.lock().await;
                    if let Some(old) = pending.remove(&rule.id) {
                        old.abort();
                    }
                    let eng = self.clone();
                    let st = state.clone();
                    let ev_c = ev.clone();
                    let r_c = rule.clone();
                    let wait = Duration::from_secs(rule.for_secs);
                    let handle = tokio::spawn(async move {
                        tokio::time::sleep(wait).await;
                        let snap = eng.states.read().await.clone();
                        let still_matches = r_c.to.as_deref().is_none_or(|want| {
                            snap.get(r_c.entity.trim())
                                .is_some_and(|cur| cur.trim().eq_ignore_ascii_case(want.trim()))
                        });
                        if !still_matches || !conditions_hold(&r_c.when, &snap) {
                            eng.pending_timers.lock().await.remove(&r_c.id);
                            return;
                        }
                        let q_now = is_quiet_hours_now(now_unix_ms() / 1000, tz_offset_secs());
                        if (q_now && !r_c.allow_quiet_hours) || eng.is_cooling_down(&r_c).await {
                            eng.pending_timers.lock().await.remove(&r_c.id);
                            return;
                        }
                        eng.pending_timers.lock().await.remove(&r_c.id);
                        eng.mark_fired(&r_c.id).await;
                        eng.execute_trigger(&st, r_c, ev_c).await;
                    });
                    pending.insert(rule.id, handle);
                }
            }
        }

        async fn execute_trigger(&self, state: &AppState, rule: TriggerRule, ev: IncomingEvent) {
            let transition = format!(
                "{} -> {}",
                ev.from.as_deref().unwrap_or("*"),
                ev.to
            );
            info!(
                "trigger firing: id={} layer={:?} entity={} ({transition})",
                rule.id, rule.layer, ev.entity
            );

            let (outcome, summary) = match rule.layer {
                TriggerLayer::Reflex => self.execute_reflex(state, &rule).await,
                TriggerLayer::Agent => self.execute_agent(state, &rule, &ev).await,
            };

            self.record_fire(FireRecord {
                trigger_id: rule.id,
                layer: rule.layer,
                entity: ev.entity,
                transition,
                at_ms: now_unix_ms(),
                outcome,
                summary,
            })
            .await;
        }

        async fn execute_reflex(&self, state: &AppState, rule: &TriggerRule) -> (String, String) {
            let Some(ref action) = rule.action else {
                return ("error".into(), "reflex rule missing action".into());
            };
            match action {
                ReflexAction::HaService {
                    domain,
                    service,
                    data,
                } => {
                    let Some(url) = self.ha_url.get() else {
                        return ("error".into(), "MAYPHUS_HA_URL not configured".into());
                    };
                    let Some(token) = self.ha_token.get() else {
                        return ("error".into(), "MAYPHUS_HA_TOKEN not configured".into());
                    };
                    let endpoint = format!("{url}/api/services/{domain}/{service}");
                    match state
                        .http
                        .post(&endpoint)
                        .bearer_auth(token)
                        .timeout(Duration::from_secs(10))
                        .json(data)
                        .send()
                        .await
                    {
                        Ok(resp) if resp.status().is_success() => {
                            ("ok".into(), format!("HA {domain}.{service} ok"))
                        }
                        Ok(resp) => {
                            let status = resp.status();
                            warn!("trigger HA service {domain}.{service} failed: {status}");
                            ("error".into(), format!("HA {domain}.{service} HTTP {status}"))
                        }
                        Err(err) => {
                            warn!("trigger HA service {domain}.{service} error: {err}");
                            ("error".into(), format!("HA error: {err}"))
                        }
                    }
                }
                ReflexAction::Tool {
                    tool,
                    args,
                    node_id,
                } => {
                    let res = if let Some(target) = node_id.as_deref().filter(|s| !s.trim().is_empty()) {
                        mayphus::mesh::call_peer_tool(state, target, tool, args).await
                    } else {
                        let owners = mayphus::agent::collect_peer_tool_owners(state).await;
                        mayphus::agent::execute_core_tool(state, &owners, tool, args).await
                    };
                    let ok = res.get("ok").and_then(Value::as_bool) == Some(true);
                    let msg = res.to_string();
                    let brief: String = msg.chars().take(180).collect();
                    (if ok { "ok" } else { "error" }.into(), brief)
                }
                ReflexAction::Announce { urgency, text } => {
                    state.announce_or_display(urgency, text, None).await;
                    ("ok".into(), format!("announced ({urgency}): {text}"))
                }
            }
        }

        async fn execute_agent(
            &self,
            state: &AppState,
            rule: &TriggerRule,
            ev: &IncomingEvent,
        ) -> (String, String) {
            let now_secs = now_unix_ms() / 1000;
            let tz = tz_offset_secs();
            let quiet = is_quiet_hours_now(now_secs, tz);
            let local_time = format_now_local(now_secs, tz);
            let states = self.states.read().await.clone();
            let prompt = build_agent_triage_prompt(rule, ev, &states, &local_time, quiet);

            let res = mayphus::agent::run_agent_turn(state, &prompt).await;
            if !res.ok {
                let err = res.error.unwrap_or_else(|| "agent turn failed".into());
                return ("error".into(), err);
            }
            let reply_trim = res.reply.trim();
            if reply_trim.eq_ignore_ascii_case("NOOP")
                || reply_trim.to_ascii_uppercase().starts_with("NOOP")
            {
                info!("trigger agent chose NOOP: id={}", rule.id);
                return ("noop".into(), "NOOP".into());
            }
            let brief: String = reply_trim.chars().take(200).collect();
            ("ok".into(), brief)
        }

        pub async fn status_json(&self) -> Value {
            let rules = self.rules.read().await.clone();
            let mut tracked: HashSet<String> = HashSet::new();
            for r in &rules {
                tracked.insert(r.entity.clone());
                for c in &r.when {
                    tracked.insert(c.entity.clone());
                }
            }
            let mut tracked_list: Vec<String> = tracked.into_iter().collect();
            tracked_list.sort();
            let pending_ids: Vec<String> = self.pending_timers.lock().await.keys().cloned().collect();
            let recent = self.recent_fires_snapshot().await;
            json!({
                "ok": true,
                "haConnected": self.ha_connected.load(Ordering::Relaxed),
                "rulesCount": rules.len(),
                "trackedEntities": tracked_list,
                "pendingDebounces": pending_ids,
                "rules": rules,
                "recentFires": recent,
            })
        }
    }

    pub fn spawn_ha_ws_loop(
        engine: Arc<TriggerEngine>,
        state: AppState,
        ha_url: String,
        ha_token: String,
    ) {
        let Some(ws_url) = ha_ws_url(&ha_url) else {
            warn!("invalid MAYPHUS_HA_URL for trigger WebSocket: {ha_url}");
            return;
        };
        let mut shutdown_rx = state.shutdown_rx.clone();
        tokio::spawn(async move {
            let mut backoff_secs = 2u64;
            loop {
                if *shutdown_rx.borrow() {
                    break;
                }
                match run_ha_ws_once(&engine, &state, &ws_url, &ha_token, &mut shutdown_rx).await {
                    Ok(()) => {
                        engine.ha_connected.store(false, Ordering::Relaxed);
                        break;
                    }
                    Err(err) => {
                        engine.ha_connected.store(false, Ordering::Relaxed);
                        warn!("HA trigger WS disconnected ({err}); retrying in {backoff_secs}s");
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                            _ = shutdown_rx.changed() => {
                                if *shutdown_rx.borrow() {
                                    break;
                                }
                            }
                        }
                        backoff_secs = (backoff_secs * 2).min(30);
                    }
                }
            }
        });
    }

    async fn run_ha_ws_once(
        engine: &Arc<TriggerEngine>,
        state: &AppState,
        ws_url: &str,
        ha_token: &str,
        shutdown_rx: &mut tokio::sync::watch::Receiver<bool>,
    ) -> Result<(), String> {
        let (ws, _) = tokio::time::timeout(Duration::from_secs(10), connect_async(ws_url))
            .await
            .map_err(|_| "connect timeout".to_string())?
            .map_err(|e| format!("connect failed: {e}"))?;
        let (mut tx, mut rx) = ws.split();

        // Expect auth_required -> send auth -> expect auth_ok.
        let auth_frame = json!({ "type": "auth", "access_token": ha_token });
        tx.send(TgMessage::Text(auth_frame.to_string().into()))
            .await
            .map_err(|e| format!("send auth failed: {e}"))?;

        let mut authed = false;
        while let Some(msg) = tokio::time::timeout(Duration::from_secs(10), rx.next())
            .await
            .map_err(|_| "auth timeout".to_string())?
        {
            let msg = msg.map_err(|e| format!("ws error during auth: {e}"))?;
            let TgMessage::Text(txt) = msg else { continue };
            let Ok(v) = serde_json::from_str::<Value>(&txt) else { continue };
            match v.get("type").and_then(Value::as_str) {
                Some("auth_ok") => {
                    authed = true;
                    break;
                }
                Some("auth_invalid") => {
                    return Err("HA auth_invalid".into());
                }
                _ => {}
            }
        }
        if !authed {
            return Err("closed before auth_ok".into());
        }

        engine.ha_connected.store(true, Ordering::Relaxed);
        info!("HA trigger WebSocket connected: {ws_url}");

        let get_states = json!({ "id": 1, "type": "get_states" });
        tx.send(TgMessage::Text(get_states.to_string().into()))
            .await
            .map_err(|e| format!("send get_states failed: {e}"))?;

        let sub = json!({ "id": 2, "type": "subscribe_events", "event_type": "state_changed" });
        tx.send(TgMessage::Text(sub.to_string().into()))
            .await
            .map_err(|e| format!("send subscribe_events failed: {e}"))?;

        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        return Ok(());
                    }
                }
                maybe_msg = rx.next() => {
                    let Some(msg) = maybe_msg else {
                        return Err("stream closed".into());
                    };
                    let msg = msg.map_err(|e| format!("ws read error: {e}"))?;
                    let TgMessage::Text(txt) = msg else {
                        if matches!(msg, TgMessage::Close(_)) {
                            return Err("server closed".into());
                        }
                        continue;
                    };
                    let Ok(v) = serde_json::from_str::<Value>(&txt) else { continue };
                    match v.get("type").and_then(Value::as_str) {
                        Some("result") if v.get("id").and_then(Value::as_u64) == Some(1) => {
                            if let Some(arr) = v.get("result").and_then(Value::as_array) {
                                let mut map = engine.states.write().await;
                                for s in arr {
                                    if let (Some(eid), Some(st)) = (
                                        s.get("entity_id").and_then(Value::as_str),
                                        s.get("state").and_then(Value::as_str),
                                    ) {
                                        map.insert(eid.to_string(), st.to_string());
                                    }
                                }
                                info!("HA trigger state cache seeded ({} entities)", map.len());
                            }
                        }
                        Some("event") => {
                            let Some(data) = v.pointer("/event/data") else { continue };
                            let Some(entity) = data.get("entity_id").and_then(Value::as_str) else { continue };
                            let Some(new_st) = data.pointer("/new_state/state").and_then(Value::as_str) else { continue };
                            let old_st = data
                                .pointer("/old_state/state")
                                .and_then(Value::as_str)
                                .map(String::from);
                            let ev = IncomingEvent {
                                source: "ha".to_string(),
                                entity: entity.to_string(),
                                from: old_st,
                                to: new_st.to_string(),
                                payload: json!({}),
                            };
                            engine.process_event(state, ev).await;
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    pub struct TriggersSkill {
        engine: Arc<TriggerEngine>,
    }

    impl Default for TriggersSkill {
        fn default() -> Self {
            Self::new()
        }
    }

    impl TriggersSkill {
        pub fn new() -> Self {
            Self {
                engine: Arc::new(TriggerEngine::new()),
            }
        }
    }

    impl Skill for TriggersSkill {
        fn tool_decls(&self) -> Vec<Value> {
            vec![]
        }

        fn handles(&self, _tool_name: &str) -> bool {
            false
        }

        fn execute(
            &self,
            _state: &AppState,
            tool_name: &str,
            _args: &Value,
        ) -> Pin<Box<dyn Future<Output = Value> + Send>> {
            let msg = format!("TriggersSkill does not handle tool '{tool_name}'");
            Box::pin(async move { json!({ "ok": false, "error": msg }) })
        }

        fn routes(&self) -> Router<AppState> {
            let eng_get = self.engine.clone();
            let eng_reload = self.engine.clone();
            let eng_ev = self.engine.clone();

            Router::new()
                .route(
                    "/api/triggers",
                    get(move || {
                        let eng = eng_get.clone();
                        async move { Json(eng.status_json().await) }
                    }),
                )
                .route(
                    "/api/triggers/reload",
                    post(move |State(state): State<AppState>| {
                        let eng = eng_reload.clone();
                        async move {
                            match eng.load_rules_from_disk(&state.config.data_dir).await {
                                Ok(count) => (
                                    StatusCode::OK,
                                    Json(json!({ "ok": true, "rulesCount": count })),
                                )
                                    .into_response(),
                                Err(err) => (
                                    StatusCode::BAD_REQUEST,
                                    Json(json!({ "ok": false, "error": err })),
                                )
                                    .into_response(),
                            }
                        }
                    }),
                )
                .route(
                    "/api/events",
                    post(move |State(state): State<AppState>, Json(ev): Json<IncomingEvent>| {
                        let eng = eng_ev.clone();
                        async move {
                            if ev.entity.trim().is_empty() {
                                return (
                                    StatusCode::BAD_REQUEST,
                                    Json(json!({ "ok": false, "error": "entity is required" })),
                                )
                                    .into_response();
                            }
                            eng.process_event(&state, ev).await;
                            (
                                StatusCode::OK,
                                Json(json!({ "ok": true, "accepted": true })),
                            )
                                .into_response()
                        }
                    }),
                )
        }

        fn on_start(&self, state: AppState) {
            if !state.config.automation_leader {
                return;
            }
            let eng = self.engine.clone();
            tokio::spawn(async move {
                let ha_url = std::env::var("MAYPHUS_HA_URL").unwrap_or_default();
                let ha_token = std::env::var("MAYPHUS_HA_TOKEN").unwrap_or_default();
                eng.configure_ha(ha_url.clone(), ha_token.clone());
                if let Err(err) = eng.load_rules_from_disk(&state.config.data_dir).await {
                    warn!("triggers.json load failed: {err}");
                }
                if !ha_url.trim().is_empty() && !ha_token.trim().is_empty() {
                    spawn_ha_ws_loop(eng, state, ha_url, ha_token);
                } else {
                    info!("HA trigger WebSocket disabled (MAYPHUS_HA_URL / MAYPHUS_HA_TOKEN unset)");
                }
            });
        }
    }
}

#[cfg(feature = "server")]
pub use server::{spawn_ha_ws_loop, TriggerEngine, TriggersSkill};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_ha_http_url_to_ws_url() {
        assert_eq!(
            ha_ws_url("http://127.0.0.1:8123"),
            Some("ws://127.0.0.1:8123/api/websocket".into())
        );
        assert_eq!(
            ha_ws_url("https://ha.example.com/"),
            Some("wss://ha.example.com/api/websocket".into())
        );
        assert_eq!(ha_ws_url("ftp://bad"), None);
        assert_eq!(ha_ws_url(""), None);
    }

    #[test]
    fn matches_transitions_and_conditions() {
        let rule = TriggerRule {
            id: "lamp_off".into(),
            enabled: true,
            layer: TriggerLayer::Reflex,
            description: "Turn off desk lamp when away".into(),
            source: "ha".into(),
            entity: "person.mayphus".into(),
            from: Some("home".into()),
            to: Some("not_home".into()),
            for_secs: 300,
            cooldown_secs: 600,
            when: vec![StateCondition {
                entity: "light.yeelink_lamp2_2320_light".into(),
                equals: Some("on".into()),
                not_equals: None,
            }],
            allow_call: false,
            allow_quiet_hours: false,
            action: Some(ReflexAction::HaService {
                domain: "light".into(),
                service: "turn_off".into(),
                data: json!({ "entity_id": "light.yeelink_lamp2_2320_light" }),
            }),
            prompt: None,
        };

        let ok_ev = IncomingEvent {
            source: "ha".into(),
            entity: "person.mayphus".into(),
            from: Some("home".into()),
            to: "not_home".into(),
            payload: json!({}),
        };
        assert!(matches_rule_transition(&rule, &ok_ev));

        let noop_ev = IncomingEvent {
            from: Some("not_home".into()),
            ..ok_ev.clone()
        };
        assert!(!matches_rule_transition(&rule, &noop_ev));

        let wrong_src = IncomingEvent {
            source: "webhook".into(),
            ..ok_ev.clone()
        };
        assert!(!matches_rule_transition(&rule, &wrong_src));

        let mut states = HashMap::new();
        states.insert("light.yeelink_lamp2_2320_light".into(), "on".into());
        assert!(conditions_hold(&rule.when, &states));
        states.insert("light.yeelink_lamp2_2320_light".into(), "off".into());
        assert!(!conditions_hold(&rule.when, &states));
    }

    #[test]
    fn quiet_hours_and_agent_prompt_guardrails() {
        // 2026-12-29 00:00:00 UTC == 08:00 CST (+8)
        let utc_midnight = 1_798_502_400i64;
        let tz = 28_800i64;
        assert!(!is_quiet_hours_now(utc_midnight + 14 * 3600 + 59 * 60, tz)); // 22:59
        assert!(is_quiet_hours_now(utc_midnight + 15 * 3600, tz)); // 23:00
        assert!(is_quiet_hours_now(utc_midnight + 21 * 3600 + 59 * 60, tz)); // 05:59
        assert!(!is_quiet_hours_now(utc_midnight + 22 * 3600, tz)); // 06:00

        let rule = TriggerRule {
            id: "print_done".into(),
            enabled: true,
            layer: TriggerLayer::Agent,
            description: "A1 mini finished".into(),
            source: "ha".into(),
            entity: "binary_sensor.a1_mini_printing".into(),
            from: Some("on".into()),
            to: Some("off".into()),
            for_secs: 0,
            cooldown_secs: 60,
            when: vec![],
            allow_call: false,
            allow_quiet_hours: false,
            action: None,
            prompt: Some("Tell the user the print finished.".into()),
        };
        let ev = IncomingEvent {
            source: "ha".into(),
            entity: "binary_sensor.a1_mini_printing".into(),
            from: Some("on".into()),
            to: "off".into(),
            payload: json!({}),
        };
        let mut states = HashMap::new();
        states.insert("person.mayphus".into(), "home".into());
        let p = build_agent_triage_prompt(&rule, &ev, &states, "2026-12-29 22:15", false);
        assert!(p.contains("DO NOT call phone_call or desk_phone_call"));
        assert!(p.contains("respond with exactly `NOOP`"));
        assert!(p.contains("person.mayphus = home"));
    }

    #[test]
    fn parses_starter_triggers_json() {
        let raw = r#"{
          "triggers": [
            {
              "id": "away-desk-lamp-off",
              "layer": "reflex",
              "entity": "person.mayphus",
              "from": "home",
              "to": "not_home",
              "forSecs": 300,
              "cooldownSecs": 600,
              "when": [{ "entity": "light.yeelink_lamp2_2320_light", "equals": "on" }],
              "action": {
                "type": "ha_service",
                "domain": "light",
                "service": "turn_off",
                "data": { "entity_id": "light.yeelink_lamp2_2320_light" }
              }
            },
            {
              "id": "away-person-security",
              "layer": "agent",
              "entity": "binary_sensor.xiaomi_person_occupancy",
              "from": "off",
              "to": "on",
              "forSecs": 10,
              "cooldownSecs": 900,
              "allowCall": true,
              "allowQuietHours": true,
              "when": [{ "entity": "person.mayphus", "equals": "not_home" }],
              "prompt": "主人不在家但客厅摄像头检测到有人，请研判是否异常。"
            }
          ]
        }"#;
        let parsed: TriggerFile = serde_json::from_str(raw).unwrap();
        assert_eq!(parsed.triggers.len(), 2);
        assert_eq!(parsed.triggers[0].layer, TriggerLayer::Reflex);
        assert_eq!(parsed.triggers[1].layer, TriggerLayer::Agent);
        assert!(parsed.triggers[1].allow_call);
    }

    #[cfg(feature = "server")]
    #[tokio::test]
    async fn engine_fires_reflex_respects_cooldown_and_cancels_debounce() {
        use std::sync::Arc;
        let dir = std::env::temp_dir().join(format!("mayphus-trig-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let mut cfg = mayphus::config::NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        let store = Arc::new(mayphus::store::NodeStore::open(&dir).unwrap());
        let state = mayphus::node::AppState::new(cfg, store);

        let eng = Arc::new(TriggerEngine::new());
        eng.set_rules(vec![
            TriggerRule {
                id: "immediate-announce".into(),
                enabled: true,
                layer: TriggerLayer::Reflex,
                description: "test".into(),
                source: "webhook".into(),
                entity: "test.sensor".into(),
                from: None,
                to: Some("on".into()),
                for_secs: 0,
                cooldown_secs: 60,
                when: vec![StateCondition {
                    entity: "gate.enabled".into(),
                    equals: Some("yes".into()),
                    not_equals: None,
                }],
                allow_call: false,
                allow_quiet_hours: true,
                action: Some(ReflexAction::Announce {
                    urgency: "normal".into(),
                    text: "ping".into(),
                }),
                prompt: None,
            },
            TriggerRule {
                id: "debounced-sensor".into(),
                enabled: true,
                layer: TriggerLayer::Reflex,
                description: "debounce".into(),
                source: "webhook".into(),
                entity: "test.flicker".into(),
                from: Some("off".into()),
                to: Some("on".into()),
                for_secs: 1,
                cooldown_secs: 60,
                when: vec![],
                allow_call: false,
                allow_quiet_hours: true,
                action: Some(ReflexAction::Announce {
                    urgency: "normal".into(),
                    text: "sustained".into(),
                }),
                prompt: None,
            },
        ])
        .await;

        // Precondition false -> must not fire.
        eng.process_event(
            &state,
            IncomingEvent {
                source: "webhook".into(),
                entity: "test.sensor".into(),
                from: Some("off".into()),
                to: "on".into(),
                payload: json!({}),
            },
        )
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        assert_eq!(eng.recent_fires_snapshot().await.len(), 0);

        // Satisfy precondition -> fires once, second event blocked by cooldown.
        eng.set_entity_state("gate.enabled".into(), "yes".into()).await;
        eng.process_event(
            &state,
            IncomingEvent {
                source: "webhook".into(),
                entity: "test.sensor".into(),
                from: Some("off".into()),
                to: "on".into(),
                payload: json!({}),
            },
        )
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        eng.process_event(
            &state,
            IncomingEvent {
                source: "webhook".into(),
                entity: "test.sensor".into(),
                from: Some("off".into()),
                to: "on".into(),
                payload: json!({}),
            },
        )
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let fires = eng.recent_fires_snapshot().await;
        assert_eq!(fires.len(), 1);
        assert_eq!(fires[0].trigger_id, "immediate-announce");
        assert_eq!(fires[0].outcome, "ok");

        // Flicker cancels debounce before 1s elapses.
        eng.process_event(
            &state,
            IncomingEvent {
                source: "webhook".into(),
                entity: "test.flicker".into(),
                from: Some("off".into()),
                to: "on".into(),
                payload: json!({}),
            },
        )
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        eng.process_event(
            &state,
            IncomingEvent {
                source: "webhook".into(),
                entity: "test.flicker".into(),
                from: Some("on".into()),
                to: "off".into(),
                payload: json!({}),
            },
        )
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
        assert_eq!(eng.recent_fires_snapshot().await.len(), 1);

        // Sustained transition fires after 1s.
        eng.process_event(
            &state,
            IncomingEvent {
                source: "webhook".into(),
                entity: "test.flicker".into(),
                from: Some("off".into()),
                to: "on".into(),
                payload: json!({}),
            },
        )
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(1250)).await;
        let fires2 = eng.recent_fires_snapshot().await;
        assert_eq!(fires2.len(), 2);
        assert_eq!(fires2[1].trigger_id, "debounced-sensor");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
