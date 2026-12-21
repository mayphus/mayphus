use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

const WEATHER_TTL: Duration = Duration::from_secs(600);
const WEATHER_CACHE_MAX: usize = 64;
const GEOCODE_CACHE_MAX: usize = 128;
const HA_WS_CACHE_TTL: Duration = Duration::from_secs(300);
const HA_HTTP_CACHE_TTL: Duration = Duration::from_secs(15);

#[derive(Clone)]
struct CachedGeo {
    lat: f64,
    lon: f64,
    name: String,
    country: String,
}

struct HaUrlCache {
    entries: HashMap<String, Value>,
    ws_live: bool,
    updated_at: Instant,
}

static GEOCODE_CACHE: OnceLock<Mutex<HashMap<String, CachedGeo>>> = OnceLock::new();
static WEATHER_CACHE: OnceLock<Mutex<HashMap<String, (Instant, Value)>>> = OnceLock::new();
static HA_STATE_CACHE: OnceLock<RwLock<HashMap<String, HaUrlCache>>> = OnceLock::new();

fn geocode_cache() -> &'static Mutex<HashMap<String, CachedGeo>> {
    GEOCODE_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn weather_cache() -> &'static Mutex<HashMap<String, (Instant, Value)>> {
    WEATHER_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn ha_state_cache() -> &'static RwLock<HashMap<String, HaUrlCache>> {
    HA_STATE_CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

fn norm_url(url: &str) -> String {
    url.trim().trim_end_matches('/').to_string()
}

