use crate::node::{constant_time_eq, extract_bearer, is_authorized, reload_brain, unauthorized_response, AppState};
use crate::scm::{read_custom_scm_source, save_mayphus_scm, upsert_top_level_form};
use crate::voice::{spawn_display_forward, sync_brain_to_peers};
use axum::{
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        Html, IntoResponse, Response,
    },
    Json,
};
use futures_util::stream;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{convert::Infallible, fs, path::Path, time::Duration};
use tokio::sync::broadcast::error::RecvError;

pub async fn handle_index() -> Html<&'static str> {
    Html(include_str!("web_ui.html"))
}

#[derive(Deserialize)]
pub struct DisplayEventsQuery {
    pub token: Option<String>,
}

#[derive(Deserialize)]
pub struct DisplayPushQuery {
    pub local: Option<u8>,
}

fn is_authorized_with_query(state: &AppState, headers: &HeaderMap, query_token: Option<&str>) -> bool {
    if state.config.admin_token.is_empty() {
        return true;
    }
    let tok = extract_bearer(headers).or_else(|| query_token.map(str::trim).filter(|s| !s.is_empty()));
    let Some(tok) = tok else {
        return false;
    };
    constant_time_eq(tok, &state.config.admin_token) || state.store.verify_token(tok).is_some()
}

pub async fn handle_display_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<DisplayEventsQuery>,
) -> Response {
    if !is_authorized_with_query(&state, &headers, q.token.as_deref()) {
        return unauthorized_response();
    }
    let rx = state.display_tx.subscribe();
    let s = stream::unfold(rx, |mut rx| async move {
        loop {
            match rx.recv().await {
                Ok(val) => {
                    return Some((Ok::<Event, Infallible>(Event::default().data(val.to_string())), rx));
                }
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return None,
            }
        }
    });
    Sse::new(s)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(20)).text("ping"))
        .into_response()
}

pub async fn handle_display_push(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<DisplayPushQuery>,
    Json(body): Json<Value>,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    let valid = body
        .get("a2ui")
        .and_then(|v| v.get("components"))
        .and_then(|v| v.as_array())
        .is_some();
    if !valid {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "a2ui surface with components array required" })),
        )
            .into_response();
    }
    let mut card = body;
    if let Some(obj) = card.as_object_mut() {
        obj.entry("type".to_string()).or_insert_with(|| json!("show_card"));
    }
    if q.local == Some(1) {
        let _ = state.display_tx.send(card);
    } else {
        spawn_display_forward(&state, "tv_show_card", card);
    }
    (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
}

pub async fn handle_display_clear(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<DisplayPushQuery>,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    if q.local == Some(1) {
        let _ = state.display_tx.send(json!({ "type": "clear_card" }));
    } else {
        spawn_display_forward(&state, "tv_clear_card", json!({}));
    }
    (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
}

fn format_hhmm(mins: u16) -> String {
    let h = (mins / 60) % 24;
    let m = mins % 60;
    format!("{h:02}:{m:02}")
}

pub async fn handle_config_get(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    let (city, language, quiet_start, quiet_end) = {
        let brain = state.brain.read().await;
        let prog = &brain.program;
        let city = prog.facts.get("city").cloned().unwrap_or_default();
        let lang = prog.facts.get("language").cloned().unwrap_or_default();
        let (qs, qe) = prog
            .quiet_hours
            .map(|(s, e)| (format_hhmm(s), format_hhmm(e)))
            .unwrap_or_else(|| ("22:30".into(), "07:00".into()));
        (city, lang, qs, qe)
    };
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "nodeId": state.config.node_id,
            "listenAddr": state.config.listen_addr,
            "profile": crate::scm::BUILD_PROFILE,
            "features": state.config.features,
            "voice": state.config.voice,
            "playbackSpeed": state.config.playback_speed,
            "volume": state.config.volume,
            "peers": state.config.peers,
            "tvUrl": state.config.tv_url,
            "geminiKeyConfigured": !state.config.gemini_api_key.trim().is_empty(),
            "needsSetup": state.config.gemini_api_key.trim().is_empty(),
            "city": city,
            "language": language,
            "quietStart": quiet_start,
            "quietEnd": quiet_end,
        })),
    )
        .into_response()
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigSaveRequest {
    pub node_id: Option<String>,
    pub gemini_api_key: Option<String>,
    pub voice: Option<String>,
    pub playback_speed: Option<f32>,
    pub volume: Option<u8>,
    pub peers: Option<Vec<String>>,
    pub tv_url: Option<String>,
    pub city: Option<String>,
    pub language: Option<String>,
    pub quiet_start: Option<String>,
    pub quiet_end: Option<String>,
}

fn set_mode_600(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    let _ = path;
}

