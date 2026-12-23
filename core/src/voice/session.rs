use super::tools::{build_live_tools, voice_mode_directive};
use super::GeminiWs;
use crate::gemini::{build_gemini_live_setup, synthesize_session_memory_updates, MemoryUpdate};
use crate::mesh::{broadcast_and_sync, SyncKind};
use crate::node::{now_unix_ms, ws_msg_to_json, AppState};
use crate::scm::{
    build_voice_instructions_with_context, build_voice_tool_guidance, format_local_time,
    ScmProgram, ScmTool,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio_tungstenite::{connect_async, tungstenite::Message as TgMessage};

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
                format!("Failed to connect to Gemini Live: {err}"),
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

#[cfg(feature = "jobs")]
pub(super) fn append_pending_decisions_context(
    instructions: &mut String,
    decisions: &[crate::jobs::DecisionRecord],
) {
    if decisions.is_empty() {
        return;
    }
    instructions.push_str(&format!(
        "\n\n## Pending Human Decisions ({})\n",
        decisions.len()
    ));
    instructions.push_str(
        "Handle the user's current request first. When natural, briefly mention that pending approval(s) are waiting; only read details or call `decision_resolve` if the user asks, or remind them they can also review via `mayphus decisions` in the CLI.\n",
    );
    for d in decisions {
        let first_line = d
            .question
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("");
        let mut summary: String = first_line.chars().take(160).collect();
        if first_line.chars().count() > 160 {
            summary.push_str("...");
        }
        instructions.push_str(&format!(
            "- Decision #{} (job #{}): {}\n",
            d.id, d.job_id, summary
        ));
    }
}

pub(super) async fn build_initial_voice_context(
    state: &AppState,
    has_camera: bool,
) -> (
    Arc<ScmProgram>,
    String,
    Arc<Vec<ScmTool>>,
    Vec<Value>,
    Arc<HashMap<String, String>>,
    String,
    f32,
) {
    let prog = state.brain.read().await.program.clone();
    let store_mems = state.store.list_active_memories_for_voice(10).unwrap_or_default();
    let recent_msgs = state
        .store
        .list_recent_messages("general", 8, 4 * 3600 * 1000)
        .unwrap_or_default();
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let tz_offset_secs = crate::config::tz_offset_secs();
    let local_time = format_local_time(now_secs, tz_offset_secs);
    #[cfg_attr(not(feature = "jobs"), allow(unused_mut))]
    let mut instructions = build_voice_instructions_with_context(
        &prog,
        &store_mems,
        &recent_msgs,
        "",
        &state.config.node_id,
        &local_time,
    );
    let active_mode = state
        .store
        .kv_get("voice:mode")
        .ok()
        .flatten()
        .and_then(|m| voice_mode_directive(&m).map(|(c, _)| c.to_string()))
        .unwrap_or_else(|| "default".into());
    if let Some((_, dir)) = voice_mode_directive(&active_mode) {
        if !dir.is_empty() {
            instructions.push_str(&format!("\n\nActive voice mode ({active_mode}): {dir}\n"));
        }
    }
    let effective_speed = state
        .store
        .kv_get("voice:speed")
        .ok()
        .flatten()
        .and_then(|s| s.parse::<f32>().ok())
        .map(|s| s.clamp(0.65, 1.4))
        .unwrap_or(state.config.playback_speed);
    if let Ok(active_timers) = state.store.list_timers(false) {
        if !active_timers.is_empty() {
            let now_ms = now_unix_ms();
            instructions.push_str("\n\nActive timers/alarms/reminders:\n");
            for t in active_timers.iter().take(10) {
                let hhmm = crate::timers::format_local_hhmm(t.fire_at_ms, tz_offset_secs);
                let rem = crate::timers::format_remaining(t.fire_at_ms - now_ms);
                instructions.push_str(&format!(
                    "- [{}] {} (at {hhmm}, {rem} left)\n",
                    t.kind, t.label
                ));
            }
        }
    }
    #[cfg(feature = "jobs")]
    {
        let pending = state.jobs.list_pending_decisions(5).unwrap_or_default();
        append_pending_decisions_context(&mut instructions, &pending);
    }
    let scm_tools = Arc::new(prog.tools.clone());
    let (mut tool_decls, tool_owners_map) =
        build_live_tools(state, &scm_tools, has_camera).await;
    tool_decls.retain(|decl| {
        decl.get("name")
            .and_then(|v| v.as_str())
            .map(|name| prog.tool_allowed(name))
            .unwrap_or(false)
    });
    let active_tool_names: Vec<&str> = tool_decls
        .iter()
        .filter_map(|d| d.get("name").and_then(|v| v.as_str()))
        .collect();
    let enable_google_search = prog.tool_allowed("web_search");
    instructions.push_str(&build_voice_tool_guidance(
        &active_tool_names,
        enable_google_search,
    ));
    (
        Arc::new(prog),
        instructions,
        scm_tools,
        tool_decls,
        Arc::new(tool_owners_map),
        active_mode,
        effective_speed,
    )
}

pub(super) fn should_dedup_reflex_tool(
    reflex_id: Option<&str>,
    tool_name: &str,
    args: &Value,
) -> bool {
    if tool_name != "tv_control" {
        return false;
    }
    let Some(rid) = reflex_id else {
        return false;
    };
    let expected_action = match rid {
        "tv-pause" => "pause",
        "tv-resume" => "resume",
        "tv-play-pause" => "play_pause",
        "tv-stop" => "stop",
        "tv-mute" => "mute",
        "tv-volume-up" => "volume_up",
        "tv-volume-down" => "volume_down",
        "tv-next" => "next",
        _ => return false,
    };
    args.get("action")
        .and_then(|v| v.as_str())
        .map(|a| a.eq_ignore_ascii_case(expected_action))
        .unwrap_or(false)
}

pub(super) fn is_noise_turn(
    user_text: &str,
    assistant_text: &str,
    has_tools: bool,
    has_reflex: bool,
) -> bool {
    if has_tools || has_reflex {
        return false;
    }
    let u = user_text.trim();
    let a = assistant_text.trim();
    if u.is_empty() && a.is_empty() {
        return true;
    }
    u.chars().count() <= 2 && a.chars().count() <= 20
}

#[derive(Debug, Clone)]
pub(super) struct SessionTurn {
    pub(super) user: String,
    pub(super) assistant: String,
    pub(super) control_only: bool,
}

pub(super) fn is_control_only_turn(tools: &[Value], has_reflex: bool) -> bool {
    if has_reflex {
        return true;
    }
    if tools.is_empty() {
        return false;
    }
    tools.iter().all(|t| {
        let name = t.get("name").and_then(|v| v.as_str()).unwrap_or("");
        name.starts_with("tv_")
            || name.starts_with("mcp_")
            || name.starts_with("job_")
            || name.starts_with("decision_")
            || matches!(
                name,
                "timer" | "weather" | "end_session" | "voice_mode" | "delegate" | "camera_look"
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
    let has_text_llm = !state.config.deepinfra_api_key.trim().is_empty()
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
            {
                let brain = state_bg.brain.read().await;
                for m in &brain.program.memories {
                    if !existing.iter().any(|e| e.eq_ignore_ascii_case(m)) {
                        existing.push(m.clone());
                    }
                }
            }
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
