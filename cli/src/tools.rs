#[cfg(feature = "edge")]
use crate::led::{set_led, write_led_ring_frame};
#[cfg(feature = "media")]
use crate::media::{
    hdmi_cec_power, list_media_library, mpv_control, mpv_status, play_media_target,
    play_next_media, stop_local_media,
};
use crate::speaker::{play_tts_locally_with_client, stop_local_audio};
use mayphus_core::{
    config::NodeConfig,
    node::{DisplayHandle, ToolExecutor},
};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;

pub fn shell_tool_decls() -> Vec<Value> {
    vec![
        json!({
            "name": "shell_exec",
            "description": "Execute a shell command on this node.",
            "voice": false,
            "dev": true,
            "parameters": {
                "command": { "type": "string" },
                "cwd": { "type": "string" },
                "timeoutSecs": { "type": "integer" }
            }
        }),
        json!({
            "name": "file_read",
            "description": "Read a UTF-8 file on this node.",
            "voice": false,
            "dev": true,
            "parameters": { "path": { "type": "string" } }
        }),
        json!({
            "name": "file_write",
            "description": "Write a UTF-8 file on this node.",
            "voice": false,
            "dev": true,
            "parameters": {
                "path": { "type": "string" },
                "content": { "type": "string" }
            }
        }),
    ]
}

const MAX_TOOL_OUTPUT_BYTES: usize = 64 * 1024;

fn truncate_utf8(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    if text.len() <= MAX_TOOL_OUTPUT_BYTES {
        return text.into_owned();
    }
    format!(
        "{}...[truncated]",
        mayphus_core::types::truncate_utf8(&text, MAX_TOOL_OUTPUT_BYTES)
    )
}

async fn run_command_with_timeout(
    mut cmd: Command,
    timeout_secs: u64,
) -> Result<std::process::Output, String> {
    cmd.kill_on_drop(true);
    match tokio::time::timeout(Duration::from_secs(timeout_secs), cmd.output()).await {
        Ok(res) => res.map_err(|e| e.to_string()),
        Err(_) => Err(format!("command timed out after {timeout_secs}s")),
    }
}

pub fn shell_tool_executor() -> ToolExecutor {
    Arc::new(|name, args| {
        Box::pin(async move {
            match name.as_str() {
                "shell_exec" => {
                    let cmd_str = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
                    let cwd_raw = args
                        .get("cwd")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or(".");
                    let cwd = expand_tilde(cwd_raw);
                    let timeout_secs = args
                        .get("timeoutSecs")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(60)
                        .clamp(1, 300);
                    let mut cmd = Command::new("bash");
                    cmd.args(["-lc", cmd_str]).current_dir(cwd);
                    let out = run_command_with_timeout(cmd, timeout_secs).await?;
                    Ok(json!({
                        "code": out.status.code(),
                        "stdout": truncate_utf8(&out.stdout),
                        "stderr": truncate_utf8(&out.stderr),
                    }))
                }
                "file_read" => {
                    let p = expand_tilde(args.get("path").and_then(|v| v.as_str()).unwrap_or(""));
                    let content = tokio::fs::read_to_string(&p).await.map_err(|e| e.to_string())?;
                    Ok(json!({ "path": p, "content": truncate_utf8(content.as_bytes()) }))
                }
                "file_write" => {
                    let p = expand_tilde(args.get("path").and_then(|v| v.as_str()).unwrap_or(""));
                    let content = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
                    tokio::fs::write(&p, content).await.map_err(|e| e.to_string())?;
                    Ok(json!({ "path": p, "bytes": content.len() }))
                }
                other => Err(format!("Unknown shell tool: {other}")),
            }
        })
    })
}

pub fn speaker_tool_decls() -> Vec<Value> {
    vec![
        json!({
            "name": "speaker_speak",
            "description": "Speak text aloud on this node's speaker.",
            "voice": false,
            "parameters": {
                "text": { "type": "string" },
                "voice": { "type": "string" }
            }
        }),
        json!({ "name": "speaker_calm", "description": "Stop speech/audio and dismiss any active card on this node.", "voice": false, "parameters": {} }),
    ]
}

