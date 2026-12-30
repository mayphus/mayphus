mod consolidation;
mod tools;

pub use consolidation::*;
pub use tools::*;

use crate::config::tz_offset_secs;
use crate::llm::{call_text_llm_tool_step_routed, resolve_tool_step_target, LlmRoute, LlmToolStep};
use crate::node::{now_unix_ms, AppState};
use crate::prompt::format_local_time;
use crate::types::truncate_chars_ellipsis;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::time::Duration;
use tracing::info;

const MAX_AGENT_STEPS: usize = 6;
const AGENT_TOTAL_BUDGET: Duration = Duration::from_secs(25);
const AGENT_STEP_MAX_TIMEOUT_SECS: u64 = 12;
const MAX_TOOL_OUTPUT_CHARS: usize = 6000;
const HA_CONTEXT_CACHE_TTL: Duration = Duration::from_secs(60);
const HA_CONTEXT_MAX_CHARS: usize = 2400;
const HA_GETLIVECONTEXT_TOOL: &str = "mcp_homeassistant_homeassistant__getlivecontext";
const MEDIA_LIBRARY_CACHE_TTL: Duration = Duration::from_secs(600);
const MEDIA_LIBRARY_MAX_CHARS: usize = 800;

const CONTEXT_RESET_CUES: &[&str] = &[
    "new topic",
    "fresh topic",
    "start over",
    "start fresh",
    "reset context",
    "clear context",
    "换个话题",
    "新话题",
    "重新开始聊",
    "清空上下文",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentResult {
    pub ok: bool,
    pub reply: String,
    pub steps: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub a2ui_card: Option<Value>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clear_card: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}


pub fn parse_context_reset_intent(task: &str) -> Option<&str> {
    let trimmed = task.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    for cue in CONTEXT_RESET_CUES {
        if lower == *cue {
            return Some("");
        }
        if lower.starts_with(cue) {
            // Find the byte boundary in `trimmed` matching `cue.len()` safely (all cues are ASCII
            // or UTF-8 phrases unchanged by `to_ascii_lowercase`).
            if let Some(rest) = trimmed.get(cue.len()..) {
                if let Some(first) = rest.chars().next() {
                    if first.is_whitespace()
                        || matches!(first, ',' | '，' | ':' | '：' | '.' | '。' | ';' | '；' | '!' | '！' | '?' | '？' | '-' | '—')
                    {
                        let cleaned = rest.trim_start_matches(|c: char| {
                            c.is_whitespace()
                                || matches!(c, ',' | '，' | ':' | '：' | '.' | '。' | ';' | '；' | '!' | '！' | '-' | '—')
                        });
                        return Some(cleaned);
                    }
                }
            }
        }
    }
    None
}

fn canonical_call_key(name: &str, args: &Value) -> (String, String) {
    (name.to_string(), args.to_string())
}

fn contains_cjk(s: &str) -> bool {
    s.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
}

pub(crate) fn compact_ha_live_context(raw: &Value) -> Option<String> {
    let inner = raw
        .get("output")
        .or_else(|| raw.get("result"))
        .unwrap_or(raw);
    let text = inner
        .get("text")
        .and_then(Value::as_str)
        .or_else(|| {
            inner
                .pointer("/raw/content/0/text")
                .and_then(Value::as_str)
        })?;
    let body = serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| v.get("result").and_then(Value::as_str).map(String::from))
        .unwrap_or_else(|| text.to_string());

    #[derive(Default)]
    struct Entry {
        name: String,
        domain: String,
        area: String,
        state: String,
        unit: String,
    }
    let mut entries: Vec<Entry> = Vec::new();
    let mut cur: Option<Entry> = None;
    let push_if_active = |entries: &mut Vec<Entry>, e: Entry| {
        let st_lower = e.state.to_ascii_lowercase();
        if e.name.is_empty() || st_lower == "unavailable" || st_lower == "unknown" {
            return;
        }
        if matches!(e.domain.as_str(), "switch" | "select") {
            let name_lower = e.name.to_ascii_lowercase();
            const NOISY_CAM_TOKENS: &[&str] = &[
                "camera",
                "watermark",
                "glimmer",
                "night vision",
                "wdr",
                "wide dynamic range",
                "indicator light",
                "motion tracking",
                "motion detection",
                "camera control",
                "sleep mode",
                "cruise",
                "ptz",
                "lens",
            ];
            if NOISY_CAM_TOKENS.iter().any(|tok| name_lower.contains(tok)) {
                return;
            }
        }
        entries.push(e);
    };
    for line in body.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("- names:") {
            if let Some(e) = cur.take() {
                push_if_active(&mut entries, e);
            }
            cur = Some(Entry {
                name: rest.trim().to_string(),
                ..Entry::default()
            });
        } else if let Some(ref mut e) = cur {
            if let Some(rest) = trimmed.strip_prefix("domain:") {
                e.domain = rest.trim().to_string();
            } else if let Some(rest) = trimmed.strip_prefix("areas:") {
                e.area = rest.trim().to_string();
            } else if let Some(rest) = trimmed.strip_prefix("state:") {
                e.state = rest
                    .trim()
                    .trim_matches(|c| c == '\'' || c == '"')
                    .to_string();
            } else if let Some(rest) = trimmed.strip_prefix("unit_of_measurement:") {
                e.unit = rest
                    .trim()
                    .trim_matches(|c| c == '\'' || c == '"')
                    .to_string();
            }
        }
    }
    if let Some(e) = cur.take() {
        push_if_active(&mut entries, e);
    }
    if entries.is_empty() {
        return None;
    }

    // Prioritize primary lights/fans/climate/sensors so dashboards & light control see them first.
    let priority = |d: &str| match d {
        "light" | "fan" | "climate" | "cover" | "lock" | "scene" | "script" => 0u8,
        "sensor" => 1u8,
        "switch" | "media_player" | "vacuum" | "todo" => 2u8,
        _ => 3u8,
    };
    entries.sort_by_key(|e| priority(&e.domain));

    let mut out = String::new();
    for e in entries {
        let mut meta = Vec::new();
        if !e.domain.is_empty() {
            meta.push(e.domain);
        }
        if !e.area.is_empty() {
            meta.push(format!("area={}", e.area));
        }
        if !e.state.is_empty() {
            if !e.unit.is_empty() {
                meta.push(format!("state={}{}", e.state, e.unit));
            } else {
                meta.push(format!("state={}", e.state));
            }
        }
        let line = if meta.is_empty() {
            format!("- {}\n", e.name)
        } else {
            format!("- {} ({})\n", e.name, meta.join(", "))
        };
        if out.len() + line.len() > HA_CONTEXT_MAX_CHARS && !out.is_empty() {
            break;
        }
        out.push_str(&line);
    }
    if out.trim().is_empty() {
        None
    } else {
        Some(out.trim_end().to_string())
    }
}

