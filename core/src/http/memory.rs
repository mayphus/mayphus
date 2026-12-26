use crate::mesh::{broadcast_and_sync, SyncKind};
use crate::node::AppState;
use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
pub struct MemoryWriteRequest {
    pub note: String,
    #[serde(default)]
    pub tier: Option<String>,
}

#[derive(Deserialize)]
pub struct MemoryConsolidateRequest {
    #[serde(default)]
    pub apply: bool,
}

#[derive(Deserialize)]
pub struct MemoryForgetRequest {
    pub query: String,
}

#[derive(Deserialize)]
pub struct MemoryQuery {
    pub since: Option<i64>,
}

pub async fn handle_memory_read(
    State(state): State<AppState>,
    Query(query): Query<MemoryQuery>,
) -> impl IntoResponse {
    let since_ms = query.since.unwrap_or(0);
    let records = state.store.list_memory_records(since_ms, 500).unwrap_or_default();
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "content": state.store.read_memory(),
            "records": records
        })),
    )
        .into_response()
}

pub async fn handle_memory_write(
    State(state): State<AppState>,
    Json(req): Json<MemoryWriteRequest>,
) -> impl IntoResponse {
    let add_res = state.store.append_message("memory", "system", &req.note).and_then(|_| {
        if let Some(ref tier) = req.tier {
            state.store.add_memory_tiered(&req.note, "api", tier)
        } else {
            state.store.add_memory(&req.note, "api")
        }
    });
    match add_res {
        Ok(inserted) => {
            if inserted {
                let st_bg = state.clone();
                tokio::spawn(async move {
                    broadcast_and_sync(st_bg, SyncKind::Memories).await;
                });
            }
            (StatusCode::OK, Json(json!({ "ok": true, "inserted": inserted }))).into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": err })),
        )
            .into_response(),
    }
}

pub async fn handle_memory_consolidate(
    State(state): State<AppState>,
    body: Option<Json<MemoryConsolidateRequest>>,
) -> impl IntoResponse {
    let apply = body.map(|b| b.apply).unwrap_or(false);
    let records = match state.store.list_memory_records(0, 200) {
        Ok(r) => r,
        Err(err) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": err })),
            )
                .into_response();
        }
    };
    let known_context = state.known_context().await;
    let llm = state.config.text_llm_config();
    if !llm.is_configured() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "no LLM API key configured for memory consolidation" })),
        )
            .into_response();
    }
    let actions = match crate::llm::propose_memory_consolidation(
        &state.http,
        llm,
        &records,
        &known_context,
    )
    .await
    {
        Ok(a) => a,
        Err(err) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "ok": false, "error": err })),
            )
                .into_response();
        }
    };
    let report = if apply && !actions.is_empty() {
        match crate::llm::apply_consolidation_actions(&state.store, &actions) {
            Ok(r) => {
                let st_bg = state.clone();
                tokio::spawn(async move {
                    broadcast_and_sync(st_bg, SyncKind::Memories).await;
                });
                Some(r)
            }
            Err(err) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "ok": false, "error": err })),
                )
                    .into_response();
            }
        }
    } else {
        None
    };
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "applied": apply,
            "actions": actions,
            "report": report
        })),
    )
        .into_response()
}

pub async fn handle_memory_forget(
    State(state): State<AppState>,
    Json(req): Json<MemoryForgetRequest>,
) -> impl IntoResponse {
    match state.store.forget_memory(&req.query) {
        Ok(forgotten) => {
            if !forgotten.is_empty() {
                let st_bg = state.clone();
                tokio::spawn(async move {
                    broadcast_and_sync(st_bg, SyncKind::Memories).await;
                });
            }
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "forgotten": forgotten,
                    "count": forgotten.len()
                })),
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