pub fn media_tool_decls() -> Vec<Value> {
    vec![
        json!({
            "name": "media_play",
            "description": "Play video, shows, or music fullscreen on this HDMI/media node via mpv. Automatically remembers playback progress and resumes where you left off (or advances to the next episode if finished). Pass either a direct media url OR a search query (searches local media library first, then YouTube).",
            "parameters": {
                "url": { "type": "string", "description": "Optional direct media URL (http/https/file)" },
                "query": { "type": "string", "description": "Show, video, or music search query, or 'tv'/'media'/'music' to play/resume from the local library on the TV" }
            }
        }),
        json!({
            "name": "media_control",
            "description": "Control media playback, volume, HDMI CEC power, or query the local media library.",
            "parameters": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "description": "One of: pause, resume, play_pause, stop, next, mute, volume_up, volume_down, power_on, power_off, status, library"
                    }
                },
                "required": ["action"]
            }
        }),
    ]
}

pub fn display_tool_decls() -> Vec<Value> {
    vec![
        json!({
            "name": "display_show_card",
            "description": "Display a pure A2UI v0.8 surface on this node's #000000 OLED canvas. Auto-dismisses after ttlSecs unless sticky is true.",
            "voice": false,
            "parameters": {
                "kind": { "type": "string" },
                "a2ui": { "type": "object", "description": "A2UI v0.8 surface object ({ version, surfaceId, root, styles, components })" },
                "sticky": { "type": "boolean" },
                "ttlSecs": { "type": "integer" }
            }
        }),
        json!({ "name": "display_clear_card", "description": "Dismiss any active card on this node's display.", "voice": false, "parameters": {} }),
    ]
}

pub fn tools_for_features(
    features: &[String],
    cfg: NodeConfig,
    display: DisplayHandle,
) -> (Vec<Value>, Option<ToolExecutor>) {
    let has = |name: &str| features.iter().any(|f| f == name);
    let mut decls = Vec::new();
    let has_shell = has("shell");
    let has_speaker = has("speaker") || has("audio");
    let has_media = cfg!(feature = "media") && has("media");
    let has_display = has("display");
    #[cfg(feature = "edge")]
    let has_led = has("led") || has("edge");

    if has_shell {
        decls.extend(shell_tool_decls());
    }
    if has_speaker {
        decls.extend(speaker_tool_decls());
    }
    if has_media {
        decls.extend(media_tool_decls());
    }
    if has_display {
        decls.extend(display_tool_decls());
    }
    #[cfg(feature = "edge")]
    if has_led {
        decls.extend(edge_tool_decls());
    }

    if decls.is_empty() {
        return (decls, None);
    }

    let shell_exec = if has_shell { Some(shell_tool_executor()) } else { None };
    let io_exec = if has_speaker || has_media || has_display {
        Some(node_io_tool_executor(cfg, display))
    } else {
        None
    };
    #[cfg(feature = "edge")]
    let led_exec = if has_led { Some(edge_tool_executor()) } else { None };

    let exec: ToolExecutor = Arc::new(move |name, args| {
        let shell_exec = shell_exec.clone();
        let io_exec = io_exec.clone();
        #[cfg(feature = "edge")]
        let led_exec = led_exec.clone();
        Box::pin(async move {
            if matches!(name.as_str(), "shell_exec" | "file_read" | "file_write") {
                if let Some(e) = shell_exec {
                    return e(name, args).await;
                }
            }
            #[cfg(feature = "edge")]
            if matches!(name.as_str(), "led_set" | "speaker_tone") {
                if let Some(e) = led_exec {
                    return e(name, args).await;
                }
            }
            if name.starts_with("media_")
                || name.starts_with("display_")
                || name.starts_with("speaker_")
            {
                if let Some(e) = io_exec {
                    return e(name, args).await;
                }
            }
            Err(format!("Unsupported tool on this node: {name}"))
        })
    });
    (decls, Some(exec))
}

