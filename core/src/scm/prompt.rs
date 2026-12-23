use super::ScmProgram;

pub fn format_local_time(unix_secs: i64, tz_offset_secs: i64) -> String {
    const DOW: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    let (year, m, d, hour, min, dow_idx) = crate::config::civil_date_time(unix_secs, tz_offset_secs);
    let dow = DOW[dow_idx];
    let off_h = tz_offset_secs / 3600;
    let off_sign = if off_h >= 0 { "+" } else { "" };
    format!("{dow} {year:04}-{m:02}-{d:02} {hour:02}:{min:02} (UTC{off_sign}{off_h})")
}

pub fn build_voice_instructions(prog: &ScmProgram, legacy_memory: &str) -> String {
    build_voice_instructions_with_context(prog, &[], &[], legacy_memory, "mayphus-node", "")
}

const DEFAULT_VOICE_PERSONA: &str = "You are the voice interface of the user's personal system. Speak calmly, naturally, and concisely—never chatty, never robotic. Give only the essential fact, answer, or confirmation using the fewest natural words. Avoid all filler: no pleasantries, flattery, apologies, send-offs, or follow-up offers. Keep action confirmations brief and natural (e.g. \"Lamp's on.\", \"Set for five minutes.\"), and close goodbyes with a single word or silence. Match the user's language, and elaborate only when asked. Do not use markdown, bullet lists, or URLs when speaking. Ignore brief unintelligible background noise or stray fragments instead of guessing.";

const ENGINEERING_ONLY_PRINCIPLES: &[&str] = &[
    "no-redundant-docs",
    "fast-invariant-tests",
    "simplicity-budget",
    "uniform-nodes",
];

pub fn build_voice_tool_guidance(tool_names: &[&str], enable_google_search: bool) -> String {
    let has = |name: &str| tool_names.contains(&name);
    let mut parts: Vec<String> = Vec::new();
    if has("timer") {
        parts.push("Use `timer` (action: set/list/cancel/snooze) for one-shot timers, alarms, and reminders.".into());
    }
    if enable_google_search {
        parts.push("Built-in Google Search grounding is available directly for current news, prices, sports, or live facts.".into());
    }
    if has("voice_mode") {
        parts.push("Use `voice_mode` to switch speaking mood/style or speed.".into());
    }
    if has("camera_look") {
        parts.push("Use `camera_look` to inspect what the device camera sees.".into());
    }
    if has("weather") {
        parts.push("Use `weather` for forecasts and sunrise/sunset times; if the user does not name a city, use the city in Context directly without asking.".into());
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
    if has("delegate") {
        parts.push("Use `delegate` (passing a clear natural-language task) for smart-home, Home Assistant, camera NVR, MCP actions, or multi-step cross-tool requests.".into());
    }
    if has("tv_play") || has("tv_control") {
        let mut tv_bits = Vec::new();
        if has("tv_play") {
            tv_bits.push("`tv_play` (query or url) to play shows, videos, or music on the TV (pi-tv)");
        }
        if has("tv_control") {
            tv_bits.push("`tv_control` (action: pause/resume/play_pause/stop/next/mute/volume_up/volume_down/power_on/power_off/status/library) for TV playback and library browsing");
        }
        parts.push(format!(
            "Use {}. tv_play and tv_control resume automatically remember where you left off (or advance to the next episode if finished). When asked to play something on the TV, pick a local show or pleasant video/music and call tv_play directly.",
            tv_bits.join(" and ")
        ));
    }
    if has("end_session") {
        parts.push("Use `end_session` when the user says goodbye or wants to stop listening.".into());
    }
    parts.push("Never claim a tool action, timer, alarm, or reminder succeeded if the tool returned ok=false or was not called.".into());
    format!("\n\nTool contract:\n- {}", parts.join("\n- "))
}

pub fn build_voice_instructions_with_context(
    prog: &ScmProgram,
    store_memories: &[String],
    recent_messages: &[crate::store::ThreadMessage],
    legacy_memory: &str,
    node_id: &str,
    local_time: &str,
) -> String {
    let base_prompt = prog
        .prompts
        .get("voice")
        .filter(|s| !s.trim().is_empty())
        .cloned()
        .unwrap_or_else(|| DEFAULT_VOICE_PERSONA.into());
    let mut out = format!("{base_prompt}\n");

    if !node_id.trim().is_empty() || !local_time.trim().is_empty() || !prog.facts.is_empty() {
        out.push_str("\nContext:\n");
        if !node_id.trim().is_empty() {
            out.push_str(&format!("- Device: {}\n", node_id.trim()));
        }
        if !local_time.trim().is_empty() {
            out.push_str(&format!("- Local time: {}\n", local_time.trim()));
        }
        for (k, v) in &prog.facts {
            out.push_str(&format!("- {k}: {v}\n"));
        }
    }

    let voice_rules: Vec<_> = prog
        .rules
        .iter()
        .filter(|r| !ENGINEERING_ONLY_PRINCIPLES.contains(&r.id.as_str()))
        .take(8)
        .collect();
    if !voice_rules.is_empty() {
        out.push_str("\nLiving principles:\n");
        for r in voice_rules {
            out.push_str(&format!("- {}: {}\n", r.id, r.description));
        }
    }

    let mut seen = std::collections::HashSet::new();
    let mut merged_mems = Vec::new();
    for m in prog.memories.iter().rev().take(5).rev() {
        let key = m.trim().to_lowercase();
        if !key.is_empty() && seen.insert(key) {
            merged_mems.push(m.trim().to_string());
        }
    }
    for m in store_memories.iter().take(10) {
        let key = m.trim().to_lowercase();
        if !key.is_empty() && seen.insert(key) {
            merged_mems.push(m.trim().to_string());
        }
    }

    let legacy = legacy_memory.trim();
    if !merged_mems.is_empty() || !legacy.is_empty() {
        out.push_str("\nMemory:\n");
        for m in &merged_mems {
            out.push_str(&format!("- {m}\n"));
        }
        if !legacy.is_empty() {
            let excerpt: String = legacy.chars().take(800).collect();
            out.push_str(&excerpt);
            out.push('\n');
        }
    }

    if !recent_messages.is_empty() {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let mut lines = Vec::new();
        let mut total_chars = 0usize;
        for msg in recent_messages.iter().rev().take(4).rev() {
            if msg.text.trim().chars().count() < 2 {
                continue;
            }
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
            if total_chars + line.len() > 700 && !lines.is_empty() {
                break;
            }
            total_chars += line.len();
            lines.push(line);
        }
        if !lines.is_empty() {
            out.push_str("\nRecent conversation (last few hours):\n");
            for l in lines {
                out.push_str(&l);
            }
        }
    }
    out
}

