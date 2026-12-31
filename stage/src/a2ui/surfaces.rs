use super::*;
use mayphus_tools::timers::{format_local_hhmm, format_remaining};
use mayphus::types::TimerRecord;

const STARRY_BACKDROP_DATA_URI: &str = "data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCAxMjgwIDcyMCI+PGRlZnM+PGxpbmVhckdyYWRpZW50IGlkPSJza3kiIHgxPSIwIiB5MT0iMCIgeDI9IjAiIHkyPSIxIj48c3RvcCBvZmZzZXQ9IjAlIiBzdG9wLWNvbG9yPSIjMGIxOTM4Ii8+PHN0b3Agb2Zmc2V0PSI1OCUiIHN0b3AtY29sb3I9IiMwNzEwMjQiLz48c3RvcCBvZmZzZXQ9IjEwMCUiIHN0b3AtY29sb3I9IiMwMjA1MGQiLz48L2xpbmVhckdyYWRpZW50PjxyYWRpYWxHcmFkaWVudCBpZD0iZ2xvdyIgY3g9Ijc0JSIgY3k9IjI4JSIgcj0iMzYlIj48c3RvcCBvZmZzZXQ9IjAlIiBzdG9wLWNvbG9yPSIjZmRlNjhhIiBzdG9wLW9wYWNpdHk9IjAuMzgiLz48c3RvcCBvZmZzZXQ9IjQ1JSIgc3RvcC1jb2xvcj0iIzYwYTVmYSIgc3RvcC1vcGFjaXR5PSIwLjEyIi8+PHN0b3Agb2Zmc2V0PSIxMDAlIiBzdG9wLWNvbG9yPSIjMDcxMDI0IiBzdG9wLW9wYWNpdHk9IjAiLz48L3JhZGlhbEdyYWRpZW50PjxyYWRpYWxHcmFkaWVudCBpZD0ibmViIiBjeD0iMjYlIiBjeT0iMjIlIiByPSI0MCUiPjxzdG9wIG9mZnNldD0iMCUiIHN0b3AtY29sb3I9IiMzYjgyZjYiIHN0b3Atb3BhY2l0eT0iMC4xNCIvPjxzdG9wIG9mZnNldD0iMTAwJSIgc3RvcC1jb2xvcj0iIzA3MTAyNCIgc3RvcC1vcGFjaXR5PSIwIi8+PC9yYWRpYWxHcmFkaWVudD48L2RlZnM+PHJlY3Qgd2lkdGg9IjEyODAiIGhlaWdodD0iNzIwIiBmaWxsPSJ1cmwoI3NreSkiLz48cmVjdCB3aWR0aD0iMTI4MCIgaGVpZ2h0PSI3MjAiIGZpbGw9InVybCgjbmViKSIvPjxyZWN0IHdpZHRoPSIxMjgwIiBoZWlnaHQ9IjcyMCIgZmlsbD0idXJsKCNnbG93KSIvPjxnIGZpbGw9IiNmOGZhZmMiPjxjaXJjbGUgY3g9IjExMCIgY3k9IjkwIiByPSIxLjYiIG9wYWNpdHk9IjAuOCIvPjxjaXJjbGUgY3g9IjIxMCIgY3k9IjE2MCIgcj0iMS4yIiBvcGFjaXR5PSIwLjYiLz48Y2lyY2xlIGN4PSIzMjAiIGN5PSI3MiIgcj0iMi4wIiBvcGFjaXR5PSIwLjg1Ii8+PGNpcmNsZSBjeD0iNDIwIiBjeT0iMTkwIiByPSIxLjMiIG9wYWNpdHk9IjAuNTUiLz48Y2lyY2xlIGN4PSI1MTAiIGN5PSIxMDQiIHI9IjEuOCIgb3BhY2l0eT0iMC43NSIvPjxjaXJjbGUgY3g9IjYzMCIgY3k9IjE0OCIgcj0iMS4yIiBvcGFjaXR5PSIwLjY1Ii8+PGNpcmNsZSBjeD0iNzQwIiBjeT0iNzgiIHI9IjEuOSIgb3BhY2l0eT0iMC44Ii8+PGNpcmNsZSBjeD0iODYwIiBjeT0iMTMyIiByPSIxLjQiIG9wYWNpdHk9IjAuNiIvPjxjaXJjbGUgY3g9IjEwOTAiIGN5PSIxMDUiIHI9IjIuMSIgb3BhY2l0eT0iMC44NSIvPjxjaXJjbGUgY3g9IjExODAiIGN5PSIxOTYiIHI9IjEuNSIgb3BhY2l0eT0iMC43Ii8+PGNpcmNsZSBjeD0iMTYwIiBjeT0iMjkwIiByPSIxLjQiIG9wYWNpdHk9IjAuNTUiLz48Y2lyY2xlIGN4PSIyOTAiIGN5PSIzNDAiIHI9IjEuOCIgb3BhY2l0eT0iMC42NSIvPjxjaXJjbGUgY3g9IjQ3MCIgY3k9IjMwNSIgcj0iMS4yIiBvcGFjaXR5PSIwLjUiLz48Y2lyY2xlIGN4PSI2MTAiIGN5PSIyODAiIHI9IjEuNSIgb3BhY2l0eT0iMC42Ii8+PGNpcmNsZSBjeD0iNzkwIiBjeT0iMzMwIiByPSIxLjMiIG9wYWNpdHk9IjAuNSIvPjxjaXJjbGUgY3g9IjEwMjAiIGN5PSIzNjAiIHI9IjEuNyIgb3BhY2l0eT0iMC42NSIvPjxjaXJjbGUgY3g9IjExNDAiIGN5PSIzMTAiIHI9IjEuMyIgb3BhY2l0eT0iMC41Ii8+PGNpcmNsZSBjeD0iODAiIGN5PSI0MjAiIHI9IjEuMiIgb3BhY2l0eT0iMC40Ii8+PGNpcmNsZSBjeD0iMzgwIiBjeT0iNDYwIiByPSIxLjQiIG9wYWNpdHk9IjAuNCIvPjxjaXJjbGUgY3g9IjY4MCIgY3k9IjQ0MCIgcj0iMS4xIiBvcGFjaXR5PSIwLjM1Ii8+PGNpcmNsZSBjeD0iOTIwIiBjeT0iNDcwIiByPSIxLjUiIG9wYWNpdHk9IjAuNCIvPjxjaXJjbGUgY3g9IjEyMTAiIGN5PSI0NTAiIHI9IjEuMiIgb3BhY2l0eT0iMC4zNSIvPjwvZz48ZyBmaWxsPSIjZmVmM2M3Ij48cGF0aCBkPSJNMjQ4IDExOGw0IDEzIDEzIDQtMTMgNC00IDEzLTQtMTMtMTMtNCAxMy00eiIgb3BhY2l0eT0iMC44OCIvPjxwYXRoIGQ9Ik01NjYgMTk2bDMgMTAgMTAgMy0xMCAzLTMgMTAtMy0xMC0xMC0zIDEwLTN6IiBvcGFjaXR5PSIwLjc4Ii8+PHBhdGggZD0iTTEwODYgMjQ4bDQuNSAxNCAxNCA0LjUtMTQgNC41LTQuNSAxNC00LjUtMTQtMTQtNC41IDE0LTQuNXoiIG9wYWNpdHk9IjAuOTIiLz48cGF0aCBkPSJNODE0IDE5OGwyLjUgOCA4IDIuNS04IDIuNS0yLjUgOC0yLjUtOC04LTIuNSA4LTIuNXoiIG9wYWNpdHk9IjAuNzIiLz48cGF0aCBkPSJNMTQyIDE5MmwyLjUgOCA4IDIuNS04IDIuNS0yLjUgOC0yLjUtOC04LTIuNSA4LTIuNXoiIG9wYWNpdHk9IjAuNjgiLz48L2c+PHBhdGggZD0iTTk1OCAxMzRhNjggNjggMCAxIDAgNTggMTAzIDU0IDU0IDAgMSAxLTU4LTEwM3oiIGZpbGw9IiNmZWYwOGEiLz48cGF0aCBkPSJNMCA2MjBxMjIwLTQ4IDQ4MC0xNnQ0NDAgMTIgMzYwLTM2djE0MEgweiIgZmlsbD0iIzA0MDgxMiIgb3BhY2l0eT0iMC45Ii8+PC9zdmc+";

