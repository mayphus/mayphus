use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TimerRecord {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub fire_at_ms: i64,
    pub duration_ms: i64,
    pub status: String,
    pub node_id: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadMessage {
    pub id: i64,
    pub thread_id: String,
    pub role: String,
    pub text: String,
    pub created_at_ms: i64,
}

pub fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) && end > 0 {
        end -= 1;
    }
    &s[..end]
}

pub fn truncate_chars_slice(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

pub fn truncate_chars_ellipsis(s: &str, max_chars: usize) -> String {
    let slice = truncate_chars_slice(s, max_chars);
    if slice.len() < s.len() {
        format!("{slice}...")
    } else {
        slice.to_string()
    }
}

pub fn lowercase_json_schema(schema: &Value) -> Value {
    match schema {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                if k == "type" {
                    if let Some(s) = v.as_str() {
                        out.insert(k.clone(), Value::String(s.to_ascii_lowercase()));
                        continue;
                    }
                }
                out.insert(k.clone(), lowercase_json_schema(v));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(lowercase_json_schema).collect()),
        other => other.clone(),
    }
}

pub fn to_openai_tool_decls(decls: &[Value]) -> Vec<Value> {
    decls
        .iter()
        .filter_map(|d| {
            let name = d.get("name")?.as_str()?;
            let desc = d.get("description").and_then(Value::as_str).unwrap_or(name);
            let params = d
                .get("parameters")
                .map(lowercase_json_schema)
                .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
            Some(json!({
                "type": "function",
                "function": {
                    "name": name,
                    "description": desc,
                    "parameters": params
                }
            }))
        })
        .collect()
}

pub fn builtin_agent_tool_decls() -> Vec<Value> {
    vec![
        json!({
            "name": "timer",
            "description": "Manage one-shot timers, alarms, and reminders synced across devices. Actions: set (inMinutes/inSeconds or at='HH:MM'), list, cancel (query), snooze (query, minutes).",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "action": { "type": "STRING", "description": "One of: set, list, cancel, snooze" },
                    "kind": { "type": "STRING", "description": "For set: timer, alarm, or reminder" },
                    "label": { "type": "STRING", "description": "Short label" },
                    "inMinutes": { "type": "NUMBER", "description": "Relative duration in minutes" },
                    "inSeconds": { "type": "INTEGER", "description": "Relative duration in seconds" },
                    "at": { "type": "STRING", "description": "Local wall-clock 'HH:MM' or 'YYYY-MM-DD HH:MM'" },
                    "query": { "type": "STRING", "description": "For cancel/snooze: label, kind, id, or 'all'" },
                    "minutes": { "type": "INTEGER", "description": "For snooze: minutes (default 5)" }
                },
                "required": ["action"]
            }
        }),
        json!({
            "name": "weather",
            "description": "Get live weather (Celsius), humidity, wind, and today/tomorrow forecast for a city, and display the live weather card on screen. Always call this tool for weather queries.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "city": { "type": "STRING", "description": "City name (e.g. Hangzhou, Tokyo; use city from memory if known)" }
                }
            }
        }),
        json!({
            "name": "memory_search",
            "description": "Search saved personal memories and earlier conversations using FTS/keywords.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "query": { "type": "STRING", "description": "Keyword or topic to recall" }
                },
                "required": ["query"]
            }
        }),
        json!({
            "name": "memory_write",
            "description": "Save a concise durable personal fact or preference about the user.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "note": { "type": "STRING", "description": "Concise durable fact" },
                    "tier": { "type": "STRING", "description": "Optional: preference, profile, or working" }
                },
                "required": ["note"]
            }
        }),
        json!({
            "name": "memory_forget",
            "description": "Forget outdated or incorrect personal memories matching query.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "query": { "type": "STRING", "description": "Exact text or keywords of memory to delete" }
                },
                "required": ["query"]
            }
        }),
        json!({
            "name": "ui_show",
            "description": "Render a rich visual card on connected displays (HDMI screen, Android, Web UI, ESP32) when structured visual output helps (metrics, smart-home device states, schedules, lists, progress, comparisons, or quick-action buttons). Do NOT call for trivial one-line answers.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "kind": { "type": "STRING", "description": "Short category label, e.g. home, status, schedule, list, summary" },
                    "eyebrow": { "type": "STRING", "description": "Optional small label above title" },
                    "hero": { "type": "STRING", "description": "Optional large primary readout" },
                    "title": { "type": "STRING", "description": "Card title" },
                    "subtitle": { "type": "STRING", "description": "Optional short subtitle" },
                    "body": { "type": "STRING", "description": "Optional short plain-text summary" },
                    "accent": { "type": "STRING", "description": "Optional #RRGGBB accent color" },
                    "metrics": {
                        "type": "ARRAY",
                        "description": "Up to 4 KPI tiles",
                        "items": {
                            "type": "OBJECT",
                            "properties": {
                                "value": { "type": "STRING" },
                                "label": { "type": "STRING" },
                                "color": { "type": "STRING" }
                            },
                            "required": ["value", "label"]
                        }
                    },
                    "items": {
                        "type": "ARRAY",
                        "description": "Up to 8 list rows",
                        "items": {
                            "type": "OBJECT",
                            "properties": {
                                "title": { "type": "STRING" },
                                "subtitle": { "type": "STRING" },
                                "trailing": { "type": "STRING" },
                                "badge": { "type": "STRING" },
                                "color": { "type": "STRING" }
                            },
                            "required": ["title"]
                        }
                    },
                    "progress": {
                        "type": "ARRAY",
                        "description": "Up to 4 progress bars (0-100)",
                        "items": {
                            "type": "OBJECT",
                            "properties": {
                                "label": { "type": "STRING" },
                                "value": { "type": "NUMBER" },
                                "color": { "type": "STRING" }
                            },
                            "required": ["label", "value"]
                        }
                    },
                    "badges": {
                        "type": "ARRAY",
                        "description": "Up to 6 short pill chips",
                        "items": { "type": "STRING" }
                    },
                    "imageQuery": {
                        "type": "STRING",
                        "description": "Optional English noun phrase to display a real photograph, e.g. 'Cat', 'Red apple'"
                    },
                    "svg": {
                        "type": "STRING",
                        "description": "Optional minimal self-contained <svg> diagram on transparent/dark background"
                    },
                    "actions": {
                        "type": "ARRAY",
                        "description": "Up to 3 safe quick-action buttons (name: 'agent', 'timer', 'dismiss', or a safe tool)",
                        "items": {
                            "type": "OBJECT",
                            "properties": {
                                "label": { "type": "STRING" },
                                "variant": { "type": "STRING" },
                                "name": { "type": "STRING" },
                                "context": {
                                    "type": "OBJECT",
                                    "description": "Optional action arguments (e.g. task for agent, action/query/minutes for timer)",
                                    "properties": {
                                        "task": { "type": "STRING" },
                                        "action": { "type": "STRING" },
                                        "query": { "type": "STRING" },
                                        "minutes": { "type": "INTEGER" }
                                    }
                                }
                            },
                            "required": ["label", "name"]
                        }
                    },
                    "ttlSecs": { "type": "INTEGER", "description": "Display duration in seconds (10-90, default 30)" }
                }
            }
        }),
    ]
}
