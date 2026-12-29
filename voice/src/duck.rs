use mayphus::mesh::call_peer_tool_with_timeout;
use mayphus::node::AppState;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ActiveMediaInfo {
    pub(super) peer_id: String,
    pub(super) state_label: &'static str,
    pub(super) title: String,
}

pub(super) fn parse_active_media_info(
    peer_id: &str,
    status: &Value,
    will_duck: bool,
) -> Option<ActiveMediaInfo> {
    let data = status
        .get("output")
        .or_else(|| status.get("result"))
        .unwrap_or(status);
    let active = data.get("active").and_then(Value::as_bool) == Some(true);
    let yielded = data.get("yielded").and_then(Value::as_bool) == Some(true);
    if !active && !yielded {
        return None;
    }
    let title = data
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let state_label = if !active && yielded {
        "yielded for display card"
    } else if data.get("playing").and_then(Value::as_bool) == Some(true) {
        if will_duck {
            "playing (paused while listening)"
        } else {
            "playing"
        }
    } else {
        "paused"
    };
    Some(ActiveMediaInfo {
        peer_id: peer_id.to_string(),
        state_label,
        title,
    })
}

pub fn should_suppress_media_duck_restore_tool(name: &str, args: &Value) -> bool {
    match name {
        "media_play" | "speaker_calm" => true,
        "media_control" => matches!(
            args.get("action").and_then(|v| v.as_str()).unwrap_or(""),
            "stop" | "pause" | "play_pause" | "next" | "resume"
        ),
        _ => false,
    }
}

pub fn should_suppress_media_duck_restore_delegate_result(res: &Value) -> bool {
    let Some(steps) = res.get("steps").and_then(|v| v.as_array()) else {
        return false;
    };
    steps.iter().any(|step| {
        let Some(tool) = step.get("tool").and_then(|v| v.as_str()) else {
            return false;
        };
        let lower = tool.to_ascii_lowercase();
        if lower == "media_control" {
            if let Some(action) = step.get("action").and_then(Value::as_str) {
                return matches!(
                    action.trim().to_ascii_lowercase().as_str(),
                    "stop" | "pause" | "play_pause" | "next" | "resume"
                );
            }
            return true;
        }
        matches!(lower.as_str(), "media_play" | "speaker_calm")
            || lower.contains("media")
    })
}

pub(super) fn should_restore_ducked_media_from_status(status: &Value) -> bool {
    let data = status
        .get("output")
        .or_else(|| status.get("result"))
        .unwrap_or(status);
    let active = data.get("active").and_then(|v| v.as_bool()) == Some(true);
    let playing = data.get("playing").and_then(|v| v.as_bool()) == Some(true);
    active && !playing
}

pub(super) fn is_native_media_peer(meta: &Value) -> bool {
    let has_native_tool = meta
        .get("tools")
        .and_then(Value::as_array)
        .map(|tools| {
            tools.iter().any(|t| {
                t.get("name").and_then(Value::as_str) == Some("media_control")
                    && t.get("relayed").and_then(Value::as_bool) != Some(true)
            })
        })
        .unwrap_or(false);
    if !has_native_tool {
        return false;
    }
    meta.get("features")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .map(|arr| arr.iter().any(|f| f.as_str() == Some("media")))
        .unwrap_or(true)
}

struct MediaDuckState {
    paused_peers: Vec<String>,
}

pub(super) struct MediaDuckGuard {
    task: Option<tokio::task::JoinHandle<MediaDuckState>>,
    state: Option<AppState>,
    suppress_media: Arc<std::sync::atomic::AtomicBool>,
}

impl MediaDuckGuard {
    pub(super) fn noop() -> Self {
        Self {
            task: None,
            state: None,
            suppress_media: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        }
    }