/// Build a sticky starry night-sky `backdrop` Now Playing card for audio playback.
pub fn build_now_playing_surface(res: &Value) -> Option<Value> {
    let data = res.get("output").or_else(|| res.get("result")).unwrap_or(res);
    if data.get("mediaKind").and_then(Value::as_str) != Some("audio") {
        return None;
    }
    let title = data
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Music");
    let parent_subtitle = data
        .get("playing")
        .and_then(Value::as_str)
        .and_then(|p| p.rsplit('/').nth(1))
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(title) && !s.eq_ignore_ascii_case("music"));
    let subtitle = match parent_subtitle {
        Some(folder) => format!("{folder} · Local Library"),
        None => "Audio · Local Library".to_string(),
    };
    let mut card = build_dynamic_surface(&json!({
        "kind": "music",
        "layout": "backdrop",
        "eyebrow": "NOW PLAYING",
        "title": title,
        "subtitle": subtitle,
        "imageUrl": STARRY_BACKDROP_DATA_URI,
        "accent": "#FCD34D",
        "ttlSecs": 180
    }))
    .ok()?;
    card["sticky"] = json!(true);
    card["ttlSecs"] = json!(0);
    Some(card)
}

pub struct AtmospherePipSpec<'a> {
    pub label: &'a str,
    pub value: &'a str,
    pub meta: &'a str,
    pub delta: &'a str,
    pub show_clock: bool,
}

pub struct AtmosphereCardSpec<'a> {
    pub phase: &'a str,      // "transition" | "active" | "clearing"
    pub transition: &'a str, // "warp" | "fade"
    pub title: &'a str,
    pub mood: &'a str,
    pub accent: &'a str,
    pub from_year: Option<i32>,
    pub to_year: Option<i32>,
    pub year_label: Option<&'a str>,
    pub pip: Option<AtmospherePipSpec<'a>>,
    pub image_src: Option<&'a str>,
    pub loading_image: bool,
    pub started_at_ms: i64,
}

