use crate::led::{set_led, write_led_ring_frame};
use mayphus_core::{
    audio::{mpv_control, mpv_status, play_tts_locally_with_client},
    config::NodeConfig,
    node::{play_media_url, stop_local_audio, stop_local_media, ToolExecutor},
};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;

pub fn mac_tool_decls() -> Vec<Value> {
    vec![
        json!({ "name": "mac_bash", "description": "Execute a shell command on MacBook (darwin).", "parameters": { "command": { "type": "string" } } }),
        json!({ "name": "mac_read", "description": "Read a UTF-8 file from MacBook.", "parameters": { "path": { "type": "string" } } }),
        json!({ "name": "mac_write", "description": "Write a UTF-8 file on MacBook.", "parameters": { "path": { "type": "string" }, "content": { "type": "string" } } }),
        json!({ "name": "mac_say", "description": "Speak text aloud through MacBook's speaker.", "parameters": { "text": { "type": "string" } } }),
        json!({ "name": "mac_agy", "description": "Run Antigravity CLI (agy) on MacBook.", "parameters": { "prompt": { "type": "string" } } }),
        json!({ "name": "mac_pi", "description": "Run pi coding agent on MacBook.", "parameters": { "prompt": { "type": "string" } } }),
        json!({ "name": "mac_xcode", "description": "Run xcodebuild on MacBook.", "parameters": { "action": { "type": "string" } } }),
        json!({ "name": "mac_simctl", "description": "Control iOS/macOS Simulators via xcrun simctl.", "parameters": { "action": { "type": "string" } } }),
    ]
}

const MAX_TOOL_OUTPUT_BYTES: usize = 64 * 1024;