pub fn node_io_tool_executor(cfg: NodeConfig, display: DisplayHandle) -> ToolExecutor {
    let tts_http = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    Arc::new(move |name, args| {
        let cfg = cfg.clone();
        let display = display.clone();
        let tts_http = tts_http.clone();
        Box::pin(async move {
            match name.as_str() {
                "speaker_speak" => {
                    let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");
                    let voice = args.get("voice").and_then(|v| v.as_str());
                    play_tts_locally_with_client(&tts_http, &cfg, text, voice).await?;
                    Ok(json!({ "spoken": true }))
                }
                "speaker_calm" => {
                    stop_local_audio().await;
                    display.clear_card();
                    Ok(json!({ "calmed": true }))
                }
                #[cfg(feature = "media")]
                "media_play" => {
                    stop_local_audio().await;
                    display.clear_card();
                    let url = args.get("url").and_then(|v| v.as_str()).unwrap_or("");
                    let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
                    play_media_target(url, query).await
                }
                #[cfg(feature = "media")]
                "media_control" => {
                    let action = args
                        .get("action")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim();
                    match action {
                        "library" => Ok(list_media_library()),
                        "next" => {
                            stop_local_audio().await;
                            display.clear_card();
                            play_next_media().await
                        }
                        "stop" => {
                            stop_local_media().await;
                            Ok(json!({ "stopped": true }))
                        }
                        "power_on" | "on" => hdmi_cec_power(true).await,
                        "power_off" | "off" | "standby" => {
                            stop_local_media().await;
                            hdmi_cec_power(false).await
                        }
                        "status" => Ok(mpv_status().await),
                        "play_pause" | "pause" | "resume" | "mute" | "volume_up"
                        | "volume_down" => mpv_control(action).await,
                        other => Err(format!("Unknown media_control action: {other}")),
                    }
                }
                "display_show_card" => {
                    let valid = args
                        .get("a2ui")
                        .and_then(|v| v.get("components"))
                        .and_then(|v| v.as_array())
                        .is_some();
                    if !valid {
                        return Err("a2ui surface with components array required".into());
                    }
                    display.show_card(args);
                    Ok(json!({ "shown": true }))
                }
                "display_clear_card" => {
                    display.clear_card();
                    Ok(json!({ "cleared": true }))
                }
                other => Err(format!("Unknown node I/O tool: {other}")),
            }
        })
    })
}

fn expand_tilde(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return format!("{home}/{rest}");
        }
    }
    path.to_string()
}

#[cfg(feature = "edge")]
pub fn edge_tool_decls() -> Vec<Value> {
    vec![
        json!({
            "name": "led_set",
            "description": "Set hardware LED ring/indicator state or raw 72-char RGB hex frame.",
            "voice": false,
            "parameters": {
                "state": { "type": "string" },
                "frame": { "type": "string" }
            }
        }),
        json!({
            "name": "speaker_tone",
            "description": "Play a short chime tone on this node's speaker.",
            "voice": false,
            "parameters": {
                "freq": { "type": "integer" },
                "ms": { "type": "integer" }
            }
        }),
    ]
}

