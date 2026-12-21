use serde_json::{json, Value};

pub async fn ha_get_states(
    client: &reqwest::Client,
    ha_url: &str,
    ha_token: &str,
    filter: Option<&str>,
) -> Result<Value, String> {
    if ha_url.is_empty() || ha_token.is_empty() {
        return Err("Home Assistant is not configured (set MAYPHUS_HA_URL and MAYPHUS_HA_TOKEN)".into());
    }
    let res = client
        .get(format!("{ha_url}/api/states"))
        .bearer_auth(ha_token)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("HA HTTP {}", res.status()));
    }
    let all: Vec<Value> = res.json().await.map_err(|e| e.to_string())?;
    let needle = filter.unwrap_or("").trim().to_lowercase();
    let items: Vec<Value> = all
        .into_iter()
        .filter(|s| {
            if needle.is_empty() {
                return true;
            }
            let eid = s.get("entity_id").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
            let name = s
                .pointer("/attributes/friendly_name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_lowercase();
            eid.contains(&needle) || name.contains(&needle)
        })
        .take(40)
        .map(|s| {
            let mut obj = json!({
                "entity_id": s.get("entity_id"),
                "state": s.get("state"),
                "name": s.pointer("/attributes/friendly_name"),
            });
            if let Some(attrs) = s.get("attributes").and_then(|v| v.as_object()) {
                for key in ["next_rising", "next_setting", "temperature", "humidity", "brightness"] {
                    if let Some(val) = attrs.get(key) {
                        obj[key] = val.clone();
                    }
                }
            }
            obj
        })
        .collect();
    Ok(json!({ "ok": true, "states": items }))
}

pub async fn ha_call_service(
    client: &reqwest::Client,
    ha_url: &str,
    ha_token: &str,
    domain: &str,
    service: &str,
    entity_id: Option<&str>,
    data: Option<&Value>,
) -> Result<Value, String> {
    if ha_url.is_empty() || ha_token.is_empty() {
        return Err("Home Assistant is not configured (set MAYPHUS_HA_URL and MAYPHUS_HA_TOKEN)".into());
    }
    let is_valid_ident = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !is_valid_ident(domain) || !is_valid_ident(service) {
        return Err(format!("invalid Home Assistant domain/service: {domain}.{service}"));
    }
    let mut body = serde_json::Map::new();
    if let Some(Value::Object(extra)) = data {
        for (k, v) in extra {
            body.insert(k.clone(), v.clone());
        }
    }
    if let Some(eid) = entity_id {
        if !eid.trim().is_empty() {
            body.insert("entity_id".into(), json!(eid.trim()));
        }
    }
    let res = client
        .post(format!("{ha_url}/api/services/{domain}/{service}"))
        .bearer_auth(ha_token)
        .json(&Value::Object(body))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("HA service HTTP {}", res.status()));
    }
    Ok(json!({ "ok": true, "domain": domain, "service": service }))
}

fn weather_code_label(code: i64) -> &'static str {
    match code {
        0 => "Clear",
        1 => "Mainly clear",
        2 => "Partly cloudy",
        3 => "Overcast",
        45 | 48 => "Fog",
        51 | 53 | 55 => "Drizzle",
        56 | 57 => "Freezing drizzle",
        61 | 63 | 65 => "Rain",
        66 | 67 => "Freezing rain",
        71 | 73 | 75 | 77 => "Snow",
        80..=82 => "Rain showers",
        85 | 86 => "Snow showers",
        95 | 96 | 99 => "Thunderstorm",
        _ => "Unknown",
    }
}