pub fn merge_env_lines(existing: &str, updates: &[(&str, String)]) -> String {
    let mut lines: Vec<String> = existing.lines().map(String::from).collect();
    for (key, val) in updates {
        let prefix = format!("{key}=");
        let new_line = format!("{key}={val}");
        if let Some(pos) = lines.iter().position(|l| l.starts_with(&prefix)) {
            lines[pos] = new_line;
        } else {
            lines.push(new_line);
        }
    }
    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

fn scm_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn is_valid_hhmm(s: &str) -> bool {
    let parts: Vec<&str> = s.trim().split(':').collect();
    if parts.len() != 2 {
        return false;
    }
    let (Ok(h), Ok(m)) = (parts[0].parse::<u32>(), parts[1].parse::<u32>()) else {
        return false;
    };
    h < 24 && m < 60
}

pub fn upsert_scm_config_forms(
    source: &str,
    city: Option<&str>,
    language: Option<&str>,
    quiet_start: Option<&str>,
    quiet_end: Option<&str>,
) -> String {
    let mut out = source.to_string();
    if let Some(c) = city.map(str::trim).filter(|s| !s.is_empty()) {
        out = upsert_top_level_form(
            &out,
            "fact",
            "city",
            &format!("(fact city \"{}\")", scm_escape(c)),
        );
    }
    if let Some(l) = language.map(str::trim).filter(|s| !s.is_empty()) {
        out = upsert_top_level_form(
            &out,
            "fact",
            "language",
            &format!("(fact language \"{}\")", scm_escape(l)),
        );
    }
    if let (Some(qs), Some(qe)) = (quiet_start, quiet_end) {
        let (qs, qe) = (qs.trim(), qe.trim());
        if is_valid_hhmm(qs) && is_valid_hhmm(qe) {
            let new_form = format!("(quiet-hours \"{qs}\" \"{qe}\")");
            let mut replaced = false;
            let mut kept: Vec<String> = Vec::new();
            for line in out.lines() {
                if line.trim_start().starts_with("(quiet-hours ") {
                    if !replaced {
                        kept.push(new_form.clone());
                        replaced = true;
                    }
                } else {
                    kept.push(line.to_string());
                }
            }
            if !replaced {
                if !kept.is_empty() && !kept.last().map(|l| l.is_empty()).unwrap_or(true) {
                    kept.push(String::new());
                }
                kept.push(new_form);
            }
            out = kept.join("\n") + "\n";
        }
    }
    out
}

pub async fn handle_config_save(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ConfigSaveRequest>,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    let data_dir = &state.config.data_dir;
    if let Err(e) = fs::create_dir_all(data_dir) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("create data dir: {e}") })),
        )
            .into_response();
    }

    let mut env_updates: Vec<(&str, String)> = Vec::new();
    if let Some(ref id) = req.node_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        env_updates.push(("MAYPHUS_NODE_ID", (*id).to_string()));
    }
    if let Some(ref v) = req.voice.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        env_updates.push(("MAYPHUS_VOICE", (*v).to_string()));
    }
    if let Some(spd) = req.playback_speed {
        env_updates.push(("MAYPHUS_VOICE_PLAYBACK_SPEED", format!("{:.2}", spd.clamp(0.5, 2.0))));
    }
    if let Some(vol) = req.volume {
        env_updates.push(("MAYPHUS_VOICE_VOLUME", vol.min(100).to_string()));
    }
    if let Some(ref peers) = req.peers {
        let joined = peers
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(",");
        env_updates.push(("MAYPHUS_PEERS", joined));
    }
    if let Some(ref u) = req.tv_url {
        env_updates.push(("MAYPHUS_TV_URL", u.trim().trim_end_matches('/').to_string()));
    }

    let mut env_changed = false;
    if !env_updates.is_empty() {
        let env_path = data_dir.join("node.env");
        let existing = fs::read_to_string(&env_path).unwrap_or_default();
        let merged = merge_env_lines(&existing, &env_updates);
        if let Err(e) = fs::write(&env_path, merged) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": format!("write node.env: {e}") })),
            )
                .into_response();
        }
        set_mode_600(&env_path);
        env_changed = true;
    }

    if let Some(key) = req.gemini_api_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let auth_path = data_dir.join("auth.json");
        let mut auth: Value = fs::read_to_string(&auth_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| json!({}));
        if !auth.is_object() {
            auth = json!({});
        }
        auth["google"] = json!({ "key": key });
        match serde_json::to_string_pretty(&auth) {
            Ok(encoded) => {
                if let Err(e) = fs::write(&auth_path, encoded) {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({ "ok": false, "error": format!("write auth.json: {e}") })),
                    )
                        .into_response();
                }
                set_mode_600(&auth_path);
                env_changed = true;
            }
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "ok": false, "error": format!("encode auth.json: {e}") })),
                )
                    .into_response();
            }
        }
    }

    let scm_requested = req.city.is_some()
        || req.language.is_some()
        || (req.quiet_start.is_some() && req.quiet_end.is_some());
    let brain_rev = if scm_requested {
        let cur = read_custom_scm_source(data_dir);
        let updated = upsert_scm_config_forms(
            &cur,
            req.city.as_deref(),
            req.language.as_deref(),
            req.quiet_start.as_deref(),
            req.quiet_end.as_deref(),
        );
        if let Err(e) = save_mayphus_scm(data_dir, &updated) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": e })),
            )
                .into_response();
        }
        let rev = reload_brain(&state).await;
        sync_brain_to_peers(&state, &rev).await;
        rev
    } else {
        state.brain.read().await.rev.clone()
    };

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "brainRev": brain_rev,
            "restartRecommended": env_changed
        })),
    )
        .into_response()
}

