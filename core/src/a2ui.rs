use crate::config::tz_offset_secs;
use crate::node::{now_unix_ms, AppState};
use crate::store::TimerRecord;
use crate::timers::{format_local_hhmm, format_remaining};
use serde_json::{json, Value};

pub const A2UI_VERSION: &str = "0.8";

fn a2ui_surface(primary_color: &str, root_id: &str, components: Vec<Value>) -> Value {
    json!({
        "version": A2UI_VERSION,
        "surfaceId": "main",
        "root": root_id,
        "styles": {
            "primaryColor": primary_color,
            "background": "#000000"
        },
        "components": components
    })
}

fn comp_column(id: &str, children: Vec<&str>, gap: &str) -> Value {
    json!({
        "id": id,
        "component": {
            "Column": {
                "children": children,
                "gap": gap
            }
        }
    })
}

fn comp_row(id: &str, children: Vec<&str>, gap: &str, wrap: bool) -> Value {
    json!({
        "id": id,
        "component": {
            "Row": {
                "children": children,
                "gap": gap,
                "wrap": wrap
            }
        }
    })
}

fn comp_text(id: &str, text: &str, usage_hint: &str, color: Option<&str>) -> Value {
    let mut obj = json!({
        "text": text,
        "usageHint": usage_hint
    });
    if let Some(c) = color {
        obj["color"] = json!(c);
    }
    json!({
        "id": id,
        "component": { "Text": obj }
    })
}

fn comp_badge(id: &str, text: &str, color: &str) -> Value {
    json!({
        "id": id,
        "component": {
            "Badge": {
                "text": text,
                "color": color
            }
        }
    })
}

fn comp_card(id: &str, child: &str, accent: &str) -> Value {
    json!({
        "id": id,
        "component": {
            "Card": {
                "child": child,
                "accent": accent
            }
        }
    })
}

fn comp_divider(id: &str) -> Value {
    json!({
        "id": id,
        "component": { "Divider": {} }
    })
}

fn comp_button(id: &str, label: &str, variant: &str, action_name: &str, context: Value) -> Value {
    json!({
        "id": id,
        "component": {
            "Button": {
                "label": label,
                "variant": variant,
                "action": {
                    "name": action_name,
                    "context": context
                }
            }
        }
    })
}

pub fn weather_accent_color(cond: &str, temp_c: Option<f64>) -> &'static str {
    let lower = cond.to_ascii_lowercase();
    if lower.contains("rain")
        || lower.contains("drizzle")
        || lower.contains("shower")
        || lower.contains("storm")
    {
        "#4E8FD9"
    } else if lower.contains("snow") || lower.contains("ice") || lower.contains("sleet") {
        "#CFD8E3"
    } else if lower.contains("cloud")
        || lower.contains("overcast")
        || lower.contains("fog")
        || lower.contains("mist")
    {
        "#7E8794"
    } else if temp_c.unwrap_or(18.0) <= 5.0 {
        "#6FA8DC"
    } else {
        "#F25C43"
    }
}

pub fn build_weather_surface(res: &Value) -> Option<Value> {
    let data = res.get("result").unwrap_or(res);
    let location = data
        .get("location")
        .and_then(|v| v.as_str())
        .unwrap_or("Weather");
    let cond = data.get("condition").and_then(|v| v.as_str()).unwrap_or("");
    let temp = data.get("temperature_c").and_then(|v| v.as_f64());
    let feels = data.get("feels_like_c").and_then(|v| v.as_f64());
    let hum = data.get("humidity_pct").and_then(|v| v.as_f64());
    let wind = data.get("wind_kmh").and_then(|v| v.as_f64());

    let big_temp = match temp {
        Some(t) => format!("{t:.0}°"),
        None => "--°".to_string(),
    };
    let subtitle = match (cond.is_empty(), feels) {
        (false, Some(f)) => format!("{cond}  ·  {location}  ·  Feels {f:.0}°"),
        (false, None) => format!("{cond}  ·  {location}"),
        (true, _) => location.to_string(),
    };

    let mut metrics: Vec<String> = Vec::new();
    if let (Some(lo), Some(hi)) = (
        data.pointer("/today/low_c").and_then(|v| v.as_f64()),
        data.pointer("/today/high_c").and_then(|v| v.as_f64()),
    ) {
        metrics.push(format!("{lo:.0}°–{hi:.0}°"));
        if let Some(r) = data
            .pointer("/today/rain_prob_pct")
            .and_then(|v| v.as_f64())
        {
            metrics.push(format!("Rain {r:.0}%"));
        }
    }
    if let Some(h) = hum {
        metrics.push(format!("Humidity {h:.0}%"));
    }
    if let Some(w) = wind {
        metrics.push(format!("Wind {w:.0} km/h"));
    }

    let accent = weather_accent_color(cond, temp);
    let mut components = vec![
        comp_column("root", vec!["card"], "md"),
        comp_card("card", "inner", accent),
        comp_text("loc", location, "caption", Some("#9CA3AF")),
        comp_text("temp", &big_temp, "hero", Some("#FFFFFF")),
        comp_text("sub", &subtitle, "h2", Some("#D1D5DB")),
    ];

    let mut inner_children = vec!["loc", "temp", "sub"];
    let mut metric_ids = Vec::new();
    if !metrics.is_empty() {
        components.push(comp_divider("div"));
        inner_children.push("div");
        for (i, m) in metrics.iter().enumerate() {
            let id = format!("m{i}");
            components.push(comp_badge(&id, m, accent));
            metric_ids.push(id);
        }
        let metric_refs: Vec<&str> = metric_ids.iter().map(String::as_str).collect();
        components.push(comp_row("metrics", metric_refs, "sm", true));
        inner_children.push("metrics");
    }
    components.push(comp_column("inner", inner_children, "md"));

    Some(json!({
        "type": "show_card",
        "kind": "weather",
        "sticky": false,
        "ttlSecs": 25,
        "a2ui": a2ui_surface(accent, "root", components)
    }))
}

