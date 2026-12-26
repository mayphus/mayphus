use crate::node::AppState;
use axum::{
    extract::{Request, State},
    http::{header, HeaderMap, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
pub struct EnrollRequest {
    #[serde(rename = "nodeId")]
    pub node_id: String,
    pub name: Option<String>,
    #[serde(rename = "deviceKind")]
    pub device_kind: Option<String>,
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
    is_authorized_with_query(state, headers, None)
}

pub fn is_authorized_with_query(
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

pub fn unauthorized_response() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({ "ok": false, "error": "unauthorized" })),
    )
        .into_response()
}

pub async fn require_auth(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    if !is_authorized(&state, req.headers()) {
        return unauthorized_response();
    }
    next.run(req).await
}

pub async fn handle_enroll(
    State(state): State<AppState>,
    Json(req): Json<EnrollRequest>,
) -> impl IntoResponse {
    let name = req.name.as_deref().unwrap_or(&req.node_id);
    let kind = req.device_kind.as_deref().unwrap_or("device");
    match state.store.enroll_device(&req.node_id, name, kind) {
        Ok(token) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "token": token,
                "device": { "id": req.node_id, "name": name, "deviceKind": kind }
            })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

pub async fn handle_auth_status(State(state): State<AppState>, headers: HeaderMap) -> Json<Value> {
    let token = extract_bearer(&headers);
    if !state.config.admin_token.is_empty() {
        if let Some(tok) = token {
            if constant_time_eq(tok, &state.config.admin_token) {
                return Json(json!({
                    "authenticated": true,
                    "role": "admin",
                    "deviceId": Value::Null,
                }));
            }
        }
    }
    let device_id = token.and_then(|tok| state.store.verify_token(tok));
    Json(json!({
        "authenticated": device_id.is_some(),
        "role": if device_id.is_some() { "device" } else { "public" },
        "deviceId": device_id,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::NodeConfig;
    use crate::store::NodeStore;
    use std::sync::Arc;

    #[test]
    fn auth_respects_admin_and_device_tokens() {
        let dir = std::env::temp_dir().join(format!("mayphus-auth-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(NodeStore::open(&dir).expect("store"));
        let dev_tok = store.enroll_device("mi8", "Mi 8", "android").expect("enroll");
        let mut cfg = NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        cfg.admin_token = String::new();

        let state = AppState::new(cfg.clone(), store.clone());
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
        assert!(is_authorized_with_query(&locked, &empty, Some("secret-admin")));
        assert!(!is_authorized_with_query(&locked, &empty, Some("wrong")));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
