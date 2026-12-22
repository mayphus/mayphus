use crate::led::{set_led, write_led_ring_frame};
use mayphus_core::{
    audio::{mpv_control, mpv_status, play_tts_locally_with_client},
    config::NodeConfig,
    node::{
        list_media_library, play_media_target, play_next_media, stop_local_audio, stop_local_media,
        ToolExecutor,
    },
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
            "parameters": {
                "command": { "type": "string" },
                "cwd": { "type": "string" },
                "timeoutSecs": { "type": "integer" }
            }
        }),
        json!({
            "name": "file_read",
            "description": "Read a UTF-8 file on this node.",
            "parameters": { "path": { "type": "string" } }
        }),
        json!({
            "name": "file_write",
            "description": "Write a UTF-8 file on this node.",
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
        json!({ "name": "tv_speak", "description": "Speak text aloud on this node's speaker.", "parameters": { "text": { "type": "string" } } }),
        json!({ "name": "tv_calm", "description": "Stop speech/audio and dismiss any active card on this node.", "parameters": {} }),
    ]
}

pub fn media_tool_decls() -> Vec<Value> {
    vec![
        json!({
            "name": "tv_play",
            "description": "Play video, shows, or music fullscreen on the TV (pi-tv) via mpv. Automatically remembers playback progress and resumes where you left off (or advances to the next episode if finished). Pass either a direct media url OR a search query (searches local TV media library first, then YouTube).",
            "parameters": {
                "url": { "type": "string", "description": "Optional direct media URL (http/https/file)" },
                "query": { "type": "string", "description": "Show, video, or music search query (searches local library first, then YouTube)" }
            }
        }),
        json!({ "name": "tv_library", "description": "List shows, music, and stories available in the local TV media library.", "parameters": {} }),
        json!({ "name": "tv_next", "description": "Play the next episode or track in the current or last-watched TV show.", "parameters": {} }),
        json!({ "name": "tv_stop", "description": "Stop fullscreen media playback.", "parameters": {} }),
        json!({ "name": "tv_play_pause", "description": "Toggle play/pause on media playback.", "parameters": {} }),
        json!({ "name": "tv_pause", "description": "Pause media playback.", "parameters": {} }),
        json!({ "name": "tv_resume", "description": "Resume paused media playback, or relaunch the last watched TV show where you left off.", "parameters": {} }),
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
            "description": "Display one chromeless visual on this node's #000000 canvas. Prefer composed SVG posters (svg, 1920x1080, big bold numbers/charts/diagrams, zero boxes or borders) or images (image) over plain text memos. Never send raw voice transcripts. Auto-dismisses after ttlSecs.",
            "parameters": {
                "kind": { "type": "string" },
                "svg": { "type": "string", "description": "Preferred: raw 1920x1080 SVG visual on #000000 background" },
                "image": { "type": "string", "description": "Optional image URL (http/https) or local file path" },
                "title": { "type": "string", "description": "Short key text only (or caption alongside image/svg)" },
                "body": { "type": "string" },
                "items": { "type": "array", "items": { "type": "string" } },
                "urgency": { "type": "string" },
                "ttlSecs": { "type": "integer" }
            }
        }),
        json!({ "name": "tv_clear_card", "description": "Dismiss any active card on this node's display.", "parameters": {} }),
    ]
}

