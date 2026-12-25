use crate::config::{merge_env_lines, set_mode_600};
use crate::node::AppState;
use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::fs;

pub async fn handle_config_get(State(state): State<AppState>) -> Response {
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "nodeId": state.config.node_id,
            "listenAddr": state.config.listen_addr,
            "features": state.config.features,
            "voice": state.config.voice,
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
}
