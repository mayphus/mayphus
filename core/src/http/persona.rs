use crate::node::AppState;
use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
pub struct PersonaUpdateRequest {
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub params: Option<std::collections::BTreeMap<String, Value>>,
    #[serde(default)]
    pub reset: bool,
}

pub async fn handle_persona_get(State(state): State<AppState>) -> Json<Value> {
    let catalog = state.persona_catalog();
    let (spec, active) = state.active_persona();
    let uses_qwen = state.config.uses_qwen_voice();
    let default_voice = &state.config.voice;
    Json(json!({
        "ok": true,
        "active": crate::persona::persona_active_json(&spec, &active, uses_qwen, default_voice),
        "personas": crate::persona::persona_catalog_json(&catalog, uses_qwen, default_voice),
    }))
}

pub async fn handle_persona_set(
    State(state): State<AppState>,
    Json(req): Json<PersonaUpdateRequest>,
) -> Response {
    let role = req.role.as_deref().or(req.id.as_deref());
    let param_map = req
        .params
        .as_ref()
        .map(crate::persona::parse_param_patch)
        .unwrap_or_default();
    let patch_opt = if param_map.is_empty() {
        None
    } else {
        Some(&param_map)
    };
    match state.apply_persona_update(role, patch_opt, req.reset).await {
        Ok((spec, active, changed)) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "changed": changed,
                "active": crate::persona::persona_active_json(
                    &spec,
                    &active,
                    state.config.uses_qwen_voice(),
                    &state.config.voice,
                ),
                "greeting": spec.greeting,
            })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}