/// Build an A2UI v1.0 dynamic room atmosphere surface (scene backdrop + optional warp transition + floating PIP HUD).
pub fn build_atmosphere_surface(spec: &AtmosphereCardSpec<'_>) -> Value {
    let accent = sanitize_hex_color(Some(spec.accent), "#38BDF8");
    let eyebrow = match (spec.phase, spec.transition) {
        ("transition", "warp") => "TEMPORAL JUMP",
        ("transition", _) => "SETTING ATMOSPHERE",
        ("clearing", _) => "RETURNING TO NORMAL",
        _ => spec
            .pip
            .as_ref()
            .map(|p| p.label)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("ATMOSPHERE"),
    };
    let clean_title = spec.title.trim();
    let clean_mood = spec.mood.trim();
    let hero_text = spec
        .year_label
        .filter(|s| !s.trim().is_empty())
        .or_else(|| spec.pip.as_ref().map(|p| p.value).filter(|s| !s.trim().is_empty()))
        .unwrap_or(clean_title);

    let mut components = Vec::new();
    let mut root_children: Vec<String> = Vec::new();
    components.push(comp_text("eyebrow", eyebrow, "caption", Some(&accent)));
    root_children.push("eyebrow".into());
    if !hero_text.is_empty() {
        components.push(comp_text("hero", hero_text, "hero", Some("#FFFFFF")));
        root_children.push("hero".into());
    }
    if !clean_title.is_empty() && clean_title != hero_text {
        components.push(comp_text("title", clean_title, "h2", Some("#D1D5DB")));
        root_children.push("title".into());
    }
    if !clean_mood.is_empty() {
        components.push(comp_text("mood", clean_mood, "body", Some("#9CA3AF")));
        root_children.push("mood".into());
    }
    let clean_img = spec.image_src.map(str::trim).filter(|s| !s.is_empty());
    if let Some(src) = clean_img {
        let alt = if clean_title.is_empty() { hero_text } else { clean_title };
        components.push(comp_image("scene", src, alt));
        root_children.push("scene".into());
    }
    if spec.phase == "active" {
        components.push(comp_button(
            "btn_clear",
            "Return to Normal",
            "secondary",
            "atmosphere",
            json!({ "action": "clear" }),
        ));
        components.push(comp_row_aligned(
            "actions",
            vec!["btn_clear"],
            "sm",
            false,
            Some("center"),
        ));
        root_children.push("actions".into());
    }
    let root_refs: Vec<&str> = root_children.iter().map(String::as_str).collect();
    components.push(comp_column_aligned("root", root_refs, "sm", Some("center")));

    let sticky = spec.phase != "clearing";
    let ttl_secs = if sticky { 0 } else { 4 };
    let pip_json = spec.pip.as_ref().map(|p| {
        json!({
            "label": p.label.trim(),
            "value": p.value.trim(),
            "meta": p.meta.trim(),
            "delta": p.delta.trim(),
            "showClock": p.show_clock,
        })
    });

    let mut env = json!({
        "type": "show_card",
        "kind": "atmosphere",
        "cardId": "atmosphere-active",
        "sticky": sticky,
        "ttlSecs": ttl_secs,
        "force": true,
        "atmosphere": {
            "phase": spec.phase,
            "transition": spec.transition,
            "title": clean_title,
            "mood": clean_mood,
            "accent": accent,
            "fromYear": spec.from_year,
            "toYear": spec.to_year,
            "yearLabel": spec.year_label,
            "pip": pip_json,
            "imageSrc": clean_img,
            "loadingImage": spec.loading_image,
            "startedAtMs": spec.started_at_ms
        },
        "a2ui": a2ui_surface(&accent, "root", components)
    });
    if let Some(src) = clean_img {
        env["backdropUrl"] = json!(src);
    }
    env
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
    components.push(comp_column_aligned("root", root_children, "md", Some("center")));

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

fn escape_xml(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn format_chart_num(v: f64, unit: &str) -> String {
    let s = if (v - v.round()).abs() < 0.05 {
        format!("{:.0}", v.round())
    } else {
        format!("{v:.1}")
    };
    if unit.is_empty() {
        s
    } else {
        format!("{s}{unit}")
    }
}

/// Compile a deterministic dark-mode SVG chart (`"line"` or `"bar"`) from structured numeric points.
pub fn build_chart_svg(chart: &Value, accent: &str) -> Option<String> {
    let points_arr = chart.get("points").and_then(Value::as_array)?;
    let mut pts: Vec<(String, f64)> = Vec::new();
    for p in points_arr.iter().take(16) {
        let Some(val) = p.get("value").and_then(Value::as_f64).filter(|v| v.is_finite()) else {
            continue;
        };
        let label = p
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        pts.push((label, val));
    }
    if pts.len() < 2 {
        return None;
    }

    let kind = chart
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("line")
        .trim()
        .to_ascii_lowercase();
    let unit = chart
        .get("unit")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let col = sanitize_hex_color(Some(accent), "#3B82F6");

    let mut min_v = pts.iter().map(|(_, v)| *v).fold(f64::INFINITY, f64::min);
    let mut max_v = pts.iter().map(|(_, v)| *v).fold(f64::NEG_INFINITY, f64::max);
    let is_bar = kind == "bar";
    if is_bar && min_v > 0.0 {
        min_v = 0.0;
    }
    if (max_v - min_v).abs() < 1e-6 {
        let pad = if max_v.abs() > 1.0 { max_v.abs() * 0.1 } else { 1.0 };
        min_v -= pad;
        max_v += pad;
    } else if !is_bar {
        let pad = (max_v - min_v) * 0.12;
        min_v -= pad;
        max_v += pad;
    } else {
        max_v *= 1.12;
    }
    let range = (max_v - min_v).max(1e-6);

    let (vw, vh) = (640.0f64, 240.0f64);
    let (pad_l, pad_r, pad_t, pad_b) = (64.0f64, 24.0f64, 28.0f64, 42.0f64);
    let pw = vw - pad_l - pad_r;
    let ph = vh - pad_t - pad_b;
    let y_of = |v: f64| pad_t + ph * (1.0 - (v - min_v) / range);

    let mut svg = String::from(
        "<svg viewBox=\"0 0 640 240\" xmlns=\"http://www.w3.org/2000/svg\" font-family=\"ui-monospace,SFMono-Regular,Menlo,monospace\">",
    );
    // Horizontal gridlines & y-axis labels.
    for step in 0..=2 {
        let frac = step as f64 / 2.0;
        let val = min_v + (max_v - min_v) * frac;
        let y = y_of(val);
        svg.push_str(&format!(
            "<line x1=\"{pad_l:.1}\" y1=\"{y:.1}\" x2=\"{:.1}\" y2=\"{y:.1}\" stroke=\"rgba(255,255,255,0.12)\" stroke-width=\"1\"/>",
            vw - pad_r
        ));
        svg.push_str(&format!(
            "<text x=\"{:.1}\" y=\"{:.1}\" fill=\"#9CA3AF\" font-size=\"12\" text-anchor=\"end\">{}</text>",
            pad_l - 8.0,
            y + 4.0,
            escape_xml(&format_chart_num(val, unit))
        ));
    }

    let n = pts.len();
    if is_bar {
        let slot = pw / n as f64;
        let bar_w = (slot * 0.62).clamp(14.0, 72.0);
        let baseline = y_of(0.0_f64.clamp(min_v, max_v));
        for (i, (lbl, val)) in pts.iter().enumerate() {
            let cx = pad_l + slot * (i as f64 + 0.5);
            let x = cx - bar_w / 2.0;
            let y_val = y_of(*val);
            let top = y_val.min(baseline);
            let h = (baseline - y_val).abs().max(2.0);
            svg.push_str(&format!(
                "<rect x=\"{x:.1}\" y=\"{top:.1}\" width=\"{bar_w:.1}\" height=\"{h:.1}\" rx=\"4\" fill=\"{col}\" fill-opacity=\"0.9\"/>"
            ));
            let val_y = (top - 8.0).max(14.0);
            svg.push_str(&format!(
                "<text x=\"{cx:.1}\" y=\"{val_y:.1}\" fill=\"#F2F3F5\" font-size=\"13\" font-weight=\"600\" text-anchor=\"middle\">{}</text>",
                escape_xml(&format_chart_num(*val, unit))
            ));
            if !lbl.is_empty() {
                svg.push_str(&format!(
                    "<text x=\"{cx:.1}\" y=\"{:.1}\" fill=\"#9CA3AF\" font-size=\"12\" text-anchor=\"middle\">{}</text>",
                    vh - 14.0,
                    escape_xml(lbl)
                ));
            }
        }
    } else {
        let coords: Vec<(f64, f64)> = pts
            .iter()
            .enumerate()
            .map(|(i, (_, val))| {
                let x = pad_l + pw * (i as f64 / (n - 1) as f64);
                (x, y_of(*val))
            })
            .collect();
        let line_pts = coords
            .iter()
            .map(|(x, y)| format!("{x:.1},{y:.1}"))
            .collect::<Vec<_>>()
            .join(" ");
        let base_y = pad_t + ph;
        let area_pts = format!(
            "{:.1},{base_y:.1} {line_pts} {:.1},{base_y:.1}",
            coords[0].0,
            coords[coords.len() - 1].0
        );
        svg.push_str(&format!(
            "<polygon points=\"{area_pts}\" fill=\"{col}\" fill-opacity=\"0.14\"/>"
        ));
        svg.push_str(&format!(
            "<polyline points=\"{line_pts}\" fill=\"none\" stroke=\"{col}\" stroke-width=\"3\" stroke-linejoin=\"round\" stroke-linecap=\"round\"/>"
        ));
        let max_idx = pts
            .iter()
            .enumerate()
            .max_by(|a, b| a.1 .1.partial_cmp(&b.1 .1).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(i, _)| i)
            .unwrap_or(0);
        for (i, ((x, y), (lbl, val))) in coords.iter().zip(pts.iter()).enumerate() {
            svg.push_str(&format!(
                "<circle cx=\"{x:.1}\" cy=\"{y:.1}\" r=\"4\" fill=\"{col}\"/>"
            ));
            let show_val = n <= 7 || i == 0 || i == n - 1 || i == max_idx;
            if show_val {
                svg.push_str(&format!(
                    "<text x=\"{x:.1}\" y=\"{:.1}\" fill=\"#F2F3F5\" font-size=\"12\" text-anchor=\"middle\">{}</text>",
                    (y - 10.0).max(14.0),
                    escape_xml(&format_chart_num(*val, unit))
                ));
            }
            let show_lbl = n <= 8 || i == 0 || i == n - 1 || i % ((n / 4).max(1)) == 0;
            if show_lbl && !lbl.is_empty() {
                svg.push_str(&format!(
                    "<text x=\"{x:.1}\" y=\"{:.1}\" fill=\"#9CA3AF\" font-size=\"12\" text-anchor=\"middle\">{}</text>",
                    vh - 14.0,
                    escape_xml(lbl)
                ));
            }
        }
    }
    svg.push_str("</svg>");
    sanitize_svg(&svg)
}

/// Compile high-level semantic card blocks from LLM `ui_show` args into validated A2UI v1.0 JSON.
pub fn build_dynamic_surface(args: &Value) -> Result<Value, String> {
    let kind = sanitize_card_kind(args.get("kind").and_then(Value::as_str));
    let requested_layout = args
        .get("layout")
        .and_then(Value::as_str)
        .unwrap_or("auto")
        .trim()
        .to_ascii_lowercase();
    let accent = sanitize_hex_color(args.get("accent").and_then(Value::as_str), "#3B82F6");
    let eyebrow = args.get("eyebrow").and_then(Value::as_str).unwrap_or("").trim();
    let hero = args.get("hero").and_then(Value::as_str).unwrap_or("").trim();
    let title = args.get("title").and_then(Value::as_str).unwrap_or("").trim();
    let subtitle = args.get("subtitle").and_then(Value::as_str).unwrap_or("").trim();
    let body = args.get("body").and_then(Value::as_str).unwrap_or("").trim();
    let ttl_secs = args
        .get("ttlSecs")
        .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f.round().max(0.0) as u64)))
        .unwrap_or(90)
        .clamp(10, 180);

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
    let chart_svg = args
        .get("chart")
        .and_then(|c| build_chart_svg(c, &accent));

    let mut components = Vec::new();
    let mut media_children: Vec<String> = Vec::new();
    let mut content_children: Vec<String> = Vec::new();
    let want_backdrop = requested_layout == "backdrop";

    if let Some(src) = image_url.filter(|_| !want_backdrop) {
        let alt = if !title.is_empty() { title } else { &kind };
        components.push(comp_image("image", src, alt));
        media_children.push("image".into());
    }
    if let Some(ref svg) = safe_svg {
        components.push(comp_svg("svg", svg));
        media_children.push("svg".into());
    }

    if !eyebrow.is_empty() {
        components.push(comp_text("eyebrow", eyebrow, "caption", Some("#9CA3AF")));
        content_children.push("eyebrow".into());
    }
    if !hero.is_empty() {
        components.push(comp_text("hero", hero, "hero", Some("#FFFFFF")));
        content_children.push("hero".into());
    }
    if !title.is_empty() {
        components.push(comp_text("title", title, "h1", Some("#FFFFFF")));
        content_children.push("title".into());
    }
    if !subtitle.is_empty() {
        components.push(comp_text("subtitle", subtitle, "h2", Some("#D1D5DB")));
        content_children.push("subtitle".into());
    }
    if !body.is_empty() {
        components.push(comp_text("body", body, "body", Some("#E5E5EA")));
        content_children.push("body".into());
    }
    if let Some(ref csvg) = chart_svg {
        components.push(comp_svg("chart", csvg));
        content_children.push("chart".into());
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
            content_children.push("metrics_row".into());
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
            content_children.push(id);
            progress_count += 1;
        }
    }

    let mut item_ids = Vec::new();
    if let Some(items) = args.get("items").and_then(Value::as_array) {
        let had_header = !content_children.is_empty();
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
                content_children.push("div_items".into());
            }
            content_children.extend(item_ids.clone());
        }
    }

    if hero.is_empty()
        && title.is_empty()
        && body.is_empty()
        && image_url.is_none()
        && safe_svg.is_none()
        && chart_svg.is_none()
        && metric_ids.is_empty()
        && item_ids.is_empty()
        && progress_count == 0
    {
        return Err(
            "ui_show requires at least one of title, hero, body, imageUrl, svg, chart, metrics, items, or progress"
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
            content_children.push("badges_row".into());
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
            content_children.push("actions_row".into());
        }
    }

    let use_backdrop = want_backdrop && !content_children.is_empty();
    let backdrop_url = if use_backdrop { image_url } else { None };
    if want_backdrop && !use_backdrop {
        if let Some(src) = image_url {
            let alt = if !title.is_empty() { title } else { &kind };
            components.push(comp_image("image", src, alt));
            media_children.push("image".into());
        }
    }

    let has_visual = !media_children.is_empty();
    let has_rich_text = !body.is_empty()
        || chart_svg.is_some()
        || !metric_ids.is_empty()
        || !item_ids.is_empty()
        || progress_count > 0;
    let use_statement = !use_backdrop
        && requested_layout == "statement"
        && media_children.is_empty()
        && chart_svg.is_none()
        && metric_ids.is_empty()
        && item_ids.is_empty()
        && progress_count == 0;
    let use_split = !use_backdrop
        && !use_statement
        && has_visual
        && !content_children.is_empty()
        && ((requested_layout == "split") || (requested_layout == "auto" && has_rich_text));

    let effective_layout = if use_backdrop {
        let align = if has_rich_text { None } else { Some("center") };
        let root_refs: Vec<&str> = content_children.iter().map(String::as_str).collect();
        components.push(comp_column_aligned("root", root_refs, "md", align));
        "backdrop"
    } else if use_split {
        let media_refs: Vec<&str> = media_children.iter().map(String::as_str).collect();
        let content_refs: Vec<&str> = content_children.iter().map(String::as_str).collect();
        components.push(comp_column_aligned("media_col", media_refs, "sm", Some("center")));
        components.push(comp_column("content_col", content_refs, "md"));
        components.push(comp_row("root", vec!["media_col", "content_col"], "lg", false));
        "split"
    } else if use_statement {
        let root_refs: Vec<&str> = content_children.iter().map(String::as_str).collect();
        components.push(comp_column_aligned("root", root_refs, "md", Some("center")));
        "statement"
    } else {
        let mut root_children = media_children;
        root_children.extend(content_children);
        let align = args
            .get("align")
            .and_then(Value::as_str)
            .map(str::trim)
            .and_then(|s| match s {
                "center" => Some("center"),
                "end" => Some("end"),
                _ => None,
            });
        let root_refs: Vec<&str> = root_children.iter().map(String::as_str).collect();
        components.push(comp_column_aligned("root", root_refs, "md", align));
        if has_rich_text || requested_layout == "board" {
            "board"
        } else {
            "focus"
        }
    };

    let mut env = json!({
        "type": "show_card",
        "kind": kind,
        "layout": effective_layout,
        "sticky": false,
        "ttlSecs": ttl_secs,
        "a2ui": a2ui_surface(&accent, "root", components)
    });
    if let Some(src) = backdrop_url {
        env["backdropUrl"] = json!(src);
    }
    if let Some(cid) = args
        .get("cardId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        env["cardId"] = json!(cid);
    }
    Ok(env)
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
            "sunrise": day.get("sunrise").cloned().unwrap_or(Value::Null),
            "sunset": day.get("sunset").cloned().unwrap_or(Value::Null),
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
        "ttlSecs": 45,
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
        components.push(comp_row_aligned("actions", vec!["btn_snooze", "btn_dismiss"], "md", true, Some("center")));
    } else {
        components.push(comp_button(
            "btn_cancel",
            "Cancel",
            "danger",
            "timer",
            json!({ "action": "cancel", "query": rec.id }),
        ));
        components.push(comp_row_aligned("actions", vec!["btn_cancel"], "md", true, Some("center")));
    }
    root_children.push("actions");
    components.push(comp_column_aligned("root", root_children, "md", Some("center")));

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandbyCue {
    pub label: String,
    pub accent: String,
}

