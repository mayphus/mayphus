use axum::{
    extract::{Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        Html, IntoResponse, Response,
    },
    routing::{get, post},
    Json, Router,
};
use futures_util::stream;
use mayphus::node::{
    constant_time_eq, extract_bearer, forward_display_sync, spawn_display_forward,
    unauthorized_response, AppState,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{convert::Infallible, time::Duration};
use tokio::sync::broadcast::error::RecvError;

pub fn public_routes() -> Router<AppState> {
    Router::new()
        .route("/", get(handle_index))
        .route("/display", get(handle_display))
        // SSE/frame endpoints authenticate via Bearer header or `?token=` query param.
        .route("/api/display/events", get(handle_display_events))
        .route("/api/display/frame", get(handle_display_frame))
}

pub fn protected_routes() -> Router<AppState> {
    Router::new()
        .route("/api/display/card", post(handle_display_push))
        .route("/api/display/clear", post(handle_display_clear))
        .route("/api/a2ui/action", post(handle_a2ui_action))
}

pub async fn handle_index() -> Html<&'static str> {
    Html(include_str!("../assets/web_ui.html"))
}

pub async fn handle_display() -> Html<&'static str> {
    Html(include_str!("../assets/display_ui.html"))
}

#[derive(Deserialize)]
pub struct DisplayEventsQuery {
    pub token: Option<String>,
}

#[derive(Deserialize)]
pub struct DisplayFrameQuery {
    pub w: Option<u32>,
    pub h: Option<u32>,
    pub fmt: Option<String>,
    pub token: Option<String>,
}

#[derive(Deserialize)]
pub struct DisplayPushQuery {
    pub local: Option<u8>,
}

#[derive(Deserialize)]
pub struct A2uiActionRequest {
    pub name: String,
    #[serde(default)]
    pub context: Value,
}

fn is_authorized_with_query(
    state: &AppState,
    headers: &HeaderMap,
    query_token: Option<&str>,
) -> bool {
    if state.config.admin_token.is_empty() {
        return true;
    }
    let tok = extract_bearer(headers)
        .or_else(|| query_token.map(str::trim).filter(|s| !s.is_empty()));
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

pub async fn handle_display_frame(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<DisplayFrameQuery>,
) -> Response {
    if !is_authorized_with_query(&state, &headers, q.token.as_deref()) {
        return unauthorized_response();
    }
    let Some(card) = state.display.active_card() else {
        return StatusCode::NO_CONTENT.into_response();
    };
    let w = q.w.unwrap_or(240).clamp(64, 480);
    let h = q.h.unwrap_or(240).clamp(64, 480);
    let want_png = q
        .fmt
        .as_deref()
        .map(|s| s.eq_ignore_ascii_case("png"))
        .unwrap_or(false);
    let gen = state.display.generation();
    let now_ms = mayphus::types::now_unix_ms();

    let rendered = tokio::task::spawn_blocking(move || {
        let (img, meta) = crate::frame::render_card_rgba(&card, w, h, now_ms)?;
        let bytes = if want_png {
            crate::frame::rgba_to_png(&img).ok()?
        } else {
            crate::frame::rgba_to_rgb565_be(&img)
        };
        Some((bytes, meta))
    })
    .await
    .ok()
    .flatten();

    let Some((bytes, meta)) = rendered else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": "frame render failed" })),
        )
            .into_response();
    };

    let content_type = if want_png {
        "image/png"
    } else {
        "application/octet-stream"
    };
    let mut resp = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "no-store")
        .header("X-Mayphus-Generation", gen.to_string())
        .header("X-Mayphus-Ttl-Secs", meta.ttl_secs.to_string())
        .header("X-Mayphus-Countdown", if meta.countdown { "1" } else { "0" })
        .header("X-Mayphus-Card-Kind", meta.kind);
    if let Ok(built) = resp.body(axum::body::Body::from(bytes)) {
        built
    } else {
        resp = Response::builder().status(StatusCode::INTERNAL_SERVER_ERROR);
        resp.body(axum::body::Body::empty()).unwrap()
    }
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
        obj.entry("type".to_string())
            .or_insert_with(|| json!("show_card"));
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
    let report = forward_display_sync(&state, "display_show_card", card).await;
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
    let report = forward_display_sync(&state, "display_clear_card", json!({})).await;
    let status = if report.get("ok").and_then(Value::as_bool) == Some(true) {
        StatusCode::OK
    } else {
        StatusCode::BAD_GATEWAY
    };
    (status, Json(report)).into_response()
}

