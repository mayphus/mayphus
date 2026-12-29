use serde_json::{json, Value};
#[cfg(feature = "server")]
use std::collections::HashMap;
#[cfg(feature = "server")]
use std::sync::{Mutex, OnceLock};
#[cfg(feature = "server")]
use std::time::{Duration, Instant};

#[cfg(feature = "server")]
const WEATHER_TTL: Duration = Duration::from_secs(600);
#[cfg(feature = "server")]
const WEATHER_CACHE_MAX: usize = 64;
#[cfg(feature = "server")]
const GEOCODE_CACHE_MAX: usize = 128;

#[derive(Clone)]
pub struct CachedGeo {
    pub lat: f64,
    pub lon: f64,
    pub name: String,
    pub country: String,
}

#[cfg(feature = "server")]
static GEOCODE_CACHE: OnceLock<Mutex<HashMap<String, CachedGeo>>> = OnceLock::new();
#[cfg(feature = "server")]
static WEATHER_CACHE: OnceLock<Mutex<HashMap<String, (Instant, Value)>>> = OnceLock::new();

#[cfg(feature = "server")]
fn geocode_cache() -> &'static Mutex<HashMap<String, CachedGeo>> {
    GEOCODE_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(feature = "server")]
fn weather_cache() -> &'static Mutex<HashMap<String, (Instant, Value)>> {
    WEATHER_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn weather_code_label(code: i64) -> &'static str {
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

#[cfg(feature = "server")]
fn weather_cache_get(city_key: &str, ttl: Duration) -> Option<Value> {
    let map = weather_cache().lock().ok()?;
    let (ts, val) = map.get(city_key)?;
    if ts.elapsed() < ttl {
        Some(val.clone())
    } else {
        None
    }
}

#[cfg(feature = "server")]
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

#[cfg(feature = "server")]
fn geocode_cache_get(city_key: &str) -> Option<CachedGeo> {
    geocode_cache().lock().ok()?.get(city_key).cloned()
}

#[cfg(feature = "server")]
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

pub use mayphus::types::url_encode_component;

pub fn weather_tool_decl() -> Value {
    json!({
        "name": "weather",
        "description": "Get live weather (Celsius), humidity, wind, and today/tomorrow forecast for a city, and display the live weather card on screen. Always call this tool for weather queries. Omit `city` to use the configured home city.",
        "parameters": {
            "type": "OBJECT",
            "properties": {
                "city": { "type": "STRING", "description": "Optional city name (e.g. Hangzhou, Tokyo; defaults to configured home city)" }
            }
        }
    })
}

pub fn geocode_url(city: &str) -> String {
    format!(
        "https://geocoding-api.open-meteo.com/v1/search?name={}&count=1&language=en&format=json",
        url_encode_component(city.trim())
    )
}

pub fn forecast_url(lat: f64, lon: f64) -> String {
    format!(
        "https://api.open-meteo.com/v1/forecast?latitude={lat:.4}&longitude={lon:.4}&current=temperature_2m,apparent_temperature,relative_humidity_2m,precipitation,weather_code,wind_speed_10m&daily=weather_code,temperature_2m_max,temperature_2m_min,sunrise,sunset,precipitation_probability_max&timezone=auto&forecast_days=2"
    )
}

pub fn parse_geocode_response(body: &str, fallback_city: &str) -> Result<CachedGeo, String> {
    let geo_json: Value =
        serde_json::from_str(body).map_err(|e| format!("weather geocode json: {e}"))?;
    let Some(place) = geo_json
        .get("results")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
    else {
        return Err(format!("city not found: {fallback_city}"));
    };
    Ok(CachedGeo {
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
            .unwrap_or(fallback_city)
            .to_string(),
        country: place
            .get("country")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
    })
}

pub fn parse_forecast_response(body: &str, location_label: &str) -> Result<Value, String> {
    let forecast: Value =
        serde_json::from_str(body).map_err(|e| format!("weather forecast json: {e}"))?;
    let cur = forecast.get("current").cloned().unwrap_or_else(|| json!({}));
    let daily = forecast.get("daily").cloned().unwrap_or_else(|| json!({}));
    let code = cur.get("weather_code").and_then(|v| v.as_i64()).unwrap_or(-1);
    let daily_idx = |key: &str, i: usize| -> Option<Value> {
        daily
            .get(key)
            .and_then(|v| v.as_array())
            .and_then(|a| a.get(i))
            .cloned()
    };
    let daily_cond = |i: usize| -> Option<&'static str> {
        daily_idx("weather_code", i)
            .and_then(|v| v.as_i64())
            .map(weather_code_label)
    };

    Ok(json!({
        "ok": true,
        "location": location_label,
        "condition": weather_code_label(code),
        "code": code,
        "temperature_c": cur.get("temperature_2m"),
        "feels_like_c": cur.get("apparent_temperature"),
        "humidity_pct": cur.get("relative_humidity_2m"),
        "wind_kmh": cur.get("wind_speed_10m"),
        "precipitation_mm": cur.get("precipitation"),
        "today": {
            "condition": daily_cond(0),
            "code": daily_idx("weather_code", 0),
            "high_c": daily_idx("temperature_2m_max", 0),
            "low_c": daily_idx("temperature_2m_min", 0),
            "rain_prob_pct": daily_idx("precipitation_probability_max", 0),
            "sunrise": daily_idx("sunrise", 0),
            "sunset": daily_idx("sunset", 0),
        },
        "tomorrow": {
            "condition": daily_cond(1),
            "code": daily_idx("weather_code", 1),
            "high_c": daily_idx("temperature_2m_max", 1),
            "low_c": daily_idx("temperature_2m_min", 1),
            "rain_prob_pct": daily_idx("precipitation_probability_max", 1),
            "sunrise": daily_idx("sunrise", 1),
            "sunset": daily_idx("sunset", 1),
        }
    }))
}

