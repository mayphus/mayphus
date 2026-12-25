use mayphus::config::civil_date_time;
#[cfg(feature = "server")]
use mayphus::config::tz_offset_secs;
#[cfg(feature = "server")]
use mayphus::mesh::{broadcast_and_sync, SyncKind};
#[cfg(feature = "server")]
use mayphus::node::{now_unix_ms, AppState};
pub use mayphus::types::TimerRecord;
use serde_json::{json, Value};
#[cfg(feature = "server")]
use std::time::Duration;
#[cfg(feature = "server")]
use tracing::info;

pub fn timer_tool_decl() -> Value {
    json!({
        "name": "timer",
        "description": "Manage one-shot timers, alarms, and reminders synced across devices. Actions: set (inMinutes/inSeconds or at='HH:MM'), list, cancel (query), snooze (query, minutes).",
        "parameters": {
            "type": "OBJECT",
            "properties": {
                "action": { "type": "STRING", "description": "One of: set, list, cancel, snooze" },
                "kind": { "type": "STRING", "description": "For set: timer, alarm, or reminder" },
                "label": { "type": "STRING", "description": "Short label" },
                "inMinutes": { "type": "NUMBER", "description": "Relative duration in minutes" },
                "inSeconds": { "type": "INTEGER", "description": "Relative duration in seconds" },
                "at": { "type": "STRING", "description": "Local wall-clock 'HH:MM' or 'YYYY-MM-DD HH:MM'" },
                "query": { "type": "STRING", "description": "For cancel/snooze: label, kind, id, or 'all'" },
                "minutes": { "type": "INTEGER", "description": "For snooze: minutes (default 5)" }
            },
            "required": ["action"]
        }
    })
}

const MAX_TIMER_DURATION_MS: i64 = 30 * 86_400_000;

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_from_civil(year: i64, month: u64, day: u64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400) as u64;
    let m = month;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

fn days_in_month(year: i64, month: u64) -> u64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn parse_hms(s: &str) -> Result<(u32, u32, u32), String> {
    let parts: Vec<&str> = s.trim().split(':').collect();
    if parts.len() != 2 && parts.len() != 3 {
        return Err(format!("invalid time format '{s}' (expected HH:MM or HH:MM:SS)"));
    }
    let h: u32 = parts[0]
        .parse()
        .map_err(|_| format!("invalid hour in '{s}'"))?;
    let m: u32 = parts[1]
        .parse()
        .map_err(|_| format!("invalid minute in '{s}'"))?;
    let sec: u32 = if parts.len() == 3 {
        parts[2]
            .parse()
            .map_err(|_| format!("invalid second in '{s}'"))?
    } else {
        0
    };
    if h >= 24 || m >= 60 || sec >= 60 {
        return Err(format!("time out of range: '{s}'"));
    }
    Ok((h, m, sec))
}