pub async fn handle_mcp_config_get(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    let path = state.config.data_dir.join("mcp.json");
    let content = fs::read_to_string(&path)
        .unwrap_or_else(|_| "{\n  \"mcpServers\": {}\n}\n".to_string());
    let loaded_tools = state
        .local_tools
        .iter()
        .filter(|t| {
            t.get("name")
                .and_then(|v| v.as_str())
                .is_some_and(|n| n.starts_with("mcp_"))
        })
        .count();
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "content": content,
            "loadedTools": loaded_tools,
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
pub struct McpConfigSaveRequest {
    pub content: String,
}

pub fn validate_mcp_config_json(raw: &str) -> Result<String, String> {
    let parsed: crate::mcp::McpConfigFile =
        serde_json::from_str(raw).map_err(|e| format!("invalid mcp.json: {e}"))?;
    let val: Value = serde_json::from_str(raw).map_err(|e| format!("invalid JSON: {e}"))?;
    let _ = parsed;
    serde_json::to_string_pretty(&val)
        .map(|s| s + "\n")
        .map_err(|e| format!("format json: {e}"))
}

pub async fn handle_mcp_config_save(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<McpConfigSaveRequest>,
) -> Response {
    if !is_authorized(&state, &headers) {
        return unauthorized_response();
    }
    let formatted = match validate_mcp_config_json(&req.content) {
        Ok(s) => s,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": e })),
            )
                .into_response();
        }
    };
    let path = state.config.data_dir.join("mcp.json");
    if let Err(e) = fs::create_dir_all(&state.config.data_dir) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response();
    }
    if let Err(e) = fs::write(&path, formatted) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response();
    }
    set_mode_600(&path);
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "restartRecommended": true })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_env_lines_preserving_untouched_keys() {
        let existing = "MAYPHUS_NODE_ID=old\nMAYPHUS_ADMIN_TOKEN=secret\n";
        let merged = merge_env_lines(
            existing,
            &[
                ("MAYPHUS_NODE_ID", "dot-niece".into()),
                ("MAYPHUS_VOICE", "Aoede".into()),
            ],
        );
        assert!(merged.contains("MAYPHUS_NODE_ID=dot-niece\n"));
        assert!(merged.contains("MAYPHUS_ADMIN_TOKEN=secret\n"));
        assert!(merged.contains("MAYPHUS_VOICE=Aoede\n"));
        assert_eq!(merged.matches("MAYPHUS_NODE_ID=").count(), 1);
    }

    #[test]
    fn upserts_scm_facts_and_quiet_hours_without_clobbering_rules() {
        let src = "(fact city \"OldCity\")\n(rule r1 (at sunrise) (do (ha-call \"light\" \"turn_on\" \"light.a\")))\n(quiet-hours \"23:00\" \"07:00\")\n";
        let updated = upsert_scm_config_forms(
            src,
            Some("Hangzhou"),
            Some("zh"),
            Some("21:30"),
            Some("07:30"),
        );
        assert!(updated.contains("(fact city \"Hangzhou\")"));
        assert!(updated.contains("(fact language \"zh\")"));
        assert!(updated.contains("(quiet-hours \"21:30\" \"07:30\")"));
        assert!(updated.contains("(rule r1 (at sunrise)"));
        assert_eq!(updated.matches("(quiet-hours ").count(), 1);
    }

    #[test]
    fn validates_mcp_config_json() {
        assert!(validate_mcp_config_json("{not json").is_err());
        assert!(validate_mcp_config_json(r#"{"mcpServers":"bad"}"#).is_err());
        let ok = validate_mcp_config_json(
            r#"{"mcpServers":{"cal":{"url":"http://127.0.0.1:8080/mcp"}}}"#,
        )
        .expect("valid mcp json");
        assert!(ok.contains("mcpServers"));
        assert!(ok.contains("http://127.0.0.1:8080/mcp"));
    }

    #[tokio::test]
    async fn display_tx_receives_spawn_display_forward_events() {
        let dir = std::env::temp_dir().join(format!("mayphus-webui-tx-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = std::sync::Arc::new(crate::store::NodeStore::open(&dir).expect("store"));
        let mut cfg = crate::config::NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        let (display_tx, mut rx) = tokio::sync::broadcast::channel(8);
        let state = AppState {
            config: cfg,
            store,
            #[cfg(feature = "jobs")]
            jobs: std::sync::Arc::new(crate::jobs::JobStore::open(&dir).expect("jobs")),
            brain: std::sync::Arc::new(tokio::sync::RwLock::new(
                crate::scm::CompiledBrain::load(&dir),
            )),
            http: reqwest::Client::new(),
            peers: std::sync::Arc::new(tokio::sync::RwLock::new(std::collections::HashMap::new())),
            peer_senders: std::sync::Arc::new(tokio::sync::RwLock::new(
                std::collections::HashMap::new(),
            )),
            pending_calls: std::sync::Arc::new(tokio::sync::RwLock::new(
                std::collections::HashMap::new(),
            )),
            diagnostics: std::sync::Arc::new(tokio::sync::RwLock::new(
                crate::node::NodeDiagnostics::default(),
            )),
            local_tools: std::sync::Arc::new(vec![]),
            tool_executor: None,
            display_tx,
        };
        let card = crate::a2ui::build_notice_surface("notice", "INFO", "Hi", "Ready", "#3B82F6", 10);
        spawn_display_forward(&state, "tv_show_card", card.clone());
        let ev1 = rx.recv().await.expect("show_card event");
        assert_eq!(ev1["type"], "show_card");
        assert_eq!(ev1["a2ui"]["version"], "0.8");

        spawn_display_forward(&state, "tv_clear_card", json!({}));
        let ev2 = rx.recv().await.expect("clear_card event");
        assert_eq!(ev2["type"], "clear_card");
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn display_push_and_clear_local_broadcast_without_peer_loop() {
        let dir = std::env::temp_dir().join(format!("mayphus-webui-local-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = std::sync::Arc::new(crate::store::NodeStore::open(&dir).expect("store"));
        let mut cfg = crate::config::NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        cfg.admin_token.clear();
        let (display_tx, mut rx) = tokio::sync::broadcast::channel(8);
        let state = AppState {
            config: cfg,
            store,
            #[cfg(feature = "jobs")]
            jobs: std::sync::Arc::new(crate::jobs::JobStore::open(&dir).expect("jobs")),
            brain: std::sync::Arc::new(tokio::sync::RwLock::new(
                crate::scm::CompiledBrain::load(&dir),
            )),
            http: reqwest::Client::new(),
            peers: std::sync::Arc::new(tokio::sync::RwLock::new(std::collections::HashMap::new())),
            peer_senders: std::sync::Arc::new(tokio::sync::RwLock::new(
                std::collections::HashMap::new(),
            )),
            pending_calls: std::sync::Arc::new(tokio::sync::RwLock::new(
                std::collections::HashMap::new(),
            )),
            diagnostics: std::sync::Arc::new(tokio::sync::RwLock::new(
                crate::node::NodeDiagnostics::default(),
            )),
            local_tools: std::sync::Arc::new(vec![]),
            tool_executor: None,
            display_tx,
        };

        let bad_resp = handle_display_push(
            State(state.clone()),
            HeaderMap::new(),
            Query(DisplayPushQuery { local: Some(1) }),
            Json(json!({ "title": "not a2ui" })),
        )
        .await;
        assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

        let card = crate::a2ui::build_notice_surface("notice", "INFO", "Hi", "Local", "#3B82F6", 10);
        let ok_resp = handle_display_push(
            State(state.clone()),
            HeaderMap::new(),
            Query(DisplayPushQuery { local: Some(1) }),
            Json(card),
        )
        .await;
        assert_eq!(ok_resp.status(), StatusCode::OK);
        let ev1 = rx.recv().await.expect("local show_card event");
        assert_eq!(ev1["type"], "show_card");
        assert_eq!(ev1["a2ui"]["version"], "0.8");

        let clr_resp = handle_display_clear(
            State(state),
            HeaderMap::new(),
            Query(DisplayPushQuery { local: Some(1) }),
        )
        .await;
        assert_eq!(clr_resp.status(), StatusCode::OK);
        let ev2 = rx.recv().await.expect("local clear_card event");
        assert_eq!(ev2["type"], "clear_card");
        let _ = fs::remove_dir_all(&dir);
    }
}