#[cfg(feature = "edge")]
pub fn edge_tool_executor() -> ToolExecutor {
    Arc::new(|name, args| {
        Box::pin(async move {
            match name.as_str() {
                "led_set" => {
                    if let Some(frame) = args.get("frame").and_then(|v| v.as_str()) {
                        let trimmed = frame.trim();
                        if trimmed.len() == 72 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
                            write_led_ring_frame(trimmed);
                            return Ok(json!({ "ok": true, "frame": trimmed }));
                        }
                        return Err("frame must be 72 hex characters (12 x RRGGBB)".into());
                    }
                    let state = args.get("state").and_then(|v| v.as_str()).unwrap_or("idle");
                    set_led(state);
                    Ok(json!({ "ok": true, "state": state }))
                }
                "speaker_tone" => {
                    let freq = args.get("freq").and_then(|v| v.as_u64()).unwrap_or(660);
                    let ms = args.get("ms").and_then(|v| v.as_u64()).unwrap_or(140);
                    let Ok(bin) = std::env::var("MAYPHUS_AUDIO_BIN") else {
                        return Err("MAYPHUS_AUDIO_BIN not configured".into());
                    };
                    let bin = bin.trim().to_string();
                    if bin.is_empty() {
                        return Err("MAYPHUS_AUDIO_BIN not configured".into());
                    }
                    let status = Command::new(&bin)
                        .args(["tone", &freq.to_string(), &ms.to_string()])
                        .status()
                        .await
                        .map_err(|e| e.to_string())?;
                    Ok(json!({ "ok": status.success(), "freq": freq, "ms": ms }))
                }
                other => Err(format!("Unknown edge tool: {other}")),
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_config() -> NodeConfig {
        NodeConfig::from_env()
    }

    #[test]
    fn shell_feature_registers_cross_platform_tools() {
        let (decls, exec) = tools_for_features(&["shell".into()], test_config(), DisplayHandle::new());
        let names: Vec<&str> = decls
            .iter()
            .filter_map(|d| d.get("name").and_then(|v| v.as_str()))
            .collect();
        assert_eq!(names, vec!["shell_exec", "file_read", "file_write"]);
        assert!(exec.is_some());
    }

    #[test]
    fn default_features_register_no_shell_tools() {
        let (decls, exec) = tools_for_features(&["voice".into(), "mesh".into()], test_config(), DisplayHandle::new());
        assert!(decls.is_empty());
        assert!(exec.is_none());
    }

    #[cfg(feature = "edge")]
    #[tokio::test]
    async fn led_feature_registers_and_routes_capability_verbs_without_conflict() {
        let (decls, exec) = tools_for_features(&["led".into()], test_config(), DisplayHandle::new());
        let names: Vec<&str> = decls
            .iter()
            .filter_map(|d| d.get("name").and_then(|v| v.as_str()))
            .collect();
        assert_eq!(names, vec!["led_set", "speaker_tone"]);
        assert!(exec.is_some());

        let (both_decls, both_exec) = tools_for_features(
            &["speaker".into(), "led".into()],
            test_config(),
            DisplayHandle::new(),
        );
        let both_names: Vec<&str> = both_decls
            .iter()
            .filter_map(|d| d.get("name").and_then(|v| v.as_str()))
            .collect();
        assert!(both_names.contains(&"speaker_speak"));
        assert!(both_names.contains(&"speaker_tone"));
        assert!(both_names.contains(&"led_set"));

        let exec = both_exec.expect("combined executor must exist");
        let err = exec("speaker_tone".into(), json!({ "freq": 440, "ms": 50 }))
            .await
            .expect_err("routes to edge_tool_executor, not node_io_tool_executor");
        assert!(
            !err.contains("Unknown node I/O tool"),
            "speaker_tone should route to edge_tool_executor, got: {err}"
        );
    }

    #[tokio::test]
    async fn shell_tools_roundtrip() {
        let (_, exec) = tools_for_features(&["shell".into()], test_config(), DisplayHandle::new());
        let exec = exec.expect("shell executor must exist");
        let path = std::env::temp_dir().join(format!(
            "mayphus-shell-test-{}-{}.txt",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let path_str = path.to_string_lossy().to_string();

        let written = exec("file_write".into(), json!({ "path": path_str, "content": "hello mesh" }))
            .await
            .expect("file_write ok");
        assert_eq!(written["bytes"], 10);

        let read = exec("file_read".into(), json!({ "path": path_str }))
            .await
            .expect("file_read ok");
        assert_eq!(read["content"], "hello mesh");

        let ran = exec(
            "shell_exec".into(),
            json!({ "command": format!("cat '{}'", path_str) }),
        )
        .await
        .expect("shell_exec ok");
        assert_eq!(ran["code"], 0);
        assert_eq!(ran["stdout"], "hello mesh");

        let _ = tokio::fs::remove_file(&path).await;
    }
}