pub fn build_timer_surface(
    rec: &TimerRecord,
    now_ms: i64,
    tz_offset_secs: i64,
    fired: bool,
) -> Value {
    let accent = if fired || rec.kind == "alarm" {
        "#FF453A"
    } else if rec.kind == "reminder" {
        "#30D158"
    } else {
        "#FF9F0A"
    };
    let hhmm = format_local_hhmm(rec.fire_at_ms, tz_offset_secs);
    let headline = if fired {
        match rec.kind.as_str() {
            "alarm" => "ALARM".to_string(),
            "reminder" => "REMIND".to_string(),
            _ => "DONE".to_string(),
        }
    } else if rec.kind == "alarm" || rec.kind == "reminder" {
        hhmm.clone()
    } else {
        format_remaining(rec.fire_at_ms - now_ms)
    };
    let kind_label = match rec.kind.as_str() {
        "alarm" => "Alarm",
        "reminder" => "Reminder",
        _ => "Timer",
    };
    let meta = if fired {
        format!("{kind_label}  ·  {hhmm}")
    } else {
        format!(
            "{kind_label}  ·  At {hhmm}  ·  {} left",
            format_remaining(rec.fire_at_ms - now_ms)
        )
    };

    let mut components = vec![
        comp_column("root", vec!["card"], "md"),
        comp_card("card", "inner", accent),
        comp_column("inner", vec!["kind_badge", "headline", "label", "meta", "div", "actions"], "md"),
        comp_badge("kind_badge", &kind_label.to_uppercase(), accent),
        comp_text("headline", &headline, "hero", Some("#FFFFFF")),
        comp_text("label", &rec.label, "h1", Some("#E5E7EB")),
        comp_text("meta", &meta, "caption", Some("#9CA3AF")),
        comp_divider("div"),
    ];

    if fired {
        components.push(comp_button(
            "btn_snooze",
            "Snooze 5m",
            "primary",
            "timer",
            json!({ "action": "snooze", "query": rec.id, "minutes": 5 }),
        ));
        components.push(comp_button(
            "btn_dismiss",
            "Dismiss",
            "secondary",
            "dismiss",
            json!({ "timerId": rec.id }),
        ));
        components.push(comp_row("actions", vec!["btn_snooze", "btn_dismiss"], "md", true));
    } else {
        components.push(comp_button(
            "btn_cancel",
            "Cancel",
            "danger",
            "timer",
            json!({ "action": "cancel", "query": rec.id }),
        ));
        components.push(comp_button(
            "btn_dismiss",
            "Dismiss",
            "secondary",
            "dismiss",
            json!({}),
        ));
        components.push(comp_row("actions", vec!["btn_cancel", "btn_dismiss"], "md", true));
    }

    json!({
        "type": "show_card",
        "kind": "timer",
        "timerId": rec.id,
        "fired": fired,
        "sticky": false,
        "ttlSecs": if fired { 45 } else { 25 },
        "a2ui": a2ui_surface(accent, "root", components)
    })
}

fn source_label_from_pair(title: &str, url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.trim_start_matches("www.").to_string()))
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| title.trim().to_string())
}

