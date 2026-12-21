use crate::config::NodeConfig;
use crate::gemini::synthesize_gemini_tts_wav;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::Mutex;

static ACTIVE_AUDIO_PID: Mutex<Option<u32>> = Mutex::const_new(None);
static ACTIVE_MEDIA_PID: Mutex<Option<u32>> = Mutex::const_new(None);
static ACTIVE_MEDIA_TITLE: Mutex<Option<String>> = Mutex::const_new(None);
static TTS_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn mpv_socket_path() -> PathBuf {
    if let Ok(p) = std::env::var("MAYPHUS_MPV_SOCKET") {
        let p = p.trim();
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    PathBuf::from("/tmp/mayphus-mpv.sock")
}

pub async fn play_tts_locally(
    config: &NodeConfig,
    text: &str,
    voice: Option<&str>,
) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;
    play_tts_locally_with_client(&client, config, text, voice).await
}

pub async fn play_tts_locally_with_client(
    client: &reqwest::Client,
    config: &NodeConfig,
    text: &str,
    voice: Option<&str>,
) -> Result<(), String> {
    stop_local_audio().await;

    let wav = if !config.gemini_api_key.trim().is_empty() {
        let v = voice.unwrap_or(&config.voice);
        synthesize_gemini_tts_wav(
            client,
            &config.gemini_api_key,
            &config.gemini_tts_model,
            v,
            text,
        )
        .await?
    } else if let Some(peer) = config.peers.first() {
        let base = peer.trim().trim_end_matches('/');
        let res = client
            .post(format!("{base}/api/voice/tts"))
            .json(&json!({ "text": text }))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !res.status().is_success() {
            return Err(format!("peer TTS HTTP {}", res.status()));
        }
        res.bytes().await.map_err(|e| e.to_string())?.to_vec()
    } else {
        return Err("no GEMINI_API_KEY or peer TTS available".into());
    };

    let seq = TTS_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = std::env::temp_dir().join(format!("mayphus-tts-{}-{seq}.wav", std::process::id()));
    tokio::fs::write(&tmp, &wav)
        .await
        .map_err(|e| e.to_string())?;

    let mut child = if cfg!(target_os = "macos") {
        tokio::process::Command::new("afplay").arg(&tmp).spawn()
    } else {
        tokio::process::Command::new("aplay")
            .args(["-q", &tmp.to_string_lossy()])
            .spawn()
    }
    .map_err(|e| e.to_string())?;

    *ACTIVE_AUDIO_PID.lock().await = child.id();
    let _ = child.wait().await;
    *ACTIVE_AUDIO_PID.lock().await = None;
    let _ = tokio::fs::remove_file(&tmp).await;
    Ok(())
}

pub async fn stop_local_audio() {
    if let Some(pid) = ACTIVE_AUDIO_PID.lock().await.take() {
        let _ = tokio::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status()
            .await;
    }
}

pub fn mpv_watch_later_dir() -> PathBuf {
    if let Ok(p) = std::env::var("MAYPHUS_MPV_WATCH_LATER_DIR") {
        let p = p.trim();
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let home = home.trim();
        if !home.is_empty() {
            return PathBuf::from(home).join(".mayphus").join("mpv-watch-later");
        }
    }
    PathBuf::from("/tmp/mayphus-mpv-watch-later")
}

pub async fn play_media_url(url: &str) -> Result<(), String> {
    stop_local_media().await;
    let sock = mpv_socket_path();
    let _ = tokio::fs::remove_file(&sock).await;
    let watch_dir = mpv_watch_later_dir();
    let _ = tokio::fs::create_dir_all(&watch_dir).await;
    let ipc_arg = format!("--input-ipc-server={}", sock.display());
    let watch_arg = format!("--watch-later-directory={}", watch_dir.display());
    let child = tokio::process::Command::new("mpv")
        .args([
            "--fs",
            "--no-terminal",
            "--save-position-on-quit",
            &watch_arg,
            &ipc_arg,
            url,
        ])
        .spawn()
        .map_err(|e| e.to_string())?;
    *ACTIVE_MEDIA_PID.lock().await = child.id();
    *ACTIVE_MEDIA_TITLE.lock().await = Some(url.to_string());
    Ok(())
}

