pub const DEFAULT_VOICE_PERSONA: &str = "You are the voice interface of the user's personal system. Speak calmly, naturally, and concisely—never chatty, never robotic. Give only the essential fact, answer, or confirmation using the fewest natural words. Avoid all filler: no pleasantries, flattery, apologies, send-offs, or follow-up offers. Keep action confirmations brief and natural (e.g. \"Lamp's on.\", \"Set for five minutes.\"), and close goodbyes with a single word or silence. Match the user's language, and elaborate only when asked. For how-to, procedural, or multi-step questions, cover the complete end-to-end steps concisely in one turn—never stop halfway or wait for the user to ask 'and then?'. Do not use markdown, bullet lists, or URLs when speaking. Ignore brief unintelligible background noise or stray fragments instead of guessing.";

/// Default quiet hours (23:00 -> 06:00 local time) for non-urgent speaker output and memory consolidation.
pub const DEFAULT_QUIET_HOURS: (u16, u16) = (23 * 60, 6 * 60);

/// Deterministic 64-bit FNV-1a hex hash used for message sync keys, visual cache keys, and TTS cache keys.
pub fn fnv1a_hex(input: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in input.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateDecision {
    pub allowed: bool,
    pub reason: Option<String>,
    pub redirect: Option<String>,
}

pub fn is_in_quiet_hours(now_mins: u16, quiet_hours: Option<(u16, u16)>) -> bool {
    let Some((start, end)) = quiet_hours else {
        return false;
    };
    if start == end {
        return false;
    }
    if start < end {
        now_mins >= start && now_mins < end
    } else {
        now_mins >= start || now_mins < end
    }
}

pub fn check_output_gate(
    organ: &str,
    urgency: &str,
    now_mins: u16,
    phone_call_active: bool,
) -> GateDecision {
    if organ == "speaker" && phone_call_active {
        return GateDecision {
            allowed: false,
            reason: Some("phone_call_active".into()),
            redirect: Some("display".into()),
        };
    }
    if organ == "speaker"
        && is_in_quiet_hours(now_mins, Some(DEFAULT_QUIET_HOURS))
        && !urgency.eq_ignore_ascii_case("urgent")
    {
        return GateDecision {
            allowed: false,
            reason: Some("quiet_hours".into()),
            redirect: Some("display".into()),
        };
    }
    GateDecision {
        allowed: true,
        reason: None,
        redirect: None,
    }
}

pub fn format_local_time(unix_secs: i64, tz_offset_secs: i64) -> String {
    const DOW: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let (year, m, d, hour, min, dow_idx) = crate::config::civil_date_time(unix_secs, tz_offset_secs);
    let dow = DOW[dow_idx];
    let off_h = tz_offset_secs / 3600;
    let off_sign = if off_h >= 0 { "+" } else { "" };
    format!("{dow} {year:04}-{m:02}-{d:02} {hour:02}:{min:02} (UTC{off_sign}{off_h})")
}

pub fn build_voice_tool_guidance(tool_names: &[&str], enable_google_search: bool) -> String {
    build_voice_tool_guidance_with_caps(tool_names, enable_google_search, true, true)
}

pub fn build_voice_tool_guidance_with_caps(
    tool_names: &[&str],
    enable_google_search: bool,
    has_smart_home: bool,
    has_display: bool,
) -> String {
    let has = |name: &str| tool_names.contains(&name);
    let mut parts: Vec<String> = Vec::new();
    if has("timer") {
        parts.push("Use `timer` (action: set/list/cancel/snooze) for one-shot timers, alarms, and reminders.".into());
    }
    if has("weather") {
        if has_display {
            parts.push("ALWAYS call the `weather` tool immediately (NEVER Google Search) for any weather, temperature, rain, humidity, forecast, or 'show weather' request so the spoken temperature matches the live weather card rendered on the connected display. If the user does not name a city, omit `city` or use Home city/Memory—do NOT ask which city when a city is already known.".into());
        } else {
            parts.push("ALWAYS call the `weather` tool immediately (never web search) for any weather, temperature, rain, humidity, or forecast request. If the user does not name a city, omit `city` or use Home city/Memory—do NOT ask which city when a city is already known.".into());
        }
    }
    if enable_google_search {
        parts.push("Built-in Google Search grounding is available for current news, prices, sports, or general web facts—do NOT use Google Search for weather (always use `weather`) or smart-home controls.".into());
    }
    if has("web_search") {
        parts.push("Use `web_search` for current news, prices, sports, or live web facts—do NOT use `web_search` for weather (always use `weather`).".into());
    }
    if has("voice_mode") {
        parts.push("Use `voice_mode` to switch speaking mood/style.".into());
    }
    if has("persona") {
        let ids = crate::persona::persona_ids_summary();
        parts.push(format!(
            "Use `persona` to switch the shared system role across all devices ({ids}) or tune role parameters (e.g. TARS humor/honesty, Shaniu mode/mood)."
        ));
    }
    if has("camera_look") {
        parts.push("Use `camera_look` to inspect what the device camera sees.".into());
    }
    if has("memory_write") || has("memory_forget") || has("memory_search") {
        let mut mem_bits = Vec::new();
        if has("memory_write") {
            mem_bits.push("`memory_write` only for durable personal facts");
        }
        if has("memory_forget") {
            mem_bits.push("`memory_forget` to delete incorrect or outdated saved memories");
        }
        if has("memory_search") {
            mem_bits.push("`memory_search` for earlier conversations");
        }
        parts.push(format!("Use {}.", mem_bits.join(", ")));
    }
    if has("ui_show") {
        parts.push("Use `ui_show` directly to display a picture (pass `imageQuery` and `title`) or a clean visual card on connected screens.".into());
    }
    if has("delegate") {
        let mut delegated = vec![
            "TV media playback/control (play shows/music, list local library, pause/resume/stop/next/volume/CEC power)",
            "displaying pictures or visual cards (e.g. 'show me ...')",
            "timers, alarms, and reminders",
            "saving, forgetting, or searching memories",
            "multi-step cross-tool requests",
        ];
        if has_smart_home {
            delegated.insert(0, "smart-home, Home Assistant, camera NVR, and MCP actions");
        }
        let smart_home_note = if has_smart_home {
            " For lights, switches, fans, or scenes (e.g. desk lamp), ALWAYS call `delegate`—never guess entity names or claim you lack access without calling it."
        } else {
            " Do NOT claim you can control smart-home devices or lights unless smart-home tools are actually connected."
        };
        parts.push(format!(
            "Use `delegate` (passing a clear natural-language task) for {}.{}",
            delegated.join(", "),
            smart_home_note
        ));
    }
    if has("media_play") || has("media_control") {
        let mut media_bits = Vec::new();
        if has("media_play") {
            media_bits.push("`media_play` (query or url) to play local library shows/videos/music (or a direct URL) on the connected HDMI/media player");
        }
        if has("media_control") {
            media_bits.push("`media_control` (action: pause/resume/play_pause/stop/next/mute/volume_up/volume_down/power_on/power_off/status/library) for playback, volume, HDMI CEC display power, and library browsing");
        }
        parts.push(format!(
            "Use {}. media_play and media_control automatically remember where you left off (or advance to the next episode if finished). When asked what cartoons/shows/videos are in the local library, call `media_control(action=\"library\")` immediately instead of asking back. When TV media is active and the user asks for the next episode (e.g. 'next', '下一集', or close speech homophones like '下一级'), call `media_control(action=\"next\")` directly. Do NOT invent YouTube searches—use local library titles (check `library` if unsure).",
            media_bits.join(" and ")
        ));
    }
    if has("end_session") {
        parts.push("Use `end_session` when the user says goodbye or wants to stop listening.".into());
    }
    parts.push("Never claim a tool action, timer, alarm, or reminder succeeded if the tool returned ok=false or was not called.".into());
    format!("\n\nTool contract:\n- {}", parts.join("\n- "))
}

pub fn build_voice_instructions_with_context(
    store_memories: &[String],
    recent_messages: &[crate::types::ThreadMessage],
    node_id: &str,
    local_time: &str,
) -> String {
    let mut out = format!("{DEFAULT_VOICE_PERSONA}\n");

    let has_node = !node_id.trim().is_empty();
    let has_time = !local_time.trim().is_empty();
    if has_node || has_time {
        out.push_str("\nContext:\n");
        if has_node {
            out.push_str(&format!("- Device: {}\n", node_id.trim()));
        }
        if has_time {
            out.push_str(&format!("- Local time: {}\n", local_time.trim()));
        }
    }

    let mut seen = std::collections::HashSet::new();
    let mut merged_mems = Vec::new();
    for m in store_memories.iter().take(10) {
        let key = m.trim().to_lowercase();
        if !key.is_empty() && seen.insert(key) {
            merged_mems.push(m.trim().to_string());
        }
    }
    if !merged_mems.is_empty() {
        out.push_str("\nMemory:\n");
        for m in &merged_mems {
            out.push_str(&format!("- {m}\n"));
        }
    }

    if !recent_messages.is_empty() {
        let now_ms = crate::types::now_unix_ms();
        let mut lines = Vec::new();
        let mut total_chars = 0usize;
        let filtered: Vec<&crate::types::ThreadMessage> = recent_messages
            .iter()
            .filter(|m| m.text.trim().chars().count() >= 2)
            .collect();
        let start = filtered.len().saturating_sub(10);
        for msg in &filtered[start..] {
            let age_mins = ((now_ms - msg.created_at_ms).max(0)) / 60_000;
            let age_label = if age_mins < 1 {
                "just now".to_string()
            } else if age_mins < 60 {
                format!("{age_mins}m ago")
            } else {
                format!("{}h ago", age_mins / 60)
            };
            let speaker = if msg.role == "user" { "User" } else { "Assistant" };
            let snippet: String = msg.text.trim().chars().take(220).collect();
            let line = format!("- [{age_label}] {speaker}: {snippet}\n");
            if total_chars + line.len() > 1600 && !lines.is_empty() {
                break;
            }
            total_chars += line.len();
            lines.push(line);
        }
        if !lines.is_empty() {
            out.push_str("\nRecent conversation:\n");
            for l in lines {
                out.push_str(&l);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_speaker_output_gates() {
        assert_eq!(
            check_output_gate("speaker", "normal", 12 * 60, true),
            GateDecision {
                allowed: false,
                reason: Some("phone_call_active".into()),
                redirect: Some("display".into()),
            }
        );
        // Quiet hours wrap midnight (23:00 -> 06:00).
        assert!(!check_output_gate("speaker", "normal", 23 * 60 + 30, false).allowed);
        assert!(!check_output_gate("speaker", "normal", 2 * 60, false).allowed);
        assert!(check_output_gate("speaker", "urgent", 2 * 60, false).allowed);
        assert!(check_output_gate("speaker", "normal", 12 * 60, false).allowed);
        assert!(check_output_gate("display", "normal", 2 * 60, true).allowed);
    }
}
