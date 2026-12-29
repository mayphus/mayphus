//! Shared zero-dependency A2UI v1.0 surface parser and display formatting helpers
//! used by native pixel renderers (`ports/esp32`, `ports/nexus-6p`).

use serde_json::Value;
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Start,
    Center,
    End,
}

pub fn parse_align(raw: Option<&str>, fallback: Align) -> Align {
    match raw.map(str::trim) {
        Some("center") => Align::Center,
        Some("end") => Align::End,
        Some("start") => Align::Start,
        _ => fallback,
    }
}

pub fn parse_hex_rgb(hex: &str) -> Option<(u8, u8, u8)> {
    let s = hex.trim().trim_start_matches('#');
    let norm = if s.len() == 3 {
        let mut out = String::with_capacity(6);
        for ch in s.chars() {
            out.push(ch);
            out.push(ch);
        }
        out
    } else if s.len() == 6 {
        s.to_string()
    } else {
        return None;
    };
    let r = u8::from_str_radix(&norm[0..2], 16).ok()?;
    let g = u8::from_str_radix(&norm[2..4], 16).ok()?;
    let b = u8::from_str_radix(&norm[4..6], 16).ok()?;
    Some((r, g, b))
}

pub fn format_temp_c(t: f64) -> String {
    format!("{}°", t.round() as i64)
}

/// Format countdown as `H:MM:SS` (when >= 1h) or `MM:SS`.
pub fn format_countdown(ms_left: i64) -> String {
    let secs = (ms_left.max(0) + 999) / 1000;
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// Format countdown compactly for small displays: `Hh MMm` (when >= 1h) or `MM:SS`.
pub fn format_countdown_compact(ms_left: i64) -> String {
    let diff_sec = (ms_left.max(0) + 500) / 1000;
    let h = diff_sec / 3600;
    let m = (diff_sec % 3600) / 60;
    let s = diff_sec % 60;
    if h > 0 {
        format!("{h}h {m:02}m")
    } else {
        format!("{m:02}:{s:02}")
    }
}

pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32)
}

/// Returns `(HH:MM, "Dow, Mon D", minute_index)`.
pub fn local_clock_parts(now_ms: i64, tz_offset_secs: i64) -> (String, String, i64) {
    const DOW: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MON: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let local_secs = now_ms / 1000 + tz_offset_secs;
    let days = local_secs.div_euclid(86_400);
    let sod = local_secs.rem_euclid(86_400);
    let hh = sod / 3600;
    let mm = (sod % 3600) / 60;
    let (_year, month, day) = civil_from_days(days);
    let dow = DOW[days.rem_euclid(7) as usize];
    let mon = MON[(month.saturating_sub(1) as usize).min(11)];
    (
        format!("{hh:02}:{mm:02}"),
        format!("{dow}, {mon} {day}"),
        local_secs.div_euclid(60),
    )
}

#[derive(Debug, Clone, PartialEq)]
pub enum A2uiBlock {
    Text {
        text: String,
        variant: String,
        color: Option<(u8, u8, u8)>,
        align: Align,
        is_headline: bool,
    },
    Image {
        url: String,
        align: Align,
    },
    BadgeRow {
        items: Vec<String>,
        color: Option<(u8, u8, u8)>,
        align: Align,
    },
    Progress {
        label: String,
        value: u8,
        color: Option<(u8, u8, u8)>,
    },
    ListItem {
        title: String,
        subtitle: String,
        trailing: String,
        color: Option<(u8, u8, u8)>,
    },
    Divider,
    Button {
        label: String,
        action_name: String,
        context: Value,
    },
}

#[derive(Debug, Clone)]
pub struct ParsedSurface {
    pub kind: String,
    pub sticky: bool,
    pub ttl_secs: u64,
    pub countdown: bool,
    pub fire_at_ms: Option<i64>,
    pub accent: (u8, u8, u8),
    pub blocks: Vec<A2uiBlock>,
}

fn extract_text(node: &Value) -> String {
    if let Some(s) = node.get("text").and_then(Value::as_str) {
        return s.to_string();
    }
    if let Some(s) = node
        .get("text")
        .and_then(|v| v.get("literalString"))
        .and_then(Value::as_str)
    {
        return s.to_string();
    }
    if let Some(s) = node.get("label").and_then(Value::as_str) {
        return s.to_string();
    }
    String::new()
}