#[cfg(feature = "server")]
fn geo_label(geo: &CachedGeo) -> String {
    if geo.country.is_empty() {
        geo.name.clone()
    } else {
        format!("{}, {}", geo.name, geo.country)
    }
}

/// Fast offline lookup for common cities to skip the geocoding TLS roundtrip.
pub fn known_city_coords(city: &str) -> Option<CachedGeo> {
    let key = city.trim().to_lowercase();
    let (lat, lon, name, country) = match key.as_str() {
        "hangzhou" | "杭州" => (30.2741, 120.1551, "Hangzhou", "China"),
        "beijing" | "北京" => (39.9042, 116.4074, "Beijing", "China"),
        "shanghai" | "上海" => (31.2304, 121.4737, "Shanghai", "China"),
        "shenzhen" | "深圳" => (22.5431, 114.0579, "Shenzhen", "China"),
        "guangzhou" | "广州" => (23.1291, 113.2644, "Guangzhou", "China"),
        "chengdu" | "成都" => (30.5728, 104.0668, "Chengdu", "China"),
        "hong kong" | "hongkong" | "香港" => (22.3193, 114.1694, "Hong Kong", "China"),
        "taipei" | "台北" => (25.0330, 121.5654, "Taipei", "Taiwan"),
        "tokyo" | "东京" => (35.6762, 139.6503, "Tokyo", "Japan"),
        "singapore" | "新加坡" => (1.3521, 103.8198, "Singapore", "Singapore"),
        "san francisco" | "sf" => (37.7749, -122.4194, "San Francisco", "United States"),
        "new york" | "nyc" => (40.7128, -74.0060, "New York", "United States"),
        "london" => (51.5074, -0.1278, "London", "United Kingdom"),
        _ => return None,
    };
    Some(CachedGeo {
        lat,
        lon,
        name: name.into(),
        country: country.into(),
    })
}

#[cfg(feature = "server")]
async fn fetch_forecast_for_coords(
    client: &reqwest::Client,
    lat: f64,
    lon: f64,
    location_label: &str,
    cache_key: &str,
) -> Result<Value, String> {
    if let Some(cached) = weather_cache_get(cache_key, WEATHER_TTL) {
        return Ok(cached);
    }

    let forecast_resp = client
        .get(forecast_url(lat, lon))
        .send()
        .await
        .map_err(|e| format!("weather forecast: {e}"))?;
    if !forecast_resp.status().is_success() {
        return Err(format!("weather forecast HTTP {}", forecast_resp.status()));
    }
    let body = forecast_resp
        .text()
        .await
        .map_err(|e| format!("weather forecast body: {e}"))?;
    let result = parse_forecast_response(&body, location_label)?;
    weather_cache_put(cache_key, result.clone());
    Ok(result)
}

#[cfg(feature = "server")]
pub async fn fetch_weather_by_coords(
    client: &reqwest::Client,
    lat: f64,
    lon: f64,
    location_label: &str,
) -> Result<Value, String> {
    let cache_key = format!("coords:{lat:.2},{lon:.2}");
    fetch_forecast_for_coords(client, lat, lon, location_label, &cache_key).await
}

#[cfg(feature = "server")]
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
    } else if let Some(known) = known_city_coords(&city_key) {
        geocode_cache_put(&city_key, known.clone());
        known
    } else {
        let geo_resp = client
            .get(geocode_url(q))
            .send()
            .await
            .map_err(|e| format!("weather geocode: {e}"))?;
        if !geo_resp.status().is_success() {
            return Err(format!("weather geocode HTTP {}", geo_resp.status()));
        }
        let body = geo_resp
            .text()
            .await
            .map_err(|e| format!("weather geocode body: {e}"))?;
        let parsed = parse_geocode_response(&body, q)?;
        geocode_cache_put(&city_key, parsed.clone());
        parsed
    };

    let label = geo_label(&geo);
    fetch_forecast_for_coords(client, geo.lat, geo.lon, &label, &city_key).await
}