#[derive(Debug, Clone, Default)]
pub struct StandbyOptions<'a> {
    pub mode: &'a str,
    pub cue: Option<StandbyCue>,
    pub backdrop_url: Option<&'a str>,
    pub caption: Option<&'a str>,
    pub subcaption: Option<&'a str>,
}

pub fn build_standby_surface(
    unix_secs: i64,
    tz_offset_secs: i64,
    weather: Option<&Value>,
) -> Value {
    build_standby_surface_for_persona(unix_secs, tz_offset_secs, weather, None, None)
}

pub fn build_standby_surface_for_persona(
    unix_secs: i64,
    tz_offset_secs: i64,
    weather: Option<&Value>,
    persona: Option<&mayphus::persona::PersonaSpec>,
    active: Option<&mayphus::persona::ActivePersona>,
) -> Value {
    build_standby_surface_with_options(
        unix_secs,
        tz_offset_secs,
        weather,
        persona,
        active,
        &StandbyOptions::default(),
    )
}

pub fn build_standby_surface_with_options(
    unix_secs: i64,
    tz_offset_secs: i64,
    weather: Option<&Value>,
    persona: Option<&mayphus::persona::PersonaSpec>,
    active: Option<&mayphus::persona::ActivePersona>,
    options: &StandbyOptions<'_>,
) -> Value {
    const DOW: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MON: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (_year, m, d, hour, min, dow_idx) =
        mayphus::config::civil_date_time(unix_secs, tz_offset_secs);
    let dow = DOW[dow_idx.min(6)];
    let mon = MON[(m.saturating_sub(1) as usize).min(11)];
    let clock = format!("{hour:02}:{min:02}");
    let date_label = format!("{dow}, {mon} {d}");

    let themed = persona.filter(|p| p.id != mayphus::persona::DEFAULT_PERSONA_ID);
    let accent = themed
        .map(|p| sanitize_hex_color(Some(&p.accent), "#34D399"))
        .unwrap_or_else(|| "#34D399".to_string());

    let eyebrow = if let Some(p) = themed {
        p.standby_eyebrow
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| p.name.to_ascii_uppercase())
    } else {
        weather
            .and_then(|w| w.get("location").and_then(Value::as_str))
            .and_then(|loc| loc.split(',').next())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_uppercase())
            .unwrap_or_else(|| "MAYPHUS".into())
    };

    let weather_line = weather.and_then(|w| {
        let temp = w.get("temperature_c").and_then(Value::as_f64);
        let cond = w
            .get("condition")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        match (temp, cond) {
            (Some(t), Some(c)) => Some(format!("{}°C · {c}", t.round() as i64)),
            (Some(t), None) => Some(format!("{}°C", t.round() as i64)),
            (None, Some(c)) => Some(c.to_string()),
            (None, None) => None,
        }
    });

    let mut components = Vec::new();
    let mut root_children: Vec<String> = Vec::new();

    if let Some(p) = themed {
        if let Some(art_id) = p.standby_art.as_deref() {
            if let Some(uri) = super::art::persona_art_data_uri(art_id) {
                components.push(comp_image("art", uri, &p.name));
                root_children.push("art".into());
            }
        }
    }

    components.push(comp_text("eyebrow", &eyebrow, "caption", Some(&accent)));
    components.push(comp_text("clock", &clock, "hero", Some("#FFFFFF")));
    components.push(comp_text("date", &date_label, "h2", Some("#D1D5DB")));
    root_children.extend(["eyebrow".into(), "clock".into(), "date".into()]);

    if let Some(p) = themed {
        let params = match active {
            Some(a) => mayphus::persona::effective_params(p, a),
            None => p.default_params.clone(),
        };
        if !params.is_empty() {
            let mut badge_ids = Vec::new();
            for (i, (k, v)) in params.iter().take(4).enumerate() {
                let label = if v.chars().all(|c| c.is_ascii_digit()) {
                    format!("{} {v}%", k.to_ascii_uppercase())
                } else {
                    v.clone()
                };
                let id = format!("pb{i}");
                components.push(comp_badge(&id, &label, &accent));
                badge_ids.push(id);
            }
            if !badge_ids.is_empty() {
                let refs: Vec<&str> = badge_ids.iter().map(String::as_str).collect();
                components.push(comp_row_aligned("persona_badges", refs, "sm", true, Some("center")));
                root_children.push("persona_badges".into());
            }
        }
    }

    if let Some(ref cue) = options.cue {
        let cue_accent = sanitize_hex_color(Some(&cue.accent), &accent);
        components.push(comp_badge("cue", &cue.label, &cue_accent));
        root_children.push("cue".into());
    }

    if let Some(ref line) = weather_line {
        components.push(comp_text("weather", line, "body", Some("#9CA3AF")));
        root_children.push("weather".into());
    }
    let root_refs: Vec<&str> = root_children.iter().map(String::as_str).collect();
    components.push(comp_column_aligned("root", root_refs, "sm", Some("center")));

    let mode = match options.mode.trim() {
        "atmosphere" => "atmosphere",
        "gallery" => "gallery",
        _ => "clock",
    };
    let mut standby_meta = json!({
        "mode": mode,
        "accent": accent,
        "presence": true,
        "clock": clock,
        "date": date_label,
    });
    if let Some(obj) = standby_meta.as_object_mut() {
        if let Some(cap) = options.caption.map(str::trim).filter(|s| !s.is_empty()) {
            obj.insert("caption".into(), json!(cap));
        }
        if let Some(sub) = options.subcaption.map(str::trim).filter(|s| !s.is_empty()) {
            obj.insert("subcaption".into(), json!(sub));
        }
        if let Some(ref cue) = options.cue {
            obj.insert(
                "cue".into(),
                json!({
                    "label": cue.label,
                    "accent": sanitize_hex_color(Some(&cue.accent), &accent),
                }),
            );
        }
    }

    let mut env = json!({
        "type": "show_card",
        "kind": "standby",
        "sticky": true,
        "ttlSecs": 0,
        "standby": standby_meta,
        "a2ui": a2ui_surface(&accent, "root", components)
    });
    if let Some(url) = options.backdrop_url.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(obj) = env.as_object_mut() {
            obj.insert("backdropUrl".into(), json!(url));
        }
    }
    env
}

