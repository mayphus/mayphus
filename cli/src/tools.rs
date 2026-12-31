#[cfg(feature = "edge")]
use mayphus_edge::led::{set_led, write_led_ring_frame};
#[cfg(feature = "media")]
use mayphus_stage::media::{
    clear_yielded_media, has_yielded_media, hdmi_cec_power, is_video_playing, list_media_library,
    mpv_control, mpv_status, play_media_target, play_next_media, restore_yielded_media,
    stop_local_media, yield_media_for_card,
};
use crate::speaker::{play_tts_locally_with_client, stop_local_audio};
use mayphus::{
    config::NodeConfig,
    node::{DisplayHandle, ToolExecutor},
};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
#[cfg(feature = "edge")]
use tokio::process::Command;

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
            "description": "Play local library video, shows, or music fullscreen on this HDMI/media node via mpv (or a direct http/https/file media URL). Automatically remembers playback progress and resumes where you left off (or advances to the next episode if finished). Use `media_control(action=\"library\")` to inspect available local titles. YouTube search is disabled by default unless MAYPHUS_MEDIA_YOUTUBE=1.",
            "parameters": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "Optional direct media URL (http/https/file)" },
                    "query": { "type": "string", "description": "Local library show/video/music title, or 'tv'/'media'/'music'/'continue' to play/resume" }
                }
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
            "description": "Display a pure A2UI v1.0 surface on this node's #000000 OLED canvas. Auto-dismisses after ttlSecs unless sticky is true.",
            "voice": false,
            "parameters": {
                "kind": { "type": "string" },
                "a2ui": { "type": "object", "description": "A2UI v1.0 surface object ({ version, createSurface: { surfaceId, catalogId, dataModel, components } })" },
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
    let has_speaker = has("speaker") || has("audio");
    let has_media = cfg!(feature = "media") && has("media");
    let has_display = has("display");
    #[cfg(feature = "edge")]
    let has_led = has("led") || has("edge");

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

    let io_exec = if has_speaker || has_media || has_display {
        Some(node_io_tool_executor(cfg, display))
    } else {
        None
    };
    #[cfg(feature = "edge")]
    let led_exec = if has_led { Some(edge_tool_executor()) } else { None };

    let exec: ToolExecutor = Arc::new(move |name, args| {
        let io_exec = io_exec.clone();
        #[cfg(feature = "edge")]
        let led_exec = led_exec.clone();
        Box::pin(async move {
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
                    #[cfg(feature = "media")]
                    clear_yielded_media().await;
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
                            display.clear_card();
                            Ok(json!({ "stopped": true, "clearCard": true }))
                        }
                        "power_on" | "on" => hdmi_cec_power(true).await,
                        "power_off" | "off" | "standby" => {
                            stop_local_media().await;
                            hdmi_cec_power(false).await
                        }
                        "status" => Ok(mpv_status().await),
                        "play_pause" | "pause" | "resume" | "mute" | "volume_up"
                        | "volume_down" => {
                            if matches!(action, "resume" | "play_pause")
                                && (has_yielded_media().await || !mayphus_stage::media::is_media_playing().await)
                            {
                                display.clear_card();
                            }
                            mpv_control(action).await
                        }
                        other => Err(format!("Unknown media_control action: {other}")),
                    }
                }
                "display_show_card" => {
                    if args.get("keepAlive").and_then(Value::as_bool) == Some(true) {
                        let ttl_secs = args
                            .get("ttlSecs")
                            .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f as u64)))
                            .unwrap_or(25)
                            .clamp(10, 180);
                        let extended = display.extend_active_ttl(ttl_secs);
                        return Ok(json!({
                            "ok": true,
                            "keepAlive": true,
                            "extended": extended
                        }));
                    }
                    if mayphus_stage::a2ui::a2ui_components(&args).is_none() {
                        return Err("a2ui v1.0 createSurface with components array required".into());
                    }
                    let is_standby = args.get("kind").and_then(Value::as_str) == Some("standby");
                    let sticky = args.get("sticky").and_then(Value::as_bool) == Some(true);
                    let ttl_secs = args
                        .get("ttlSecs")
                        .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f as u64)))
                        .unwrap_or(30)
                        .clamp(3, 3600);
                    #[cfg(feature = "media")]
                    if is_standby && is_video_playing().await {
                        return Ok(json!({
                            "shown": false,
                            "skipped": "media_playing",
                            "visible": false
                        }));
                    }
                    display.show_card(args);
                    let card_gen = display.generation();
                    let subscribers = display.subscriber_count();
                    #[cfg(feature = "media")]
                    let (media_yielded, video_covering) = if is_standby {
                        (false, is_video_playing().await)
                    } else {
                        let yielded = yield_media_for_card(card_gen).await;
                        if yielded && !sticky {
                            let disp_bg = display.clone();
                            tokio::spawn(async move {
                                tokio::time::sleep(Duration::from_secs(ttl_secs)).await;
                                if disp_bg.generation() == card_gen {
                                    disp_bg.clear_card();
                                    if let Err(err) = restore_yielded_media(Some(card_gen)).await {
                                        tracing::warn!("stage auto-resume yielded media failed: {err}");
                                    }
                                }
                            });
                        }
                        (yielded, is_video_playing().await)
                    };
                    #[cfg(not(feature = "media"))]
                    let (media_yielded, video_covering) = {
                        let _ = (is_standby, sticky, ttl_secs, card_gen);
                        (false, false)
                    };
                    Ok(json!({
                        "shown": true,
                        "subscribers": subscribers,
                        "mediaPlaying": video_covering,
                        "mediaYielded": media_yielded,
                        "visible": subscribers > 0 && !video_covering
                    }))
                }
                "display_clear_card" => {
                    display.clear_card();
                    #[cfg(feature = "media")]
                    let media_resumed = match restore_yielded_media(None).await {
                        Ok(Some(_)) => true,
                        Ok(None) => false,
                        Err(err) => {
                            tracing::warn!("stage restore yielded media on clear failed: {err}");
                            false
                        }
                    };
                    #[cfg(not(feature = "media"))]
                    let media_resumed = false;
                    Ok(json!({
                        "cleared": true,
                        "subscribers": display.subscriber_count(),
                        "mediaResumed": media_resumed
                    }))
                }
                other => Err(format!("Unknown node I/O tool: {other}")),
            }
        })
    })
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
    fn shell_feature_registers_no_tools() {
        let (decls, exec) = tools_for_features(&["shell".into()], test_config(), DisplayHandle::new());
        assert!(decls.is_empty());
        assert!(exec.is_none());
    }

    #[tokio::test]
    async fn display_tools_report_subscribers_and_visibility() {
        let display = DisplayHandle::new();
        let (_, exec) = tools_for_features(&["display".into()], test_config(), display.clone());
        let exec = exec.expect("display executor must exist");
        let card = json!({
            "kind": "notice",
            "a2ui": {
                "version": "1.0",
                "createSurface": {
                    "surfaceId": "main",
                    "catalogId": "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json",
                    "components": [{ "id": "root", "component": "Column", "children": [] }]
                }
            }
        });

        // No subscriber attached
        let r0 = exec("display_show_card".into(), card.clone())
            .await
            .expect("show card ok");
        assert_eq!(r0["shown"], true);
        assert_eq!(r0["subscribers"], 0);
        assert_eq!(r0["mediaPlaying"], false);
        assert_eq!(r0["visible"], false);

        // One subscriber attached
        let _rx = display.subscribe();
        let r1 = exec("display_show_card".into(), card)
            .await
            .expect("show card ok");
        assert_eq!(r1["subscribers"], 1);
        assert_eq!(r1["visible"], true);

        let clr = exec("display_clear_card".into(), json!({}))
            .await
            .expect("clear card ok");
        assert_eq!(clr["cleared"], true);
        assert_eq!(clr["subscribers"], 1);
    }
}