fn compact_ha_state(s: &Value) -> Option<(String, Value)> {
    let entity_id = s.get("entity_id").and_then(|v| v.as_str())?.trim();
    if entity_id.is_empty() {
        return None;
    }
    let mut obj = json!({
        "entity_id": entity_id,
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
    Some((entity_id.to_string(), obj))
}

fn filter_cached_ha_states(entries: &HashMap<String, Value>, filter: Option<&str>) -> Value {
    let needle = filter.unwrap_or("").trim().to_lowercase();
    let mut items: Vec<Value> = entries
        .values()
        .filter(|s| {
            if needle.is_empty() {
                return true;
            }
            let eid = s
                .get("entity_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_lowercase();
            let name = s
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_lowercase();
            eid.contains(&needle) || name.contains(&needle)
        })
        .cloned()
        .collect();
    items.sort_by(|a, b| {
        let ae = a.get("entity_id").and_then(|v| v.as_str()).unwrap_or("");
        let be = b.get("entity_id").and_then(|v| v.as_str()).unwrap_or("");
        ae.cmp(be)
    });
    items.truncate(40);
    json!({ "ok": true, "states": items })
}

pub fn seed_ha_state_cache(ha_url: &str, raw_states: &[Value], ws_live: bool) {
    let key = norm_url(ha_url);
    if key.is_empty() {
        return;
    }
    let mut entries = HashMap::with_capacity(raw_states.len());
    for s in raw_states {
        if let Some((eid, obj)) = compact_ha_state(s) {
            entries.insert(eid, obj);
        }
    }
    if let Ok(mut map) = ha_state_cache().write() {
        map.insert(
            key,
            HaUrlCache {
                entries,
                ws_live,
                updated_at: Instant::now(),
            },
        );
    }
}

pub fn update_ha_state_cache(ha_url: &str, entity_id: &str, new_state_obj: &Value) {
    let key = norm_url(ha_url);
    if key.is_empty() || entity_id.trim().is_empty() {
        return;
    }
    let Some((eid, obj)) = compact_ha_state(new_state_obj) else {
        return;
    };
    if let Ok(mut map) = ha_state_cache().write() {
        let slot = map.entry(key).or_insert_with(|| HaUrlCache {
            entries: HashMap::new(),
            ws_live: true,
            updated_at: Instant::now(),
        });
        slot.entries.insert(eid, obj);
        slot.ws_live = true;
        slot.updated_at = Instant::now();
    }
}

pub fn mark_ha_ws_disconnected(ha_url: &str) {
    let key = norm_url(ha_url);
    if key.is_empty() {
        return;
    }
    if let Ok(mut map) = ha_state_cache().write() {
        if let Some(slot) = map.get_mut(&key) {
            slot.ws_live = false;
        }
    }
}

pub fn invalidate_ha_state_cache(ha_url: &str) {
    let key = norm_url(ha_url);
    if key.is_empty() {
        return;
    }
    if let Ok(mut map) = ha_state_cache().write() {
        map.remove(&key);
    }
}

pub async fn ha_get_states(
    client: &reqwest::Client,
    ha_url: &str,
    ha_token: &str,
    filter: Option<&str>,
) -> Result<Value, String> {
    if ha_url.is_empty() || ha_token.is_empty() {
        return Err("Home Assistant is not configured (set MAYPHUS_HA_URL and MAYPHUS_HA_TOKEN)".into());
    }
    let key = norm_url(ha_url);
    let mut existing_ws_live = false;
    if let Ok(map) = ha_state_cache().read() {
        if let Some(cached) = map.get(&key) {
            existing_ws_live = cached.ws_live;
            let ttl = if cached.ws_live {
                HA_WS_CACHE_TTL
            } else {
                HA_HTTP_CACHE_TTL
            };
            if cached.updated_at.elapsed() < ttl && !cached.entries.is_empty() {
                return Ok(filter_cached_ha_states(&cached.entries, filter));
            }
        }
    }
    let res = client
        .get(format!("{key}/api/states"))
        .bearer_auth(ha_token)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("HA HTTP {}", res.status()));
    }
    let all: Vec<Value> = res.json().await.map_err(|e| e.to_string())?;
    seed_ha_state_cache(&key, &all, existing_ws_live);
    if let Ok(map) = ha_state_cache().read() {
        if let Some(cached) = map.get(&key) {
            return Ok(filter_cached_ha_states(&cached.entries, filter));
        }
    }
    let mut entries = HashMap::new();
    for s in &all {
        if let Some((eid, obj)) = compact_ha_state(s) {
            entries.insert(eid, obj);
        }
    }
    Ok(filter_cached_ha_states(&entries, filter))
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
    let key = norm_url(ha_url);
    let res = client
        .post(format!("{key}/api/services/{domain}/{service}"))
        .bearer_auth(ha_token)
        .json(&Value::Object(body))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("HA service HTTP {}", res.status()));
    }
    let ws_live = ha_state_cache()
        .read()
        .ok()
        .and_then(|m| m.get(&key).map(|c| c.ws_live))
        .unwrap_or(false);
    if !ws_live {
        invalidate_ha_state_cache(&key);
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

fn weather_cache_get(city_key: &str, ttl: Duration) -> Option<Value> {
    let map = weather_cache().lock().ok()?;
    let (ts, val) = map.get(city_key)?;
    if ts.elapsed() < ttl {
        Some(val.clone())
    } else {
        None
    }
}

fn weather_cache_put(city_key: &str, val: Value) {
    if let Ok(mut map) = weather_cache().lock() {
        if map.len() >= WEATHER_CACHE_MAX && !map.contains_key(city_key) {
            if let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, (ts, _))| *ts)
                .map(|(k, _)| k.clone())
            {
                map.remove(&oldest_key);
            }
        }
        map.insert(city_key.to_string(), (Instant::now(), val));
    }
}

fn geocode_cache_get(city_key: &str) -> Option<CachedGeo> {
    geocode_cache().lock().ok()?.get(city_key).cloned()
}

fn geocode_cache_put(city_key: &str, geo: CachedGeo) {
    if let Ok(mut map) = geocode_cache().lock() {
        if map.len() >= GEOCODE_CACHE_MAX && !map.contains_key(city_key) {
            if let Some(first_key) = map.keys().next().cloned() {
                map.remove(&first_key);
            }
        }
        map.insert(city_key.to_string(), geo);
    }
}

