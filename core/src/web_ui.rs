use crate::config::{merge_env_lines, set_mode_600};
use crate::node::{constant_time_eq, extract_bearer, unauthorized_response, AppState};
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
use std::{convert::Infallible, fs, time::Duration};
use tokio::sync::broadcast::error::RecvError;

pub async fn handle_index() -> Html<&'static str> {
    Html(include_str!("web_ui.html"))
}

pub async fn handle_display() -> Html<&'static str> {
    Html(include_str!("display_ui.html"))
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
    let rx = state.display.subscribe();
    let initial = state.display.active_card();
    let shutdown_rx = state.shutdown_rx.clone();
    let s = stream::unfold(
        (initial, rx, shutdown_rx),
        |(mut initial, mut rx, mut shutdown_rx)| async move {
            if let Some(card) = initial.take() {
                return Some((
                    Ok::<Event, Infallible>(Event::default().data(card.to_string())),
                    (initial, rx, shutdown_rx),
                ));
            }
            if *shutdown_rx.borrow() {
                return None;
            }
            loop {
                tokio::select! {
                    _ = shutdown_rx.changed() => return None,
                    res = rx.recv() => match res {
                        Ok(val) => {
                            return Some((
                                Ok::<Event, Infallible>(Event::default().data(val.to_string())),
                                (initial, rx, shutdown_rx),
                            ));
                        }
                        Err(RecvError::Lagged(_)) => continue,
                        Err(RecvError::Closed) => return None,
                    },
                }
            }
        },
    );
    Sse::new(s)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(20)).text("ping"))
        .into_response()
}

pub async fn handle_display_push(
    State(state): State<AppState>,
    Query(q): Query<DisplayPushQuery>,
    Json(body): Json<Value>,
) -> Response {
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
        state.display.show_card(card);
        let subs = state.display.subscriber_count();
        return (
            StatusCode::OK,
            Json(json!({ "ok": true, "localSubscribers": subs, "visible": subs > 0 })),
        )
            .into_response();
    }
    let report = crate::node::forward_display_sync(&state, "display_show_card", card).await;
    let status = if report.get("ok").and_then(Value::as_bool) == Some(true) {
        StatusCode::OK
    } else {
        StatusCode::BAD_GATEWAY
    };
    (status, Json(report)).into_response()
}

pub async fn handle_display_clear(
    State(state): State<AppState>,
    Query(q): Query<DisplayPushQuery>,
) -> Response {
    if q.local == Some(1) {
        state.display.clear_card();
        return (
            StatusCode::OK,
            Json(json!({ "ok": true, "localSubscribers": state.display.subscriber_count() })),
        )
            .into_response();
    }
    let report = crate::node::forward_display_sync(&state, "display_clear_card", json!({})).await;
    let status = if report.get("ok").and_then(Value::as_bool) == Some(true) {
        StatusCode::OK
    } else {
        StatusCode::BAD_GATEWAY
    };
    (status, Json(report)).into_response()
}

pub async fn handle_config_get(State(state): State<AppState>) -> Response {
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "nodeId": state.config.node_id,
            "listenAddr": state.config.listen_addr,
            "features": state.config.features,
            "voice": state.config.voice,
            "playbackSpeed": state.config.playback_speed,
            "volume": state.config.volume,
            "peers": state.config.peers,
            "geminiKeyConfigured": !state.config.gemini_api_key.trim().is_empty(),
            "needsSetup": state.config.gemini_api_key.trim().is_empty(),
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
}

pub async fn handle_config_save(
    State(state): State<AppState>,
    Json(req): Json<ConfigSaveRequest>,
) -> Response {
    let data_dir = &state.config.data_dir;
    if let Err(e) = fs::create_dir_all(data_dir) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("create data dir: {e}") })),
        )
            .into_response();
    }

    let mut env_updates: Vec<(&str, String)> = Vec::new();
    if let Some(id) = req.node_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        env_updates.push(("MAYPHUS_NODE_ID", id.to_string()));
    }
    if let Some(v) = req.voice.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        env_updates.push(("MAYPHUS_GEMINI_LIVE_VOICE", v.to_string()));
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

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "restartRecommended": env_changed
        })),
    )
        .into_response()
}