pub fn parse_timer_schedule(
    _kind: &str,
    at: Option<&str>,
    in_seconds: Option<u64>,
    in_minutes: Option<f64>,
    now_ms: i64,
    tz_offset_secs: i64,
) -> Result<(i64, i64), String> {
    if let Some(secs) = in_seconds.filter(|&s| s > 0) {
        let dur_ms = (secs as i128 * 1000).min(MAX_TIMER_DURATION_MS as i128) as i64;
        if dur_ms <= 0 {
            return Err("duration must be positive".into());
        }
        return Ok((now_ms.saturating_add(dur_ms), dur_ms));
    }
    if let Some(mins) = in_minutes.filter(|m| m.is_finite() && *m > 0.0) {
        let dur_ms = (mins * 60_000.0).round() as i64;
        if dur_ms <= 0 {
            return Err("duration must be positive".into());
        }
        let clamped = dur_ms.min(MAX_TIMER_DURATION_MS);
        return Ok((now_ms.saturating_add(clamped), clamped));
    }
    let Some(raw_at) = at.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err("provide inMinutes, inSeconds, or at (HH:MM / YYYY-MM-DD HH:MM)".into());
    };

    if raw_at.contains('-') {
        let (date_part, time_part) = raw_at
            .split_once('T')
            .or_else(|| raw_at.split_once(' '))
            .ok_or_else(|| format!("invalid datetime '{raw_at}' (expected YYYY-MM-DD HH:MM)"))?;
        let date_fields: Vec<&str> = date_part.trim().split('-').collect();
        if date_fields.len() != 3 {
            return Err(format!("invalid date '{date_part}'"));
        }
        let year: i64 = date_fields[0]
            .parse()
            .map_err(|_| format!("invalid year in '{raw_at}'"))?;
        let month: u64 = date_fields[1]
            .parse()
            .map_err(|_| format!("invalid month in '{raw_at}'"))?;
        let day: u64 = date_fields[2]
            .parse()
            .map_err(|_| format!("invalid day in '{raw_at}'"))?;
        let max_day = days_in_month(year, month);
        if month == 0 || month > 12 || day == 0 || day > max_day {
            return Err(format!("date out of range: '{date_part}'"));
        }
        let (h, m, sec) = parse_hms(time_part)?;
        let days = days_from_civil(year, month, day);
        let local_secs = days * 86_400 + (h as i64) * 3_600 + (m as i64) * 60 + (sec as i64);
        let fire_ms = (local_secs - tz_offset_secs) * 1000;
        let dur_ms = fire_ms - now_ms;
        if dur_ms <= 0 {
            return Err(format!("scheduled time '{raw_at}' is in the past"));
        }
        if dur_ms > MAX_TIMER_DURATION_MS {
            return Err("scheduled time is more than 30 days away".into());
        }
        return Ok((fire_ms, dur_ms));
    }

    let (h, m, sec) = parse_hms(raw_at)?;
    let now_secs = now_ms.div_euclid(1000);
    let (year, month, day, _, _, _) = civil_date_time(now_secs, tz_offset_secs);
    let today_days = days_from_civil(year, month, day);
    let mut local_secs = today_days * 86_400 + (h as i64) * 3_600 + (m as i64) * 60 + (sec as i64);
    let mut fire_ms = (local_secs - tz_offset_secs) * 1000;
    if fire_ms <= now_ms {
        local_secs += 86_400;
        fire_ms = (local_secs - tz_offset_secs) * 1000;
    }
    let dur_ms = fire_ms - now_ms;
    Ok((fire_ms, dur_ms))
}

pub fn format_remaining(ms: i64) -> String {
    if ms <= 0 {
        return "00:00".to_string();
    }
    let total_secs = (ms + 999) / 1000;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours}h {mins:02}m")
    } else {
        format!("{mins:02}:{secs:02}")
    }
}

pub fn format_local_hhmm(epoch_ms: i64, tz_offset_secs: i64) -> String {
    let secs = epoch_ms.div_euclid(1000);
    let (_, _, _, hour, minute, _) = civil_date_time(secs, tz_offset_secs);
    format!("{hour:02}:{minute:02}")
}

#[derive(Debug, Default, Clone)]
pub struct LocalTimerStore {
    next_id: u64,
    timers: Vec<TimerRecord>,
    node_id: String,
}

impl LocalTimerStore {
    pub fn new(node_id: impl Into<String>) -> Self {
        Self {
            next_id: 0,
            timers: Vec::new(),
            node_id: node_id.into(),
        }
    }