pub fn build_search_surface(
    query: &str,
    answer: &str,
    sources: &[(String, String)],
) -> Option<Value> {
    let q = query.trim();
    let a = answer.trim();
    let mut source_labels: Vec<String> = Vec::new();
    for (title, url) in sources {
        let lbl = source_label_from_pair(title, url);
        if !lbl.is_empty() && !source_labels.contains(&lbl) {
            source_labels.push(lbl);
            if source_labels.len() >= 4 {
                break;
            }
        }
    }
    if q.is_empty() && a.is_empty() && source_labels.is_empty() {
        return None;
    }

    let accent = "#3B82F6";
    let mut components = vec![
        comp_column("root", vec!["card"], "md"),
        comp_card("card", "inner", accent),
    ];
    let mut inner_children = Vec::new();
    components.push(comp_badge("badge", "SEARCH", accent));
    inner_children.push("badge");

    if !q.is_empty() {
        components.push(comp_text("query", q, "h2", Some("#93C5FD")));
        inner_children.push("query");
    }
    if !a.is_empty() {
        components.push(comp_text("answer", a, "body", Some("#F9FAFB")));
        inner_children.push("answer");
    }
    let mut chip_ids = Vec::new();
    if !source_labels.is_empty() {
        components.push(comp_divider("div"));
        inner_children.push("div");
        for (i, label) in source_labels.iter().enumerate() {
            let id = format!("src{i}");
            components.push(comp_badge(&id, label, "#6B7280"));
            chip_ids.push(id);
        }
        let chip_refs: Vec<&str> = chip_ids.iter().map(String::as_str).collect();
        components.push(comp_row("sources", chip_refs, "sm", true));
        inner_children.push("sources");
    }
    components.push(comp_column("inner", inner_children, "md"));

    Some(json!({
        "type": "show_card",
        "kind": "search",
        "sticky": false,
        "ttlSecs": 25,
        "a2ui": a2ui_surface(accent, "root", components)
    }))
}

pub fn build_search_surface_from_grounding(
    user_query: &str,
    assistant_answer: &str,
    grounding: &Value,
) -> Option<Value> {
    let query = grounding
        .get("webSearchQueries")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.iter().find_map(|x| x.as_str()))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| user_query.trim());

    let mut sources: Vec<(String, String)> = Vec::new();
    if let Some(chunks) = grounding.get("groundingChunks").and_then(|v| v.as_array()) {
        for chunk in chunks {
            let Some(web) = chunk.get("web") else { continue };
            let uri = web.get("uri").and_then(|v| v.as_str()).unwrap_or("").trim();
            let title = web
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if !title.is_empty() || !uri.is_empty() {
                sources.push((title.to_string(), uri.to_string()));
            }
        }
    }
    if sources.is_empty() && query.is_empty() {
        return None;
    }
    build_search_surface(query, assistant_answer, &sources)
}

pub fn build_nav_surface(title: &str, body: &str, items: &[String], active: bool) -> Value {
    let accent = "#34D399";
    let mut components = vec![
        comp_column("root", vec!["card"], "md"),
        comp_card("card", "inner", accent),
        comp_badge("badge", if active { "NAVIGATING" } else { "ROUTE" }, accent),
        comp_text("title", title, "hero", Some("#FFFFFF")),
    ];
    let mut inner_children = vec!["badge", "title"];
    if !body.trim().is_empty() {
        components.push(comp_text("body", body, "h2", Some("#D1D5DB")));
        inner_children.push("body");
    }
    let mut item_ids = Vec::new();
    if !items.is_empty() {
        components.push(comp_divider("div"));
        inner_children.push("div");
        for (i, line) in items.iter().take(6).enumerate() {
            let id = format!("it{i}");
            components.push(comp_text(&id, line, "body", Some("#9CA3AF")));
            item_ids.push(id);
        }
        for id in &item_ids {
            inner_children.push(id.as_str());
        }
    }
    if active {
        components.push(comp_button(
            "btn_stop",
            "Stop",
            "danger",
            "copilot_stop",
            json!({}),
        ));
        components.push(comp_row("actions", vec!["btn_stop"], "md", false));
        inner_children.push("actions");
    }
    components.push(comp_column("inner", inner_children, "md"));

    json!({
        "type": "show_card",
        "kind": "nav",
        "sticky": active,
        "ttlSecs": if active { 0 } else { 10 },
        "a2ui": a2ui_surface(accent, "root", components)
    })
}

