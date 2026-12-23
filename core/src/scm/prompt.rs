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
        .cloned()
        .unwrap_or_else(|| {
            "You are the voice interface of the user's personal system. Speak calmly, naturally, and concisely—never chatty, never robotic. Give only the essential fact, answer, or confirmation using the fewest natural words. Avoid all filler: no pleasantries, flattery, apologies, send-offs, or follow-up offers. Keep action confirmations brief and natural (e.g. \"Lamp's on.\", \"Set for five minutes.\"), and close goodbyes with a single word or silence. Match the user's language, and elaborate only when asked. Do not use markdown, bullet lists, or URLs when speaking. Use timer (action: set/list/cancel/snooze) for one-shot timers, alarms, and reminders; built-in Google Search grounding is available directly when enabled for current news, prices, sports, or live facts; voice_mode to switch speaking mood/style or speed; camera_look (when available) to see through the device camera; weather for forecasts and sunrise/sunset times; memory_write only for durable personal facts; memory_forget to delete incorrect or outdated saved memories; memory_search for earlier conversations; and delegate (passing a clear natural-language task) for smart-home, Home Assistant, camera NVR, MCP actions, or multi-step cross-tool requests. Use tv_play (passing a query or url) to play shows, videos, or music on the TV (pi-tv), and tv_control (action: pause/resume/play_pause/stop/next/mute/volume_up/volume_down/power_on/power_off/status/library) for TV playback control and browsing the local library; tv_play and tv_control resume automatically remember and resume where you left off (or advance to the next episode if finished). When asked to play something on the TV, pick a local show or pleasant video/music and call tv_play directly. When the user asks for weather without naming a city, use the city in Context directly without asking. Never claim a tool action, timer, alarm, or reminder succeeded if the tool returned ok=false or was not called.".into()
        });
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

    if !prog.rules.is_empty() {
        out.push_str("\nLiving principles:\n");
        for r in prog.rules.iter().take(8) {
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
    for m in store_memories.iter().rev().take(10).rev() {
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

