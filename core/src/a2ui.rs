#[cfg(feature = "server")]
use crate::config::tz_offset_secs;
#[cfg(feature = "server")]
use crate::node::{now_unix_ms, AppState};
use crate::timers::{format_local_hhmm, format_remaining};
use crate::types::TimerRecord;
use serde_json::{json, Value};

pub const A2UI_VERSION: &str = "0.8";

/// Compact platform-agnostic view extracted from any Mayphus A2UI v0.8 `show_card` surface.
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
        .pointer("/styles/primaryColor")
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

    if let Some(comps) = a2ui.get("components").and_then(Value::as_array) {
        for c in comps {
            if let Some(txt_obj) = c.pointer("/component/Text") {
                let text = txt_obj.get("text").and_then(Value::as_str).unwrap_or("").trim();
                if text.is_empty() {
                    continue;
                }
                match txt_obj.get("usageHint").and_then(Value::as_str).unwrap_or("body") {
                    "hero" if hero.is_none() => hero = Some(text.to_string()),
                    "h1" if heading.is_none() => heading = Some(text.to_string()),
                    "h2" | "caption" if subtitle.is_none() => subtitle = Some(text.to_string()),
                    _ if body.is_none() => body = Some(text.to_string()),
                    _ => {}
                }
            } else if let Some(m_obj) = c.pointer("/component/Metric") {
                let val = m_obj.get("value").and_then(Value::as_str).unwrap_or("").trim();
                let lbl = m_obj.get("label").and_then(Value::as_str).unwrap_or("").trim();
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
            } else if let Some(li_obj) = c.pointer("/component/ListItem") {
                let title = li_obj.get("title").and_then(Value::as_str).unwrap_or("").trim();
                if !title.is_empty() && list_summaries.len() < 3 {
                    let trailing = li_obj.get("trailing").and_then(Value::as_str).unwrap_or("").trim();
                    let badge = li_obj.get("badge").and_then(Value::as_str).unwrap_or("").trim();
                    if !trailing.is_empty() {
                        list_summaries.push(format!("{title}: {trailing}"));
                    } else if !badge.is_empty() {
                        list_summaries.push(format!("{title} [{badge}]"));
                    } else {
                        list_summaries.push(title.to_string());
                    }
                }
            } else if let Some(p_obj) = c.pointer("/component/Progress") {
                let lbl = p_obj.get("label").and_then(Value::as_str).unwrap_or("").trim();
                let val = p_obj.get("value").and_then(Value::as_u64).unwrap_or(0).min(100);
                if !lbl.is_empty() {
                    badges.push(format!("{lbl} {val}%"));
                }
            } else if let Some(b_obj) = c.pointer("/component/Badge") {
                let text = b_obj.get("text").and_then(Value::as_str).unwrap_or("").trim();
                if !text.is_empty() {
                    badges.push(text.to_string());
                }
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

fn comp_divider(id: &str) -> Value {
    json!({
        "id": id,
        "component": { "Divider": {} }
    })
}

fn comp_metric(id: &str, value: &str, label: &str, color: Option<&str>) -> Value {
    let mut obj = json!({
        "value": value,
        "label": label
    });
    if let Some(c) = color {
        obj["color"] = json!(c);
    }
    json!({
        "id": id,
        "component": { "Metric": obj }
    })
}

fn comp_list_item(
    id: &str,
    title: &str,
    subtitle: Option<&str>,
    trailing: Option<&str>,
    badge: Option<&str>,
    color: Option<&str>,
) -> Value {
    let mut obj = json!({ "title": title });
    if let Some(s) = subtitle.map(str::trim).filter(|s| !s.is_empty()) {
        obj["subtitle"] = json!(s);
    }
    if let Some(t) = trailing.map(str::trim).filter(|s| !s.is_empty()) {
        obj["trailing"] = json!(t);
    }
    if let Some(b) = badge.map(str::trim).filter(|s| !s.is_empty()) {
        obj["badge"] = json!(b);
    }
    if let Some(c) = color {
        obj["color"] = json!(c);
    }
    json!({
        "id": id,
        "component": { "ListItem": obj }
    })
}

fn comp_progress(id: &str, label: &str, value: u8, color: Option<&str>) -> Value {
    let mut obj = json!({
        "label": label,
        "value": value.min(100)
    });
    if let Some(c) = color {
        obj["color"] = json!(c);
    }
    json!({
        "id": id,
        "component": { "Progress": obj }
    })
}

fn comp_image(id: &str, url: &str, alt: &str) -> Value {
    json!({
        "id": id,
        "component": {
            "Image": {
                "url": url,
                "alt": alt
            }
        }
    })
}

fn comp_svg(id: &str, svg: &str) -> Value {
    json!({
        "id": id,
        "component": {
            "Svg": {
                "markup": svg
            }
        }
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

pub fn build_picture_surface(
    title: &str,
    subtitle: &str,
    image_src: Option<&str>,
    alt: &str,
    accent: &str,
    ttl_secs: u64,
    card_id: Option<&str>,
) -> Value {
    let t = title.trim();
    let s = subtitle.trim();
    let clean_accent = sanitize_hex_color(Some(accent), "#3B82F6");
    let eff_ttl = ttl_secs.clamp(10, 90);
    let clean_src = image_src.map(str::trim).filter(|u| !u.is_empty());
    let clean_alt = if alt.trim().is_empty() { t } else { alt.trim() };

    let mut components = Vec::new();
    let mut root_children = Vec::new();
    if let Some(src) = clean_src {
        components.push(comp_image("image", src, clean_alt));
        root_children.push("image");
    }
    if !t.is_empty() {
        components.push(comp_text("title", t, "h1", Some("#FFFFFF")));
        root_children.push("title");
    }
    if !s.is_empty() {
        components.push(comp_text("subtitle", s, "h2", Some("#9CA3AF")));
        root_children.push("subtitle");
    }
    components.push(comp_column("root", root_children, "md"));

    let mut envelope = json!({
        "type": "show_card",
        "kind": "picture",
        "sticky": false,
        "ttlSecs": eff_ttl,
        "picture": {
            "title": t,
            "subtitle": s,
            "imageSrc": clean_src,
            "alt": clean_alt,
            "loading": clean_src.is_none()
        },
        "a2ui": a2ui_surface(&clean_accent, "root", components)
    });
    if let Some(cid) = card_id.map(str::trim).filter(|v| !v.is_empty()) {
        envelope["cardId"] = json!(cid);
    }
    envelope
}

pub fn is_safe_ui_action(name: &str) -> bool {
    let n = name.trim();
    !n.is_empty() && !matches!(n, "shell_exec" | "file_read" | "file_write" | "ui_show")
}

fn sanitize_hex_color(raw: Option<&str>, fallback: &str) -> String {
    if let Some(s) = raw.map(str::trim) {
        if parse_hex_rgb(s).is_some() {
            return s.to_string();
        }
    }
    fallback.to_string()
}

fn sanitize_card_kind(raw: Option<&str>) -> String {
    let s: String = raw
        .unwrap_or("card")
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(24)
        .collect();
    if s.is_empty() {
        "card".to_string()
    } else {
        s
    }
}

/// Compile high-level semantic card blocks from LLM `ui_show` args into validated A2UI v0.8 JSON.
pub fn build_dynamic_surface(args: &Value) -> Result<Value, String> {
    let kind = sanitize_card_kind(args.get("kind").and_then(Value::as_str));
    let accent = sanitize_hex_color(args.get("accent").and_then(Value::as_str), "#3B82F6");
    let eyebrow = args.get("eyebrow").and_then(Value::as_str).unwrap_or("").trim();
    let hero = args.get("hero").and_then(Value::as_str).unwrap_or("").trim();
    let title = args.get("title").and_then(Value::as_str).unwrap_or("").trim();
    let subtitle = args.get("subtitle").and_then(Value::as_str).unwrap_or("").trim();
    let body = args.get("body").and_then(Value::as_str).unwrap_or("").trim();
    let ttl_secs = args
        .get("ttlSecs")
        .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f.round().max(0.0) as u64)))
        .unwrap_or(30)
        .clamp(10, 90);

    let image_url = args
        .get("imageUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| {
            s.starts_with("https://")
                || s.starts_with("http://")
                || s.starts_with("data:image/")
        });
    let safe_svg = args
        .get("svg")
        .and_then(Value::as_str)
        .and_then(sanitize_svg);

    let mut components = Vec::new();
    let mut root_children: Vec<String> = Vec::new();

    if !eyebrow.is_empty() {
        components.push(comp_text("eyebrow", eyebrow, "caption", Some("#9CA3AF")));
        root_children.push("eyebrow".into());
    }
    if let Some(src) = image_url {
        let alt = if !title.is_empty() { title } else { &kind };
        components.push(comp_image("image", src, alt));
        root_children.push("image".into());
    }
    if let Some(ref svg) = safe_svg {
        components.push(comp_svg("svg", svg));
        root_children.push("svg".into());
    }
    if !hero.is_empty() {
        components.push(comp_text("hero", hero, "hero", Some("#FFFFFF")));
        root_children.push("hero".into());
    }
    if !title.is_empty() {
        components.push(comp_text("title", title, "h1", Some("#FFFFFF")));
        root_children.push("title".into());
    }
    if !subtitle.is_empty() {
        components.push(comp_text("subtitle", subtitle, "h2", Some("#D1D5DB")));
        root_children.push("subtitle".into());
    }
    if !body.is_empty() {
        components.push(comp_text("body", body, "body", Some("#E5E5EA")));
        root_children.push("body".into());
    }

    let mut metric_ids = Vec::new();
    if let Some(metrics) = args.get("metrics").and_then(Value::as_array) {
        for (i, m) in metrics.iter().take(4).enumerate() {
            let val = m.get("value").and_then(Value::as_str).unwrap_or("").trim();
            if val.is_empty() {
                continue;
            }
            let lbl = m.get("label").and_then(Value::as_str).unwrap_or("").trim();
            let col = sanitize_hex_color(m.get("color").and_then(Value::as_str), &accent);
            let id = format!("metric{i}");
            components.push(comp_metric(&id, val, lbl, Some(&col)));
            metric_ids.push(id);
        }
        if !metric_ids.is_empty() {
            let refs: Vec<&str> = metric_ids.iter().map(String::as_str).collect();
            components.push(comp_row("metrics_row", refs, "sm", true));
            root_children.push("metrics_row".into());
        }
    }

    let mut progress_count = 0usize;
    if let Some(bars) = args.get("progress").and_then(Value::as_array) {
        for (i, p) in bars.iter().take(4).enumerate() {
            let lbl = p.get("label").and_then(Value::as_str).unwrap_or("").trim();
            if lbl.is_empty() {
                continue;
            }
            let raw_val = p
                .get("value")
                .and_then(|v| v.as_f64().or_else(|| v.as_u64().map(|n| n as f64)))
                .unwrap_or(0.0);
            let pct = raw_val.round().clamp(0.0, 100.0) as u8;
            let col = sanitize_hex_color(p.get("color").and_then(Value::as_str), &accent);
            let id = format!("prog{i}");
            components.push(comp_progress(&id, lbl, pct, Some(&col)));
            root_children.push(id);
            progress_count += 1;
        }
    }

    let mut item_ids = Vec::new();
    if let Some(items) = args.get("items").and_then(Value::as_array) {
        let had_header = !root_children.is_empty();
        for (i, it) in items.iter().take(8).enumerate() {
            let it_title = it.get("title").and_then(Value::as_str).unwrap_or("").trim();
            if it_title.is_empty() {
                continue;
            }
            let sub = it.get("subtitle").and_then(Value::as_str);
            let trailing = it.get("trailing").and_then(Value::as_str);
            let badge = it.get("badge").and_then(Value::as_str);
            let col = sanitize_hex_color(it.get("color").and_then(Value::as_str), &accent);
            let id = format!("item{i}");
            components.push(comp_list_item(&id, it_title, sub, trailing, badge, Some(&col)));
            item_ids.push(id);
        }
        if !item_ids.is_empty() {
            if had_header {
                components.push(comp_divider("div_items"));
                root_children.push("div_items".into());
            }
            root_children.extend(item_ids.clone());
        }
    }

    if hero.is_empty()
        && title.is_empty()
        && body.is_empty()
        && image_url.is_none()
        && safe_svg.is_none()
        && metric_ids.is_empty()
        && item_ids.is_empty()
        && progress_count == 0
    {
        return Err(
            "ui_show requires at least one of title, hero, body, imageUrl, svg, metrics, items, or progress"
                .into(),
        );
    }

    if let Some(badges) = args.get("badges").and_then(Value::as_array) {
        let mut badge_ids = Vec::new();
        for (i, b) in badges.iter().take(6).enumerate() {
            let txt = b.as_str().unwrap_or("").trim();
            if txt.is_empty() {
                continue;
            }
            let id = format!("badge{i}");
            components.push(comp_badge(&id, txt, &accent));
            badge_ids.push(id);
        }
        if !badge_ids.is_empty() {
            let refs: Vec<&str> = badge_ids.iter().map(String::as_str).collect();
            components.push(comp_row("badges_row", refs, "sm", true));
            root_children.push("badges_row".into());
        }
    }

    if let Some(actions) = args.get("actions").and_then(Value::as_array) {
        let mut action_ids = Vec::new();
        for (i, a) in actions.iter().take(3).enumerate() {
            let lbl = a.get("label").and_then(Value::as_str).unwrap_or("").trim();
            let act_name = a.get("name").and_then(Value::as_str).unwrap_or("").trim();
            if lbl.is_empty() || !is_safe_ui_action(act_name) {
                continue;
            }
            let variant = match a.get("variant").and_then(Value::as_str).unwrap_or("secondary") {
                "primary" => "primary",
                "danger" => "danger",
                _ => "secondary",
            };
            let ctx = a.get("context").cloned().unwrap_or_else(|| json!({}));
            let id = format!("btn{i}");
            components.push(comp_button(&id, lbl, variant, act_name, ctx));
            action_ids.push(id);
        }
        if !action_ids.is_empty() {
            let refs: Vec<&str> = action_ids.iter().map(String::as_str).collect();
            components.push(comp_row("actions_row", refs, "sm", true));
            root_children.push("actions_row".into());
        }
    }

    let root_refs: Vec<&str> = root_children.iter().map(String::as_str).collect();
    components.push(comp_column("root", root_refs, "md"));

    Ok(json!({
        "type": "show_card",
        "kind": kind,
        "sticky": false,
        "ttlSecs": ttl_secs,
        "a2ui": a2ui_surface(&accent, "root", components)
    }))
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
        comp_text("temp", &big_temp, "hero", Some("#FFFFFF")),
        comp_text("sub", &subtitle, "h2", Some("#D1D5DB")),
    ];

    let mut root_children = vec!["temp", "sub"];
    let mut metric_ids = Vec::new();
    if !metrics.is_empty() {
        for (i, m) in metrics.iter().enumerate() {
            let id = format!("m{i}");
            components.push(comp_badge(&id, m, accent));
            metric_ids.push(id);
        }
        let metric_refs: Vec<&str> = metric_ids.iter().map(String::as_str).collect();
        components.push(comp_row("metrics", metric_refs, "sm", true));
        root_children.push("metrics");
    }
    components.push(comp_column("root", root_children, "md"));

    let forecast_day = |ptr: &str| -> Option<Value> {
        let day = data.pointer(ptr)?;
        if !day.is_object() {
            return None;
        }
        Some(json!({
            "condition": day.get("condition").cloned().unwrap_or(Value::Null),
            "code": day.get("code").cloned().unwrap_or(Value::Null),
            "lowC": day.get("low_c").cloned().unwrap_or(Value::Null),
            "highC": day.get("high_c").cloned().unwrap_or(Value::Null),
            "rainProbPct": day.get("rain_prob_pct").cloned().unwrap_or(Value::Null),
        }))
    };
    let weather_meta = json!({
        "location": location,
        "condition": cond,
        "code": data.get("code").cloned().unwrap_or(Value::Null),
        "temperatureC": temp,
        "feelsLikeC": feels,
        "humidityPct": hum,
        "windKmh": wind,
        "today": forecast_day("/today"),
        "tomorrow": forecast_day("/tomorrow"),
    });

    Some(json!({
        "type": "show_card",
        "kind": "weather",
        "sticky": false,
        "ttlSecs": 25,
        "weather": weather_meta,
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
        if rec.kind == "alarm" || rec.kind == "reminder" {
            hhmm.clone()
        } else {
            "00:00".to_string()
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
        match rec.kind.as_str() {
            "alarm" => "Alarm".to_string(),
            "reminder" => "Reminder".to_string(),
            _ => "Timer finished".to_string(),
        }
    } else if rec.kind == "timer" {
        format!("Ends {hhmm}")
    } else {
        format!(
            "{kind_label}  ·  in {}",
            format_remaining(rec.fire_at_ms - now_ms)
        )
    };

    let headline_color = if fired { accent } else { "#FFFFFF" };
    let mut components = vec![comp_text("headline", &headline, "hero", Some(headline_color))];
    let mut root_children = vec!["headline"];

    if !rec.label.trim().is_empty() {
        components.push(comp_text("label", &rec.label, "h1", Some("#E5E7EB")));
        root_children.push("label");
    }
    components.push(comp_text("meta", &meta, "caption", Some("#9CA3AF")));
    root_children.push("meta");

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
        components.push(comp_row("actions", vec!["btn_cancel"], "md", true));
    }
    root_children.push("actions");
    components.push(comp_column("root", root_children, "md"));

    json!({
        "type": "show_card",
        "kind": "timer",
        "timerId": rec.id,
        "fired": fired,
        "fireAtMs": rec.fire_at_ms,
        "countdown": !fired && rec.kind == "timer",
        "sticky": false,
        "ttlSecs": if fired { 45 } else { 25 },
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
    let b = badge.trim();
    let t = title.trim();
    let bd = body.trim();
    let mut components = Vec::new();
    let mut root_children = Vec::new();

    if !b.is_empty() && !b.eq_ignore_ascii_case(t) {
        components.push(comp_text("eyebrow", b, "caption", Some("#9CA3AF")));
        root_children.push("eyebrow");
    }
    if !t.is_empty() {
        let hint = if bd.is_empty() && t.chars().count() > 90 {
            "h2"
        } else {
            "h1"
        };
        components.push(comp_text("title", t, hint, Some("#FFFFFF")));
        root_children.push("title");
    }
    if !bd.is_empty() {
        components.push(comp_text("body", bd, "body", Some("#D1D5DB")));
        root_children.push("body");
    }
    components.push(comp_column("root", root_children, "sm"));

    json!({
        "type": "show_card",
        "kind": kind,
        "sticky": false,
        "ttlSecs": ttl_secs,
        "a2ui": a2ui_surface(accent, "root", components)
    })
}

#[cfg(feature = "server")]
pub async fn execute_a2ui_action(state: &AppState, name: &str, context: &Value) -> Value {
    let action_name = name.trim();
    if !is_safe_ui_action(action_name) {
        return json!({ "ok": false, "error": "action not allowed from UI" });
    }
    match action_name {
        "dismiss" => json!({ "ok": true, "clearCard": true }),
        "agent" => {
            if !state.profile.read().await.tool_allowed("delegate") {
                return json!({ "ok": false, "error": "tool 'delegate' is disabled by active policy" });
            }
            let task = context.get("task").and_then(Value::as_str).unwrap_or("").trim();
            if task.is_empty() {
                return json!({ "ok": false, "error": "task is required" });
            }
            let res = crate::agent::run_agent_turn(state, task).await;
            let mut out = json!({
                "ok": res.ok,
                "reply": res.reply,
            });
            if let Some(card) = res.a2ui_card {
                out["card"] = card;
            }
            if let Some(err) = res.error {
                out["error"] = json!(err);
            }
            out
        }
        "timer" => {
            if !state.profile.read().await.tool_allowed("timer") {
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
                                crate::mesh::broadcast_and_sync(st_bg, crate::mesh::SyncKind::Timers).await;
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
                                crate::mesh::broadcast_and_sync(st_bg, crate::mesh::SyncKind::Timers).await;
                            });
                        }
                        json!({ "ok": true, "cancelled": cancelled, "count": cancelled.len(), "clearCard": true })
                    }
                    Err(e) => json!({ "ok": false, "error": e }),
                },
                other => json!({ "ok": false, "error": format!("unsupported timer action: {other}") }),
            }
        }
        other => {
            if !state.profile.read().await.tool_allowed(other) {
                return json!({ "ok": false, "error": format!("tool '{other}' is disabled by active policy") });
            }
            let mut res = state.invoke_tool(None, other, context, None).await;
            if res.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                if other == "copilot_stop" {
                    if let Some(obj) = res.as_object_mut() {
                        obj.entry("clearCard").or_insert_with(|| json!(true));
                    }
                } else if let Some(card) = crate::voice::build_tool_card(other, &res) {
                    if let Some(obj) = res.as_object_mut() {
                        obj.entry("card").or_insert(card);
                    }
                }
            }
            res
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
        assert!(!comps.iter().any(|c| c["component"].get("Card").is_some()));
        assert!(!comps.iter().any(|c| c["component"].get("Divider").is_some()));
        assert!(!comps.iter().any(|c| c["id"] == "loc"));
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
        assert_eq!(fired["fireAtMs"], 1_700_000_600_000_i64);
        assert_eq!(fired["countdown"], false);
        assert!(fired.get("title").is_none());
        assert!(fired.get("svg").is_none());
        let comps = fired["a2ui"]["components"].as_array().unwrap();
        assert!(!comps.iter().any(|c| c["component"].get("Card").is_some()));
        assert!(!comps.iter().any(|c| c["component"].get("Badge").is_some()));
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
        assert!(!active_comps
            .iter()
            .any(|c| c["component"]["Button"]["action"]["name"] == "dismiss"));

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
        assert_eq!(card["a2ui"]["styles"]["primaryColor"], "#30D158");
        let comps = card["a2ui"]["components"].as_array().unwrap();
        assert!(!comps.iter().any(|c| c["component"].get("Card").is_some()));
        assert!(!comps.iter().any(|c| c["component"].get("Badge").is_some()));
        assert!(comps.iter().any(|c| c["id"] == "eyebrow" && c["component"]["Text"]["text"] == "JOB COMPLETE"));

        let dup = build_notice_surface("notice", "Mayphus", "mayphus", "hi", "#4E8FD9", 10);
        let dup_comps = dup["a2ui"]["components"].as_array().unwrap();
        assert!(!dup_comps.iter().any(|c| c["id"] == "eyebrow"));

        let empty = build_notice_surface("notice", "", "Hello", "", "#4E8FD9", 10);
        let empty_comps = empty["a2ui"]["components"].as_array().unwrap();
        assert!(!empty_comps.iter().any(|c| c["id"] == "eyebrow"));
        assert!(empty_comps.iter().any(|c| c["id"] == "title" && c["component"]["Text"]["text"] == "Hello"));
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
        let comps = card["a2ui"]["components"].as_array().unwrap();
        assert!(comps.iter().any(|c| c["component"].get("Metric").is_some()));
        assert!(comps.iter().any(|c| c["component"].get("ListItem").is_some()));
        assert!(comps.iter().any(|c| c["component"].get("Progress").is_some()));
        assert!(comps.iter().any(|c| c["component"].get("Divider").is_some()));
        assert!(comps
            .iter()
            .any(|c| c["component"]["Button"]["action"]["name"] == "agent"));
        assert!(!comps
            .iter()
            .any(|c| c["component"]["Button"]["action"]["name"] == "shell_exec"));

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
