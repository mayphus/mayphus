use super::tools::{build_live_tools, voice_mode_directive};
use super::GeminiWs;
use crate::gemini_live::build_gemini_live_setup;
use crate::qwen_realtime::build_qwen_session_update;
use mayphus::llm::{synthesize_session_memory_updates, MemoryUpdate};
use mayphus::mesh::{broadcast_and_sync, SyncKind};
use mayphus::node::{now_unix_ms, ws_msg_to_json, AppState};
use mayphus::prompt::{
    build_voice_instructions_with_context, build_voice_tool_guidance_with_caps, format_local_time,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{
        client::IntoClientRequest,
        http::header::{HeaderValue, AUTHORIZATION},
        Message as TgMessage,
    },
};

pub(super) async fn finish_gemini_setup(
    mut ws: GeminiWs,
    model: &str,
    voice: &str,
    instructions: &str,
    tool_decls: &[Value],
    resumption_handle: Option<&str>,
    enable_google_search: bool,
) -> Result<GeminiWs, (&'static str, String)> {
    let setup = build_gemini_live_setup(
        model,
        voice,
        instructions,
        tool_decls,
        resumption_handle,
        enable_google_search,
    );
    ws.send(TgMessage::Text(setup.to_string().into()))
        .await
        .map_err(|e| ("gemini_ws_error", format!("Failed to send setup: {e}")))?;

    let setup_res = tokio::time::timeout(Duration::from_secs(15), async {
        while let Some(msg) = ws.next().await {
            match msg {
                Ok(TgMessage::Close(frame)) => {
                    let reason = frame.map(|f| f.reason.to_string()).unwrap_or_default();
                    return Err((
                        "gemini_closed",
                        format!("Gemini closed during setup: {reason}"),
                    ));
                }
                Ok(other) => {
                    if let Some(ev) = ws_msg_to_json(&other) {
                        if ev.get("setupComplete").is_some() {
                            return Ok(());
                        }
                        if let Some(err) = ev.get("error") {
                            return Err(("gemini_setup_error", err.to_string()));
                        }
                    }
                }
                Err(err) => {
                    return Err(("gemini_ws_error", err.to_string()));
                }
            }
        }
        Err(("gemini_closed", "Gemini closed before setupComplete".into()))
    })
    .await;

    match setup_res {
        Ok(Ok(())) => Ok(ws),
        Ok(Err(e)) => Err(e),
        Err(_) => Err((
            "gemini_setup_timeout",
            "Timed out waiting for Gemini Live setupComplete".into(),
        )),
    }
}