pub async fn fetch_weather(client: &reqwest::Client, city: &str) -> Result<Value, String> {
    let q = city.trim();
    if q.is_empty() {
        return Err("city is required".into());
    }
    let geo_resp = client
        .get("https://geocoding-api.open-meteo.com/v1/search")
        .query(&[("name", q), ("count", "1"), ("language", "en"), ("format", "json")])
        .send()
        .await
        .map_err(|e| format!("weather geocode: {e}"))?;
    if !geo_resp.status().is_success() {
        return Err(format!("weather geocode HTTP {}", geo_resp.status()));
    }
    let geo: Value = geo_resp
        .json()
        .await
        .map_err(|e| format!("weather geocode json: {e}"))?;
    let Some(place) = geo.get("results").and_then(|v| v.as_array()).and_then(|a| a.first()) else {
        return Err(format!("city not found: {q}"));
    };
    let lat = place.get("latitude").and_then(|v| v.as_f64()).ok_or("missing latitude")?;
    let lon = place.get("longitude").and_then(|v| v.as_f64()).ok_or("missing longitude")?;
    let name = place.get("name").and_then(|v| v.as_str()).unwrap_or(q);
    let country = place.get("country").and_then(|v| v.as_str()).unwrap_or("");

    let forecast_resp = client
        .get("https://api.open-meteo.com/v1/forecast")
        .query(&[
            ("latitude", lat.to_string()),
            ("longitude", lon.to_string()),
            ("current", "temperature_2m,apparent_temperature,relative_humidity_2m,precipitation,weather_code,wind_speed_10m".to_string()),
            ("daily", "weather_code,temperature_2m_max,temperature_2m_min,sunrise,sunset,precipitation_probability_max".to_string()),
            ("timezone", "auto".to_string()),
            ("forecast_days", "2".to_string()),
        ])
        .send()
        .await
        .map_err(|e| format!("weather forecast: {e}"))?;
    if !forecast_resp.status().is_success() {
        return Err(format!("weather forecast HTTP {}", forecast_resp.status()));
    }
    let forecast: Value = forecast_resp
        .json()
        .await
        .map_err(|e| format!("weather forecast json: {e}"))?;

    let cur = forecast.get("current").cloned().unwrap_or_else(|| json!({}));
    let daily = forecast.get("daily").cloned().unwrap_or_else(|| json!({}));
    let code = cur.get("weather_code").and_then(|v| v.as_i64()).unwrap_or(-1);
    let daily_idx = |key: &str, i: usize| -> Option<Value> {
        daily.get(key).and_then(|v| v.as_array()).and_then(|a| a.get(i)).cloned()
    };

    Ok(json!({
        "ok": true,
        "location": if country.is_empty() { name.to_string() } else { format!("{name}, {country}") },
        "condition": weather_code_label(code),
        "temperature_c": cur.get("temperature_2m"),
        "feels_like_c": cur.get("apparent_temperature"),
        "humidity_pct": cur.get("relative_humidity_2m"),
        "wind_kmh": cur.get("wind_speed_10m"),
        "precipitation_mm": cur.get("precipitation"),
        "today": {
            "high_c": daily_idx("temperature_2m_max", 0),
            "low_c": daily_idx("temperature_2m_min", 0),
            "rain_prob_pct": daily_idx("precipitation_probability_max", 0),
            "sunrise": daily_idx("sunrise", 0),
            "sunset": daily_idx("sunset", 0),
        },
        "tomorrow": {
            "high_c": daily_idx("temperature_2m_max", 1),
            "low_c": daily_idx("temperature_2m_min", 1),
            "rain_prob_pct": daily_idx("precipitation_probability_max", 1),
            "sunrise": daily_idx("sunrise", 1),
            "sunset": daily_idx("sunset", 1),
        }
    }))
}

pub async fn tv_post(
    client: &reqwest::Client,
    tv_url: &str,
    auth_token: &str,
    path: &str,
    body: Value,
) -> Result<Value, String> {
    if tv_url.is_empty() {
        return Err("MAYPHUS_TV_URL is not configured".into());
    }
    let mut req = client.post(format!("{tv_url}{path}")).json(&body);
    let tok = auth_token.trim();
    if !tok.is_empty() {
        req = req.bearer_auth(tok);
    }
    let res = req.send().await.map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("TV HTTP {}", res.status()));
    }
    Ok(json!({ "ok": true }))
}
