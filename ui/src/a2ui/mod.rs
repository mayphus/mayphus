mod art;
mod surfaces;

pub use art::persona_art_data_uri;
pub use surfaces::*;

use serde_json::{json, Value};

pub const A2UI_VERSION: &str = "1.0";
pub const A2UI_BASIC_CATALOG_ID: &str =
    "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json";

/// Return the flat component array inside an A2UI v1.0 `createSurface` envelope.
pub fn a2ui_components(card: &Value) -> Option<&Vec<Value>> {
    card.pointer("/a2ui/createSurface/components")
        .and_then(Value::as_array)
}

/// Compact platform-agnostic view extracted from any Mayphus A2UI v1.0 `show_card` surface.
/// Used by small displays (e.g. ESP32-S3 240x240 TFT, OLED, e-ink) without duplicating card schemas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct A2uiCardSummary {
    pub kind: String,
    pub primary_color_rgb: (u8, u8, u8),
    pub hero: Option<String>,
    pub heading: Option<String>,
    pub subtitle: Option<String>,
    pub body: Option<String>,
    pub badges: Vec<String>,
    pub ttl_secs: u64,
    pub fire_at_ms: Option<i64>,
    pub countdown: bool,
    pub fired: bool,
}

pub fn parse_hex_rgb(hex: &str) -> Option<(u8, u8, u8)> {
    let s = hex.trim().trim_start_matches('#');
    if s.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&s[0..2], 16).ok()?;
    let g = u8::from_str_radix(&s[2..4], 16).ok()?;
    let b = u8::from_str_radix(&s[4..6], 16).ok()?;
    Some((r, g, b))
}

pub fn extract_card_summary(card: &Value) -> Option<A2uiCardSummary> {
    if card.get("type").and_then(Value::as_str) != Some("show_card") {
        return None;
    }
    let a2ui = card.get("a2ui")?;
    let kind = card
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("notice")
        .to_string();
    let primary_color_rgb = a2ui
        .pointer("/createSurface/dataModel/accent")
        .and_then(Value::as_str)
        .and_then(parse_hex_rgb)
        .unwrap_or((255, 255, 255));
    let ttl_secs = card.get("ttlSecs").and_then(Value::as_u64).unwrap_or(20);
    let fire_at_ms = card.get("fireAtMs").and_then(Value::as_i64);
    let countdown = card.get("countdown").and_then(Value::as_bool).unwrap_or(false);
    let fired = card.get("fired").and_then(Value::as_bool).unwrap_or(false);

    let mut hero = None;
    let mut heading = None;
    let mut subtitle = None;
    let mut body = None;
    let mut badges = Vec::new();
    let mut list_summaries = Vec::new();

    if let Some(comps) = a2ui_components(card) {
        for c in comps {
            match c.get("component").and_then(Value::as_str).unwrap_or("") {
                "Text" => {
                    let text = c.get("text").and_then(Value::as_str).unwrap_or("").trim();
                    if text.is_empty() {
                        continue;
                    }
                    match c.get("variant").and_then(Value::as_str).unwrap_or("body") {
                        "hero" if hero.is_none() => hero = Some(text.to_string()),
                        "h1" if heading.is_none() => heading = Some(text.to_string()),
                        "h2" | "caption" if subtitle.is_none() => subtitle = Some(text.to_string()),
                        _ if body.is_none() => body = Some(text.to_string()),
                        _ => {}
                    }
                }
                "Metric" => {
                    let val = c.get("value").and_then(Value::as_str).unwrap_or("").trim();
                    let lbl = c.get("label").and_then(Value::as_str).unwrap_or("").trim();
                    if !val.is_empty() {
                        if hero.is_none() {
                            hero = Some(val.to_string());
                            if subtitle.is_none() && !lbl.is_empty() {
                                subtitle = Some(lbl.to_string());
                            }
                        }
                        if !lbl.is_empty() {
                            badges.push(format!("{lbl} {val}"));
                        } else {
                            badges.push(val.to_string());
                        }
                    }
                }
                "ListItem" => {
                    let title = c.get("title").and_then(Value::as_str).unwrap_or("").trim();
                    if !title.is_empty() && list_summaries.len() < 3 {
                        let trailing = c.get("trailing").and_then(Value::as_str).unwrap_or("").trim();
                        let badge = c.get("badge").and_then(Value::as_str).unwrap_or("").trim();
                        if !trailing.is_empty() {
                            list_summaries.push(format!("{title}: {trailing}"));
                        } else if !badge.is_empty() {
                            list_summaries.push(format!("{title} [{badge}]"));
                        } else {
                            list_summaries.push(title.to_string());
                        }
                    }
                }
                "Progress" => {
                    let lbl = c.get("label").and_then(Value::as_str).unwrap_or("").trim();
                    let val = c.get("value").and_then(Value::as_u64).unwrap_or(0).min(100);
                    if !lbl.is_empty() {
                        badges.push(format!("{lbl} {val}%"));
                    }
                }
                "Badge" => {
                    let text = c.get("text").and_then(Value::as_str).unwrap_or("").trim();
                    if !text.is_empty() {
                        badges.push(text.to_string());
                    }
                }
                _ => {}
            }
        }
    }

    if body.is_none() && !list_summaries.is_empty() {
        body = Some(list_summaries.join(" · "));
    }

    Some(A2uiCardSummary {
        kind,
        primary_color_rgb,
        hero,
        heading,
        subtitle,
        body,
        badges,
        ttl_secs,
        fire_at_ms,
        countdown,
        fired,
    })
}