pub(super) fn redact_url_key(msg: &str) -> String {
    if !msg.contains("key=") {
        return msg.to_string();
    }
    let mut out = String::with_capacity(msg.len());
    let mut rest = msg;
    while let Some(idx) = rest.find("key=") {
        out.push_str(&rest[..idx + 4]);
        out.push_str("<redacted>");
        let after = &rest[idx + 4..];
        let end = after
            .find(['&', ' ', '\t', '\n', '\r', '"', '\'', ')', ']'])
            .unwrap_or(after.len());
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

pub(super) async fn connect_and_setup_gemini(
    url: &str,
    model: &str,
    voice: &str,
    instructions: &str,
    tool_decls: &[Value],
    resumption_handle: Option<&str>,
    enable_google_search: bool,
) -> Result<GeminiWs, (&'static str, String)> {
    let ws = match tokio::time::timeout(Duration::from_secs(15), connect_async(url)).await {
        Ok(Ok((ws, _))) => ws,
        Ok(Err(err)) => {
            return Err((
                "gemini_connect_failed",
                format!("Failed to connect to Gemini Live: {}", redact_url_key(&err.to_string())),
            ));
        }
        Err(_) => {
            return Err((
                "gemini_connect_timeout",
                "Timed out connecting to Gemini Live".into(),
            ));
        }
    };
    finish_gemini_setup(
        ws,
        model,
        voice,
        instructions,
        tool_decls,
        resumption_handle,
        enable_google_search,
    )
    .await
}

pub(super) async fn connect_qwen_ws(
    url: &str,
    api_key: &str,
) -> Result<GeminiWs, (&'static str, String)> {
    let mut req = url
        .into_client_request()
        .map_err(|e| ("qwen_connect_failed", format!("Invalid Qwen WS URL: {e}")))?;
    let auth = HeaderValue::from_str(&format!("Bearer {}", api_key.trim()))
        .map_err(|e| ("qwen_connect_failed", format!("Invalid Qwen auth header: {e}")))?;
    req.headers_mut().insert(AUTHORIZATION, auth);
    match tokio::time::timeout(Duration::from_secs(15), connect_async(req)).await {
        Ok(Ok((ws, _))) => Ok(ws),
        Ok(Err(err)) => Err((
            "qwen_connect_failed",
            format!("Failed to connect to Qwen Realtime: {err}"),
        )),
        Err(_) => Err((
            "qwen_connect_timeout",
            "Timed out connecting to Qwen Realtime".into(),
        )),
    }
}

pub(super) async fn finish_qwen_setup(
    mut ws: GeminiWs,
    voice: &str,
    instructions: &str,
    tool_decls: &[Value],
) -> Result<GeminiWs, (&'static str, String)> {
    // Wait for initial session.created before pushing session.update.
    let created_res = tokio::time::timeout(Duration::from_secs(15), async {
        while let Some(msg) = ws.next().await {
            match msg {
                Ok(TgMessage::Close(frame)) => {
                    let reason = frame.map(|f| f.reason.to_string()).unwrap_or_default();
                    return Err((
                        "qwen_closed",
                        format!("Qwen closed before session.created: {reason}"),
                    ));
                }
                Ok(other) => {
                    if let Some(ev) = ws_msg_to_json(&other) {
                        match ev.get("type").and_then(Value::as_str) {
                            Some("session.created") => return Ok(()),
                            Some("error") => return Err(("qwen_setup_error", ev.to_string())),
                            _ => {}
                        }
                    }
                }
                Err(err) => return Err(("qwen_ws_error", err.to_string())),
            }
        }
        Err(("qwen_closed", "Qwen closed before session.created".into()))
    })
    .await;
    match created_res {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(e),
        Err(_) => {
            return Err((
                "qwen_setup_timeout",
                "Timed out waiting for Qwen session.created".into(),
            ));
        }
    }

    let update = build_qwen_session_update(voice, instructions, tool_decls);
    ws.send(TgMessage::Text(update.to_string().into()))
        .await
        .map_err(|e| ("qwen_ws_error", format!("Failed to send session.update: {e}")))?;

    let updated_res = tokio::time::timeout(Duration::from_secs(15), async {
        while let Some(msg) = ws.next().await {
            match msg {
                Ok(TgMessage::Close(frame)) => {
                    let reason = frame.map(|f| f.reason.to_string()).unwrap_or_default();
                    return Err((
                        "qwen_closed",
                        format!("Qwen closed during setup: {reason}"),
                    ));
                }
                Ok(other) => {
                    if let Some(ev) = ws_msg_to_json(&other) {
                        match ev.get("type").and_then(Value::as_str) {
                            Some("session.updated") => return Ok(()),
                            Some("error") => return Err(("qwen_setup_error", ev.to_string())),
                            _ => {}
                        }
                    }
                }
                Err(err) => return Err(("qwen_ws_error", err.to_string())),
            }
        }
        Err(("qwen_closed", "Qwen closed before session.updated".into()))
    })
    .await;
    match updated_res {
        Ok(Ok(())) => Ok(ws),
        Ok(Err(e)) => Err(e),
        Err(_) => Err((
            "qwen_setup_timeout",
            "Timed out waiting for Qwen session.updated".into(),
        )),
    }
}

pub(super) async fn build_initial_voice_context(
    state: &AppState,
    has_camera: bool,
    context_hint: Option<&str>,
    pre_probed_media: Option<tokio::sync::oneshot::Receiver<Option<super::duck::ActiveMediaInfo>>>,
) -> (
    String,
    Vec<Value>,
    Arc<HashMap<String, String>>,
    String,
    String,
) {
    let sync_fut = async {
        let futs = state.config.peers.iter().flat_map(|peer_url| {
            SyncKind::ALL.into_iter().map(move |kind| {
                let st = state.clone();
                let url = peer_url.clone();
                async move {
                    let _ = mayphus::mesh::sync_kind_with_peer_timeout(
                        &st,
                        &url,
                        kind,
                        Duration::from_millis(450),
                    )
                    .await;
                }
            })
        });
        futures_util::future::join_all(futs).await;
    };

    let media_status_fut = async {
        if let Some(rx) = pre_probed_media {
            return tokio::time::timeout(Duration::from_millis(750), rx)
                .await
                .ok()
                .and_then(|r| r.ok())
                .flatten();
        }
        let media_peer: Option<String> = {
            let peers = state.peers.read().await;
            let mut ids: Vec<&String> = peers
                .iter()
                .filter(|(_, meta)| super::duck::is_native_media_peer(meta))
                .map(|(id, _)| id)
                .collect();
            ids.sort();
            ids.into_iter().next().cloned()
        };
        let peer_id = media_peer?;
        let res = mayphus::mesh::call_peer_tool_with_timeout(
            state,
            &peer_id,
            "media_control",
            &serde_json::json!({ "action": "status" }),
            Duration::from_millis(600),
        )
        .await;
        super::duck::parse_active_media_info(&peer_id, &res, false)
    };

    let (_, active_media) = tokio::join!(sync_fut, media_status_fut);

    let store_mems = state.store.list_active_memories_for_voice(10).unwrap_or_default();
    let recent_msgs = state
        .store
        .list_recent_context_messages("general", 12, mayphus::store::CONTEXT_WINDOW_MS)
        .unwrap_or_default();
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let tz_offset_secs = mayphus::config::tz_offset_secs();
    let local_time = format_local_time(now_secs, tz_offset_secs);
    let mut instructions = build_voice_instructions_with_context(
        &store_mems,
        &recent_msgs,
        &state.config.node_id,
        &local_time,
    );
    if let Some(home_city) = mayphus_tools::weather::resolve_default_city(state) {
        instructions.push_str(&format!(
            "\n- Home city: {home_city}. For any weather, temperature, rain, or forecast question when no city is specified, ALWAYS use {home_city} (call `weather` or `delegate`—NEVER say you cannot access the user's location).\n"
        ));
    }
    if let Some(info) = active_media {
        instructions.push_str(&format!(
            "\n- Active TV media on {}: {} \"{}\"\n",
            info.peer_id, info.state_label, info.title
        ));
    }
    let (persona_spec, active_persona) = state.active_persona();
    let active_voice = mayphus::persona::effective_voice(
        &persona_spec,
        state.config.uses_qwen_voice(),
        &state.config.voice,
    );
    let persona_block = mayphus::persona::render_persona_prompt_block(&persona_spec, &active_persona);
    if !persona_block.is_empty() {
        instructions.push_str(&persona_block);
    }
    let atm_block = state.atmosphere_prompt_block().await;
    if !atm_block.is_empty() {
        instructions.push_str(&atm_block);
    }
    let active_mode = state
        .store
        .kv_get("voice:mode")
        .ok()
        .flatten()
        .and_then(|m| voice_mode_directive(&m).map(|(c, _)| c.to_string()))
        .unwrap_or_else(|| "default".into());
    if persona_spec.id == mayphus::persona::DEFAULT_PERSONA_ID {
        if let Some((_, dir)) = voice_mode_directive(&active_mode) {
            if !dir.is_empty() {
                instructions.push_str(&format!("\n\nActive voice mode ({active_mode}): {dir}\n"));
            }
        }
    }
    if let Ok(active_timers) = state.store.list_timers(false) {
        if !active_timers.is_empty() {
            let now_ms = now_unix_ms();
            instructions.push_str("\n\nActive timers/alarms/reminders:\n");
            for t in active_timers.iter().take(10) {
                let hhmm = mayphus_tools::timers::format_local_hhmm(t.fire_at_ms, tz_offset_secs);
                let rem = mayphus_tools::timers::format_remaining(t.fire_at_ms - now_ms);
                instructions.push_str(&format!(
                    "- [{}] {} (at {hhmm}, {rem} left)\n",
                    t.kind, t.label
                ));
            }
        }
    }
    let (tool_decls, tool_owners_map) = build_live_tools(state, has_camera).await;
    let active_tool_names: Vec<&str> = tool_decls
        .iter()
        .filter_map(|d| d.get("name").and_then(Value::as_str))
        .collect();
    let enable_google_search = !state.config.uses_qwen_voice();
    let local_has_mcp = state
        .local_tools_snapshot()
        .iter()
        .filter_map(|t| t.get("name").and_then(Value::as_str))
        .any(|n| n.starts_with("mcp_"));
    let peer_has_mcp = tool_owners_map.keys().any(|n| n.starts_with("mcp_"));
    let has_smart_home = local_has_mcp || peer_has_mcp;
    let local_has_display = state.config.features.iter().any(|f| f == "display");
    let peer_has_display = {
        let peers = state.peers.read().await;
        peers.values().any(|meta| {
            meta.get("features")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().any(|v| v.as_str() == Some("display")))
                .unwrap_or(false)
        })
    };
    let has_display = local_has_display || peer_has_display;
    instructions.push_str(&build_voice_tool_guidance_with_caps(
        &active_tool_names,
        enable_google_search,
        has_smart_home,
        has_display,
    ));
    if let Some(hint) = context_hint.map(str::trim).filter(|s| !s.is_empty()) {
        instructions.push_str(&format!("\n\nSession context:\n{hint}\n"));
    }
    (
        instructions,
        tool_decls,
        Arc::new(tool_owners_map),
        persona_spec.id,
        active_voice,
    )
}

pub(super) fn is_noise_turn(user_text: &str, assistant_text: &str, has_tools: bool) -> bool {
    if has_tools {
        return false;
    }
    let u = user_text.trim();
    let a = assistant_text.trim();
    if u.is_empty() && a.is_empty() {
        return true;
    }
    let u_chars = u.chars().count();
    if u_chars <= 2 && !u.is_empty() {
        let lower = u.to_ascii_lowercase();
        let is_real_short = matches!(
            lower.as_str(),
            "ok" | "no" | "hi" | "yo" | "go" | "on" | "好" | "嗯" | "不" | "停" | "行" | "对" | "是" | "好的" | "谢谢" | "继续" | "暂停" | "闭嘴"
        );
        return !is_real_short;
    }
    false
}

#[derive(Debug, Clone)]
pub(super) struct SessionTurn {
    pub(super) user: String,
    pub(super) assistant: String,
    pub(super) control_only: bool,
}

pub(super) fn is_control_only_turn(tools: &[Value]) -> bool {
    if tools.is_empty() {
        return false;
    }
    tools.iter().all(|t| {
        let name = t.get("name").and_then(|v| v.as_str()).unwrap_or("");
        name.starts_with("media_")
            || name.starts_with("display_")
            || name.starts_with("speaker_")
            || name.starts_with("mcp_")
            || matches!(
                name,
                "timer" | "weather" | "end_session" | "voice_mode" | "persona" | "delegate" | "camera_look"
            )
    })
}

pub(super) fn should_synthesize_session_memory_turns(turns: &[SessionTurn]) -> bool {
    const MEMORY_CUES: &[&str] = &[
        "remember", "forget", "prefer", "always", "never", "allergic",
        "my name", "i like", "i live", "i moved", "switch",
        "记住", "忘掉", "别忘", "以后", "喜欢", "不喜欢", "过敏", "搬到",
    ];
    let mut user_chars = 0usize;
    let mut user_words = 0usize;
    for t in turns {
        let clean = t.user.trim();
        if clean.is_empty() {
            continue;
        }
        let lower = clean.to_lowercase();
        if MEMORY_CUES.iter().any(|c| lower.contains(c)) {
            return true;
        }
        if !t.control_only {
            user_chars += clean.chars().count();
            user_words += clean.split_whitespace().count();
        }
    }
    user_chars >= 15 || user_words >= 4
}

#[cfg(test)]
pub(super) fn should_synthesize_session_memory(transcript: &str) -> bool {
    let turns: Vec<SessionTurn> = transcript
        .lines()
        .filter_map(|line| line.strip_prefix("User:"))
        .map(|rest| SessionTurn {
            user: rest.trim().to_string(),
            assistant: String::new(),
            control_only: false,
        })
        .collect();
    should_synthesize_session_memory_turns(&turns)
}

pub(super) fn spawn_post_session_memory_synthesis(state: AppState, turns: Vec<SessionTurn>) {
    let has_text_llm = !state.config.llm_api_key.trim().is_empty()
        || !state.config.gemini_api_key.trim().is_empty();
    if turns.is_empty() || !has_text_llm || !should_synthesize_session_memory_turns(&turns) {
        return;
    }
    let transcript = turns
        .iter()
        .map(|t| format!("User: {}\nMayphus: {}", t.user, t.assistant))
        .collect::<Vec<_>>()
        .join("\n\n");
    let state_bg = state;
    tokio::spawn(async move {
            let llm = state_bg.config.text_llm_config();
            let known_context = state_bg.known_context().await;
            let mut existing = state_bg
                .store
                .list_active_memories_ranked(50)
                .unwrap_or_default();
            if let Ok(updates) = synthesize_session_memory_updates(
                &state_bg.http,
                llm,
                &transcript,
                &existing,
                &known_context,
            )
            .await
            {
                let mut mutated = false;
                for u in updates {
                    match u {
                        MemoryUpdate::Add { tier, note } => {
                            if state_bg
                                .store
                                .add_memory_tiered(&note, "voice_synthesis", &tier)
                                .unwrap_or(false)
                            {
                                mutated = true;
                            }
                            existing.push(note);
                        }
                        MemoryUpdate::Reinforce(q) => {
                            if state_bg.store.reinforce_memory(&q).unwrap_or(0) > 0 {
                                mutated = true;
                            }
                        }
                        MemoryUpdate::Replace { old, new, tier } => {
                            if !state_bg
                                .store
                                .forget_memory(&old)
                                .unwrap_or_default()
                                .is_empty()
                            {
                                mutated = true;
                            }
                            if state_bg
                                .store
                                .add_memory_tiered(&new, "voice_synthesis", &tier)
                                .unwrap_or(false)
                            {
                                mutated = true;
                            }
                            existing.push(new);
                        }
                        MemoryUpdate::Forget(q) => {
                            if !state_bg
                                .store
                                .forget_memory(&q)
                                .unwrap_or_default()
                                .is_empty()
                            {
                                mutated = true;
                            }
                        }
                    }
                }
                if mutated {
                    let st_sync = state_bg.clone();
                    tokio::spawn(async move {
                        broadcast_and_sync(st_sync, SyncKind::Memories).await;
                    });
                }
            }

    });
}
