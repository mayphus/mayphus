//! Async trigger engine, rolling sensory timeline, attention loop, and HTTP skill routes.

use super::{
    build_agent_triage_prompt, build_attention_prompt, conditions_hold, ha_ws::spawn_ha_ws_loop,
    is_quiet_hours_now, is_salient_entity, is_transient_state, is_watched_entity,
    matches_rule_transition, AttentionConfig, FireRecord, IncomingEvent, JudgmentRecord,
    ReflexAction, TimelineEvent, TriggerFile, TriggerLayer, TriggerRule,
};
use axum::{
    extract::State,
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use mayphus::config::{civil_date_time, tz_offset_secs};
use mayphus::node::{now_unix_ms, AppState, Skill};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, RwLock};
use tracing::{info, warn};

const MAX_RECENT_FIRES: usize = 50;
const MAX_TIMELINE_EVENTS: usize = 40;
const MAX_RECENT_JUDGMENTS: usize = 30;
const BUDGET_WINDOW: Duration = Duration::from_secs(3600);

fn format_now_local(now_secs: i64, tz_off: i64) -> String {
    let (y, m, d, h, min, _) = civil_date_time(now_secs, tz_off);
    format!("{y:04}-{m:02}-{d:02} {h:02}:{min:02}")
}

fn format_hhmmss_local(now_secs: i64, tz_off: i64) -> String {
    let (_, _, _, h, min, _) = civil_date_time(now_secs, tz_off);
    let sec = (now_secs + tz_off).rem_euclid(60);
    format!("{h:02}:{min:02}:{sec:02}")
}