pub async fn handle_mcp_config_get(State(state): State<AppState>) -> Response {
    let path = state.config.data_dir.join("mcp.json");
    let content = fs::read_to_string(&path)
        .unwrap_or_else(|_| "{\n  \"mcpServers\": {}\n}\n".to_string());
    let loaded_tools = state
        .local_tools_snapshot()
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
    Json(req): Json<McpConfigSaveRequest>,
) -> Response {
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
                ("MAYPHUS_GEMINI_LIVE_VOICE", "Aoede".into()),
            ],
        );
        assert!(merged.contains("MAYPHUS_NODE_ID=dot-niece\n"));
        assert!(merged.contains("MAYPHUS_ADMIN_TOKEN=secret\n"));
        assert!(merged.contains("MAYPHUS_GEMINI_LIVE_VOICE=Aoede\n"));
        assert_eq!(merged.matches("MAYPHUS_NODE_ID=").count(), 1);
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
        use crate::node::spawn_display_forward;
        let dir = std::env::temp_dir().join(format!("mayphus-webui-tx-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = std::sync::Arc::new(crate::store::NodeStore::open(&dir).expect("store"));
        let mut cfg = crate::config::NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        let display = crate::node::DisplayHandle::new();
        let mut rx = display.subscribe();
        let state = AppState {
            config: cfg,
            store,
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
            local_tools: std::sync::Arc::new(std::sync::RwLock::new(vec![])),
            tool_executor: None,
            display,
            shutdown_rx: tokio::sync::watch::channel(false).1,
        };
        let card = crate::a2ui::build_notice_surface("notice", "INFO", "Hi", "Ready", "#3B82F6", 10);
        spawn_display_forward(&state, "display_show_card", card.clone());
        let ev1 = rx.recv().await.expect("show_card event");
        assert_eq!(ev1["type"], "show_card");
        assert_eq!(ev1["a2ui"]["version"], "0.8");
        assert_eq!(
            state.display.active_card().expect("retained active card")["type"],
            "show_card"
        );

        spawn_display_forward(&state, "display_clear_card", json!({}));
        let ev2 = rx.recv().await.expect("clear_card event");
        assert_eq!(ev2["type"], "clear_card");
        assert!(state.display.active_card().is_none());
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
        let display = crate::node::DisplayHandle::new();
        let mut rx = display.subscribe();
        let state = AppState {
            config: cfg,
            store,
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
            local_tools: std::sync::Arc::new(std::sync::RwLock::new(vec![])),
            tool_executor: None,
            display,
            shutdown_rx: tokio::sync::watch::channel(false).1,
        };

        let bad_resp = handle_display_push(
            State(state.clone()),
            Query(DisplayPushQuery { local: Some(1) }),
            Json(json!({ "title": "not a2ui" })),
        )
        .await;
        assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

        let card = crate::a2ui::build_notice_surface("notice", "INFO", "Hi", "Local", "#3B82F6", 10);
        let ok_resp = handle_display_push(
            State(state.clone()),
            Query(DisplayPushQuery { local: Some(1) }),
            Json(card),
        )
        .await;
        assert_eq!(ok_resp.status(), StatusCode::OK);
        let ev1 = rx.recv().await.expect("local show_card event");
        assert_eq!(ev1["type"], "show_card");
        assert_eq!(ev1["a2ui"]["version"], "0.8");
        assert!(state.display.active_card().is_some());

        let clr_resp = handle_display_clear(
            State(state.clone()),
            Query(DisplayPushQuery { local: Some(1) }),
        )
        .await;
        assert_eq!(clr_resp.status(), StatusCode::OK);
        let ev2 = rx.recv().await.expect("local clear_card event");
        assert_eq!(ev2["type"], "clear_card");
        assert!(state.display.active_card().is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn display_events_replays_active_card_to_late_subscriber() {
        let dir = std::env::temp_dir().join(format!("mayphus-webui-replay-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = std::sync::Arc::new(crate::store::NodeStore::open(&dir).expect("store"));
        let mut cfg = crate::config::NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        cfg.admin_token.clear();
        let display = crate::node::DisplayHandle::new();
        let state = AppState {
            config: cfg,
            store,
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
            local_tools: std::sync::Arc::new(std::sync::RwLock::new(vec![])),
            tool_executor: None,
            display,
            shutdown_rx: tokio::sync::watch::channel(false).1,
        };

        let card = crate::a2ui::build_notice_surface("weather", "20°", "Hangzhou", "Sunny", "#3B82F6", 15);
        state.display.show_card(card);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, crate::http::build_router(state)).await;
        });

        let resp = reqwest::Client::new()
            .get(format!("http://{addr}/api/display/events"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let mut stream = resp;
        let chunk = tokio::time::timeout(Duration::from_secs(2), stream.chunk())
            .await
            .expect("replay timeout")
            .expect("chunk ok")
            .expect("chunk bytes");
        let text = String::from_utf8_lossy(&chunk);
        assert!(text.contains("show_card"), "expected replayed show_card: {text}");
        assert!(text.contains("Hangzhou"), "expected card payload: {text}");

        srv.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn display_push_reports_honest_delivery_status() {
        let dir = std::env::temp_dir().join(format!("mayphus-webui-sync-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = std::sync::Arc::new(crate::store::NodeStore::open(&dir).expect("store"));
        let mut cfg = crate::config::NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        cfg.admin_token.clear();
        let display = crate::node::DisplayHandle::new();
        let state = AppState {
            config: cfg,
            store,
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
            local_tools: std::sync::Arc::new(std::sync::RwLock::new(vec![])),
            tool_executor: None,
            display: display.clone(),
            shutdown_rx: tokio::sync::watch::channel(false).1,
        };

        let card = crate::a2ui::build_notice_surface("notice", "INFO", "Hi", "Sync", "#3B82F6", 10);
        // No local subscribers and no display peers -> 502 with ok: false
        let fail_resp = handle_display_push(
            State(state.clone()),
            Query(DisplayPushQuery { local: None }),
            Json(card.clone()),
        )
        .await;
        assert_eq!(fail_resp.status(), StatusCode::BAD_GATEWAY);
        let fail_bytes = axum::body::to_bytes(fail_resp.into_body(), 1024 * 64)
            .await
            .unwrap();
        let fail_json: Value = serde_json::from_slice(&fail_bytes).unwrap();
        assert_eq!(fail_json["ok"], false);
        assert_eq!(fail_json["visible"], false);
        assert_eq!(fail_json["localSubscribers"], 0);

        // With an active local subscriber -> 200 with ok: true, localSubscribers: 1, visible: true
        let _rx = display.subscribe();
        let ok_resp = handle_display_push(
            State(state),
            Query(DisplayPushQuery { local: None }),
            Json(card),
        )
        .await;
        assert_eq!(ok_resp.status(), StatusCode::OK);
        let ok_bytes = axum::body::to_bytes(ok_resp.into_body(), 1024 * 64)
            .await
            .unwrap();
        let ok_json: Value = serde_json::from_slice(&ok_bytes).unwrap();
        assert_eq!(ok_json["ok"], true);
        assert_eq!(ok_json["visible"], true);
        assert_eq!(ok_json["localSubscribers"], 1);

        let _ = fs::remove_dir_all(&dir);
    }
}