pub(super) fn a2ui_surface(primary_color: &str, _root_id: &str, components: Vec<Value>) -> Value {
    json!({
        "version": A2UI_VERSION,
        "createSurface": {
            "surfaceId": "main",
            "catalogId": A2UI_BASIC_CATALOG_ID,
            "dataModel": {
                "accent": primary_color
            },
            "components": components
        }
    })
}

pub(super) fn comp_column(id: &str, children: Vec<&str>, gap: &str) -> Value {
    comp_column_aligned(id, children, gap, None)
}

pub(super) fn comp_column_aligned(
    id: &str,
    children: Vec<&str>,
    gap: &str,
    align: Option<&str>,
) -> Value {
    let mut obj = json!({
        "id": id,
        "component": "Column",
        "children": children,
        "gap": gap
    });
    if let Some(a) = align {
        if matches!(a, "center" | "end") {
            obj["align"] = json!(a);
        }
    }
    obj
}

pub(super) fn comp_row(id: &str, children: Vec<&str>, gap: &str, wrap: bool) -> Value {
    comp_row_aligned(id, children, gap, wrap, None)
}

pub(super) fn comp_row_aligned(
    id: &str,
    children: Vec<&str>,
    gap: &str,
    wrap: bool,
    align: Option<&str>,
) -> Value {
    let mut obj = json!({
        "id": id,
        "component": "Row",
        "children": children,
        "gap": gap,
        "wrap": wrap
    });
    if let Some(a) = align {
        if matches!(a, "center" | "end") {
            obj["align"] = json!(a);
        }
    }
    obj
}

pub(super) fn comp_text(id: &str, text: &str, variant: &str, color: Option<&str>) -> Value {
    let mut obj = json!({
        "id": id,
        "component": "Text",
        "text": text,
        "variant": variant
    });
    if let Some(c) = color {
        obj["color"] = json!(c);
    }
    obj
}

pub(super) fn comp_badge(id: &str, text: &str, color: &str) -> Value {
    json!({
        "id": id,
        "component": "Badge",
        "text": text,
        "color": color
    })
}

pub(super) fn comp_button(id: &str, label: &str, variant: &str, action_name: &str, context: Value) -> Value {
    json!({
        "id": id,
        "component": "Button",
        "label": label,
        "variant": variant,
        "action": {
            "name": action_name,
            "context": context
        }
    })
}

pub(super) fn comp_divider(id: &str) -> Value {
    json!({
        "id": id,
        "component": "Divider"
    })
}