fn truncate_utf8(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    if text.len() <= MAX_TOOL_OUTPUT_BYTES {
        return text.into_owned();
    }
    let mut end = MAX_TOOL_OUTPUT_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...[truncated]", &text[..end])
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

pub fn mac_tool_executor() -> ToolExecutor {
    Arc::new(|name, args| {
        Box::pin(async move {
            match name.as_str() {
                "mac_bash" => {
                    let cmd_str = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
                    let cwd = args.get("cwd").and_then(|v| v.as_str()).unwrap_or(".");
                    let mut cmd = Command::new("bash");
                    cmd.args(["-lc", cmd_str]).current_dir(cwd);
                    let out = run_command_with_timeout(cmd, 60).await?;
                    Ok(json!({
                        "code": out.status.code(),
                        "stdout": truncate_utf8(&out.stdout),
                        "stderr": truncate_utf8(&out.stderr),
                    }))
                }
                "mac_read" => {
                    let p = expand_tilde(args.get("path").and_then(|v| v.as_str()).unwrap_or(""));
                    let content = tokio::fs::read_to_string(&p).await.map_err(|e| e.to_string())?;
                    Ok(json!({ "path": p, "content": content }))
                }
                "mac_write" => {
                    let p = expand_tilde(args.get("path").and_then(|v| v.as_str()).unwrap_or(""));
                    let content = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
                    tokio::fs::write(&p, content).await.map_err(|e| e.to_string())?;
                    Ok(json!({ "path": p, "bytes": content.len() }))
                }
                "mac_say" => {
                    let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");
                    let status = Command::new("say")
                        .arg(text)
                        .status()
                        .await
                        .map_err(|e| e.to_string())?;
                    Ok(json!({ "spoken": status.success() }))
                }
                "mac_agy" | "mac_pi" => {
                    let bin = if name == "mac_agy" { "agy" } else { "pi" };
                    let prompt = args.get("prompt").and_then(|v| v.as_str()).unwrap_or("");
                    let mut cmd = Command::new(bin);
                    cmd.args(["-p", prompt]);
                    let out = run_command_with_timeout(cmd, 180).await?;
                    Ok(json!({
                        "code": out.status.code(),
                        "stdout": truncate_utf8(&out.stdout),
                        "stderr": truncate_utf8(&out.stderr),
                    }))
                }
                "mac_xcode" => {
                    let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("-list");
                    let mut cmd = Command::new("xcodebuild");
                    cmd.arg(action);
                    let out = run_command_with_timeout(cmd, 60).await?;
                    Ok(json!({
                        "code": out.status.code(),
                        "stdout": truncate_utf8(&out.stdout),
                    }))
                }
                "mac_simctl" => {
                    let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("list");
                    let mut cmd = Command::new("xcrun");
                    cmd.args(["simctl", action]);
                    let out = run_command_with_timeout(cmd, 60).await?;
                    Ok(json!({
                        "code": out.status.code(),
                        "stdout": truncate_utf8(&out.stdout),
                    }))
                }
                other => Err(format!("Unknown Mac tool: {other}")),
            }
        })
    })
}

pub fn speaker_tool_decls() -> Vec<Value> {
    vec![
        json!({ "name": "tv_speak", "description": "Speak text aloud on this node's speaker.", "parameters": { "text": { "type": "string" } } }),
        json!({ "name": "tv_calm", "description": "Stop speech/audio and dismiss any active card on this node.", "parameters": {} }),
    ]
}

pub fn media_tool_decls() -> Vec<Value> {
    vec![
        json!({ "name": "tv_play", "description": "Play a media URL fullscreen via mpv.", "parameters": { "url": { "type": "string" } } }),
        json!({ "name": "tv_stop", "description": "Stop fullscreen media playback.", "parameters": {} }),
        json!({ "name": "tv_play_pause", "description": "Toggle play/pause on media playback.", "parameters": {} }),
        json!({ "name": "tv_pause", "description": "Pause media playback.", "parameters": {} }),
        json!({ "name": "tv_resume", "description": "Resume media playback.", "parameters": {} }),
        json!({ "name": "tv_mute", "description": "Toggle mute on media playback.", "parameters": {} }),
        json!({ "name": "tv_volume_up", "description": "Increase media volume.", "parameters": {} }),
        json!({ "name": "tv_volume_down", "description": "Decrease media volume.", "parameters": {} }),
        json!({ "name": "tv_status", "description": "Get media playback status.", "parameters": {} }),
    ]
}

pub fn display_tool_decls() -> Vec<Value> {
    vec![
        json!({
            "name": "tv_show_card",
            "description": "Show an ephemeral minimal card on this node's display (auto-dismisses after ttlSecs).",
            "parameters": {
                "kind": { "type": "string" },
                "title": { "type": "string" },
                "body": { "type": "string" },
                "items": { "type": "array", "items": { "type": "string" } },
                "state": { "type": "string" },
                "source": { "type": "string" },
                "ttlSecs": { "type": "integer" }
            }
        }),
        json!({ "name": "tv_clear_card", "description": "Dismiss any active card on this node's display.", "parameters": {} }),
    ]
}

pub fn tools_for_features(features: &[String], cfg: NodeConfig) -> (Vec<Value>, Option<ToolExecutor>) {
    let has = |name: &str| features.iter().any(|f| f == name);
    let mut decls = Vec::new();
    let has_mac = has("mac") || (has("shell") && cfg!(target_os = "macos"));
    let has_speaker = has("speaker") || has("audio") || has("tv");
    let has_media = has("media") || has("tv");
    let has_display = has("display") || has("tv");
    let has_led = has("led") || has("edge");

    if has_mac {
        decls.extend(mac_tool_decls());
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
    if has_led {
        decls.extend(edge_tool_decls());
    }

    if decls.is_empty() {
        return (decls, None);
    }

    let mac_exec = if has_mac { Some(mac_tool_executor()) } else { None };
    let tv_exec = if has_speaker || has_media || has_display {
        Some(tv_tool_executor(cfg))
    } else {
        None
    };
    let led_exec = if has_led { Some(edge_tool_executor()) } else { None };

    let exec: ToolExecutor = Arc::new(move |name, args| {
        let mac_exec = mac_exec.clone();
        let tv_exec = tv_exec.clone();
        let led_exec = led_exec.clone();
        Box::pin(async move {
            if name.starts_with("mac_") {
                if let Some(e) = mac_exec {
                    return e(name, args).await;
                }
            } else if name.starts_with("tv_") {
                if let Some(e) = tv_exec {
                    return e(name, args).await;
                }
            } else if name.starts_with("echo_") {
                if let Some(e) = led_exec {
                    return e(name, args).await;
                }
            }
            Err(format!("Unsupported tool on this node: {name}"))
        })
    });
    (decls, Some(exec))
}

#[allow(dead_code)]
pub fn tv_tool_decls() -> Vec<Value> {
    let mut decls = Vec::new();
    decls.extend(speaker_tool_decls());
    decls.extend(media_tool_decls());
    decls.extend(display_tool_decls());
    decls
}

pub fn tv_tool_executor(cfg: NodeConfig) -> ToolExecutor {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    let tts_http = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    Arc::new(move |name, args| {
        let cfg = cfg.clone();
        let http = http.clone();
        let tts_http = tts_http.clone();
        Box::pin(async move {
            match name.as_str() {
                "tv_speak" => {
                    let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");
                    play_tts_locally_with_client(&tts_http, &cfg, text, None).await?;
                    Ok(json!({ "spoken": true }))
                }
                "tv_calm" => {
                    stop_local_audio().await;
                    let _ = post_tv_card(&http, "/card/clear", &json!({})).await;
                    Ok(json!({ "calmed": true }))
                }
                "tv_play" => {
                    stop_local_audio().await;
                    let _ = post_tv_card(&http, "/card/clear", &json!({})).await;
                    let url = args.get("url").and_then(|v| v.as_str()).unwrap_or("");
                    play_media_url(url).await?;
                    Ok(json!({ "playing": url }))
                }
                "tv_stop" => {
                    stop_local_media().await;
                    Ok(json!({ "stopped": true }))
                }
                "tv_play_pause" | "tv_pause" | "tv_resume" | "tv_mute" | "tv_volume_up"
                | "tv_volume_down" => {
                    let action = name.strip_prefix("tv_").unwrap_or("play_pause");
                    mpv_control(action).await
                }
                "tv_status" => Ok(mpv_status().await),
                "tv_show_card" => {
                    post_tv_card(&http, "/card", &args).await?;
                    Ok(json!({ "shown": true }))
                }
                "tv_clear_card" => {
                    post_tv_card(&http, "/card/clear", &json!({})).await?;
                    Ok(json!({ "cleared": true }))
                }
                other => Err(format!("Unknown TV tool: {other}")),
            }
        })
    })
}

async fn post_tv_card(http: &reqwest::Client, path: &str, body: &Value) -> Result<(), String> {
    let base = std::env::var("MAYPHUS_TV_CARD_URL")
        .unwrap_or_else(|_| "http://127.0.0.1:9131".into());
    let url = format!("{}{}", base.trim_end_matches('/'), path);
    let res = http
        .post(&url)
        .json(body)
        .send()
        .await
        .map_err(|e| format!("tv card post {url}: {e}"))?;
    if !res.status().is_success() {
        return Err(format!("tv card request failed ({}): {url}", res.status()));
    }
    Ok(())
}

fn expand_tilde(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return format!("{home}/{rest}");
        }
    }
    path.to_string()
}

pub fn edge_tool_decls() -> Vec<Value> {
    vec![
        json!({
            "name": "echo_led",
            "description": "Set Echo Dot LED ring state or raw 72-char RGB hex frame.",
            "parameters": {
                "state": { "type": "string" },
                "frame": { "type": "string" }
            }
        }),
        json!({
            "name": "echo_tone",
            "description": "Play a short chime tone on Echo Dot speaker.",
            "parameters": {
                "freq": { "type": "integer" },
                "ms": { "type": "integer" }
            }
        }),
    ]
}

pub fn edge_tool_executor() -> ToolExecutor {
    Arc::new(|name, args| {
        Box::pin(async move {
            match name.as_str() {
                "echo_led" => {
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
                "echo_tone" => {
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