fn task_may_need_media(task: &str) -> bool {
    let lower = task.to_ascii_lowercase();
    const CUES: &[&str] = &[
        "play", "watch", "pause", "resume", "stop", "skip", "next", "previous", "tv", "video",
        "movie", "episode", "cartoon", "series", "music", "volume", "media", "mpv",
        "播放", "暂停", "继续", "停止", "下一集", "上一集", "电视", "视频", "电影", "动画",
        "音乐", "声音", "音量",
    ];
    CUES.iter().any(|c| lower.contains(c))
}

fn task_may_need_ha(task: &str) -> bool {
    let lower = task.to_ascii_lowercase();
    const CUES: &[&str] = &[
        "light", "lamp", "bulb", "bright", "dim", "turn on", "turn off", "switch", "fan",
        "purifier", "ac", "aircon", "climate", "curtain", "blind", "plug", "sensor", "temp",
        "humidity", "pm2.5", "home", "house", "room", "bedroom", "living", "status", "device",
        "灯", "亮", "暗", "开", "关", "空调", "风扇", "净化", "窗帘", "插座", "传感器", "温度",
        "湿度", "家里", "房间", "卧室", "客厅", "状态", "设备",
    ];
    CUES.iter().any(|c| lower.contains(c))
}

async fn get_cached_ha_context(
    state: &AppState,
    tool_owners: &std::collections::HashMap<String, String>,
    allow_fetch: bool,
) -> Option<String> {
    {
        let cache = state.ha_context_cache.read().await;
        if let Some((ts, ref compact)) = *cache {
            if ts.elapsed() < HA_CONTEXT_CACHE_TTL {
                return Some(compact.clone());
            }
        }
    }
    if !allow_fetch {
        return None;
    }
    let res = tokio::time::timeout(
        Duration::from_secs(3),
        execute_core_tool(state, tool_owners, HA_GETLIVECONTEXT_TOOL, &json!({})),
    )
    .await
    .ok()?;
    if res.get("ok").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let compact = compact_ha_live_context(&res)?;
    *state.ha_context_cache.write().await = Some((std::time::Instant::now(), compact.clone()));
    Some(compact)
}

pub(crate) fn compact_media_library(raw: &Value) -> Option<String> {
    let data = raw
        .get("output")
        .or_else(|| raw.get("result"))
        .unwrap_or(raw);
    let cols = data.get("collections").and_then(Value::as_array)?;
    let mut names = Vec::new();
    let mut total_len = 0usize;
    for col in cols {
        let Some(name) = col.get("name").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let add_len = name.len() + if names.is_empty() { 0 } else { 2 };
        if total_len + add_len > MEDIA_LIBRARY_MAX_CHARS && !names.is_empty() {
            break;
        }
        total_len += add_len;
        names.push(name);
    }
    if names.is_empty() {
        None
    } else {
        Some(names.join(", "))
    }
}

async fn get_cached_media_library(
    state: &AppState,
    tool_owners: &std::collections::HashMap<String, String>,
    allow_fetch: bool,
) -> Option<String> {
    {
        let cache = state.media_library_cache.read().await;
        if let Some((ts, ref compact)) = *cache {
            if ts.elapsed() < MEDIA_LIBRARY_CACHE_TTL {
                return Some(compact.clone());
            }
        }
    }
    if !allow_fetch {
        return None;
    }
    let res = tokio::time::timeout(
        Duration::from_secs(2),
        execute_core_tool(
            state,
            tool_owners,
            "media_control",
            &json!({ "action": "library" }),
        ),
    )
    .await
    .ok()?;
    if res.get("ok").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let compact = compact_media_library(&res)?;
    *state.media_library_cache.write().await = Some((std::time::Instant::now(), compact.clone()));
    Some(compact)
}

fn is_ha_action_suffix(name: &str) -> Option<&'static str> {
    if !name.starts_with("mcp_homeassistant_") {
        return None;
    }
    if name.ends_with("__hassturnon") {
        Some("turn_on")
    } else if name.ends_with("__hassturnoff") {
        Some("turn_off")
    } else if name.ends_with("__hasslightset") {
        Some("light_set")
    } else if name.ends_with("__hasssetposition") {
        Some("set_position")
    } else if name.contains("__hassclimate") {
        Some("climate")
    } else {
        None
    }
}

fn is_deterministic_action_tool(name: &str, args: &Value) -> bool {
    if is_ha_action_suffix(name).is_some()
        || matches!(
            name,
            "ui_show"
                | "display_show_card"
                | "display_clear_card"
                | "media_play"
                | "memory_write"
                | "memory_forget"
        )
    {
        return true;
    }
    if name == "media_control" {
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        return !action.is_empty() && !matches!(action.as_str(), "status" | "library");
    }
    if name == "timer" {
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        return matches!(action.as_str(), "set" | "cancel" | "snooze");
    }
    false
}