    pub fn set_scheduled(
        &mut self,
        kind: &str,
        label: &str,
        fire_at_ms: i64,
        duration_ms: i64,
        now_ms: i64,
    ) -> TimerRecord {
        self.next_id += 1;
        let clean_kind = match kind.trim().to_ascii_lowercase().as_str() {
            "alarm" => "alarm",
            "reminder" => "reminder",
            _ => "timer",
        };
        let clean_label = if label.trim().is_empty() {
            match clean_kind {
                "alarm" => "Alarm".to_string(),
                "reminder" => "Reminder".to_string(),
                _ => "Timer".to_string(),
            }
        } else {
            label.trim().to_string()
        };
        let rec = TimerRecord {
            id: format!("{}-{}", self.node_id, self.next_id),
            kind: clean_kind.into(),
            label: clean_label,
            fire_at_ms,
            duration_ms,
            status: "active".into(),
            node_id: self.node_id.clone(),
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        self.timers.push(rec.clone());
        rec
    }

    pub fn set(
        &mut self,
        kind: &str,
        label: &str,
        in_seconds: u64,
        now_ms: i64,
    ) -> TimerRecord {
        let dur_ms = (in_seconds.max(1) as i64).saturating_mul(1000);
        self.set_scheduled(kind, label, now_ms.saturating_add(dur_ms), dur_ms, now_ms)
    }

    pub fn exec_tool_json(&mut self, args: &Value, now_ms: i64, tz_offset_secs: i64) -> Value {
        let action = args.get("action").and_then(Value::as_str).unwrap_or("list");
        match action {
            "set" => {
                let kind = args.get("kind").and_then(Value::as_str).unwrap_or("timer");
                let label = args.get("label").and_then(Value::as_str).unwrap_or("");
                let at = args.get("at").and_then(Value::as_str);
                let in_seconds = args
                    .get("inSeconds")
                    .or_else(|| args.get("in_seconds"))
                    .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())));
                let in_minutes = args
                    .get("inMinutes")
                    .or_else(|| args.get("in_minutes"))
                    .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())));
                match parse_timer_schedule(kind, at, in_seconds, in_minutes, now_ms, tz_offset_secs) {
                    Ok((fire_at_ms, duration_ms)) => {
                        let rec = self.set_scheduled(kind, label, fire_at_ms, duration_ms, now_ms);
                        json!({
                            "ok": true,
                            "timer": rec,
                            "fireAtLocal": format_local_hhmm(fire_at_ms, tz_offset_secs),
                            "remaining": format_remaining(duration_ms),
                        })
                    }
                    Err(e) => json!({ "ok": false, "error": e }),
                }
            }
            "cancel" => {
                let q = args.get("query").and_then(Value::as_str).unwrap_or("all");
                let removed = self.cancel(q);
                json!({ "ok": true, "removed": removed })
            }
            _ => {
                let list: Vec<Value> = self
                    .list()
                    .iter()
                    .map(|t| {
                        let rem = ((t.fire_at_ms - now_ms) / 1000).max(0);
                        json!({
                            "id": t.id,
                            "kind": t.kind,
                            "label": t.label,
                            "fireAtLocal": format_local_hhmm(t.fire_at_ms, tz_offset_secs),
                            "remaining_seconds": rem,
                        })
                    })
                    .collect();
                json!({ "ok": true, "timers": list })
            }
        }
    }

    pub fn list(&self) -> &[TimerRecord] {
        &self.timers
    }

    pub fn cancel(&mut self, query: &str) -> usize {
        let q = query.trim().to_lowercase();
        let before = self.timers.len();
        if q.is_empty() || q == "all" {
            self.timers.clear();
        } else {
            self.timers.retain(|t| {
                !t.label.to_lowercase().contains(&q)
                    && t.id.to_lowercase() != q
                    && t.kind.to_lowercase() != q
            });
        }
        before - self.timers.len()
    }

    pub fn pop_due(&mut self, now_ms: i64) -> Vec<TimerRecord> {
        let mut due = Vec::new();
        let mut keep = Vec::new();
        for mut t in self.timers.drain(..) {
            if now_ms >= t.fire_at_ms {
                t.status = "fired".into();
                t.updated_at_ms = now_ms;
                due.push(t);
            } else {
                keep.push(t);
            }
        }
        self.timers = keep;
        due
    }
}

#[cfg(feature = "server")]
fn is_leader_node() -> bool {
    matches!(
        std::env::var("MAYPHUS_AUTOMATION_LEADER")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes"
    )
}