pub async fn handle_a2ui_action(
    State(state): State<AppState>,
    Json(req): Json<A2uiActionRequest>,
) -> impl IntoResponse {
    let res = crate::actions::execute_a2ui_action(&state, &req.name, &req.context).await;
    if res.get("clearCard").and_then(|v| v.as_bool()) == Some(true) {
        spawn_display_forward(&state, "display_clear_card", json!({}));
    } else if let Some(card) = res.get("card").cloned() {
        spawn_display_forward(&state, "display_show_card", card);
    }
    let status = if res.get("ok").and_then(|v| v.as_bool()) == Some(true) {
        StatusCode::OK
    } else {
        StatusCode::BAD_REQUEST
    };
    (status, Json(res)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use mayphus::node::{DisplayHandle, NodeDiagnostics};
    use std::fs;

    fn test_state(tag: &str, admin_token: &str) -> (AppState, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("mayphus-webui-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = std::sync::Arc::new(mayphus::store::NodeStore::open(&dir).expect("store"));
        let mut cfg = mayphus::config::NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        cfg.admin_token = admin_token.to_string();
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
            diagnostics: std::sync::Arc::new(tokio::sync::RwLock::new(NodeDiagnostics::default())),
            local_tools: std::sync::Arc::new(std::sync::RwLock::new(vec![])),
            tool_executor: None,
            display: DisplayHandle::new(),
            ui: crate::hooks(),
            skills: vec![],
            shutdown_rx: tokio::sync::watch::channel(false).1,
        };
        (state, dir)
    }

    #[tokio::test]
    async fn display_tx_receives_spawn_display_forward_events() {
        let (state, dir) = test_state("tx", "");
        let mut rx = state.display.subscribe();
        let card = crate::a2ui::build_notice_surface("notice", "INFO", "Hi", "Ready", "#3B82F6", 10);
        spawn_display_forward(&state, "display_show_card", card);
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
        let (state, dir) = test_state("local", "");
        let mut rx = state.display.subscribe();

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
        let (state, dir) = test_state("replay", "");
        let card =
            crate::a2ui::build_notice_surface("weather", "20°", "Hangzhou", "Sunny", "#3B82F6", 15);
        state.display.show_card(card);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, mayphus::http::build_router(state)).await;
        });

        let mut stream = reqwest::Client::new()
            .get(format!("http://{addr}/api/display/events"))
            .send()
            .await
            .unwrap();
        assert_eq!(stream.status(), StatusCode::OK);
        let chunk = tokio::time::timeout(Duration::from_secs(2), stream.chunk())
            .await
            .expect("replay timeout")
            .expect("chunk ok")
            .expect("chunk bytes");
        let text = String::from_utf8_lossy(&chunk);
        assert!(
            text.contains("show_card"),
            "expected replayed show_card: {text}"
        );
        assert!(text.contains("Hangzhou"), "expected card payload: {text}");

        srv.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn display_push_reports_honest_delivery_status() {
        let (state, dir) = test_state("sync", "");
        let display = state.display.clone();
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

    #[tokio::test]
    async fn sse_route_enforces_auth_and_accepts_query_token() {
        let (state, dir) = test_state("sse-auth", "secret-tok");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, mayphus::http::build_router(state)).await;
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        let sse_unauth = client
            .get(format!("{base}/api/display/events"))
            .send()
            .await
            .unwrap();
        assert_eq!(sse_unauth.status(), StatusCode::UNAUTHORIZED);

        let sse_auth = client
            .get(format!("{base}/api/display/events?token=secret-tok"))
            .send()
            .await
            .unwrap();
        assert_eq!(sse_auth.status(), StatusCode::OK);
        drop(sse_auth);

        srv.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn display_frame_returns_204_when_empty_and_rgb565_when_active() {
        let (state, dir) = test_state("frame", "tok");
        let display = state.display.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, mayphus::http::build_router(state)).await;
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        let unauth = client
            .get(format!("{base}/api/display/frame"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        let empty = client
            .get(format!("{base}/api/display/frame?token=tok"))
            .send()
            .await
            .unwrap();
        assert_eq!(empty.status(), StatusCode::NO_CONTENT);

        let card = crate::a2ui::build_notice_surface("notice", "Hi", "你好 ESP32", "Ready", "#3B82F6", 20);
        display.show_card(card);

        let ok = client
            .get(format!("{base}/api/display/frame?w=240&h=240&fmt=rgb565&token=tok"))
            .send()
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK);
        assert_eq!(
            ok.headers()
                .get("x-mayphus-card-kind")
                .and_then(|v| v.to_str().ok()),
            Some("notice")
        );
        let bytes = ok.bytes().await.unwrap();
        assert_eq!(bytes.len(), 240 * 240 * 2);

        srv.abort();
        let _ = fs::remove_dir_all(&dir);
    }
}