pub(super) fn comp_metric(id: &str, value: &str, label: &str, color: Option<&str>) -> Value {
    let mut obj = json!({
        "id": id,
        "component": "Metric",
        "value": value,
        "label": label
    });
    if let Some(c) = color {
        obj["color"] = json!(c);
    }
    obj
}

pub(super) fn comp_list_item(
    id: &str,
    title: &str,
    subtitle: Option<&str>,
    trailing: Option<&str>,
    badge: Option<&str>,
    color: Option<&str>,
) -> Value {
    let mut obj = json!({
        "id": id,
        "component": "ListItem",
        "title": title
    });
    if let Some(s) = subtitle.map(str::trim).filter(|s| !s.is_empty()) {
        obj["subtitle"] = json!(s);
    }
    if let Some(t) = trailing.map(str::trim).filter(|t| !t.is_empty()) {
        obj["trailing"] = json!(t);
    }
    if let Some(b) = badge.map(str::trim).filter(|b| !b.is_empty()) {
        obj["badge"] = json!(b);
    }
    if let Some(c) = color {
        obj["color"] = json!(c);
    }
    obj
}

pub(super) fn comp_progress(id: &str, label: &str, value: u8, color: Option<&str>) -> Value {
    let mut obj = json!({
        "id": id,
        "component": "Progress",
        "label": label,
        "value": value.min(100)
    });
    if let Some(c) = color {
        obj["color"] = json!(c);
    }
    obj
}

pub(super) fn comp_image(id: &str, url: &str, alt: &str) -> Value {
    json!({
        "id": id,
        "component": "Image",
        "url": url,
        "alt": alt
    })
}

pub(super) fn comp_svg(id: &str, svg: &str) -> Value {
    json!({
        "id": id,
        "component": "Svg",
        "markup": svg
    })
}