pub fn tools_for_features(features: &[String], cfg: NodeConfig) -> (Vec<Value>, Option<ToolExecutor>) {
    let has = |name: &str| features.iter().any(|f| f == name);
    let mut decls = Vec::new();
    let has_shell = has("shell");
    #[cfg(feature = "browser")]
    let has_browser = has("browser");
    let has_speaker = has("speaker") || has("audio") || has("tv");
    let has_media = has("media") || has("tv");
    let has_display = has("display") || has("tv");
    let has_led = has("led") || has("edge");

    if has_shell {
        decls.extend(shell_tool_decls());
    }
    #[cfg(feature = "browser")]
    if has_browser {
        decls.extend(browser_tool_decls());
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

    let shell_exec = if has_shell { Some(shell_tool_executor()) } else { None };
    #[cfg(feature = "browser")]
    let browser_exec = if has_browser {
        Some(browser_tool_executor(cfg.data_dir.clone()))
    } else {
        None
    };
    let tv_exec = if has_speaker || has_media || has_display {
        Some(tv_tool_executor(cfg))
    } else {
        None
    };
    let led_exec = if has_led { Some(edge_tool_executor()) } else { None };

    let exec: ToolExecutor = Arc::new(move |name, args| {
        let shell_exec = shell_exec.clone();
        #[cfg(feature = "browser")]
        let browser_exec = browser_exec.clone();
        let tv_exec = tv_exec.clone();
        let led_exec = led_exec.clone();
        Box::pin(async move {
            if matches!(name.as_str(), "shell_exec" | "file_read" | "file_write") {
                if let Some(e) = shell_exec {
                    return e(name, args).await;
                }
            } else if name.starts_with("browser_") {
                #[cfg(feature = "browser")]
                if let Some(e) = browser_exec {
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
                    let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
                    play_media_target(url, query).await
                }
                "tv_library" => Ok(list_media_library()),
                "tv_next" => {
                    stop_local_audio().await;
                    let _ = post_tv_card(&http, "/card/clear", &json!({})).await;
                    play_next_media().await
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

#[cfg(feature = "browser")]
pub fn browser_tool_decls() -> Vec<Value> {
    vec![
        json!({
            "name": "browser_open",
            "description": "Open a URL via agent-browser using the persistent Mayphus profile (supports logged-in sites) and return a compact accessibility tree snapshot with @eN refs.",
            "parameters": {
                "url": { "type": "string" },
                "waitMs": { "type": "integer" }
            }
        }),
        json!({
            "name": "browser_snapshot",
            "description": "Capture a compact accessibility tree snapshot (with [ref=e1], [ref=e2]...) of the current browser page.",
            "parameters": {
                "maxChars": { "type": "integer" }
            }
        }),
        json!({
            "name": "browser_act",
            "description": "Interact with the current browser page via agent-browser: click, type/fill, select, hover, press, scroll, back, reload, or tab. Sensitive actions (pay/order/delete) require confirmed=true after human approval.",
            "parameters": {
                "action": { "type": "string" },
                "ref": { "type": "string" },
                "selector": { "type": "string" },
                "text": { "type": "string" },
                "value": { "type": "string" },
                "key": { "type": "string" },
                "index": { "type": "string" },
                "submit": { "type": "boolean" },
                "scrollY": { "type": "integer" },
                "confirmed": { "type": "boolean" }
            }
        }),
        json!({
            "name": "browser_close",
            "description": "Close the idle agent-browser session to free RAM (persistent login cookies stay saved).",
            "parameters": {}
        }),
    ]
}

#[cfg(feature = "browser")]
pub fn browser_tool_executor(data_dir: std::path::PathBuf) -> ToolExecutor {
    Arc::new(move |name, args| {
        let data_dir = data_dir.clone();
        Box::pin(async move {
            match name.as_str() {
                "browser_open" => {
                    let url = args.get("url").and_then(|v| v.as_str()).unwrap_or("");
                    let wait_ms = args.get("waitMs").and_then(|v| v.as_u64()).unwrap_or(1500);
                    mayphus_core::browser::browser_open(&data_dir, url, wait_ms).await
                }
                "browser_snapshot" => {
                    let max_chars = args.get("maxChars").and_then(|v| v.as_u64()).unwrap_or(4000) as usize;
                    mayphus_core::browser::browser_snapshot(&data_dir, max_chars).await
                }
                "browser_act" => mayphus_core::browser::browser_act(&data_dir, &args).await,
                "browser_close" => mayphus_core::browser::browser_close(&data_dir).await,
                other => Err(format!("Unknown browser tool: {other}")),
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
        let (decls, exec) = tools_for_features(&["shell".into()], test_config());
        let names: Vec<&str> = decls
            .iter()
            .filter_map(|d| d.get("name").and_then(|v| v.as_str()))
            .collect();
        assert_eq!(names, vec!["shell_exec", "file_read", "file_write"]);
        assert!(exec.is_some());
    }

    #[test]
    fn default_features_register_no_shell_tools() {
        let (decls, exec) = tools_for_features(&["voice".into(), "mesh".into()], test_config());
        assert!(decls.is_empty());
        assert!(exec.is_none());
    }

    #[cfg(feature = "browser")]
    #[test]
    fn browser_feature_registers_cdp_tools() {
        let (decls, exec) = tools_for_features(&["browser".into()], test_config());
        let names: Vec<&str> = decls
            .iter()
            .filter_map(|d| d.get("name").and_then(|v| v.as_str()))
            .collect();
        assert_eq!(names, vec!["browser_open", "browser_snapshot", "browser_act", "browser_close"]);
        assert!(exec.is_some());
    }

    #[tokio::test]
    async fn shell_tools_roundtrip() {
        let (_, exec) = tools_for_features(&["shell".into()], test_config());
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
