use crate::mesh::{broadcast_state_updated, SyncKind};
use crate::node::AppState;
use crate::store::{MemoryRecord, MessageSyncRecord};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimerSyncRequest {
    #[serde(default)]
    pub since_ms: i64,
    #[serde(default)]
    pub records: Vec<crate::store::TimerRecord>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemorySyncRequest {
    #[serde(default)]
    pub records: Vec<MemoryRecord>,
    #[serde(default)]
    pub since_ms: i64,
}

fn default_general_thread() -> String {
    "general".into()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageSyncRequest {
    #[serde(default)]
    pub records: Vec<MessageSyncRecord>,
    #[serde(default = "default_general_thread")]
    pub thread_id: String,
    #[serde(default)]
    pub max_age_ms: i64,
    #[serde(default)]
    pub limit: usize,
}

pub async fn handle_sync(
    State(state): State<AppState>,
    Path(kind_str): Path<String>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let Ok(kind) = kind_str.parse::<SyncKind>() else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": format!("unknown sync kind: {kind_str}") })),
        )
            .into_response();
    };
    match kind {
        SyncKind::Memories => {
            let Ok(req) = serde_json::from_value::<MemorySyncRequest>(body) else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": "invalid memories sync payload" })),
                )
                    .into_response();
            };
            match state.store.merge_memories(&req.records) {
                Ok(merged) => {
                    if merged > 0 {
                        let st_bg = state.clone();
                        tokio::spawn(async move {
                            broadcast_state_updated(&st_bg, SyncKind::Memories).await;
                        });
                    }
                    let records = state
                        .store
                        .list_memory_records_for_sync(req.since_ms, 500)
                        .unwrap_or_default();
                    (
                        StatusCode::OK,
                        Json(json!({ "ok": true, "merged": merged, "records": records })),
                    )
                        .into_response()
                }
                Err(err) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "ok": false, "error": err })),
                )
                    .into_response(),
            }
        }
        SyncKind::Timers => {
            let Ok(req) = serde_json::from_value::<TimerSyncRequest>(body) else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": "invalid timers sync payload" })),
                )
                    .into_response();
            };
            match state.store.merge_timers(&req.records) {
                Ok(merged) => {
                    if merged > 0 {
                        let st_bg = state.clone();
                        tokio::spawn(async move {
                            broadcast_state_updated(&st_bg, SyncKind::Timers).await;
                        });
                    }
                    let records = state
                        .store
                        .list_timers_for_sync(req.since_ms, 500)
                        .unwrap_or_default();
                    (
                        StatusCode::OK,
                        Json(json!({ "ok": true, "merged": merged, "records": records })),
                    )
                        .into_response()
                }
                Err(err) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "ok": false, "error": err })),
                )
                    .into_response(),
            }
        }
        SyncKind::Messages => {
            let Ok(req) = serde_json::from_value::<MessageSyncRequest>(body) else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": "invalid messages sync payload" })),
                )
                    .into_response();
            };
            match state.store.merge_messages(&req.records) {
                Ok(merged) => {
                    if merged > 0 {
                        let st_bg = state.clone();
                        tokio::spawn(async move {
                            broadcast_state_updated(&st_bg, SyncKind::Messages).await;
                        });
                    }
                    let thread_id = if req.thread_id.trim().is_empty() {
                        "general"
                    } else {
                        req.thread_id.trim()
                    };
                    let max_age_ms = if req.max_age_ms <= 0 {
                        4 * 3_600_000
                    } else {
                        req.max_age_ms.clamp(60_000, 24 * 3_600_000)
                    };
                    let limit = if req.limit == 0 {
                        20
                    } else {
                        req.limit.clamp(1, 50)
                    };
                    let records = state
                        .store
                        .list_recent_message_records(thread_id, max_age_ms, limit)
                        .unwrap_or_default();
                    (
                        StatusCode::OK,
                        Json(json!({ "ok": true, "merged": merged, "records": records })),
                    )
                        .into_response()
                }
                Err(err) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "ok": false, "error": err })),
                )
                    .into_response(),
            }
        }
    }
}