/// Extract a canonical known city name from free-form text (e.g. a saved memory note).
pub fn extract_city_from_text(text: &str) -> Option<String> {
    let lower = text.to_lowercase();
    const PATTERNS: &[(&str, &str)] = &[
        ("hangzhou", "Hangzhou"),
        ("杭州", "Hangzhou"),
        ("beijing", "Beijing"),
        ("北京", "Beijing"),
        ("shanghai", "Shanghai"),
        ("上海", "Shanghai"),
        ("shenzhen", "Shenzhen"),
        ("深圳", "Shenzhen"),
        ("guangzhou", "Guangzhou"),
        ("广州", "Guangzhou"),
        ("chengdu", "Chengdu"),
        ("成都", "Chengdu"),
        ("hong kong", "Hong Kong"),
        ("hongkong", "Hong Kong"),
        ("香港", "Hong Kong"),
        ("taipei", "Taipei"),
        ("台北", "Taipei"),
        ("tokyo", "Tokyo"),
        ("东京", "Tokyo"),
        ("singapore", "Singapore"),
        ("新加坡", "Singapore"),
        ("san francisco", "San Francisco"),
        ("new york", "New York"),
        ("london", "London"),
    ];
    for (needle, canonical) in PATTERNS {
        if lower.contains(needle) {
            return Some((*canonical).to_string());
        }
    }
    None
}

#[cfg(feature = "server")]
pub fn resolve_default_city(state: &mayphus::node::AppState) -> Option<String> {
    state
        .config
        .weather_city
        .clone()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            state
                .store
                .list_active_memories_for_voice(10)
                .ok()
                .and_then(|mems| mems.into_iter().find_map(|m| extract_city_from_text(&m)))
        })
}

#[cfg(feature = "server")]
pub struct WeatherModule;

#[cfg(feature = "server")]
impl mayphus::node::Module for WeatherModule {
    fn tool_decls(&self) -> Vec<Value> {
        vec![weather_tool_decl()]
    }

    fn handles(&self, tool_name: &str) -> bool {
        tool_name == "weather"
    }

    fn execute(
        &self,
        state: &mayphus::node::AppState,
        _tool_name: &str,
        args: &Value,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Value> + Send>> {
        let http = state.http.clone();
        let city = args
            .get("city")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .or_else(|| resolve_default_city(state));
        Box::pin(async move {
            let Some(city) = city else {
                return json!({
                    "ok": false,
                    "error": "city is required; use city from memories or ask the user"
                });
            };
            match fetch_weather(&http, &city).await {
                Ok(v) => v,
                Err(e) => json!({
                    "ok": false,
                    "error": format!("weather lookup failed for '{city}': {e}")
                }),
            }
        })
    }
}

#[cfg(all(test, feature = "server"))]
mod tests {
    use super::*;
    use mayphus::node::Module;

    #[tokio::test]
    async fn weather_skill_rejects_missing_city() {
        let dir = std::env::temp_dir().join(format!("mayphus-weather-skill-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = std::sync::Arc::new(mayphus::store::NodeStore::open(&dir).expect("store"));
        let mut cfg = mayphus::config::NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        cfg.weather_city = None;
        let state = mayphus::node::AppState::new(cfg, store);
        let res = WeatherModule.execute(&state, "weather", &json!({})).await;
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(res["ok"], false);
        assert!(res["error"].as_str().unwrap_or("").contains("city is required"));
    }

    #[tokio::test]
    async fn weather_skill_uses_configured_home_city_fallback() {
        weather_cache_put("test-home-city-xyz", json!({ "ok": true, "temperature_c": 12.0 }));
        let dir = std::env::temp_dir().join(format!("mayphus-weather-home-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = std::sync::Arc::new(mayphus::store::NodeStore::open(&dir).expect("store"));
        let mut cfg = mayphus::config::NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        cfg.weather_city = Some("test-home-city-xyz".into());
        let state = mayphus::node::AppState::new(cfg, store);
        let res = WeatherModule.execute(&state, "weather", &json!({})).await;
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(res["ok"], true);
        assert_eq!(res["temperature_c"], json!(12.0));
    }

    #[tokio::test]
    async fn weather_skill_falls_back_to_memory_city() {
        weather_cache_put(
            "hangzhou",
            json!({ "ok": true, "location": "Hangzhou, China", "temperature_c": 4.0 }),
        );
        let dir = std::env::temp_dir().join(format!("mayphus-weather-mem-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = std::sync::Arc::new(mayphus::store::NodeStore::open(&dir).expect("store"));
        store.add_memory("User lives in Hangzhou.", "test").unwrap();
        let mut cfg = mayphus::config::NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        cfg.weather_city = None;
        let state = mayphus::node::AppState::new(cfg, store);
        assert_eq!(resolve_default_city(&state).as_deref(), Some("Hangzhou"));
        let res = WeatherModule.execute(&state, "weather", &json!({})).await;
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(res["ok"], true);
        assert_eq!(res["location"], json!("Hangzhou, China"));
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

    #[test]
    fn known_cities_resolve_without_geocoding() {
        let hz = known_city_coords("Hangzhou").expect("Hangzhou");
        assert_eq!(hz.name, "Hangzhou");
        let hz_zh = known_city_coords("杭州").expect("杭州");
        assert_eq!(hz_zh.name, "Hangzhou");
        assert!(known_city_coords("SomeNonExistentTown123").is_none());
    }
}