#[cfg(feature = "server")]
pub fn spawn_timer_scheduler(state: AppState) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        loop {
            interval.tick().await;
            let now = now_unix_ms();
            let due = match state.store.due_timers(now) {
                Ok(list) => list,
                Err(_) => continue,
            };
            if due.is_empty() {
                continue;
            }
            for rec in due {
                let owns_timer = rec.node_id == state.config.node_id;
                let should_fire = if owns_timer {
                    true
                } else {
                    let peers = state.peers.read().await;
                    let owner_online = peers.contains_key(&rec.node_id);
                    let no_peers = peers.is_empty();
                    drop(peers);
                    !owner_online && (is_leader_node() || no_peers)
                };
                if !should_fire {
                    continue;
                }
                match state.store.mark_timer_fired(&rec.id, now) {
                    Ok(true) => {}
                    _ => continue,
                }
                info!("timer fired: {} ({}) '{}'", rec.id, rec.kind, rec.label);
                let st_sync = state.clone();
                tokio::spawn(async move {
                    broadcast_and_sync(st_sync, SyncKind::Timers).await;
                });
                let card = state.ui.build_timer_card(&rec, now, tz_offset_secs(), true);
                let urgency = if rec.kind == "reminder" {
                    "normal"
                } else {
                    "urgent"
                };
                let spoken = match rec.kind.as_str() {
                    "alarm" => format!("Alarm: {}.", rec.label),
                    "reminder" => format!("Reminder: {}.", rec.label),
                    _ => format!("Timer done: {}.", rec.label),
                };
                let st_ann = state.clone();
                tokio::spawn(async move {
                    st_ann.announce_or_display(urgency, &spoken, card).await;
                });
            }
        }
    });
}

#[cfg(feature = "server")]
pub struct TimersSkill;

#[cfg(feature = "server")]
impl mayphus::node::Skill for TimersSkill {
    fn tool_decls(&self) -> Vec<Value> {
        vec![timer_tool_decl()]
    }

    fn handles(&self, tool_name: &str) -> bool {
        tool_name == "timer"
    }