pub struct TriggerEngine {
    rules: RwLock<Vec<TriggerRule>>,
    attention: RwLock<AttentionConfig>,
    states: RwLock<HashMap<String, String>>,
    last_fired: RwLock<HashMap<String, Instant>>,
    pending_timers: Mutex<HashMap<String, tokio::task::JoinHandle<()>>>,
    recent_fires: RwLock<VecDeque<FireRecord>>,
    timeline: RwLock<VecDeque<TimelineEvent>>,
    recent_judgments: RwLock<VecDeque<JudgmentRecord>>,
    last_judgment_at: RwLock<Option<Instant>>,
    pending_coalesce: Mutex<Option<tokio::task::JoinHandle<()>>>,
    pending_salient_count: AtomicUsize,
    call_timestamps: Mutex<VecDeque<Instant>>,
    sms_timestamps: Mutex<VecDeque<Instant>>,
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
            attention: RwLock::new(AttentionConfig::default()),
            states: RwLock::new(HashMap::new()),
            last_fired: RwLock::new(HashMap::new()),
            pending_timers: Mutex::new(HashMap::new()),
            recent_fires: RwLock::new(VecDeque::new()),
            timeline: RwLock::new(VecDeque::new()),
            recent_judgments: RwLock::new(VecDeque::new()),
            last_judgment_at: RwLock::new(None),
            pending_coalesce: Mutex::new(None),
            pending_salient_count: AtomicUsize::new(0),
            call_timestamps: Mutex::new(VecDeque::new()),
            sms_timestamps: Mutex::new(VecDeque::new()),
            ha_connected: AtomicBool::new(false),
            ha_url: OnceLock::new(),
            ha_token: OnceLock::new(),
        }
    }

    pub(super) fn set_ha_connected(&self, connected: bool) {
        self.ha_connected.store(connected, Ordering::Relaxed);
    }

    pub(super) async fn seed_states(&self, entries: Vec<(String, String)>) -> usize {
        let mut map = self.states.write().await;
        for (entity, state) in entries {
            map.insert(entity, state);
        }
        map.len()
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

    pub async fn set_attention_config(&self, cfg: AttentionConfig) {
        *self.attention.write().await = cfg;
    }

    pub async fn timeline_snapshot(&self) -> Vec<TimelineEvent> {
        self.timeline.read().await.iter().cloned().collect()
    }

    pub async fn load_rules_from_disk(&self, data_dir: &Path) -> Result<usize, String> {
        let path = data_dir.join("triggers.json");
        if !path.is_file() {
            self.set_rules(Vec::new()).await;
            self.set_attention_config(AttentionConfig::default()).await;
            info!("no triggers.json found at {}; loaded 0 rules", path.display());
            return Ok(0);
        }
        let raw = std::fs::read_to_string(&path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        let parsed: TriggerFile =
            serde_json::from_str(&raw).map_err(|e| format!("invalid triggers.json: {e}"))?;
        let count = parsed.triggers.len();
        let att_enabled = parsed.attention.enabled;
        self.set_rules(parsed.triggers).await;
        self.set_attention_config(parsed.attention).await;
        info!(
            "loaded {count} trigger rule(s) (attention_enabled={att_enabled}) from {}",
            path.display()
        );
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

    pub async fn process_event(self: &Arc<Self>, state: &AppState, ev: IncomingEvent) {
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
                        info!(
                            "trigger debounce cancelled: id={} entity={}",
                            rule.id, ev.entity
                        );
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

        // Record into rolling sensory timeline & arm coalesced open-ended attention check.
        let att = self.attention.read().await.clone();
        if att.enabled
            && !is_transient_state(&ev.to)
            && ev.from.as_deref().is_none_or(|f| {
                !is_transient_state(f) && !f.trim().eq_ignore_ascii_case(ev.to.trim())
            })
            && is_watched_entity(&att, &ev.entity)
        {
            let salient = is_salient_entity(&att, &ev.entity);
            let now_ms = now_unix_ms();
            let item = TimelineEvent {
                at_ms: now_ms,
                local_hhmmss: format_hhmmss_local(now_ms / 1000, tz_offset_secs()),
                source: ev.source.clone(),
                entity: ev.entity.clone(),
                from: ev.from.clone(),
                to: ev.to.clone(),
                salient,
            };
            {
                let mut tl = self.timeline.write().await;
                while tl.len() >= MAX_TIMELINE_EVENTS {
                    tl.pop_front();
                }
                tl.push_back(item);
            }
            if salient {
                self.pending_salient_count.fetch_add(1, Ordering::Relaxed);
                self.arm_attention_coalesce(state, att.coalesce_secs, att.min_interval_secs)
                    .await;
            }
        }
    }

    async fn arm_attention_coalesce(
        self: &Arc<Self>,
        state: &AppState,
        coalesce_secs: u64,
        min_interval_secs: u64,
    ) {
        let mut slot = self.pending_coalesce.lock().await;
        if slot.as_ref().is_some_and(|h| !h.is_finished()) {
            return;
        }
        let eng = self.clone();
        let st = state.clone();
        let handle = tokio::spawn(async move {
            if coalesce_secs > 0 {
                tokio::time::sleep(Duration::from_secs(coalesce_secs)).await;
            }
            let remaining = {
                let last = eng.last_judgment_at.read().await;
                last.map(|t| {
                    let min_d = Duration::from_secs(min_interval_secs);
                    min_d.saturating_sub(t.elapsed())
                })
                .unwrap_or(Duration::ZERO)
            };
            if !remaining.is_zero() {
                tokio::time::sleep(remaining).await;
            }
            let n = eng.pending_salient_count.swap(0, Ordering::Relaxed);
            if n > 0 {
                let _ = eng.run_attention_judgment(&st, "salient_events").await;
            }
            *eng.pending_coalesce.lock().await = None;
        });
        *slot = Some(handle);
    }

    fn prune_window(queue: &mut VecDeque<Instant>) {
        while queue.front().is_some_and(|t| t.elapsed() >= BUDGET_WINDOW) {
            queue.pop_front();
        }
    }

    pub async fn run_attention_judgment(&self, state: &AppState, reason: &str) -> JudgmentRecord {
        *self.last_judgment_at.write().await = Some(Instant::now());
        let att = self.attention.read().await.clone();
        let calls_left = {
            let mut q = self.call_timestamps.lock().await;
            Self::prune_window(&mut q);
            att.max_calls_per_hour.saturating_sub(q.len())
        };
        let sms_left = {
            let mut q = self.sms_timestamps.lock().await;
            Self::prune_window(&mut q);
            att.max_sms_per_hour.saturating_sub(q.len())
        };
        let timeline_vec: Vec<TimelineEvent> = self.timeline.read().await.iter().cloned().collect();
        let event_count = timeline_vec.len();
        let mut watched_snapshot: Vec<(String, String)> = {
            let st_map = self.states.read().await;
            st_map
                .iter()
                .filter(|(k, v)| is_watched_entity(&att, k) && !is_transient_state(v))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        };
        watched_snapshot.sort_by(|a, b| a.0.cmp(&b.0));

        let recent_actions: Vec<JudgmentRecord> = {
            let j = self.recent_judgments.read().await;
            j.iter()
                .rev()
                .filter(|r| r.outcome == "acted")
                .take(3)
                .cloned()
                .collect()
        };

        let now_secs = now_unix_ms() / 1000;
        let tz = tz_offset_secs();
        let quiet = is_quiet_hours_now(now_secs, tz);
        let local_time = format_now_local(now_secs, tz);
        let prompt = build_attention_prompt(
            reason,
            &local_time,
            quiet,
            &timeline_vec,
            &watched_snapshot,
            &recent_actions,
            calls_left,
            sms_left,
        );

        let res = mayphus::agent::run_agent_turn(state, &prompt).await;
        let mut tools_used = Vec::new();
        let mut used_call = false;
        let mut used_sms = false;
        for step in &res.steps {
            if let Some(t) = step.get("tool").and_then(Value::as_str) {
                tools_used.push(t.to_string());
                if step.get("ok").and_then(Value::as_bool) == Some(true) {
                    if t == "phone_call" || t == "desk_phone_call" {
                        used_call = true;
                    } else if t == "sms_send" {
                        used_sms = true;
                    }
                }
            }
        }
        if used_call {
            self.call_timestamps.lock().await.push_back(Instant::now());
        }
        if used_sms {
            self.sms_timestamps.lock().await.push_back(Instant::now());
        }

        let reply_trim = res.reply.trim();
        let (outcome, summary) = if !res.ok {
            (
                "error".to_string(),
                res.error.unwrap_or_else(|| "agent turn failed".into()),
            )
        } else if tools_used.is_empty()
            && (reply_trim.eq_ignore_ascii_case("NOOP")
                || reply_trim.to_ascii_uppercase().starts_with("NOOP"))
        {
            ("noop".to_string(), "NOOP".to_string())
        } else {
            let brief: String = reply_trim.chars().take(240).collect();
            ("acted".to_string(), brief)
        };

        let rec = JudgmentRecord {
            at_ms: now_unix_ms(),
            reason: reason.to_string(),
            event_count,
            outcome: outcome.clone(),
            tools: tools_used,
            summary,
        };
        {
            let mut q = self.recent_judgments.write().await;
            while q.len() >= MAX_RECENT_JUDGMENTS {
                q.pop_front();
            }
            q.push_back(rec.clone());
        }
        info!(
            "attention judgment complete: reason={reason} outcome={outcome} tools={:?}",
            rec.tools
        );
        rec
    }

    async fn execute_trigger(&self, state: &AppState, rule: TriggerRule, ev: IncomingEvent) {
        let transition = format!("{} -> {}", ev.from.as_deref().unwrap_or("*"), ev.to);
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
        let attention = self.attention.read().await.clone();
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
        let timeline: Vec<TimelineEvent> = self.timeline.read().await.iter().cloned().collect();
        let judgments: Vec<JudgmentRecord> =
            self.recent_judgments.read().await.iter().cloned().collect();
        json!({
            "ok": true,
            "haConnected": self.ha_connected.load(Ordering::Relaxed),
            "rulesCount": rules.len(),
            "trackedEntities": tracked_list,
            "pendingDebounces": pending_ids,
            "rules": rules,
            "recentFires": recent,
            "attention": attention,
            "timeline": timeline,
            "recentJudgments": judgments,
        })
    }
}

pub fn spawn_periodic_attention_loop(engine: Arc<TriggerEngine>, state: AppState) {
    let mut shutdown_rx = state.shutdown_rx.clone();
    let boot_at = Instant::now();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(60)) => {}
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
            }
            let att = engine.attention.read().await.clone();
            if !att.enabled || att.periodic_secs == 0 {
                continue;
            }
            let quiet = is_quiet_hours_now(now_unix_ms() / 1000, tz_offset_secs());
            if quiet && !att.allow_quiet_periodic {
                continue;
            }
            let elapsed = {
                let last = engine.last_judgment_at.read().await;
                last.map(|t| t.elapsed()).unwrap_or_else(|| boot_at.elapsed())
            };
            if elapsed >= Duration::from_secs(att.periodic_secs) {
                let _ = engine.run_attention_judgment(&state, "periodic_glance").await;
            }
        }
    });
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
        let eng_judge = self.engine.clone();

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
                "/api/triggers/judge",
                post(move |State(state): State<AppState>| {
                    let eng = eng_judge.clone();
                    async move {
                        let judgment = eng.run_attention_judgment(&state, "manual_check").await;
                        (
                            StatusCode::OK,
                            Json(json!({ "ok": true, "judgment": judgment })),
                        )
                    }
                }),
            )
            .route(
                "/api/events",
                post(
                    move |State(state): State<AppState>, Json(ev): Json<IncomingEvent>| {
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
                    },
                ),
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
                spawn_ha_ws_loop(eng.clone(), state.clone(), ha_url, ha_token);
            } else {
                info!("HA trigger WebSocket disabled (MAYPHUS_HA_URL / MAYPHUS_HA_TOKEN unset)");
            }
            spawn_periodic_attention_loop(eng, state);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::triggers::StateCondition;

    #[tokio::test]
    async fn engine_fires_reflex_respects_cooldown_and_cancels_debounce() {
        let dir = std::env::temp_dir().join(format!("mayphus-trig-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let mut cfg = mayphus::config::NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        let store = Arc::new(mayphus::store::NodeStore::open(&dir).unwrap());
        let state = AppState::new(cfg, store);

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
        tokio::time::sleep(Duration::from_millis(80)).await;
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
        tokio::time::sleep(Duration::from_millis(120)).await;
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
        tokio::time::sleep(Duration::from_millis(100)).await;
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
        tokio::time::sleep(Duration::from_millis(200)).await;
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
        tokio::time::sleep(Duration::from_millis(1000)).await;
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
        tokio::time::sleep(Duration::from_millis(1250)).await;
        let fires2 = eng.recent_fires_snapshot().await;
        assert_eq!(fires2.len(), 2);
        assert_eq!(fires2[1].trigger_id, "debounced-sensor");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn attention_timeline_records_valid_changes_and_skips_transients() {
        let dir = std::env::temp_dir().join(format!("mayphus-att-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let mut cfg = mayphus::config::NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        let store = Arc::new(mayphus::store::NodeStore::open(&dir).unwrap());
        let state = AppState::new(cfg, store);

        let eng = Arc::new(TriggerEngine::new());
        eng.set_attention_config(AttentionConfig {
            enabled: true,
            coalesce_secs: 60,
            ..AttentionConfig::default()
        })
        .await;

        // Transient edge -> skipped.
        eng.process_event(
            &state,
            IncomingEvent {
                source: "ha".into(),
                entity: "person.alice".into(),
                from: Some("unavailable".into()),
                to: "home".into(),
                payload: json!({}),
            },
        )
        .await;
        // Unwatched sensor -> skipped.
        eng.process_event(
            &state,
            IncomingEvent {
                source: "ha".into(),
                entity: "sensor.internet_latency".into(),
                from: Some("20".into()),
                to: "45".into(),
                payload: json!({}),
            },
        )
        .await;
        // Real watched transition -> recorded.
        eng.process_event(
            &state,
            IncomingEvent {
                source: "ha".into(),
                entity: "light.desk_lamp".into(),
                from: Some("off".into()),
                to: "on".into(),
                payload: json!({}),
            },
        )
        .await;

        let tl = eng.timeline_snapshot().await;
        assert_eq!(tl.len(), 1);
        assert_eq!(tl[0].entity, "light.desk_lamp");
        assert!(!tl[0].salient);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