    pub(super) fn suppress_media_restore(&self) {
        self.suppress_media
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub(super) fn start_with_probe(
        state: AppState,
    ) -> (Self, oneshot::Receiver<Option<ActiveMediaInfo>>) {
        let suppress_media = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (probe_tx, probe_rx) = oneshot::channel();
        let should_duck = state.config.duck_media;
        let s = state.clone();
        let task = tokio::spawn(async move {
            let mut paused_peers = Vec::new();
            let probe_timeout = Duration::from_millis(600);
            let duck_timeout = Duration::from_millis(1200);

            let mut media_peers: Vec<String> = {
                let peers = s.peers.read().await;
                peers
                    .iter()
                    .filter(|(_, meta)| is_native_media_peer(meta))
                    .map(|(id, _)| id.clone())
                    .collect()
            };
            media_peers.sort();

            if media_peers.is_empty() {
                let _ = probe_tx.send(None);
                return MediaDuckState { paused_peers };
            }

            let status_futs = media_peers.into_iter().map(|peer_id| {
                let s = s.clone();
                async move {
                    let status = call_peer_tool_with_timeout(
                        &s,
                        &peer_id,
                        "media_control",
                        &json!({ "action": "status" }),
                        probe_timeout,
                    )
                    .await;
                    (peer_id, status)
                }
            });
            let statuses = futures_util::future::join_all(status_futs).await;

            // Publish the pre-duck media snapshot immediately before pausing peers.
            let active_info = statuses
                .iter()
                .find_map(|(peer_id, status)| parse_active_media_info(peer_id, status, should_duck));
            let _ = probe_tx.send(active_info);

            if !should_duck {
                return MediaDuckState { paused_peers };
            }

            let pause_futs = statuses.into_iter().filter_map(|(peer_id, status)| {
                let data = status
                    .get("output")
                    .or_else(|| status.get("result"))
                    .unwrap_or(&status);
                let playing = data.get("playing").and_then(|v| v.as_bool()) == Some(true);
                let paused = data.get("paused").and_then(|v| v.as_bool()) == Some(true);
                if playing && !paused {
                    let s = s.clone();
                    Some(async move {
                        let res = call_peer_tool_with_timeout(
                            &s,
                            &peer_id,
                            "media_control",
                            &json!({ "action": "pause" }),
                            duck_timeout,
                        )
                        .await;
                        if res.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                            Some(peer_id)
                        } else {
                            None
                        }
                    })
                } else {
                    None
                }
            });
            paused_peers.extend(
                futures_util::future::join_all(pause_futs)
                    .await
                    .into_iter()
                    .flatten(),
            );

            if !paused_peers.is_empty() {
                tracing::info!("voice media duck: peers={:?}", paused_peers);
            }
            MediaDuckState { paused_peers }
        });
        (
            Self {
                task: Some(task),
                state: Some(state),
                suppress_media,
            },
            probe_rx,
        )
    }
}

impl Drop for MediaDuckGuard {
    fn drop(&mut self) {
        let Some(task) = self.task.take() else { return };
        let Some(s) = self.state.take() else { return };
        let suppress_media = self.suppress_media.clone();
        tokio::spawn(async move {
            let Ok(ducked) = task.await else { return };
            if ducked.paused_peers.is_empty() {
                return;
            }
            let restore_timeout = Duration::from_millis(1500);
            let media_suppressed = suppress_media.load(std::sync::atomic::Ordering::Relaxed);
            let mut restored_peers = Vec::new();
            let mut skipped_peers = Vec::new();
            for peer_id in &ducked.paused_peers {
                if media_suppressed {
                    skipped_peers.push((peer_id.clone(), "suppressed"));
                    continue;
                }
                let status = call_peer_tool_with_timeout(
                    &s,
                    peer_id,
                    "media_control",
                    &json!({ "action": "status" }),
                    restore_timeout,
                )
                .await;
                if !should_restore_ducked_media_from_status(&status) {
                    skipped_peers.push((peer_id.clone(), "not_paused"));
                    continue;
                }
                let _ = call_peer_tool_with_timeout(
                    &s,
                    peer_id,
                    "media_control",
                    &json!({ "action": "resume" }),
                    restore_timeout,
                )
                .await;
                restored_peers.push(peer_id.clone());
            }
            tracing::info!(
                "voice media restore: restored_peers={:?} skipped_peers={:?}",
                restored_peers,
                skipped_peers,
            );
        });
    }
}

