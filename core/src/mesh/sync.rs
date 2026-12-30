use crate::mesh::{parse_peer_candidates, MeshFrame};
use crate::node::AppState;
use crate::store::{MemoryRecord, MessageSyncRecord, TimerRecord};
use serde_json::{json, Value};
use std::time::Duration;
use tracing::warn;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncKind {
    Memories,
    Timers,
    Messages,
}

impl SyncKind {
    pub const ALL: [SyncKind; 3] = [
        SyncKind::Memories,
        SyncKind::Messages,
        SyncKind::Timers,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            SyncKind::Memories => "memories",
            SyncKind::Timers => "timers",
            SyncKind::Messages => "messages",
        }
    }
}

impl std::str::FromStr for SyncKind {
    type Err = ();

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "memories" | "memory" => Ok(SyncKind::Memories),
            "timers" | "timer" => Ok(SyncKind::Timers),
            "messages" | "message" => Ok(SyncKind::Messages),
            _ => Err(()),
        }
    }
}

async fn broadcast_frame(state: &AppState, frame: String) {
    let senders: Vec<_> = {
        let map = state.peer_senders.read().await;
        map.iter().map(|(id, tx)| (id.clone(), tx.clone())).collect()
    };
    for (id, tx) in senders {
        if let Err(code) = tx.try_send(frame.clone()) {
            if code == "queue_full" {
                warn!("mesh broadcast dropped for slow peer {id} (queue_full)");
            }
        }
    }
}

pub async fn broadcast_state_updated(state: &AppState, kind: SyncKind) {
    let frame = MeshFrame::StateUpdated {
        kind: kind.as_str().to_string(),
        from: Some(state.config.node_id.clone()),
    }
    .to_json_string();
    broadcast_frame(state, frame).await;
}

pub async fn broadcast_persona_updated(
    state: &AppState,
    persona: &crate::persona::ActivePersona,
    exclude_peer: Option<&str>,
) {
    let frame = MeshFrame::PersonaUpdated {
        persona: persona.clone(),
        from: Some(state.config.node_id.clone()),
    }
    .to_json_string();
    let senders: Vec<_> = {
        let map = state.peer_senders.read().await;
        map.iter()
            .filter(|(id, _)| exclude_peer.is_none_or(|ex| id.as_str() != ex))
            .map(|(id, tx)| (id.clone(), tx.clone()))
            .collect()
    };
    for (id, tx) in senders {
        if let Err(code) = tx.try_send(frame.clone()) {
            if code == "queue_full" {
                warn!("persona.updated dropped for slow peer {id} (queue_full)");
            }
        }
    }
}

pub async fn sync_kind_with_peer(
    state: &AppState,
    peer_url: &str,
    kind: SyncKind,
) -> Result<usize, String> {
    sync_kind_with_peer_timeout(state, peer_url, kind, Duration::from_secs(3)).await
}

pub async fn sync_kind_with_peer_timeout(
    state: &AppState,
    peer_url: &str,
    kind: SyncKind,
    timeout: Duration,
) -> Result<usize, String> {
    let base = peer_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Ok(0);
    }
    let payload = match kind {
        SyncKind::Memories => {
            let records = state
                .store
                .list_memory_records_for_sync(0, 500)
                .unwrap_or_default();
            json!({ "records": records, "sinceMs": 0 })
        }
        SyncKind::Timers => {
            let records = state
                .store
                .list_timers_for_sync(0, 500)
                .unwrap_or_default();
            json!({ "records": records, "sinceMs": 0 })
        }
        SyncKind::Messages => {
            let max_age_ms = 4 * 3_600_000i64;
            let limit = 20usize;
            let records = state
                .store
                .list_recent_message_records("general", max_age_ms, limit)
                .unwrap_or_default();
            json!({
                "records": records,
                "threadId": "general",
                "maxAgeMs": max_age_ms,
                "limit": limit,
            })
        }
    };

    let url = format!("{base}/api/sync/{}", kind.as_str());
    let mut req = state.http.post(&url).timeout(timeout).json(&payload);
    let tok = state.config.admin_token.trim();
    if !tok.is_empty() {
        req = req.bearer_auth(tok);
    }
    let res = req.send().await.map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("peer /api/sync/{} HTTP {}", kind.as_str(), res.status()));
    }
    let body: Value = res.json().await.map_err(|e| e.to_string())?;
    let Some(arr) = body.get("records") else {
        return Ok(0);
    };
    match kind {
        SyncKind::Memories => {
            let records: Vec<MemoryRecord> =
                serde_json::from_value(arr.clone()).unwrap_or_default();
            state.store.merge_memories(&records)
        }
        SyncKind::Timers => {
            let records: Vec<TimerRecord> =
                serde_json::from_value(arr.clone()).unwrap_or_default();
            state.store.merge_timers(&records)
        }
        SyncKind::Messages => {
            let records: Vec<MessageSyncRecord> =
                serde_json::from_value(arr.clone()).unwrap_or_default();
            state.store.merge_messages(&records)
        }
    }
}

pub async fn resolve_active_peer_url(state: &AppState, peer_spec: &str) -> Option<String> {
    if let Some(active) = state.active_peer_urls.read().await.get(peer_spec).cloned() {
        return Some(active);
    }
    parse_peer_candidates(peer_spec).into_iter().next()
}

pub async fn broadcast_and_sync(state: AppState, kind: SyncKind) {
    broadcast_state_updated(&state, kind).await;
    let mut urls = Vec::with_capacity(state.config.peers.len());
    for peer_spec in &state.config.peers {
        if let Some(url) = resolve_active_peer_url(&state, peer_spec).await {
            urls.push(url);
        }
    }
    let futs = urls.iter().map(|peer_url| {
        let state = &state;
        async move {
            if let Err(err) = sync_kind_with_peer(state, peer_url, kind).await {
                warn!("{} sync with {peer_url} failed: {err}", kind.as_str());
            }
        }
    });
    futures_util::future::join_all(futs).await;
}
