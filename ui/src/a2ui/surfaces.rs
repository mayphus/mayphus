use super::*;
use mayphus_skills::timers::{format_local_hhmm, format_remaining};
use mayphus::types::TimerRecord;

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

/// Compile high-level semantic card blocks from LLM `ui_show` args into validated A2UI v1.0 JSON.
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

    if let Some(ref line) = weather_line {
        components.push(comp_text("weather", line, "body", Some("#9CA3AF")));
        root_children.push("weather".into());
    }
    let root_refs: Vec<&str> = root_children.iter().map(String::as_str).collect();
    components.push(comp_column_aligned("root", root_refs, "sm", Some("center")));

    json!({
        "type": "show_card",
        "kind": "standby",
        "sticky": true,
        "ttlSecs": 0,
        "a2ui": a2ui_surface(&accent, "root", components)
    })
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
        assert!(s_comps.iter().any(|c| c["component"] == "Badge" && c["text"] == "真人模式"));
        assert!(s_comps.iter().any(|c| c["component"] == "Badge" && c["text"] == "乖"));
    }

    #[test]
    fn sets_center_align_only_on_centered_surfaces() {
        let pic = build_picture_surface("Cat", "猫", None, "Cat", "#F59E0B", 30, None);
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
}