/// Validate and reject unsafe inline SVG markup before placing it in an A2UI surface.
pub fn sanitize_svg(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 16_000 {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("<svg") || !lower.ends_with("</svg>") {
        return None;
    }
    for forbidden in ["<script", "</script", "<foreignobject", "javascript:", "vbscript:", "data:text/html"] {
        if lower.contains(forbidden) {
            return None;
        }
    }
    // Reject inline event handler attributes such as onclick=, onload=, onerror=.
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i + 4 < bytes.len() {
        if matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r' | b'/' | b'"' | b'\'')
            && bytes[i + 1] == b'o'
            && bytes[i + 2] == b'n'
            && bytes[i + 3].is_ascii_alphabetic()
        {
            let mut j = i + 3;
            while j < bytes.len() && bytes[j].is_ascii_alphabetic() {
                j += 1;
            }
            let mut k = j;
            while k < bytes.len() && matches!(bytes[k], b' ' | b'\t' | b'\n' | b'\r') {
                k += 1;
            }
            if k < bytes.len() && bytes[k] == b'=' {
                return None;
            }
        }
        i += 1;
    }
    Some(trimmed.to_string())
}


#[cfg(test)]
mod tests {
    use super::*;
    use mayphus::types::TimerRecord;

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
        assert_eq!(card["a2ui"]["version"], "1.0");
        assert_eq!(card["a2ui"]["createSurface"]["catalogId"], A2UI_BASIC_CATALOG_ID);
        assert!(card.get("title").is_none());
        assert!(card.get("body").is_none());
        assert!(card.get("items").is_none());
        assert!(card.get("svg").is_none());
        let comps = a2ui_components(&card).unwrap();
        assert!(!comps.iter().any(|c| c["component"] == "Card"));
        assert!(!comps.iter().any(|c| c["component"] == "Divider"));
        assert!(!comps.iter().any(|c| c["id"] == "loc"));
        assert!(comps.iter().any(|c| c["id"] == "temp" && c["component"] == "Text" && c["text"] == "18°" && c["variant"] == "hero"));
        assert!(comps.iter().any(|c| c["id"] == "sub" && c["component"] == "Text" && c["text"].as_str().unwrap().contains("Hangzhou & West Lake")));
        assert!(comps.iter().any(|c| c["component"] == "Badge" && c["text"] == "Rain 70%"));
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
        assert_eq!(fired["fireAtMs"], 1_700_000_600_000_i64);
        assert_eq!(fired["countdown"], false);
        assert!(fired.get("title").is_none());
        assert!(fired.get("svg").is_none());
        let comps = a2ui_components(&fired).unwrap();
        assert!(!comps.iter().any(|c| c["component"] == "Card"));
        assert!(!comps.iter().any(|c| c["component"] == "Badge"));
        assert!(comps
            .iter()
            .any(|c| c["component"] == "Button"
                && c["action"]["name"] == "timer"
                && c["action"]["context"]["action"] == "snooze"));
        assert!(comps
            .iter()
            .any(|c| c["component"] == "Button" && c["action"]["name"] == "dismiss"));

        let active = build_timer_surface(&rec, 1_700_000_000_000, 28_800, false);
        let active_comps = a2ui_components(&active).unwrap();
        assert!(active_comps
            .iter()
            .any(|c| c["component"] == "Button"
                && c["action"]["name"] == "timer"
                && c["action"]["context"]["action"] == "cancel"));
        assert!(!active_comps
            .iter()
            .any(|c| c["component"] == "Button" && c["action"]["name"] == "dismiss"));

        let countdown_rec = TimerRecord {
            kind: "timer".into(),
            ..rec
        };
        let countdown = build_timer_surface(&countdown_rec, 1_700_000_000_000, 28_800, false);
        assert_eq!(countdown["countdown"], true);
        assert_eq!(countdown["fireAtMs"], 1_700_000_600_000_i64);
    }

    #[test]
    fn builds_notice_a2ui_surface() {
        let card = build_notice_surface("job", "JOB COMPLETE", "Deploy", "ok", "#30D158", 12);
        assert_eq!(card["kind"], "job");
        assert_eq!(card["ttlSecs"], 12);
        assert!(card.get("title").is_none());
        assert_eq!(card["a2ui"]["createSurface"]["dataModel"]["accent"], "#30D158");
        let comps = a2ui_components(&card).unwrap();
        assert!(!comps.iter().any(|c| c["component"] == "Card"));
        assert!(!comps.iter().any(|c| c["component"] == "Badge"));
        assert!(comps.iter().any(|c| c["id"] == "eyebrow" && c["component"] == "Text" && c["text"] == "JOB COMPLETE"));

        let dup = build_notice_surface("notice", "Mayphus", "mayphus", "hi", "#4E8FD9", 10);
        let dup_comps = a2ui_components(&dup).unwrap();
        assert!(!dup_comps.iter().any(|c| c["id"] == "eyebrow"));

        let empty = build_notice_surface("notice", "", "Hello", "", "#4E8FD9", 10);
        let empty_comps = a2ui_components(&empty).unwrap();
        assert!(!empty_comps.iter().any(|c| c["id"] == "eyebrow"));
        assert!(empty_comps.iter().any(|c| c["id"] == "title" && c["component"] == "Text" && c["text"] == "Hello"));
    }

    #[test]
    fn builds_dynamic_surface_and_degrades_summary_for_small_screens() {
        assert!(build_dynamic_surface(&json!({ "eyebrow": "ONLY EYEBROW" })).is_err());

        let card = build_dynamic_surface(&json!({
            "kind": "Home Status!",
            "accent": "#30D158",
            "title": "Living Room",
            "subtitle": "Evening scene",
            "metrics": [
                { "value": "23°C", "label": "Temp" },
                { "value": "54%", "label": "Humidity" }
            ],
            "progress": [
                { "label": "Battery", "value": 82 }
            ],
            "items": [
                { "title": "Desk Lamp", "subtitle": "Warm white", "trailing": "On", "badge": "80%" },
                { "title": "Air Purifier", "trailing": "Auto" }
            ],
            "badges": ["Quiet Mode"],
            "actions": [
                { "label": "All Off", "variant": "danger", "name": "agent", "context": { "task": "turn off lights" } },
                { "label": "Bad", "name": "shell_exec", "context": { "command": "rm -rf /" } }
            ],
            "ttlSecs": 40
        }))
        .expect("dynamic card");

        assert_eq!(card["type"], "show_card");
        assert_eq!(card["kind"], "homestatus");
        assert_eq!(card["ttlSecs"], 40);
        let comps = a2ui_components(&card).unwrap();
        assert!(comps.iter().any(|c| c["component"] == "Metric"));
        assert!(comps.iter().any(|c| c["component"] == "ListItem"));
        assert!(comps.iter().any(|c| c["component"] == "Progress"));
        assert!(comps.iter().any(|c| c["component"] == "Divider"));
        assert!(comps
            .iter()
            .any(|c| c["component"] == "Button" && c["action"]["name"] == "agent"));
        assert!(!comps
            .iter()
            .any(|c| c["component"] == "Button" && c["action"]["name"] == "shell_exec"));

        let sum = extract_card_summary(&card).expect("summary");
        assert_eq!(sum.hero.as_deref(), Some("23°C"));
        assert_eq!(sum.heading.as_deref(), Some("Living Room"));
        assert_eq!(sum.body.as_deref(), Some("Desk Lamp: On · Air Purifier: Auto"));
        assert!(sum.badges.iter().any(|b| b == "Temp 23°C"));
        assert!(sum.badges.iter().any(|b| b == "Battery 82%"));
        assert!(sum.badges.iter().any(|b| b == "Quiet Mode"));
    }

    #[test]
    fn sanitizes_svg_and_rejects_scripts_or_handlers() {
        let safe = r##"<svg viewBox="0 0 100 100"><circle cx="50" cy="50" r="40" fill="#3B82F6"/></svg>"##;
        assert!(sanitize_svg(safe).is_some());
        assert!(sanitize_svg(r#"<svg><script>alert(1)</script></svg>"#).is_none());
        assert!(sanitize_svg(r#"<svg onload="alert(1)"></svg>"#).is_none());
        assert!(sanitize_svg(r#"<svg><foreignObject>hi</foreignObject></svg>"#).is_none());
        assert!(sanitize_svg("not an svg").is_none());
    }

    #[test]
    fn builds_picture_surface_and_weather_metadata() {
        let pic = build_picture_surface(
            "Cat",
            "猫",
            Some("data:image/jpeg;base64,abc"),
            "Domestic cat",
            "#F59E0B",
            35,
            Some("pic-1"),
        );
        assert_eq!(pic["type"], "show_card");
        assert_eq!(pic["kind"], "picture");
        assert_eq!(pic["cardId"], "pic-1");
        assert_eq!(pic["picture"]["loading"], false);
        assert_eq!(pic["picture"]["title"], "Cat");
        assert_eq!(pic["picture"]["subtitle"], "猫");
        let sum = extract_card_summary(&pic).expect("picture summary");
        assert_eq!(sum.kind, "picture");
        assert_eq!(sum.heading.as_deref(), Some("Cat"));
        assert_eq!(sum.subtitle.as_deref(), Some("猫"));

        let wx = build_weather_surface(&json!({
            "ok": true,
            "location": "Hangzhou",
            "condition": "Drizzle",
            "code": 51,
            "temperature_c": 8.0,
            "today": { "low_c": 5.0, "high_c": 10.0, "rain_prob_pct": 80.0, "condition": "Drizzle" },
            "tomorrow": { "low_c": 4.0, "high_c": 12.0, "rain_prob_pct": 20.0, "condition": "Partly cloudy" }
        }))
        .expect("weather card");
        assert_eq!(wx["weather"]["code"], 51);
        assert_eq!(wx["weather"]["tomorrow"]["condition"], "Partly cloudy");
        assert_eq!(wx["weather"]["tomorrow"]["highC"], 12.0);
    }
}