pub fn build_notice_surface(
    kind: &str,
    badge: &str,
    title: &str,
    body: &str,
    accent: &str,
    ttl_secs: u64,
) -> Value {
    let mut components = vec![
        comp_column("root", vec!["card"], "md"),
        comp_card("card", "inner", accent),
        comp_badge("badge", badge, accent),
        comp_text("title", title, "h1", Some("#FFFFFF")),
    ];
    let mut inner_children = vec!["badge", "title"];
    if !body.trim().is_empty() {
        components.push(comp_text("body", body, "body", Some("#D1D5DB")));
        inner_children.push("body");
    }
    components.push(comp_column("inner", inner_children, "md"));

    json!({
        "type": "show_card",
        "kind": kind,
        "sticky": false,
        "ttlSecs": ttl_secs,
        "a2ui": a2ui_surface(accent, "root", components)
    })
}

pub async fn execute_a2ui_action(state: &AppState, name: &str, context: &Value) -> Value {
    match name.trim() {
        "dismiss" => json!({ "ok": true, "clearCard": true }),
        "timer" => {
            if !state.brain.read().await.program.tool_allowed("timer") {
                return json!({ "ok": false, "error": "tool 'timer' is disabled by active policy" });
            }
            let op = context.get("action").and_then(|v| v.as_str()).unwrap_or("").trim();
            let query = context
                .get("query")
                .or_else(|| context.get("timerId"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            match op {
                "snooze" => {
                    let minutes = context
                        .get("minutes")
                        .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                        .unwrap_or(5);
                    match state.store.snooze_timer(query, minutes) {
                        Ok(Some(timer)) => {
                            let st_bg = state.clone();
                            tokio::spawn(async move {
                                crate::mesh::broadcast_and_sync_timers(st_bg).await;
                            });
                            let card =
                                build_timer_surface(&timer, now_unix_ms(), tz_offset_secs(), false);
                            json!({ "ok": true, "timer": timer, "card": card })
                        }
                        Ok(None) => json!({ "ok": false, "error": "no matching timer to snooze" }),
                        Err(e) => json!({ "ok": false, "error": e }),
                    }
                }
                "cancel" => match state.store.cancel_timers(query) {
                    Ok(cancelled) => {
                        if !cancelled.is_empty() {
                            let st_bg = state.clone();
                            tokio::spawn(async move {
                                crate::mesh::broadcast_and_sync_timers(st_bg).await;
                            });
                        }
                        json!({ "ok": true, "cancelled": cancelled, "count": cancelled.len(), "clearCard": true })
                    }
                    Err(e) => json!({ "ok": false, "error": e }),
                },
                other => json!({ "ok": false, "error": format!("unsupported timer action: {other}") }),
            }
        }
        #[cfg(feature = "jobs")]
        "decision_resolve" => {
            if !state.brain.read().await.program.tool_allowed("decision_resolve") {
                return json!({ "ok": false, "error": "tool 'decision_resolve' is disabled by active policy" });
            }
            let id = context
                .get("id")
                .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                .unwrap_or(0);
            let approved = context
                .get("approved")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let answer = context.get("answer").and_then(|v| v.as_str()).unwrap_or("");
            if id <= 0 {
                return json!({ "ok": false, "error": "valid decision id is required" });
            }
            match state.jobs.resolve_decision(id, approved, answer) {
                Ok(job_id) => {
                    json!({ "ok": true, "jobId": job_id, "approved": approved, "clearCard": true })
                }
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        other => {
            // Dispatch actions matching registered local platform/MCP tools (e.g. Android `copilot_stop`).
            let has_local = state
                .local_tools
                .iter()
                .any(|t| t.get("name").and_then(|v| v.as_str()) == Some(other));
            if has_local {
                if !state.brain.read().await.program.tool_allowed(other) {
                    return json!({ "ok": false, "error": format!("tool '{other}' is disabled by active policy") });
                }
                if let Some(ref exec) = state.tool_executor {
                    return match exec(other.to_string(), context.clone()).await {
                        Ok(mut res) => {
                            if let Some(obj) = res.as_object_mut() {
                                obj.entry("ok").or_insert_with(|| json!(true));
                                if other == "copilot_stop" {
                                    obj.entry("clearCard").or_insert_with(|| json!(true));
                                }
                            }
                            res
                        }
                        Err(e) => json!({ "ok": false, "error": e }),
                    };
                }
            }
            json!({ "ok": false, "error": format!("unsupported a2ui action: {other}") })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_weather_a2ui_pure_surface() {
        let res = json!({
            "ok": true,
            "result": {
                "location": "Hangzhou & West Lake",
                "condition": "Light Rain",
                "temperature_c": 18.4,
                "feels_like_c": 17.0,
                "humidity_pct": 82.0,
                "wind_kmh": 14.0,
                "today": { "low_c": 14.0, "high_c": 21.0, "rain_prob_pct": 70.0 }
            }
        });
        let card = build_weather_surface(&res).expect("weather card");
        assert_eq!(card["type"], "show_card");
        assert_eq!(card["kind"], "weather");
        assert_eq!(card["a2ui"]["version"], "0.8");
        assert!(card.get("title").is_none());
        assert!(card.get("body").is_none());
        assert!(card.get("items").is_none());
        assert!(card.get("svg").is_none());
        let comps = card["a2ui"]["components"].as_array().unwrap();
        assert!(comps.iter().any(|c| c["id"] == "temp" && c["component"]["Text"]["text"] == "18°"));
        assert!(comps.iter().any(|c| c["id"] == "sub" && c["component"]["Text"]["text"].as_str().unwrap().contains("Hangzhou & West Lake")));
        assert!(comps.iter().any(|c| c["component"]["Badge"]["text"] == "Rain 70%"));
    }

    #[test]
    fn builds_timer_a2ui_with_interactive_buttons() {
        let rec = TimerRecord {
            id: "t-1".into(),
            kind: "alarm".into(),
            label: "Wake up".into(),
            fire_at_ms: 1_700_000_600_000,
            duration_ms: 600_000,
            status: "fired".into(),
            node_id: "mi8".into(),
            created_at_ms: 1_700_000_000_000,
            updated_at_ms: 1_700_000_600_000,
        };
        let fired = build_timer_surface(&rec, 1_700_000_600_000, 28_800, true);
        assert_eq!(fired["timerId"], "t-1");
        assert_eq!(fired["fired"], true);
        assert!(fired.get("title").is_none());
        assert!(fired.get("svg").is_none());
        let comps = fired["a2ui"]["components"].as_array().unwrap();
        assert!(comps
            .iter()
            .any(|c| c["component"]["Button"]["action"]["name"] == "timer"
                && c["component"]["Button"]["action"]["context"]["action"] == "snooze"));
        assert!(comps
            .iter()
            .any(|c| c["component"]["Button"]["action"]["name"] == "dismiss"));

        let active = build_timer_surface(&rec, 1_700_000_000_000, 28_800, false);
        let active_comps = active["a2ui"]["components"].as_array().unwrap();
        assert!(active_comps
            .iter()
            .any(|c| c["component"]["Button"]["action"]["name"] == "timer"
                && c["component"]["Button"]["action"]["context"]["action"] == "cancel"));
    }

    #[test]
    fn builds_search_surface_from_grounding_metadata() {
        let grounding = json!({
            "webSearchQueries": ["rust 2026 release"],
            "groundingChunks": [
                { "web": { "title": "Rust Blog", "uri": "https://www.rust-lang.org/news" } },
                { "web": { "title": "Duplicate", "uri": "https://rust-lang.org/other" } },
                { "web": { "title": "LWN", "uri": "https://lwn.net/Articles/1" } }
            ]
        });
        let card = build_search_surface_from_grounding("fallback", "Latest release shipped.", &grounding)
            .expect("grounding card");
        assert_eq!(card["kind"], "search");
        assert_eq!(card["a2ui"]["version"], "0.8");
        assert!(card.get("title").is_none());
        assert!(card.get("items").is_none());
        let comps = card["a2ui"]["components"].as_array().unwrap();
        assert!(comps.iter().any(|c| c["id"] == "query" && c["component"]["Text"]["text"] == "rust 2026 release"));
        assert!(comps.iter().any(|c| c["component"]["Badge"]["text"] == "rust-lang.org"));
        assert!(comps.iter().any(|c| c["component"]["Badge"]["text"] == "lwn.net"));
    }

    #[test]
    fn builds_notice_a2ui_surface() {
        let card = build_notice_surface("job", "JOB COMPLETE", "Deploy", "ok", "#30D158", 12);
        assert_eq!(card["kind"], "job");
        assert_eq!(card["ttlSecs"], 12);
        assert!(card.get("title").is_none());
        assert_eq!(card["a2ui"]["styles"]["primaryColor"], "#30D158");
    }

    #[test]
    fn builds_nav_surface_with_stop_button_when_active() {
        let active = build_nav_surface(
            "↱  250 m",
            "Turn right onto Xihu Rd",
            &["2.3 km · ~6 min to Station".into()],
            true,
        );
        assert_eq!(active["sticky"], true);
        assert!(active["a2ui"]["components"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["component"]["Button"]["action"]["name"] == "copilot_stop"));

        let idle = build_nav_surface("Station", "Summary", &[], false);
        assert_eq!(idle["sticky"], false);
        assert!(!idle["a2ui"]["components"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["component"]["Button"]["action"]["name"] == "copilot_stop"));
    }
}