fn turn_arrow(instruction: &str) -> &'static str {
    let low = instruction.to_ascii_lowercase();
    if low.contains("u-turn") {
        "↺"
    } else if low.contains("left") {
        "↰"
    } else if low.contains("right") {
        "↱"
    } else if low.contains("arrive") {
        "◎"
    } else {
        "↑"
    }
}

fn format_nav_eta(mins: u64) -> String {
    if mins >= 60 {
        let h = mins / 60;
        let m = mins % 60;
        if m == 0 {
            format!("{h}h")
        } else {
            format!("{h}h {m}m")
        }
    } else {
        format!("{mins} min")
    }
}

fn build_nav_surface_parts(title: &str, body: &str, items: &[String], active: bool) -> Value {
    let accent = "#34D399";
    let mut components = vec![comp_text("title", title, "hero", Some("#FFFFFF"))];
    let mut root_children = vec!["title".to_string()];
    if !body.trim().is_empty() {
        components.push(comp_text("body", body, "h2", Some("#D1D5DB")));
        root_children.push("body".to_string());
    }
    for (i, line) in items.iter().take(6).enumerate() {
        let id = format!("it{i}");
        components.push(comp_text(&id, line, "body", Some("#9CA3AF")));
        root_children.push(id);
    }
    if active {
        components.push(comp_button(
            "btn_stop",
            "Stop",
            "danger",
            "navigate",
            json!({ "action": "stop" }),
        ));
        components.push(comp_row("actions", vec!["btn_stop"], "md", false));
        root_children.push("actions".to_string());
    }
    let root_refs: Vec<&str> = root_children.iter().map(String::as_str).collect();
    components.push(comp_column("root", root_refs, "md"));

    json!({
        "type": "show_card",
        "kind": "nav",
        "sticky": active,
        "ttlSecs": if active { 0 } else { 10 },
        "a2ui": a2ui_surface(accent, "root", components)
    })
}