pub async fn stop_local_media() {
    let pid = ACTIVE_MEDIA_PID.lock().await.take();
    if pid.is_some() {
        // Ask mpv to persist watch-later position cleanly before falling back to SIGTERM.
        if mpv_ipc(json!(["quit-watch-later"])).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
    if let Some(pid) = pid {
        let _ = tokio::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status()
            .await;
    }
    *ACTIVE_MEDIA_TITLE.lock().await = None;
    let _ = tokio::fs::remove_file(mpv_socket_path()).await;
}

pub async fn mpv_ipc(command: Value) -> Result<Value, String> {
    let sock = mpv_socket_path();
    let stream = tokio::time::timeout(Duration::from_millis(800), UnixStream::connect(&sock))
        .await
        .map_err(|_| "mpv IPC connect timed out".to_string())?
        .map_err(|e| format!("mpv IPC unavailable: {e}"))?;

    let (reader, mut writer) = stream.into_split();
    let payload = format!("{}\n", json!({ "command": command }));
    writer
        .write_all(payload.as_bytes())
        .await
        .map_err(|e| format!("mpv IPC write: {e}"))?;
    writer
        .flush()
        .await
        .map_err(|e| format!("mpv IPC flush: {e}"))?;

    let mut lines = BufReader::new(reader).lines();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(1200);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err("mpv IPC read timed out".into());
        }
        let line = tokio::time::timeout(remaining, lines.next_line())
            .await
            .map_err(|_| "mpv IPC read timed out".to_string())?
            .map_err(|e| format!("mpv IPC read: {e}"))?
            .ok_or_else(|| "mpv IPC closed".to_string())?;
        if let Ok(val) = serde_json::from_str::<Value>(&line) {
            if val.get("error").is_some() {
                if val.get("error").and_then(|v| v.as_str()) == Some("success") {
                    return Ok(val);
                }
                return Err(format!("mpv error: {}", val["error"]));
            }
        }
    }
}

pub fn mpv_action_command(action: &str) -> Result<Option<Value>, String> {
    match action.trim().to_ascii_lowercase().as_str() {
        "play_pause" | "toggle" => Ok(Some(json!(["cycle", "pause"]))),
        "pause" => Ok(Some(json!(["set_property", "pause", true]))),
        "resume" | "play" => Ok(Some(json!(["set_property", "pause", false]))),
        "stop" => Ok(None),
        "mute" | "toggle_mute" => Ok(Some(json!(["cycle", "mute"]))),
        "volume_up" | "vol_up" => Ok(Some(json!(["add", "volume", 10]))),
        "volume_down" | "vol_down" => Ok(Some(json!(["add", "volume", -10]))),
        "seek_forward" | "ff" => Ok(Some(json!(["seek", 15, "relative"]))),
        "seek_back" | "rew" => Ok(Some(json!(["seek", -15, "relative"]))),
        other => Err(format!("unknown media action: {other}")),
    }
}

pub async fn mpv_control(action: &str) -> Result<Value, String> {
    match mpv_action_command(action)? {
        None => {
            stop_local_media().await;
            Ok(json!({ "ok": true, "action": "stop" }))
        }
        Some(cmd) => {
            let res = mpv_ipc(cmd).await?;
            Ok(json!({ "ok": true, "action": action, "data": res.get("data") }))
        }
    }
}

pub async fn mpv_status() -> Value {
    let fallback_title = ACTIVE_MEDIA_TITLE.lock().await.clone().unwrap_or_default();
    let has_pid = ACTIVE_MEDIA_PID.lock().await.is_some();
    if !has_pid {
        return json!({ "active": false });
    }
    let paused = mpv_ipc(json!(["get_property", "pause"])).await.ok();
    if paused.is_none() {
        return json!({ "active": false });
    }
    let is_paused = paused
        .and_then(|v| v.get("data").and_then(|d| d.as_bool()))
        .unwrap_or(false);
    let time_sec = mpv_ipc(json!(["get_property", "time-pos"]))
        .await
        .ok()
        .and_then(|v| v.get("data").and_then(|d| d.as_f64()))
        .unwrap_or(0.0);
    let duration_sec = mpv_ipc(json!(["get_property", "duration"]))
        .await
        .ok()
        .and_then(|v| v.get("data").and_then(|d| d.as_f64()))
        .unwrap_or(0.0);
    let title = mpv_ipc(json!(["get_property", "media-title"]))
        .await
        .ok()
        .and_then(|v| v.get("data").and_then(|d| d.as_str()).map(String::from))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(fallback_title);
    json!({
        "active": true,
        "mediaKind": "video",
        "title": title,
        "playing": !is_paused,
        "timeSec": time_sec,
        "durationSec": duration_sec,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mpv_action_command_maps_known_actions() {
        assert_eq!(
            mpv_action_command("play_pause").unwrap(),
            Some(json!(["cycle", "pause"]))
        );
        assert_eq!(
            mpv_action_command("pause").unwrap(),
            Some(json!(["set_property", "pause", true]))
        );
        assert_eq!(
            mpv_action_command("resume").unwrap(),
            Some(json!(["set_property", "pause", false]))
        );
        assert_eq!(
            mpv_action_command("mute").unwrap(),
            Some(json!(["cycle", "mute"]))
        );
        assert_eq!(
            mpv_action_command("volume_up").unwrap(),
            Some(json!(["add", "volume", 10]))
        );
        assert_eq!(
            mpv_action_command("volume_down").unwrap(),
            Some(json!(["add", "volume", -10]))
        );
        assert_eq!(mpv_action_command("stop").unwrap(), None);
        assert!(mpv_action_command("bogus").is_err());
    }
}