    fn execute(
        &self,
        state: &AppState,
        _tool_name: &str,
        args: &Value,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Value> + Send>> {
        let state = state.clone();
        let args = args.clone();
        Box::pin(async move { execute_timer_tool(&state, &args) })
    }

    fn routes(&self) -> axum::Router<AppState> {
        routes()
    }

    fn on_start(&self, state: AppState) {
        spawn_timer_scheduler(state);
    }
}

#[cfg(feature = "server")]
pub fn execute_timer_tool(state: &AppState, args: &Value) -> Value {
    let op = args.get("action").and_then(Value::as_str).unwrap_or("").trim();
    let tz = tz_offset_secs();
    match op {
        "set" => {
            let kind = args.get("kind").and_then(Value::as_str).unwrap_or("timer");
            let label = args.get("label").and_then(Value::as_str).unwrap_or("");
            let at = args.get("at").and_then(Value::as_str);
            let in_seconds = args
                .get("inSeconds")
                .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())));
            let in_minutes = args
                .get("inMinutes")
                .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())));
            let now = now_unix_ms();
            match parse_timer_schedule(kind, at, in_seconds, in_minutes, now, tz) {
                Ok((fire_at_ms, duration_ms)) => match state.store.create_timer(
                    kind,
                    label,
                    fire_at_ms,
                    duration_ms,
                    &state.config.node_id,
                ) {
                    Ok(timer) => {
                        let st_bg = state.clone();
                        tokio::spawn(async move {
                            broadcast_and_sync(st_bg, SyncKind::Timers).await;
                        });
                        json!({
                            "ok": true,
                            "timer": timer,
                            "fireAtLocal": format_local_hhmm(fire_at_ms, tz),
                            "remaining": format_remaining(duration_ms),
                        })
                    }
                    Err(e) => json!({ "ok": false, "error": e }),
                },
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        "list" => {
            let now = now_unix_ms();
            match state.store.list_timers(false) {
                Ok(list) => {
                    let items: Vec<Value> = list
                        .into_iter()
                        .map(|t| {
                            json!({
                                "id": t.id,
                                "kind": t.kind,
                                "label": t.label,
                                "fireAtLocal": format_local_hhmm(t.fire_at_ms, tz),
                                "remaining": format_remaining(t.fire_at_ms - now),
                            })
                        })
                        .collect();
                    json!({ "ok": true, "timers": items, "count": items.len() })
                }
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        "cancel" => {
            let query = args.get("query").and_then(Value::as_str).unwrap_or("");
            match state.store.cancel_timers(query) {
                Ok(cancelled) => {
                    if !cancelled.is_empty() {
                        let st_bg = state.clone();
                        tokio::spawn(async move {
                            broadcast_and_sync(st_bg, SyncKind::Timers).await;
                        });
                    }
                    json!({ "ok": true, "cancelled": cancelled, "count": cancelled.len() })
                }
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        "snooze" => {
            let query = args.get("query").and_then(Value::as_str).unwrap_or("");
            let minutes = args
                .get("minutes")
                .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                .unwrap_or(5);
            match state.store.snooze_timer(query, minutes) {
                Ok(Some(timer)) => {
                    let st_bg = state.clone();
                    tokio::spawn(async move {
                        broadcast_and_sync(st_bg, SyncKind::Timers).await;
                    });
                    json!({
                        "ok": true,
                        "timer": timer,
                        "fireAtLocal": format_local_hhmm(timer.fire_at_ms, tz),
                    })
                }
                Ok(None) => json!({ "ok": false, "error": "no matching timer to snooze" }),
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        other => json!({
            "ok": false,
            "error": format!("unknown timer action '{other}' (use set, list, cancel, or snooze)")
        }),
    }
}

#[cfg(feature = "server")]
#[derive(serde::Deserialize)]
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

#[cfg(feature = "server")]
fn default_timer_kind() -> String {
    "timer".into()
}

#[cfg(feature = "server")]
#[derive(serde::Deserialize)]
pub struct TimerCancelRequest {
    #[serde(default)]
    pub query: String,
}

#[cfg(feature = "server")]
#[derive(serde::Deserialize)]
pub struct TimerSnoozeRequest {
    #[serde(default)]
    pub query: String,
    #[serde(default = "default_snooze_minutes")]
    pub minutes: u64,
}

#[cfg(feature = "server")]
fn default_snooze_minutes() -> u64 {
    5
}

#[cfg(feature = "server")]
#[derive(serde::Deserialize)]
pub struct TimerListQuery {
    pub all: Option<u8>,
}

#[cfg(feature = "server")]
pub fn routes() -> axum::Router<AppState> {
    axum::Router::new()
        .route(
            "/api/timers",
            axum::routing::get(handle_timers_list).post(handle_timers_create),
        )
        .route("/api/timers/cancel", axum::routing::post(handle_timers_cancel))
        .route("/api/timers/snooze", axum::routing::post(handle_timers_snooze))
}

#[cfg(feature = "server")]
async fn handle_timers_list(
    axum::extract::State(state): axum::extract::State<AppState>,
    axum::extract::Query(query): axum::extract::Query<TimerListQuery>,
) -> impl axum::response::IntoResponse {
    use axum::{http::StatusCode, response::IntoResponse, Json};
    let include_finished = query.all.unwrap_or(0) != 0;
    match state.store.list_timers(include_finished) {
        Ok(timers) => {
            (StatusCode::OK, Json(json!({ "ok": true, "timers": timers }))).into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

#[cfg(feature = "server")]
async fn handle_timers_create(
    axum::extract::State(state): axum::extract::State<AppState>,
    axum::Json(req): axum::Json<TimerCreateRequest>,
) -> impl axum::response::IntoResponse {
    use axum::{http::StatusCode, response::IntoResponse, Json};
    let now = now_unix_ms();
    let (fire_at_ms, duration_ms) = match parse_timer_schedule(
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
    match state.store.create_timer(
        &req.kind,
        &req.label,
        fire_at_ms,
        duration_ms,
        &state.config.node_id,
    ) {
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

#[cfg(feature = "server")]
async fn handle_timers_cancel(
    axum::extract::State(state): axum::extract::State<AppState>,
    axum::Json(req): axum::Json<TimerCancelRequest>,
) -> impl axum::response::IntoResponse {
    use axum::{http::StatusCode, response::IntoResponse, Json};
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

#[cfg(feature = "server")]
async fn handle_timers_snooze(
    axum::extract::State(state): axum::extract::State<AppState>,
    axum::Json(req): axum::Json<TimerSnoozeRequest>,
) -> impl axum::response::IntoResponse {
    use axum::{http::StatusCode, response::IntoResponse, Json};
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_relative_and_wall_clock_schedules() {
        // 2026-12-22 20:00:00 UTC+8
        let tz = 28_800i64;
        let now_local_secs = days_from_civil(2026, 12, 22) * 86_400 + 20 * 3600;
        let now_ms = (now_local_secs - tz) * 1000;

        let (fire_s, dur_s) = parse_timer_schedule("timer", None, Some(90), None, now_ms, tz).unwrap();
        assert_eq!(dur_s, 90_000);
        assert_eq!(fire_s, now_ms + 90_000);

        let (fire_m, dur_m) = parse_timer_schedule("timer", None, None, Some(10.0), now_ms, tz).unwrap();
        assert_eq!(dur_m, 600_000);
        assert_eq!(fire_m, now_ms + 600_000);

        // Same day 21:30
        let (fire_today, dur_today) = parse_timer_schedule("alarm", Some("21:30"), None, None, now_ms, tz).unwrap();
        assert_eq!(dur_today, 90 * 60_000);
        assert_eq!(format_local_hhmm(fire_today, tz), "21:30");

        // Past time 07:30 rolls over to tomorrow
        let (fire_next, dur_next) = parse_timer_schedule("alarm", Some("07:30"), None, None, now_ms, tz).unwrap();
        assert_eq!(dur_next, (11 * 3600 + 30 * 60) * 1000);
        assert_eq!(format_local_hhmm(fire_next, tz), "07:30");

        // Explicit future date
        let (fire_dt, _) = parse_timer_schedule("reminder", Some("2026-12-23 09:00"), None, None, now_ms, tz).unwrap();
        assert_eq!(format_local_hhmm(fire_dt, tz), "09:00");
        assert!(fire_dt > now_ms);

        // Past explicit date rejected
        assert!(parse_timer_schedule("reminder", Some("2026-12-22 19:00"), None, None, now_ms, tz).is_err());
    }

    #[test]
    fn formats_remaining_durations() {
        assert_eq!(format_remaining(0), "00:00");
        assert_eq!(format_remaining(585_000), "09:45");
        assert_eq!(format_remaining(4_500_000), "1h 15m");
    }

    #[test]
    fn local_timer_store_exec_tool_json_handles_schedule_formats_list_and_cancel() {
        let tz = 28_800i64;
        let now_local_secs = days_from_civil(2026, 12, 22) * 86_400 + 20 * 3600;
        let now_ms = (now_local_secs - tz) * 1000;
        let mut store = LocalTimerStore::new("esp32-cube");

        let r1 = store.exec_tool_json(&json!({ "action": "set", "label": "Tea", "inMinutes": 5 }), now_ms, tz);
        assert_eq!(r1["ok"], true);
        assert_eq!(r1["timer"]["durationMs"], 300_000);
        assert_eq!(r1["remaining"], "05:00");

        let r2 = store.exec_tool_json(&json!({ "action": "set", "label": "Egg", "inSeconds": 90 }), now_ms, tz);
        assert_eq!(r2["ok"], true);
        assert_eq!(r2["timer"]["durationMs"], 90_000);

        let r3 = store.exec_tool_json(&json!({ "action": "set", "label": "Stretch", "in_seconds": 30 }), now_ms, tz);
        assert_eq!(r3["ok"], true);
        assert_eq!(r3["timer"]["durationMs"], 30_000);

        let r4 = store.exec_tool_json(&json!({ "action": "set", "kind": "alarm", "label": "Walk", "at": "21:30" }), now_ms, tz);
        assert_eq!(r4["ok"], true);
        assert_eq!(r4["fireAtLocal"], "21:30");

        let list = store.exec_tool_json(&json!({ "action": "list" }), now_ms, tz);
        assert_eq!(list["timers"].as_array().unwrap().len(), 4);

        let bad = store.exec_tool_json(&json!({ "action": "set" }), now_ms, tz);
        assert_eq!(bad["ok"], false);

        let cancel_one = store.exec_tool_json(&json!({ "action": "cancel", "query": "Egg" }), now_ms, tz);
        assert_eq!(cancel_one["removed"], 1);
        assert_eq!(store.list().len(), 3);

        let cancel_all = store.exec_tool_json(&json!({ "action": "cancel", "query": "all" }), now_ms, tz);
        assert_eq!(cancel_all["removed"], 3);
        assert!(store.list().is_empty());
    }
}