fn collect_blocks(
    node: &Value,
    comp_map: &HashMap<&str, &Value>,
    cur_align: Align,
    max_row_pills: usize,
    out: &mut Vec<A2uiBlock>,
) {
    let comp_type = node.get("component").and_then(Value::as_str).unwrap_or("");
    let id = node.get("id").and_then(Value::as_str).unwrap_or("");
    match comp_type {
        "Column" => {
            let col_align = parse_align(node.get("align").and_then(Value::as_str), cur_align);
            if let Some(children) = node.get("children").and_then(Value::as_array) {
                for ch in children {
                    if let Some(cid) = ch.as_str() {
                        if let Some(child_node) = comp_map.get(cid) {
                            collect_blocks(child_node, comp_map, col_align, max_row_pills, out);
                        }
                    } else if ch.is_object() {
                        collect_blocks(ch, comp_map, col_align, max_row_pills, out);
                    }
                }
            }
        }
        "Card" => {
            if let Some(children) = node.get("children").and_then(Value::as_array) {
                for ch in children {
                    if let Some(cid) = ch.as_str() {
                        if let Some(child_node) = comp_map.get(cid) {
                            collect_blocks(child_node, comp_map, cur_align, max_row_pills, out);
                        }
                    } else if ch.is_object() {
                        collect_blocks(ch, comp_map, cur_align, max_row_pills, out);
                    }
                }
            } else if let Some(cid) = node.get("child").and_then(Value::as_str) {
                if let Some(child_node) = comp_map.get(cid) {
                    collect_blocks(child_node, comp_map, cur_align, max_row_pills, out);
                }
            }
        }
        "Row" => {
            let row_align = parse_align(node.get("align").and_then(Value::as_str), cur_align);
            let mut kids: Vec<&Value> = Vec::new();
            if let Some(children) = node.get("children").and_then(Value::as_array) {
                for ch in children {
                    if let Some(cid) = ch.as_str() {
                        if let Some(child_node) = comp_map.get(cid) {
                            kids.push(*child_node);
                        }
                    } else if ch.is_object() {
                        kids.push(ch);
                    }
                }
            }
            let all_pills = !kids.is_empty()
                && kids.iter().all(|k| {
                    matches!(
                        k.get("component").and_then(Value::as_str),
                        Some("Badge") | Some("Metric")
                    )
                });
            if all_pills {
                let mut items = Vec::new();
                for k in kids {
                    if items.len() >= max_row_pills {
                        break;
                    }
                    match k.get("component").and_then(Value::as_str).unwrap_or("") {
                        "Badge" => {
                            let text = extract_text(k);
                            let t = text.trim();
                            if !t.is_empty() {
                                items.push(t.to_string());
                            }
                        }
                        "Metric" => {
                            let val = k.get("value").and_then(Value::as_str).unwrap_or("").trim();
                            let lbl = k.get("label").and_then(Value::as_str).unwrap_or("").trim();
                            if !val.is_empty() {
                                items.push(if lbl.is_empty() {
                                    val.to_string()
                                } else {
                                    format!("{lbl} {val}")
                                });
                            }
                        }
                        _ => {}
                    }
                }
                if !items.is_empty() {
                    out.push(A2uiBlock::BadgeRow {
                        items,
                        color: None,
                        align: row_align,
                    });
                }
            } else {
                for k in kids {
                    collect_blocks(k, comp_map, row_align, max_row_pills, out);
                }
            }
        }
        "Text" => {
            let text = extract_text(node).trim().to_string();
            let variant = node
                .get("variant")
                .or_else(|| node.get("usageHint"))
                .and_then(Value::as_str)
                .unwrap_or("body")
                .to_string();
            let color = node
                .get("color")
                .and_then(Value::as_str)
                .and_then(parse_hex_rgb);
            let is_headline = id == "headline" || matches!(variant.as_str(), "hero" | "h1" | "display");
            if !text.is_empty() || is_headline {
                out.push(A2uiBlock::Text {
                    text,
                    variant,
                    color,
                    align: cur_align,
                    is_headline,
                });
            }
        }
        "Image" => {
            if let Some(u) = node
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                out.push(A2uiBlock::Image {
                    url: u.to_string(),
                    align: cur_align,
                });
            }
        }
        "Badge" => {
            let text = extract_text(node).trim().to_string();
            if !text.is_empty() {
                let color = node
                    .get("color")
                    .and_then(Value::as_str)
                    .and_then(parse_hex_rgb);
                out.push(A2uiBlock::BadgeRow {
                    items: vec![text],
                    color,
                    align: cur_align,
                });
            }
        }
        "Metric" => {
            let val = node.get("value").and_then(Value::as_str).unwrap_or("").trim();
            let lbl = node.get("label").and_then(Value::as_str).unwrap_or("").trim();
            if !val.is_empty() {
                let color = node
                    .get("color")
                    .and_then(Value::as_str)
                    .and_then(parse_hex_rgb);
                let entry = if lbl.is_empty() {
                    val.to_string()
                } else {
                    format!("{lbl} {val}")
                };
                out.push(A2uiBlock::BadgeRow {
                    items: vec![entry],
                    color,
                    align: cur_align,
                });
            }
        }
        "Progress" => {
            let label = node.get("label").and_then(Value::as_str).unwrap_or("").trim();
            if !label.is_empty() {
                let value = node.get("value").and_then(Value::as_u64).unwrap_or(0).min(100) as u8;
                let color = node
                    .get("color")
                    .and_then(Value::as_str)
                    .and_then(parse_hex_rgb);
                out.push(A2uiBlock::Progress {
                    label: label.to_string(),
                    value,
                    color,
                });
            }
        }
        "ListItem" => {
            let title = node.get("title").and_then(Value::as_str).unwrap_or("").trim();
            if !title.is_empty() {
                let subtitle = node
                    .get("subtitle")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                let trailing = node
                    .get("trailing")
                    .or_else(|| node.get("badge"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                let color = node
                    .get("color")
                    .and_then(Value::as_str)
                    .and_then(parse_hex_rgb);
                out.push(A2uiBlock::ListItem {
                    title: title.to_string(),
                    subtitle: subtitle.to_string(),
                    trailing: trailing.to_string(),
                    color,
                });
            }
        }
        "Divider" => out.push(A2uiBlock::Divider),
        "Button" => {
            let label = extract_text(node).trim().to_string();
            let action_name = node
                .pointer("/action/name")
                .and_then(Value::as_str)
                .unwrap_or("tap")
                .to_string();
            let context = node
                .pointer("/action/context")
                .cloned()
                .unwrap_or(Value::Null);
            out.push(A2uiBlock::Button {
                label: if label.is_empty() {
                    "OK".to_string()
                } else {
                    label
                },
                action_name,
                context,
            });
        }
        _ => {}
    }
}

/// Parse an A2UI v1.0 `show_card` envelope into flat layout blocks.
pub fn parse_surface(
    envelope: &Value,
    default_accent: (u8, u8, u8),
    max_row_pills: usize,
) -> Option<ParsedSurface> {
    let comps = envelope
        .pointer("/a2ui/createSurface/components")
        .and_then(Value::as_array)?;
    let kind = envelope
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("notice")
        .to_string();
    let sticky = envelope
        .get("sticky")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let ttl_secs = envelope.get("ttlSecs").and_then(Value::as_u64).unwrap_or(25);
    let countdown = envelope
        .get("countdown")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let fire_at_ms = envelope.get("fireAtMs").and_then(Value::as_i64);
    let accent = envelope
        .pointer("/a2ui/createSurface/dataModel/accent")
        .and_then(Value::as_str)
        .and_then(parse_hex_rgb)
        .unwrap_or(default_accent);

    let mut comp_map: HashMap<&str, &Value> = HashMap::with_capacity(comps.len());
    for c in comps {
        if let Some(id) = c.get("id").and_then(Value::as_str) {
            comp_map.insert(id, c);
        }
    }

    let mut blocks = Vec::new();
    if let Some(root) = comp_map.get("root") {
        collect_blocks(root, &comp_map, Align::Start, max_row_pills, &mut blocks);
    } else {
        for c in comps {
            let ct = c.get("component").and_then(Value::as_str).unwrap_or("");
            if !matches!(ct, "Column" | "Row" | "Card") {
                collect_blocks(c, &comp_map, Align::Start, max_row_pills, &mut blocks);
            }
        }
    }

    Some(ParsedSurface {
        kind,
        sticky,
        ttl_secs,
        countdown,
        fire_at_ms,
        accent,
        blocks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_hex_and_formats_time_helpers() {
        assert_eq!(parse_hex_rgb("#fff"), Some((255, 255, 255)));
        assert_eq!(parse_hex_rgb("38bdf8"), Some((0x38, 0xbd, 0xf8)));
        assert_eq!(parse_hex_rgb("xyz"), None);

        assert_eq!(format_temp_c(21.6), "22°");
        assert_eq!(format_countdown(90_000), "01:30");
        assert_eq!(format_countdown(3_661_000), "1:01:01");
        assert_eq!(format_countdown_compact(3_661_000), "1h 01m");
        assert_eq!(format_countdown_compact(90_000), "01:30");

        // 2026-12-29 00:00:00 UTC == 08:00 CST (+8)
        let (hhmm, date, _) = local_clock_parts(1_798_502_400_000, 28_800);
        assert_eq!(hhmm, "08:00");
        assert_eq!(date, "Tue, Dec 29");
    }

    #[test]
    fn parses_surface_tree_pills_and_buttons() {
        let env = json!({
            "kind": "timer",
            "sticky": true,
            "ttlSecs": 60,
            "countdown": true,
            "fireAtMs": 123456,
            "a2ui": {
                "createSurface": {
                    "dataModel": { "accent": "#f59e0b" },
                    "components": [
                        { "id": "root", "component": "Column", "align": "center", "children": ["headline", "meta", "bar", "item", "div", "btn"] },
                        { "id": "headline", "component": "Text", "variant": "hero", "text": "05:00" },
                        { "id": "meta", "component": "Row", "children": ["b1", "m1", "b2"] },
                        { "id": "b1", "component": "Badge", "text": "Kitchen" },
                        { "id": "m1", "component": "Metric", "label": "Temp", "value": "22°" },
                        { "id": "b2", "component": "Badge", "text": "Ignored" },
                        { "id": "bar", "component": "Progress", "label": "Bake", "value": 45 },
                        { "id": "item", "component": "ListItem", "title": "Timer", "subtitle": "Oven", "trailing": "5m" },
                        { "id": "div", "component": "Divider" },
                        { "id": "btn", "component": "Button", "text": "Stop", "action": { "name": "cancel", "context": { "id": "t1" } } }
                    ]
                }
            }
        });
        let parsed = parse_surface(&env, (0, 0, 0), 2).unwrap();
        assert_eq!(parsed.kind, "timer");
        assert!(parsed.sticky);
        assert_eq!(parsed.ttl_secs, 60);
        assert!(parsed.countdown);
        assert_eq!(parsed.fire_at_ms, Some(123456));
        assert_eq!(parsed.accent, (0xf5, 0x9e, 0x0b));
        assert_eq!(parsed.blocks.len(), 6);
        assert_eq!(
            parsed.blocks[1],
            A2uiBlock::BadgeRow {
                items: vec!["Kitchen".into(), "Temp 22°".into()],
                color: None,
                align: Align::Center,
            }
        );
        assert!(matches!(parsed.blocks[5], A2uiBlock::Button { ref label, .. } if label == "Stop"));
    }

    #[test]
    fn parses_rootless_components_fallback() {
        let env = json!({
            "a2ui": {
                "createSurface": {
                    "components": [
                        { "id": "col", "component": "Column", "children": [] },
                        { "id": "t1", "component": "Text", "text": "Hello" },
                        { "id": "img", "component": "Image", "url": "data:image/png;base64,AAA" }
                    ]
                }
            }
        });
        let parsed = parse_surface(&env, (1, 2, 3), 4).unwrap();
        assert_eq!(parsed.blocks.len(), 2);
        assert_eq!(parsed.accent, (1, 2, 3));
    }
}