fn build_fast_action_reply(batch: &[(String, Value, Value)]) -> String {
    let mut parts = Vec::with_capacity(batch.len());
    for (name, args, res) in batch {
        let entity = args
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let part = match is_ha_action_suffix(name.as_str()) {
            Some("turn_on") => entity
                .map(|n| format!("{n} turned on."))
                .unwrap_or_else(|| "Turned on.".into()),
            Some("turn_off") => entity
                .map(|n| format!("{n} turned off."))
                .unwrap_or_else(|| "Turned off.".into()),
            Some("light_set") => entity
                .map(|n| format!("Updated {n}."))
                .unwrap_or_else(|| "Light updated.".into()),
            Some("set_position") => entity
                .map(|n| format!("Adjusted {n}."))
                .unwrap_or_else(|| "Position updated.".into()),
            Some("climate") => entity
                .map(|e| format!("Adjusted {e}."))
                .unwrap_or_else(|| "Climate updated.".into()),
            _ => match name.as_str() {
                "ui_show" => {
                    let title = args
                        .get("title")
                        .or_else(|| args.get("imageQuery"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let mut facts = Vec::new();
                    if let Some(metrics) = args.get("metrics").and_then(Value::as_array) {
                        for m in metrics.iter().take(3) {
                            let val = m.get("value").and_then(Value::as_str).unwrap_or("").trim();
                            let lbl = m.get("label").and_then(Value::as_str).unwrap_or("").trim();
                            if !val.is_empty() {
                                facts.push(if lbl.is_empty() {
                                    val.to_string()
                                } else {
                                    format!("{lbl}: {val}")
                                });
                            }
                        }
                    }
                    if facts.is_empty() {
                        if let Some(pts) = args.pointer("/chart/points").and_then(Value::as_array) {
                            let unit = args
                                .pointer("/chart/unit")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .trim();
                            for p in pts.iter().take(4) {
                                if let Some(v) = p.get("value").and_then(Value::as_f64) {
                                    let lbl = p
                                        .get("label")
                                        .and_then(Value::as_str)
                                        .unwrap_or("")
                                        .trim();
                                    let vs = if (v - v.round()).abs() < 0.05 {
                                        format!("{:.0}{unit}", v.round())
                                    } else {
                                        format!("{v:.1}{unit}")
                                    };
                                    facts.push(if lbl.is_empty() {
                                        vs
                                    } else {
                                        format!("{lbl} {vs}")
                                    });
                                }
                            }
                        }
                    }
                    let base = match title {
                        Some(t) => format!("Showing {t}"),
                        None if args.get("imagePrompt").and_then(Value::as_str).is_some() => {
                            "Showing visual".to_string()
                        }
                        None => "Displayed".to_string(),
                    };
                    if facts.is_empty() {
                        format!("{base}.")
                    } else {
                        truncate_chars_ellipsis(
                            &format!("{base} on screen ({}).", facts.join("; ")),
                            200,
                        )
                    }
                }
                "display_show_card" => "Displayed.".into(),
                "display_clear_card" => "Cleared display.".into(),
                "media_play" => res
                    .get("output")
                    .unwrap_or(res)
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|t| format!("Playing {t}."))
                    .unwrap_or_else(|| "Playing.".into()),
                "media_control" => {
                    let act = args.get("action").and_then(Value::as_str).unwrap_or("done");
                    format!("Media {act}.")
                }
                "timer" => {
                    let act = args
                        .get("action")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_ascii_lowercase();
                    let label = res
                        .get("output")
                        .unwrap_or(res)
                        .pointer("/timer/label")
                        .or_else(|| args.get("label"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    match act.as_str() {
                        "set" => label
                            .map(|l| format!("Timer set: {l}."))
                            .unwrap_or_else(|| "Timer set.".into()),
                        "cancel" => "Timer cancelled.".into(),
                        "snooze" => "Timer snoozed.".into(),
                        _ => "Done.".into(),
                    }
                }
                "memory_write" => "Saved to memory.".into(),
                "memory_forget" => "Updated memory.".into(),
                _ => "Done.".into(),
            },
        };
        parts.push(part);
    }
    parts.join(" ")
}

pub fn is_hard_agent_task(task: &str) -> bool {
    let trimmed = task.trim();
    if trimmed.chars().count() >= 180 {
        return true;
    }
    let lower = trimmed.to_lowercase();
    const HARD_CUES: &[&str] = &[
        "analyze",
        "analysis",
        "architect",
        "debug",
        "diagnose",
        "tradeoff",
        "trade-off",
        "pros and cons",
        "strategy",
        "deep dive",
        "refactor",
        "algorithm",
        "design a",
        "write code",
        "troubleshoot",
        "step by step",
        "compare in detail",
        "explain why",
        "深度",
        "详细分析",
        "分析一下",
        "架构",
        "排查",
        "调试",
        "方案",
        "权衡",
        "优缺点",
        "规划",
        "原理",
        "写代码",
        "重构",
        "推理",
    ];
    HARD_CUES.iter().any(|c| lower.contains(c))
}

pub async fn run_agent_turn(state: &AppState, task: &str) -> AgentResult {
    run_agent_turn_with_route(state, task, false).await
}

pub async fn run_agent_turn_with_route(
    state: &AppState,
    task: &str,
    realtime: bool,
) -> AgentResult {
    let task = task.trim();
    if task.is_empty() {
        return AgentResult {
            ok: false,
            reply: String::new(),
            steps: vec![],
            a2ui_card: None,
            clear_card: false,
            error: Some("task is required".into()),
        };
    }
    let effective_task = if let Some(remainder) = parse_context_reset_intent(task) {
        let _ = state.store.reset_conversation_context();
        if remainder.is_empty() {
            let reply = if contains_cjk(task) {
                "好的，已开启新话题。"
            } else {
                "Fresh topic."
            };
            return AgentResult {
                ok: true,
                reply: reply.into(),
                steps: vec![json!({ "tool": "context_reset", "ok": true })],
                a2ui_card: None,
                clear_card: false,
                error: None,
            };
        }
        remainder
    } else {
        task
    };
    let llm = state.config.text_llm_config();
    if !llm.is_configured() {
        return AgentResult {
            ok: false,
            reply: String::new(),
            steps: vec![],
            a2ui_card: None,
            clear_card: false,
            error: Some("no backend text LLM configured".into()),
        };
    }

    let tools = build_agent_tools(state).await;
    let tool_owners = collect_peer_tool_owners(state).await;
    let local_time = format_local_time(now_unix_ms() / 1000, tz_offset_secs());
    let top_mems = state
        .store
        .list_active_memories_for_voice(6)
        .unwrap_or_default();
    let recent_msgs = state
        .store
        .list_recent_context_messages("general", 6, crate::store::CONTEXT_WINDOW_MS)
        .unwrap_or_default();

    let (persona_spec, active_persona) = state.active_persona();
    let persona_block = crate::persona::render_persona_prompt_block(&persona_spec, &active_persona);
    let atm_block = state.atmosphere_prompt_block().await;
    let mut system = format!(
        "You are the user's personal agent.\n\
         Local time: {local_time}\n\
         Complete requests accurately using available tools, chaining calls as needed. \
         ALWAYS call `weather` for weather, temperature, rain, or forecast queries so the live weather card is displayed (if the user omits a city, infer it from Memories when known; otherwise ask briefly and save it with `memory_write`). \
         Use `memory_search` when past context may help. \
         Use `web_search` ONLY for live/real-time facts (today's news, current prices, sports scores, recent events). For stable general knowledge, science, geography, or comparisons (e.g. city population/climate), answer directly and call `ui_show` in step 1 without `web_search`. \
         When the answer involves multiple metrics, device states, schedules, lists, comparisons, or useful quick-action buttons, call ui_show to display a clean visual card alongside your brief spoken summary. Keep displays quiet for simple conversational replies. \
         For concrete topics/animals/places/objects with facts, combine `imageQuery` + `metrics`/`items`/`body` in `ui_show` so wide screens automatically render a crisp split visual+facts layout. \
         For creative, imaginary, or stylized illustrations ('draw/generate/imagine a cat astronaut'), pass `imagePrompt` in `ui_show` to generate a custom dark-background image. \
         For numeric trends or quantitative comparisons, pass `chart` (`type: \"line\"|\"bar\"`, `unit`, `points`) in `ui_show` for a crisp deterministic chart. \
         For conceptual takeaways, quotes, or simplified summaries, pass `layout: \"statement\"` in `ui_show`. \
         For any dynamic room atmosphere, immersive scene/mood ('rainy Kyoto tea house', 'fireplace cabin', 'orbiting Saturn', 'cyberpunk focus'), OR time travel / 时空穿梭 / era jump / return-to-normal request, ALWAYS call `atmosphere` (passing `title`, `mood`, optional `year`/`date` for time travel warp + Time PIP, optional `pip`, `transition`, `imagePrompt`, `accent`, `ledPattern`, `sound`, or `action: \"clear\"` to return to normal) to transform displays, PIP HUD, LEDs, chimes, and room lights together. \
         For any visual inspection request ('look at this', 'what is this', 'check the 3D printer / living room / Mi 8 camera', '看看这个', '帮我看看'), call `camera_look` (pass `question`, optional `camera` name/node, `facing`, `zoom`; or `action: \"list\"` to list available cameras across the mesh). \
         For personal Apple Photos library searches or TV photo slideshows ('show my photos from...', '看看去年的照片', '放宝宝的照片', 'next photo', 'stop slideshow'), call `photos_show` or `photos_control` when available (if not advertised, honestly say the MacBook photo library peer is offline). \
         Never claim an action succeeded if its tool returned ok=false or was not called. \
         When done, respond with ONE concise plain-text factual summary suitable to speak aloud (no markdown, no filler)."
    );
    let has_media_tools = tools
        .iter()
        .any(|t| t.get("name").and_then(Value::as_str) == Some("media_play"))
        && tools
            .iter()
            .any(|t| t.get("name").and_then(Value::as_str) == Some("media_control"));
    let has_ha_context_tool = tools
        .iter()
        .any(|t| t.get("name").and_then(Value::as_str) == Some(HA_GETLIVECONTEXT_TOOL));
    let has_mcp_tools = tools.iter().any(|t| {
        t.get("name")
            .and_then(Value::as_str)
            .is_some_and(|n| n.starts_with("mcp_"))
    });
    let allow_media_fetch = has_media_tools && task_may_need_media(effective_task);
    let allow_ha_fetch = has_mcp_tools && has_ha_context_tool && task_may_need_ha(effective_task);
    let (media_lib, ha_ctx) = tokio::join!(
        async {
            if has_media_tools {
                get_cached_media_library(state, &tool_owners, allow_media_fetch).await
            } else {
                None
            }
        },
        async {
            if has_mcp_tools && has_ha_context_tool {
                get_cached_ha_context(state, &tool_owners, allow_ha_fetch).await
            } else {
                None
            }
        },
    );
    if let Some(lib) = media_lib {
        system.push_str(&format!(
            "\nLocal TV media library (use exact title with media_play; do NOT invent unavailable titles): {lib}"
        ));
    }
    if !persona_block.is_empty() {
        system.push_str(&persona_block);
    }
    if !atm_block.is_empty() {
        system.push_str(&atm_block);
    }
    if let Some(screen) = state.display.active_card_summary() {
        system.push_str(&format!(
            "\nCurrent screen (evolve or replace cleanly if the user refers to what's on screen, e.g. 'simplify', 'translate', 'add X'):\n{screen}\n"
        ));
    }
    let mut ha_ctx_injected = false;
    if has_mcp_tools {
        if let Some(ha_ctx) = ha_ctx {
            ha_ctx_injected = true;
            system.push_str(&format!(
                "\nHome Assistant entities (live snapshot — do NOT call getlivecontext unless a tool call fails):\n\
                 - CRITICAL: always pass the EXACT verbatim entity name from this list (e.g. 'Desk lamp Light', NEVER shorten to 'desk lamp') and omit 'area' when using an exact entity name.\n\
                 - For 'the light' (turn on/off/up/down/brighter/dim), ignore camera indicator light switches and control the active domain=light entity directly (never ask 'which light?'). For 'turn up'/'brighter' call hasslightset with brightness=100; for 'dim'/'turn down' use brightness=20.\n\
                 - When asked to show/display home or device status, ALWAYS call ui_show in step 1 with concise sensor metrics (up to 4: e.g. Living Room Temp, Humidity, Bedroom Temp, PM2.5) and key device items (up to 5 clean short labels like 'Desk Lamp', 'Air Purifier' with room in subtitle and 'ON'/'OFF' in badge—never put domain names like 'light'/'fan'/'switch' in trailing, and never output markdown bullets).\n{ha_ctx}"
            ));
        } else {
            system.push_str(
                "\nSmart-home: For lights (e.g. desk lamp), switches, or fans, if an entity's exact name/language is unknown or a direct turn-on/off fails, call `getlivecontext` first (e.g. with domain=\"light\") to inspect actual device names, then call the matching control tool with the exact name.",
            );
        }
    }
    {
        let peers = state.peers.read().await;
        if !peers.is_empty() {
            let mut nodes = vec![format!(
                "{} [{}]",
                state.config.node_id,
                state.config.features.join(", ")
            )];
            let mut peer_ids: Vec<&String> = peers.keys().collect();
            peer_ids.sort();
            for id in peer_ids {
                let feats = peers
                    .get(id)
                    .and_then(|m| m.get("features"))
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                nodes.push(format!("{id} [{feats}]"));
            }
            system.push_str(&format!(
                "\nNodes: {}\nWhen the user names a specific device, pass its nodeId as targetNode if the tool accepts targetNode.",
                nodes.join(", ")
            ));
        }
    }
    if !top_mems.is_empty() {
        system.push_str("\n\nMemories:\n");
        for m in &top_mems {
            system.push_str(&format!("- {m}\n"));
        }
    }
    if !recent_msgs.is_empty() {
        let mut lines = Vec::new();
        let mut total_chars = 0usize;
        for msg in &recent_msgs {
            let speaker = if msg.role == "user" { "User" } else { "Assistant" };
            let text = truncate_chars_ellipsis(msg.text.trim(), 140);
            if text.is_empty() {
                continue;
            }
            let line = format!("- {speaker}: {text}\n");
            if total_chars + line.len() > 500 && !lines.is_empty() {
                break;
            }
            total_chars += line.len();
            lines.push(line);
        }
        if !lines.is_empty() {
            system.push_str("\nRecent turns (last 30m):\n");
            for l in lines {
                system.push_str(&l);
            }
        }
    }

    let route = if is_hard_agent_task(effective_task) {
        LlmRoute::Hard
    } else if realtime {
        LlmRoute::Fast
    } else {
        LlmRoute::Daily
    };
    let started = tokio::time::Instant::now();
    let mut messages = vec![json!({ "role": "user", "content": effective_task })];
    let mut steps = Vec::new();
    let mut last_card: Option<Value> = None;
    let mut clear_card = false;
    let mut failed_calls: HashSet<(String, String)> = HashSet::new();
    let mut ha_tool_failed = false;

    for step_idx in 0..MAX_AGENT_STEPS {
        let rem_secs = AGENT_TOTAL_BUDGET
            .saturating_sub(started.elapsed())
            .as_secs();
        if rem_secs < 2 {
            info!(
                "agent turn ok=false steps={} ms={} err=timeout",
                steps.len(),
                started.elapsed().as_millis()
            );
            return AgentResult {
                ok: false,
                reply: String::new(),
                steps,
                a2ui_card: last_card,
                clear_card,
                error: Some("agent timed out".into()),
            };
        }
        let step_timeout = rem_secs.min(AGENT_STEP_MAX_TIMEOUT_SECS);
        let filtered_tools: Vec<Value>;
        let step_tools: &[Value] = if ha_ctx_injected && !ha_tool_failed {
            filtered_tools = tools
                .iter()
                .filter(|t| t.get("name").and_then(Value::as_str) != Some(HA_GETLIVECONTEXT_TOOL))
                .cloned()
                .collect();
            &filtered_tools
        } else {
            &tools
        };
        let step_model = resolve_tool_step_target(llm, route)
            .map(|(_, m)| m)
            .unwrap_or("unknown");
        let llm_started = tokio::time::Instant::now();
        let step = match call_text_llm_tool_step_routed(
            &state.http,
            llm,
            &system,
            &messages,
            step_tools,
            route,
            step_timeout,
        )
        .await
        {
            Ok(s) => s,
            Err(e) => {
                info!(
                    "agent turn ok=false steps={} ms={} route={} model={} err=llm_step",
                    steps.len(),
                    started.elapsed().as_millis(),
                    route.as_str(),
                    step_model
                );
                return AgentResult {
                    ok: false,
                    reply: String::new(),
                    steps,
                    a2ui_card: last_card,
                    clear_card,
                    error: Some(e),
                };
            }
        };
        let llm_ms = llm_started.elapsed().as_millis();

        match step {
            LlmToolStep::FinalText(text) => {
                info!(
                    "agent step={} route={} model={} llm_ms={} tool_ms=0 tools=[] fast_exit=false",
                    step_idx + 1,
                    route.as_str(),
                    step_model,
                    llm_ms
                );
                info!(
                    "agent turn ok=true steps={} ms={}",
                    steps.len(),
                    started.elapsed().as_millis()
                );
                return AgentResult {
                    ok: true,
                    reply: if text.trim().is_empty() {
                        "Done.".into()
                    } else {
                        text.trim().to_string()
                    },
                    steps,
                    a2ui_card: last_card,
                    clear_card,
                    error: None,
                };
            }
            LlmToolStep::ToolCalls {
                assistant_message,
                calls,
            } => {
                messages.push(assistant_message);
                let tool_started = tokio::time::Instant::now();
                let mut seen_in_batch: HashSet<(String, String)> = HashSet::new();
                let mut unique_calls = Vec::with_capacity(calls.len());
                let mut dup_calls = Vec::new();
                for call in calls {
                    let key = canonical_call_key(&call.name, &call.args);
                    if seen_in_batch.insert(key.clone()) {
                        unique_calls.push((call, key));
                    } else {
                        dup_calls.push((call, key));
                    }
                }
                let failed_ref = &failed_calls;
                let futs = unique_calls.into_iter().map(|(call, key)| {
                    let owners_ref = &tool_owners;
                    async move {
                        let res = if call.name == "delegate" {
                            json!({ "ok": false, "error": "cannot recurse into delegate" })
                        } else if failed_ref.contains(&key) {
                            json!({
                                "ok": false,
                                "error": "identical tool call already failed earlier in this turn; try different arguments or report the failure to the user"
                            })
                        } else {
                            execute_core_tool(state, owners_ref, &call.name, &call.args).await
                        };
                        (call, key, res)
                    }
                });
                let results = futures_util::future::join_all(futs).await;
                for (dup_call, _) in dup_calls {
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": dup_call.id,
                        "name": dup_call.name,
                        "content": "{\"ok\":true,\"note\":\"deduplicated identical call in same batch\"}"
                    }));
                }
                let tool_ms = tool_started.elapsed().as_millis();
                let mut all_ok = true;
                let mut all_fast_exit = !results.is_empty();
                let mut batch_names = Vec::with_capacity(results.len());
                let mut batch_summary_items = Vec::with_capacity(results.len());
                let mut invalidate_ha_cache = false;
                let mut invalidate_media_cache = false;
                for (call, key, res) in results {
                    let ok = res.get("ok").and_then(Value::as_bool).unwrap_or(true)
                        && res.pointer("/output/ok").and_then(Value::as_bool).unwrap_or(true);
                    if !ok {
                        all_ok = false;
                        failed_calls.insert(key);
                        if call.name.starts_with("mcp_homeassistant_") {
                            invalidate_ha_cache = true;
                            ha_tool_failed = true;
                        }
                        if call.name == "media_play" {
                            invalidate_media_cache = true;
                        }
                    } else if is_ha_action_suffix(&call.name).is_some() {
                        invalidate_ha_cache = true;
                    }
                    if !is_deterministic_action_tool(&call.name, &call.args) {
                        all_fast_exit = false;
                    }
                    let wants_clear = res.get("clearCard").and_then(Value::as_bool) == Some(true)
                        || res.pointer("/output/clearCard").and_then(Value::as_bool) == Some(true);
                    if ok && wants_clear {
                        last_card = None;
                        clear_card = true;
                    } else if let Some(card) = state.ui.build_tool_card(&call.name, &res) {
                        last_card = Some(card);
                        clear_card = false;
                    }
                    let mut step_entry = json!({ "tool": call.name, "ok": ok });
                    if call.name == "media_control" {
                        if let Some(act) = call.args.get("action").and_then(Value::as_str) {
                            step_entry["action"] = json!(act);
                        }
                    }
                    steps.push(step_entry);
                    batch_names.push(call.name.clone());
                    let mut content = res.to_string();
                    if content.chars().count() > MAX_TOOL_OUTPUT_CHARS {
                        content = content.chars().take(MAX_TOOL_OUTPUT_CHARS).collect();
                        content.push_str("...[truncated]");
                    }
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": call.id,
                        "name": call.name,
                        "content": content
                    }));
                    batch_summary_items.push((call.name, call.args, res));
                }
                if invalidate_ha_cache {
                    *state.ha_context_cache.write().await = None;
                }
                if invalidate_media_cache {
                    *state.media_library_cache.write().await = None;
                }
                let fast_exit = all_ok && all_fast_exit;
                info!(
                    "agent step={} route={} model={} llm_ms={} tool_ms={} tools={:?} fast_exit={}",
                    step_idx + 1,
                    route.as_str(),
                    step_model,
                    llm_ms,
                    tool_ms,
                    batch_names,
                    fast_exit
                );
                if fast_exit {
                    let reply = build_fast_action_reply(&batch_summary_items);
                    info!(
                        "agent turn ok=true steps={} ms={} fast_exit=true",
                        steps.len(),
                        started.elapsed().as_millis()
                    );
                    return AgentResult {
                        ok: true,
                        reply,
                        steps,
                        a2ui_card: last_card,
                        clear_card,
                        error: None,
                    };
                }
            }
        }
    }

    info!(
        "agent turn ok=false steps={} ms={} err=max_steps",
        steps.len(),
        started.elapsed().as_millis()
    );
    AgentResult {
        ok: false,
        reply: String::new(),
        steps,
        a2ui_card: last_card,
        clear_card,
        error: Some("reached max reasoning steps before finishing".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use crate::config::NodeConfig;
    use crate::store::NodeStore;
    use axum::{routing::post, Json, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[tokio::test]
    async fn agent_turn_runs_parallel_tools_and_recovers() {
        let round = Arc::new(AtomicUsize::new(0));
        let round_srv = round.clone();
        let app = Router::new().route(
            "/chat/completions",
            post(move |Json(body): Json<Value>| {
                let round = round_srv.clone();
                async move {
                    let r = round.fetch_add(1, Ordering::SeqCst);
                    if r == 0 {
                        Json(json!({
                            "choices": [{
                                "message": {
                                    "role": "assistant",
                                    "content": Value::Null,
                                    "tool_calls": [
                                        {
                                            "id": "call-mem",
                                            "type": "function",
                                            "function": {
                                                "name": "memory_search",
                                                "arguments": "{\"query\":\"oolong\"}"
                                            }
                                        },
                                        {
                                            "id": "call-mem-write",
                                            "type": "function",
                                            "function": {
                                                "name": "memory_write",
                                                "arguments": "{}"
                                            }
                                        }
                                    ]
                                }
                            }]
                        }))
                    } else {
                        let msgs = body
                            .get("messages")
                            .and_then(Value::as_array)
                            .expect("messages array");
                        let joined = serde_json::to_string(msgs).unwrap_or_default();
                        assert!(
                            joined.contains("oolong tea"),
                            "expected memory search output in tool messages: {joined}"
                        );
                        assert!(
                            joined.contains("note is required"),
                            "expected missing-note error in tool messages: {joined}"
                        );
                        Json(json!({
                            "choices": [{
                                "message": {
                                    "role": "assistant",
                                    "content": "You drink oolong tea."
                                }
                            }]
                        }))
                    }
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock llm");
        let addr = listener.local_addr().expect("mock addr");
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = std::env::temp_dir().join(format!("mayphus-agent-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(NodeStore::open(&dir).expect("store"));
        store
            .add_memory("User drinks oolong tea.", "profile")
            .expect("seed memory");

        let mut cfg = NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        cfg.llm_base_url = format!("http://{addr}");
        cfg.llm_api_key = "mock-key".into();
        cfg.llm_model = "mock-model".into();
        cfg.gemini_api_key.clear();
        cfg.peers.clear();

        let state = AppState::new(cfg, store);

        let res = run_agent_turn(&state, "What tea do I drink and how is the weather?").await;
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);

        assert!(res.ok, "agent turn failed: {:?}", res.error);
        assert_eq!(res.steps.len(), 2);
        assert_eq!(res.reply, "You drink oolong tea.");
    }

    #[test]
    fn parses_explicit_context_reset_cues_without_false_positives() {
        assert_eq!(parse_context_reset_intent("new topic"), Some(""));
        assert_eq!(parse_context_reset_intent("  Start Over. "), Some(""));
        assert_eq!(parse_context_reset_intent("换个话题"), Some(""));
        assert_eq!(
            parse_context_reset_intent("new topic, what's the weather?"),
            Some("what's the weather?")
        );
        assert_eq!(
            parse_context_reset_intent("换个话题：明天会下雨吗？"),
            Some("明天会下雨吗？")
        );
        assert_eq!(
            parse_context_reset_intent("let's discuss a new topic for my presentation"),
            None
        );
        assert_eq!(parse_context_reset_intent("new topic ideas"), Some("ideas"));
        assert_eq!(parse_context_reset_intent("turn off the lamp"), None);
    }

    #[tokio::test]
    async fn execute_core_tool_respects_explicit_target_and_local_first() {
        let dir = std::env::temp_dir().join(format!("mayphus-agent-route-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(NodeStore::open(&dir).expect("store"));
        let mut cfg = NodeConfig::from_env();
        cfg.node_id = "local-node".into();
        cfg.data_dir = dir.clone();

        let local_exec: crate::node::ToolExecutor = Arc::new(|name, args| {
            Box::pin(async move {
                Ok(json!({ "ranOn": "local-node", "tool": name, "hasTarget": args.get("targetNode").is_some() }))
            })
        });
        let mut state = AppState::new(cfg, store);
        state.local_tools = Arc::new(std::sync::RwLock::new(vec![json!({
            "name": "speaker_speak",
            "description": "Speak text",
            "parameters": { "text": { "type": "string" } }
        })]));
        state.tool_executor = Some(local_exec);
        let owners = HashMap::new();

        // Tier 2: local-first
        let local = execute_core_tool(&state, &owners, "speaker_speak", &json!({ "text": "hi" })).await;
        assert_eq!(local["ok"], true);
        assert_eq!(local["ranOn"], "local-node");

        // Tier 1: explicit target matching local strips targetNode
        let self_target = execute_core_tool(
            &state,
            &owners,
            "speaker_speak",
            &json!({ "text": "hi", "targetNode": "local-node" }),
        )
        .await;
        assert_eq!(self_target["ok"], true);
        assert_eq!(self_target["hasTarget"], false);

        // Tier 1: explicit offline peer fails cleanly instead of falling back locally
        let missing = execute_core_tool(
            &state,
            &owners,
            "speaker_speak",
            &json!({ "text": "hi", "targetNode": "ghost-node" }),
        )
        .await;
        assert_eq!(missing["ok"], false);
        assert!(missing["error"].as_str().unwrap().contains("ghost-node"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn agent_turn_blocks_duplicate_failed_tool_call() {
        use axum::{routing::post, Json, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let llm_step = Arc::new(AtomicUsize::new(0));
        let seen_guard_msg = Arc::new(std::sync::Mutex::new(false));
        let llm_step_c = llm_step.clone();
        let seen_guard_c = seen_guard_msg.clone();

        let app = Router::new().route(
            "/chat/completions",
            post(move |Json(body): Json<Value>| {
                let llm_step_c = llm_step_c.clone();
                let seen_guard_c = seen_guard_c.clone();
                async move {
                    let n = llm_step_c.fetch_add(1, Ordering::SeqCst);
                    if n == 2 {
                        let raw = body.to_string();
                        if raw.contains("already failed earlier in this turn") {
                            *seen_guard_c.lock().unwrap() = true;
                        }
                        Json(json!({
                            "choices": [{
                                "message": {
                                    "role": "assistant",
                                    "content": "That device is currently offline."
                                }
                            }]
                        }))
                    } else {
                        Json(json!({
                            "choices": [{
                                "message": {
                                    "role": "assistant",
                                    "content": Value::Null,
                                    "tool_calls": [{
                                        "id": format!("call-{n}"),
                                        "type": "function",
                                        "function": {
                                            "name": "speaker_speak",
                                            "arguments": "{\"text\":\"hello\"}"
                                        }
                                    }]
                                }
                            }]
                        }))
                    }
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock llm");
        let addr = listener.local_addr().expect("mock addr");
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let exec_count = Arc::new(AtomicUsize::new(0));
        let exec_count_c = exec_count.clone();
        let local_exec: crate::node::ToolExecutor = Arc::new(move |_name, _args| {
            let exec_count_c = exec_count_c.clone();
            Box::pin(async move {
                exec_count_c.fetch_add(1, Ordering::SeqCst);
                Err("device offline".into())
            })
        });

        let dir = std::env::temp_dir().join(format!("mayphus-agent-dup-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(NodeStore::open(&dir).expect("store"));
        let mut cfg = NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        cfg.llm_base_url = format!("http://{addr}");
        cfg.llm_api_key = "mock-key".into();
        cfg.llm_model = "mock-model".into();
        cfg.gemini_api_key.clear();
        cfg.peers.clear();

        let mut state = AppState::new(cfg, store);
        state.local_tools = Arc::new(std::sync::RwLock::new(vec![json!({
            "name": "speaker_speak",
            "description": "Speak text",
            "parameters": { "text": { "type": "string" } }
        })]));
        state.tool_executor = Some(local_exec);

        let res = run_agent_turn(&state, "Say hello").await;
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);

        assert!(res.ok, "turn should finish cleanly: {:?}", res.error);
        assert_eq!(exec_count.load(Ordering::SeqCst), 1, "tool must only run once");
        assert!(*seen_guard_msg.lock().unwrap(), "second call must return guard error");
    }

    #[test]
    fn compacts_ha_live_context_and_prioritizes_controllable_domains() {
        let raw = json!({
            "ok": true,
            "output": {
                "ok": true,
                "text": "{\"result\": \"Live Context: overview\\n- names: A1MINI Chamber light\\n  domain: light\\n  state: unavailable\\n- names: TP-Link IR lamp\\n  domain: switch\\n  state: unknown\\n- names: Mi 360 Camera Control Switch Status\\n  domain: switch\\n  state: 'on'\\n- names: Mi 360° Home Security Camera 2K Pro Motion Detection\\n  domain: switch\\n  state: 'off'\\n- names: Mi 360° Home Security Camera 2K Pro Wide Dynamic Range Mode\\n  domain: switch\\n  state: 'on'\\n- names: Glimmer Full Color Switch Status\\n  domain: switch\\n  state: 'on'\\n- names: Time Watermark Switch Status\\n  domain: switch\\n  state: 'on'\\n- names: CPU temp\\n  domain: sensor\\n  state: '33.0'\\n  attributes:\\n    unit_of_measurement: °C\\n- names: Desk lamp Light\\n  domain: light\\n  state: 'on'\\n  areas: Second Bedroom\\n- names: Air Purifier\\n  domain: fan\\n  state: 'off'\\n  areas: Bedroom\\n\"}"
            }
        });
        let compact = compact_ha_live_context(&raw).expect("compact");
        let lines: Vec<&str> = compact.lines().collect();
        assert_eq!(lines.len(), 3, "unavailable/unknown and noisy camera switches must be filtered out: {lines:?}");
        assert_eq!(lines[0], "- Desk lamp Light (light, area=Second Bedroom, state=on)");
        assert_eq!(lines[1], "- Air Purifier (fan, area=Bedroom, state=off)");
        assert_eq!(lines[2], "- CPU temp (sensor, state=33.0°C)");
        assert!(is_deterministic_action_tool(
            "mcp_homeassistant_light__hasslightset",
            &json!({ "name": "Desk lamp Light", "brightness": 80 })
        ));
        assert_eq!(
            build_fast_action_reply(&[(
                "mcp_homeassistant_light__hasslightset".into(),
                json!({ "name": "Desk lamp Light" }),
                json!({ "ok": true })
            )]),
            "Updated Desk lamp Light."
        );
    }

    #[tokio::test]
    async fn hides_getlivecontext_when_ha_cache_fresh_and_reexposes_on_ha_failure() {
        let round = Arc::new(AtomicUsize::new(0));
        let round_srv = round.clone();
        let seen_has_ctx_tool = Arc::new(std::sync::Mutex::new(Vec::<bool>::new()));
        let seen_srv = seen_has_ctx_tool.clone();
        let app = Router::new().route(
            "/chat/completions",
            post(move |Json(body): Json<Value>| {
                let round = round_srv.clone();
                let seen = seen_srv.clone();
                async move {
                    let has_ctx = body
                        .get("tools")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter().any(|t| {
                                t.pointer("/function/name").and_then(Value::as_str)
                                    == Some(HA_GETLIVECONTEXT_TOOL)
                            })
                        })
                        .unwrap_or(false);
                    seen.lock().unwrap().push(has_ctx);
                    let r = round.fetch_add(1, Ordering::SeqCst);
                    if r == 0 {
                        Json(json!({
                            "choices": [{
                                "message": {
                                    "role": "assistant",
                                    "content": Value::Null,
                                    "tool_calls": [{
                                        "id": "call-ha-fail",
                                        "type": "function",
                                        "function": {
                                            "name": "mcp_homeassistant_intent__hassturnon",
                                            "arguments": "{\"name\":\"Missing Light\"}"
                                        }
                                    }]
                                }
                            }]
                        }))
                    } else {
                        Json(json!({
                            "choices": [{
                                "message": {
                                    "role": "assistant",
                                    "content": "Could not find Missing Light."
                                }
                            }]
                        }))
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = std::env::temp_dir().join(format!("mayphus-agent-hactx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(NodeStore::open(&dir).unwrap());
        let mut cfg = NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        cfg.llm_base_url = format!("http://{addr}");
        cfg.llm_api_key = "mock-key".into();
        cfg.llm_model = "mock-model".into();
        cfg.gemini_api_key.clear();
        cfg.peers.clear();

        let mut state = AppState::new(cfg, store);
        *state.ha_context_cache.write().await = Some((
            std::time::Instant::now(),
            "- Desk lamp Light (light, state=on)".into(),
        ));
        state.local_tools = Arc::new(std::sync::RwLock::new(vec![
            json!({
                "name": HA_GETLIVECONTEXT_TOOL,
                "description": "Get HA live context",
                "parameters": {}
            }),
            json!({
                "name": "mcp_homeassistant_intent__hassturnon",
                "description": "Turn on HA entity",
                "parameters": { "name": { "type": "string" } }
            }),
        ]));
        state.tool_executor = Some(Arc::new(|_name, _args| {
            Box::pin(async { Ok(json!({ "ok": false, "error": "entity not found" })) })
        }));

        let res = run_agent_turn(&state, "Turn on missing light").await;
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);

        assert!(res.ok);
        assert_eq!(
            *seen_has_ctx_tool.lock().unwrap(),
            vec![false, true],
            "getlivecontext must be hidden when cache is fresh and re-exposed after HA error"
        );
    }

    #[test]
    fn unwraps_peer_tool_result_and_propagates_inner_failure() {
        let err_env = json!({
            "type": "tool.result",
            "callId": "rs-1",
            "ok": true,
            "output": {
                "ok": false,
                "text": "Error calling tool: No entities matched"
            }
        });
        let unwrapped = unwrap_peer_tool_result(err_env);
        assert_eq!(unwrapped["ok"], false);
        assert_eq!(unwrapped["text"], "Error calling tool: No entities matched");

        let ok_env = json!({
            "type": "tool.result",
            "callId": "rs-2",
            "ok": true,
            "output": {
                "title": "Sarah and Duck S02E22"
            }
        });
        let ok_unwrapped = unwrap_peer_tool_result(ok_env);
        assert_eq!(ok_unwrapped["ok"], true);
        assert_eq!(ok_unwrapped["title"], "Sarah and Duck S02E22");
    }

    #[tokio::test]
    async fn deterministic_action_fast_exits_after_one_llm_call() {
        let round = Arc::new(AtomicUsize::new(0));
        let round_srv = round.clone();
        let app = Router::new().route(
            "/chat/completions",
            post(move |Json(_body): Json<Value>| {
                let round = round_srv.clone();
                async move {
                    let r = round.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(r, 0, "fast-exit must skip second LLM round-trip");
                    Json(json!({
                        "choices": [{
                            "message": {
                                "role": "assistant",
                                "content": Value::Null,
                                "tool_calls": [{
                                    "id": "call-light",
                                    "type": "function",
                                    "function": {
                                        "name": "mcp_homeassistant_intent__hassturnoff",
                                        "arguments": "{\"name\":\"Desk lamp Light\"}"
                                    }
                                }]
                            }
                        }]
                    }))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = std::env::temp_dir().join(format!("mayphus-agent-fast-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(NodeStore::open(&dir).unwrap());
        let mut cfg = NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        cfg.llm_base_url = format!("http://{addr}");
        cfg.llm_api_key = "mock-key".into();
        cfg.llm_model = "mock-model".into();
        cfg.gemini_api_key.clear();
        cfg.peers.clear();

        let mut state = AppState::new(cfg, store);
        state.local_tools = Arc::new(std::sync::RwLock::new(vec![json!({
            "name": "mcp_homeassistant_intent__hassturnoff",
            "description": "Turn off HA entity",
            "parameters": { "name": { "type": "string" } }
        })]));
        state.tool_executor = Some(Arc::new(|_name, _args| {
            Box::pin(async { Ok(json!({ "ok": true })) })
        }));

        let res = run_agent_turn(&state, "Turn off desk lamp").await;
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);

        assert!(res.ok);
        assert_eq!(res.reply, "Desk lamp Light turned off.");
        assert_eq!(round.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn compacts_media_library_and_handles_timer_memory_fast_exit() {
        let raw = json!({
            "output": {
                "collections": [
                    { "name": "Bluey" },
                    { "name": "Sarah and Duck" }
                ]
            }
        });
        assert_eq!(
            compact_media_library(&raw).as_deref(),
            Some("Bluey, Sarah and Duck")
        );
        assert!(is_deterministic_action_tool("timer", &json!({ "action": "set" })));
        assert!(is_deterministic_action_tool("timer", &json!({ "action": "cancel" })));
        assert!(!is_deterministic_action_tool("timer", &json!({ "action": "list" })));
        assert!(is_deterministic_action_tool("memory_write", &json!({ "note": "x" })));
        assert_eq!(
            build_fast_action_reply(&[(
                "timer".into(),
                json!({ "action": "set", "label": "Tea" }),
                json!({ "ok": true, "timer": { "label": "Tea" } })
            )]),
            "Timer set: Tea."
        );
        assert_eq!(
            build_fast_action_reply(&[(
                "ui_show".into(),
                json!({
                    "title": "Saturn",
                    "metrics": [
                        { "label": "Diameter", "value": "120,536 km" },
                        { "label": "Moons", "value": "146" }
                    ]
                }),
                json!({ "ok": true })
            )]),
            "Showing Saturn on screen (Diameter: 120,536 km; Moons: 146)."
        );
    }

    #[test]
    fn detects_hard_agent_tasks_accurately() {
        assert!(!is_hard_agent_task("Turn off the desk lamp"));
        assert!(!is_hard_agent_task("What's the weather in Hangzhou?"));
        assert!(!is_hard_agent_task("Set a 5 minute timer"));
        assert!(!is_hard_agent_task("Show Saturn on screen"));
        assert!(!is_hard_agent_task("打开台灯"));

        assert!(is_hard_agent_task(
            "Analyze the tradeoffs between peer-to-peer mesh sync and hub-and-spoke."
        ));
        assert!(is_hard_agent_task("Debug why the WebSocket reconnect loops"));
        assert!(is_hard_agent_task("详细分析一下这个架构方案的优缺点"));
        assert!(is_hard_agent_task(&"a".repeat(185)));
    }
}