pub async fn fetch_weather(client: &reqwest::Client, city: &str) -> Result<Value, String> {
    let q = city.trim();
    if q.is_empty() {
        return Err("city is required".into());
    }
    let city_key = q.to_lowercase();
    if let Some(cached) = weather_cache_get(&city_key, WEATHER_TTL) {
        return Ok(cached);
    }

    let geo = if let Some(cached_geo) = geocode_cache_get(&city_key) {
        cached_geo
    } else {
        let geo_resp = client
            .get("https://geocoding-api.open-meteo.com/v1/search")
            .query(&[("name", q), ("count", "1"), ("language", "en"), ("format", "json")])
            .send()
            .await
            .map_err(|e| format!("weather geocode: {e}"))?;
        if !geo_resp.status().is_success() {
            return Err(format!("weather geocode HTTP {}", geo_resp.status()));
        }
        let geo_json: Value = geo_resp
            .json()
            .await
            .map_err(|e| format!("weather geocode json: {e}"))?;
        let Some(place) = geo_json
            .get("results")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
        else {
            return Err(format!("city not found: {q}"));
        };
        let parsed = CachedGeo {
            lat: place
                .get("latitude")
                .and_then(|v| v.as_f64())
                .ok_or("missing latitude")?,
            lon: place
                .get("longitude")
                .and_then(|v| v.as_f64())
                .ok_or("missing longitude")?,
            name: place
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or(q)
                .to_string(),
            country: place
                .get("country")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        };
        geocode_cache_put(&city_key, parsed.clone());
        parsed
    };

    let forecast_resp = client
        .get("https://api.open-meteo.com/v1/forecast")
        .query(&[
            ("latitude", geo.lat.to_string()),
            ("longitude", geo.lon.to_string()),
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

    let result = json!({
        "ok": true,
        "location": if geo.country.is_empty() { geo.name.clone() } else { format!("{}, {}", geo.name, geo.country) },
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
    });
    weather_cache_put(&city_key, result.clone());
    Ok(result)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ha_state_cache_seeds_updates_filters_and_marks_disconnected() {
        let url = "http://test-ha-cache.local:8123/";
        invalidate_ha_state_cache(url);
        seed_ha_state_cache(
            url,
            &[
                json!({
                    "entity_id": "light.desk",
                    "state": "off",
                    "attributes": { "friendly_name": "Desk Lamp", "brightness": 0 }
                }),
                json!({
                    "entity_id": "sun.sun",
                    "state": "above_horizon",
                    "attributes": { "friendly_name": "Sun", "next_setting": "17:15" }
                }),
            ],
            true,
        );
        update_ha_state_cache(
            url,
            "light.desk",
            &json!({
                "entity_id": "light.desk",
                "state": "on",
                "attributes": { "friendly_name": "Desk Lamp", "brightness": 180 }
            }),
        );
        {
            let map = ha_state_cache().read().unwrap();
            let slot = map.get("http://test-ha-cache.local:8123").expect("slot");
            assert!(slot.ws_live);
            let filtered = filter_cached_ha_states(&slot.entries, Some("desk"));
            let arr = filtered["states"].as_array().unwrap();
            assert_eq!(arr.len(), 1);
            assert_eq!(arr[0]["state"], "on");
            assert_eq!(arr[0]["brightness"], 180);
        }
        mark_ha_ws_disconnected(url);
        {
            let map = ha_state_cache().read().unwrap();
            let slot = map.get("http://test-ha-cache.local:8123").expect("slot");
            assert!(!slot.ws_live);
        }
        invalidate_ha_state_cache(url);
    }

    #[test]
    fn weather_and_geocode_cache_respect_ttl() {
        let key = "test-city-cache-xyz";
        geocode_cache_put(
            key,
            CachedGeo {
                lat: 30.25,
                lon: 120.16,
                name: "Hangzhou".into(),
                country: "China".into(),
            },
        );
        let geo = geocode_cache_get(key).expect("geo hit");
        assert_eq!(geo.name, "Hangzhou");

        weather_cache_put(key, json!({ "ok": true, "temperature_c": 18.0 }));
        assert_eq!(
            weather_cache_get(key, Duration::from_secs(60)).unwrap()["temperature_c"],
            json!(18.0)
        );
        assert!(weather_cache_get(key, Duration::from_secs(0)).is_none());
    }
}