/// Build an A2UI v1.0 navigation card from a `navigate` skill tool result.
pub fn build_nav_surface(res: &Value) -> Option<Value> {
    let data = res.get("result").unwrap_or(res);
    let dest = data
        .get("destination")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let eta = data.get("eta_min").and_then(Value::as_u64);
    let active = data.get("active").and_then(Value::as_bool).unwrap_or(true);
    let first_step = data
        .get("next_steps")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .unwrap_or("");
    let arrow = turn_arrow(first_step);
    let step_dist = data.get("step_distance_m").and_then(Value::as_u64);
    let title = if let Some(d) = step_dist {
        if d >= 1000 {
            format!("{arrow}  {:.1} km", d as f64 / 1000.0)
        } else {
            format!("{arrow}  {d} m")
        }
    } else if let Some(m) = eta {
        format!("{arrow}  {dest} · {}", format_nav_eta(m))
    } else {
        dest.to_string()
    };
    let body = if !first_step.is_empty() && step_dist.is_some() {
        first_step.to_string()
    } else {
        data.get("summary")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let mut items = Vec::new();
    if step_dist.is_some() {
        if let Some(m) = eta {
            let rem = data
                .get("remaining_km")
                .and_then(Value::as_f64)
                .map(|k| format!("{k:.1} km · "))
                .unwrap_or_default();
            items.push(format!("{rem}~{} to {dest}", format_nav_eta(m)));
        }
    } else if let Some(steps) = data.get("next_steps").and_then(Value::as_array) {
        for s in steps.iter().take(2) {
            if let Some(txt) = s.as_str() {
                if !txt.trim().is_empty() {
                    items.push(txt.to_string());
                }
            }
        }
    }
    if let Some(w) = data.get("weather") {
        if let (Some(cond), Some(t)) = (
            w.get("condition").and_then(Value::as_str),
            w.get("temperature_c").and_then(Value::as_f64),
        ) {
            items.push(format!("Destination: {cond} {t:.0}°C"));
        }
    }
    Some(build_nav_surface_parts(&title, &body, &items, active))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_standby_surface_with_clock_date_and_weather() {
        // 2026-12-25 15:48:00 UTC -> 2026-12-25 23:48 UTC+8 (Fri, Dec 25)
        let weather = json!({
            "location": "Hangzhou, China",
            "temperature_c": 3.4,
            "condition": "Overcast"
        });
        let card = build_standby_surface(1_798_213_680, 28_800, Some(&weather));
        assert_eq!(card["type"], "show_card");
        assert_eq!(card["kind"], "standby");
        assert_eq!(card["sticky"], true);
        assert_eq!(card["a2ui"]["version"], "1.0");
        let comps = a2ui_components(&card).expect("components");
        assert!(comps.iter().any(|c| c["id"] == "eyebrow" && c["text"] == "HANGZHOU"));
        assert!(comps.iter().any(|c| c["id"] == "clock" && c["text"] == "23:48"));
        assert!(comps.iter().any(|c| c["id"] == "date" && c["text"] == "Fri, Dec 25"));
        assert!(comps.iter().any(|c| c["id"] == "weather" && c["text"] == "3°C · Overcast"));

        let no_w = build_standby_surface(1_798_213_680, 28_800, None);
        let comps_nw = a2ui_components(&no_w).expect("components");
        assert!(comps_nw.iter().any(|c| c["id"] == "eyebrow" && c["text"] == "MAYPHUS"));
        assert!(!comps_nw.iter().any(|c| c["id"] == "weather"));
    }

    #[test]
    fn builds_themed_persona_standby_surfaces_with_art_and_badges() {
        let cat = mayphus::persona::builtin_personas();
        let hal = mayphus::persona::resolve_persona(&cat, "hal9000").unwrap();
        let hal_card = build_standby_surface_for_persona(1_798_213_680, 28_800, None, Some(hal), None);
        assert_eq!(hal_card["a2ui"]["createSurface"]["dataModel"]["accent"], "#EF4444");
        let hal_comps = a2ui_components(&hal_card).unwrap();
        assert!(hal_comps.iter().any(|c| c["component"] == "Image" && c["url"].as_str().unwrap().starts_with("data:image/png;base64,")));
        assert!(hal_comps.iter().any(|c| c["id"] == "eyebrow" && c["text"] == "HAL 9000"));
        assert!(hal_comps.iter().any(|c| c["id"] == "root" && c["align"] == "center"));

        for (id, expected_eyebrow) in [
            ("baymax", "BAYMAX"),
            ("her", "SAMANTHA"),
            ("glados", "APERTURE // GLaDOS"),
            ("moss", "550W // MOSS"),
            ("jarvis", "J.A.R.V.I.S."),
        ] {
            let p = mayphus::persona::resolve_persona(&cat, id).unwrap();
            let card = build_standby_surface_for_persona(1_798_213_680, 28_800, None, Some(p), None);
            let comps = a2ui_components(&card).unwrap();
            assert!(
                comps.iter().any(|c| c["component"] == "Image" && c["url"].as_str().unwrap().starts_with("data:image/png;base64,")),
                "{id}: expected Image"
            );
            assert!(
                comps.iter().any(|c| c["id"] == "eyebrow" && c["text"] == expected_eyebrow),
                "{id}: expected eyebrow {expected_eyebrow}"
            );
            assert!(
                comps.iter().any(|c| c["id"] == "root" && c["align"] == "center"),
                "{id}: expected centered root"
            );
        }

        let tars = mayphus::persona::resolve_persona(&cat, "tars").unwrap();
        let t_active = mayphus::persona::ActivePersona {
            id: "tars".into(),
            params: [("humor".into(), "40".into())].into_iter().collect(),
            updated_at_ms: 100,
        };
        let t_card = build_standby_surface_for_persona(1_798_213_680, 28_800, None, Some(tars), Some(&t_active));
        let t_comps = a2ui_components(&t_card).unwrap();
        assert!(t_comps.iter().any(|c| c["component"] == "Image"));
        assert!(t_comps.iter().any(|c| c["component"] == "Badge" && c["text"] == "HUMOR 40%"));
        assert!(t_comps.iter().any(|c| c["component"] == "Badge" && c["text"] == "HONESTY 90%"));
        assert!(t_comps.iter().any(|c| c["id"] == "persona_badges" && c["align"] == "center"));

        let shaniu = mayphus::persona::resolve_persona(&cat, "shaniu").unwrap();
        let s_card = build_standby_surface_for_persona(1_798_213_680, 28_800, None, Some(shaniu), None);
        let s_comps = a2ui_components(&s_card).unwrap();
        assert!(!s_comps.iter().any(|c| c["component"] == "Image"));
        assert!(s_comps.iter().any(|c| c["component"] == "Badge" && c["text"] == "Human"));
        assert!(s_comps.iter().any(|c| c["component"] == "Badge" && c["text"] == "Sweet"));
    }

    #[test]
    fn sets_center_align_only_on_centered_surfaces() {
        let pic = build_picture_surface("Cat", "Feline", None, "Cat", "#F59E0B", 30, None);
        let pic_root = a2ui_components(&pic).unwrap().iter().find(|c| c["id"] == "root").unwrap();
        assert_eq!(pic_root["align"], "center");

        let rec = TimerRecord {
            id: "t1".into(),
            kind: "timer".into(),
            label: "Tea".into(),
            fire_at_ms: 1_700_000_600_000,
            duration_ms: 600_000,
            status: "active".into(),
            node_id: "pb62".into(),
            created_at_ms: 1_700_000_000_000,
            updated_at_ms: 1_700_000_000_000,
        };
        let timer = build_timer_surface(&rec, 1_700_000_000_000, 28_800, false);
        let t_comps = a2ui_components(&timer).unwrap();
        assert_eq!(t_comps.iter().find(|c| c["id"] == "root").unwrap()["align"], "center");
        assert_eq!(t_comps.iter().find(|c| c["id"] == "actions").unwrap()["align"], "center");

        let notice = build_notice_surface("notice", "INFO", "Hi", "Ready", "#3B82F6", 10);
        let n_root = a2ui_components(&notice).unwrap().iter().find(|c| c["id"] == "root").unwrap();
        assert!(n_root.get("align").is_none());

        let dyn_center = build_dynamic_surface(&json!({ "title": "Centered", "align": "center" })).unwrap();
        let dc_root = a2ui_components(&dyn_center).unwrap().iter().find(|c| c["id"] == "root").unwrap();
        assert_eq!(dc_root["align"], "center");
    }

    #[test]
    fn builds_nav_surface_and_stop_action() {
        let wrapped = json!({
            "ok": true,
            "result": {
                "destination": "West Lake",
                "eta_min": 18,
                "summary": "7.4 km · ~18 min · 6 lights",
                "next_steps": ["Head south on Moganshan Rd", "Turn right after gas station"],
                "weather": { "condition": "Overcast", "temperature_c": 3.0 }
            }
        });
        let card = build_nav_surface(&wrapped).expect("nav card");
        assert_eq!(card["type"], "show_card");
        assert_eq!(card["kind"], "nav");
        assert_eq!(card["sticky"], true);
        assert_eq!(card["a2ui"]["version"], "1.0");
        let comps = a2ui_components(&card).unwrap();
        assert!(comps.iter().any(|c| c["id"] == "title" && c["component"] == "Text" && c["text"] == "↑  West Lake · 18 min"));
        assert!(comps.iter().any(|c| c["id"] == "it2"));
        assert!(comps.iter().any(|c| c["component"] == "Button"
            && c["action"]["name"] == "navigate"
            && c["action"]["context"]["action"] == "stop"));
        assert_eq!(turn_arrow("Turn right onto Lakeside Rd"), "↱");
        assert_eq!(turn_arrow("Turn left ahead"), "↰");
        assert_eq!(turn_arrow("Make a U-turn"), "↺");

        let idle = build_nav_surface_parts("Station", "Summary", &[], false);
        assert_eq!(idle["sticky"], false);
        assert!(!a2ui_components(&idle)
            .unwrap()
            .iter()
            .any(|c| c["component"] == "Button" && c["action"]["name"] == "navigate"));

        assert!(build_nav_surface(&json!({ "ok": true, "active": false })).is_none());
    }

    #[test]
    fn standby_omits_theme_and_sun_fields() {
        let wx = json!({
            "today": {
                "sunrise": "2026-12-27T06:54",
                "sunset": "2026-12-27T17:04"
            }
        });
        let sb = build_standby_surface(1_798_333_200, 28_800, Some(&wx));
        assert!(sb.get("theme").is_none());
        assert!(sb.get("sun").is_none());
    }

    #[test]
    fn builds_chart_svg_and_adaptive_split_and_board_layouts() {
        let bar = json!({
            "type": "bar",
            "unit": "W",
            "points": [
                { "label": "ESP32", "value": 0.5 },
                { "label": "Dot & <Mi>", "value": 2.0 },
                { "label": "Pi 4", "value": 6.0 }
            ]
        });
        let bar_svg = build_chart_svg(&bar, "#34D399").expect("bar svg");
        assert!(bar_svg.contains("<rect"));
        assert!(bar_svg.contains("Dot &amp; &lt;Mi&gt;"));
        assert!(bar_svg.contains("6W"));

        let line = json!({
            "type": "line",
            "unit": "°C",
            "points": [
                { "label": "00:00", "value": 5.0 },
                { "label": "12:00", "value": 5.0 }
            ]
        });
        let line_svg = build_chart_svg(&line, "#60A5FA").expect("flat line svg");
        assert!(line_svg.contains("<polyline"));
        assert!(line_svg.contains("<polygon"));

        let split_card = build_dynamic_surface(&json!({
            "title": "Saturn",
            "imageUrl": "https://example.com/saturn.jpg",
            "metrics": [{ "value": "9.5h", "label": "Day" }]
        }))
        .expect("split card");
        assert_eq!(split_card["layout"], "split");
        let comps = a2ui_components(&split_card).expect("components");
        let root = comps.iter().find(|c| c["id"] == "root").expect("root");
        assert_eq!(root["component"], "Row");
        assert_eq!(root["children"], json!(["media_col", "content_col"]));

        let board_card = build_dynamic_surface(&json!({
            "title": "Power Draw",
            "chart": bar,
            "metrics": [{ "value": "11.5W", "label": "Total" }]
        }))
        .expect("board card");
        assert_eq!(board_card["layout"], "board");
        assert!(a2ui_components(&board_card)
            .unwrap()
            .iter()
            .any(|c| c["id"] == "chart" && c["component"] == "Svg"));

        let stmt = build_dynamic_surface(&json!({
            "layout": "statement",
            "cardId": "stmt-42",
            "eyebrow": "Memory",
            "title": "Review right before you forget.",
            "subtitle": "Ebbinghaus forgetting curve"
        }))
        .expect("statement card");
        assert_eq!(stmt["layout"], "statement");
        assert_eq!(stmt["cardId"], "stmt-42");
        assert_eq!(stmt["ttlSecs"], 90);
        let stmt_root = a2ui_components(&stmt)
            .unwrap()
            .iter()
            .find(|c| c["id"] == "root")
            .expect("stmt root");
        assert_eq!(stmt_root["align"], "center");
    }

    #[test]
    fn backdrop_layout_attaches_backdrop_url_and_keeps_layout_on_preview() {
        let preview = build_dynamic_surface(&json!({
            "layout": "backdrop",
            "cardId": "bd-1",
            "title": "Gentle Shows",
            "items": [{ "title": "Sarah and Duck" }, { "title": "Bluey" }]
        }))
        .expect("backdrop preview");
        assert_eq!(preview["layout"], "backdrop");
        assert!(preview.get("backdropUrl").is_none());

        let full = build_dynamic_surface(&json!({
            "layout": "backdrop",
            "cardId": "bd-1",
            "title": "Gentle Shows",
            "items": [{ "title": "Sarah and Duck" }, { "title": "Bluey" }],
            "imageUrl": "https://example.com/shows.jpg"
        }))
        .expect("backdrop full");
        assert_eq!(full["layout"], "backdrop");
        assert_eq!(full["backdropUrl"], "https://example.com/shows.jpg");
        assert!(a2ui_components(&full)
            .unwrap()
            .iter()
            .all(|c| c["component"] != "Image"));
    }

    #[test]
    fn builds_now_playing_backdrop_only_for_audio() {
        let video = json!({
            "ok": true,
            "output": {
                "ok": true,
                "mediaKind": "video",
                "title": "Big Buck Bunny",
                "playing": "/mnt/media/Videos/Big Buck Bunny.mp4"
            }
        });
        assert!(build_now_playing_surface(&video).is_none());

        let audio = json!({
            "ok": true,
            "output": {
                "ok": true,
                "mediaKind": "audio",
                "title": "Twinkle Twinkle Little Star",
                "playing": "/mnt/media/Music/Twinkle Twinkle Little Star/Twinkle Twinkle Little Star.mp3"
            }
        });
        let card = build_now_playing_surface(&audio).expect("audio now playing card");
        assert_eq!(card["kind"], "music");
        assert_eq!(card["layout"], "backdrop");
        assert_eq!(card["sticky"], true);
        assert_eq!(card["ttlSecs"], 0);
        assert!(card["backdropUrl"]
            .as_str()
            .unwrap_or("")
            .starts_with("data:image/svg+xml;base64,"));
        assert!(a2ui_components(&card)
            .unwrap()
            .iter()
            .all(|c| c["component"] != "Image"));
    }
}

