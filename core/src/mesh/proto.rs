use crate::persona::ActivePersona;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;
use tokio::sync::mpsc;

pub const MESH_PROTOCOL_VERSION: u32 = 2;
pub const PEER_SEND_QUEUE: usize = 64;

/// Bounded per-connection outbound sender tagged with a monotonic `conn_id`
/// so stale disconnect cleanup can never evict a newer connection for the same `nodeId`.
#[derive(Clone, Debug)]
pub struct PeerSender {
    pub conn_id: u64,
    tx: mpsc::Sender<String>,
}

impl PeerSender {
    pub fn channel(conn_id: u64) -> (Self, mpsc::Receiver<String>) {
        let (tx, rx) = mpsc::channel(PEER_SEND_QUEUE);
        (Self { conn_id, tx }, rx)
    }

    pub fn same_conn(&self, conn_id: u64) -> bool {
        self.conn_id == conn_id
    }

    /// Non-blocking bounded send for broadcasts/heartbeats so a slow peer never grows RAM unbounded.
    pub fn try_send(&self, frame: String) -> Result<(), &'static str> {
        match self.tx.try_send(frame) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(_)) => Err("queue_full"),
            Err(mpsc::error::TrySendError::Closed(_)) => Err("offline"),
        }
    }

    /// Bounded async send for RPC frames (`tool.call` / `tool.result` / `tool.cancel`) that waits
    /// briefly for queue space before failing with backpressure instead of OOM'ing.
    pub async fn send_bounded(&self, frame: String, wait: Duration) -> Result<(), &'static str> {
        match tokio::time::timeout(wait, self.tx.send(frame)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err("offline"),
            Err(_) => Err("queue_full"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum MeshFrame {
    #[serde(rename = "node.register", rename_all = "camelCase")]
    NodeRegister {
        node_id: String,
        #[serde(default)]
        features: Vec<String>,
        #[serde(default)]
        tools: Vec<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        persona: Option<ActivePersona>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        protocol_version: Option<u32>,
    },
    #[serde(rename = "node.ack", rename_all = "camelCase")]
    NodeAck {
        node_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        persona: Option<ActivePersona>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        protocol_version: Option<u32>,
    },
    #[serde(rename = "node.heartbeat", rename_all = "camelCase")]
    NodeHeartbeat {
        #[serde(default)]
        node_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sent_at_ms: Option<i64>,
    },
    #[serde(rename = "node.pong", rename_all = "camelCase")]
    NodePong {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sent_at_ms: Option<i64>,
    },
    #[serde(rename = "mesh.peers", rename_all = "camelCase")]
    MeshPeers {
        hub_id: String,
        #[serde(default)]
        peers: Vec<Value>,
    },
    #[serde(rename = "persona.updated", rename_all = "camelCase")]
    PersonaUpdated {
        persona: ActivePersona,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
    },
    #[serde(rename = "state.updated", rename_all = "camelCase")]
    StateUpdated {
        kind: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
    },
    #[serde(rename = "tool.call", rename_all = "camelCase")]
    ToolCall {
        call_id: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        target_node: String,
        tool_name: String,
        #[serde(default)]
        args: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_secs: Option<u64>,
    },
    #[serde(rename = "tool.result", rename_all = "camelCase")]
    ToolResult {
        call_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error_code: Option<String>,
    },
    #[serde(rename = "tool.cancel", rename_all = "camelCase")]
    ToolCancel {
        call_id: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        target_node: String,
    },
}

impl MeshFrame {
    pub fn to_json_string(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".into())
    }
}

/// Split a single peer target spec into ordered failover candidate URLs.
/// Example: `"http://192.168.66.170:9123|http://100.120.167.78:9123"` -> LAN first, Tailscale fallback.
pub fn parse_peer_candidates(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split('|') {
        let cleaned = part.trim().trim_end_matches('/').to_string();
        if !cleaned.is_empty() && !out.iter().any(|u| u == &cleaned) {
            out.push(cleaned);
        }
    }
    out
}

/// Compute jittered exponential backoff (seconds -> milliseconds) to prevent reconnect storms.
pub fn backoff_with_jitter_ms(fail_streak: u32, salt: u64) -> u64 {
    let base_secs: u64 = match fail_streak {
        0 => 2,
        1 => 3,
        2 => 6,
        3 => 12,
        4 => 20,
        _ => 30,
    };
    let base_ms = base_secs * 1000;
    // Deterministic ±20% jitter derived from salt (timestamp + conn_id).
    let span = (base_ms / 5).max(1);
    let offset = (salt.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407) >> 32)
        % (span * 2 + 1);
    base_ms.saturating_sub(span).saturating_add(offset)
}
