use mayphus::mesh::call_peer_tool_with_timeout;
use mayphus::node::AppState;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

fn media_duck_enabled() -> bool {
    match std::env::var("MAYPHUS_DUCK_MEDIA") {
        Ok(v) => !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"),
        Err(_) => true,
    }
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
        matches!(lower.as_str(), "media_play" | "speaker_calm" | "media_control")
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
    pub(super) fn suppress_media_restore(&self) {
        self.suppress_media
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub(super) fn start(state: AppState) -> Self {
        let suppress_media = Arc::new(std::sync::atomic::AtomicBool::new(false));
        if !media_duck_enabled() {
            return Self {
                task: None,
                state: None,
                suppress_media,
            };
        }
        let s = state.clone();
        let task = tokio::spawn(async move {
            let mut paused_peers = Vec::new();
            let duck_timeout = Duration::from_millis(1200);

            let media_peers: Vec<String> = {
                let peers = s.peers.read().await;
                peers
                    .iter()
                    .filter(|(_, meta)| is_native_media_peer(meta))
                    .map(|(id, _)| id.clone())
                    .collect()
            };

            let futs = media_peers.into_iter().map(|peer_id| {
                let s = s.clone();
                async move {
                    let status = call_peer_tool_with_timeout(
                        &s,
                        &peer_id,
                        "media_control",
                        &json!({ "action": "status" }),
                        duck_timeout,
                    )
                    .await;
                    let data = status
                        .get("output")
                        .or_else(|| status.get("result"))
                        .unwrap_or(&status);
                    let playing = data.get("playing").and_then(|v| v.as_bool()) == Some(true);
                    let paused = data.get("paused").and_then(|v| v.as_bool()) == Some(true);
                    if playing && !paused {
                        let res = call_peer_tool_with_timeout(
                            &s,
                            &peer_id,
                            "media_control",
                            &json!({ "action": "pause" }),
                            duck_timeout,
                        )
                        .await;
                        if res.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                            return Some(peer_id);
                        }
                    }
                    None
                }
            });
            paused_peers.extend(
                futures_util::future::join_all(futs)
                    .await
                    .into_iter()
                    .flatten(),
            );

            if !paused_peers.is_empty() {
                tracing::info!("voice media duck: peers={:?}", paused_peers);
            }
            MediaDuckState { paused_peers }
        });
        Self {
            task: Some(task),
            state: Some(state),
            suppress_media,
        }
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

