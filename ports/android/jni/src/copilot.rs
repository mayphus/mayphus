use mayphus_skills::weather::{fetch_weather, fetch_weather_by_coords};
use reqwest::Client;
use serde_json::{json, Value};
use std::sync::{OnceLock, RwLock};

static ORIGIN_LONLAT: OnceLock<RwLock<String>> = OnceLock::new();
static AMAP_KEY: OnceLock<RwLock<String>> = OnceLock::new();

pub fn set_origin_lonlat(val: &str) {
    let slot = ORIGIN_LONLAT.get_or_init(|| RwLock::new(String::new()));
    if let Ok(mut g) = slot.write() {
        *g = val.trim().to_string();
    }
}

pub fn get_origin_lonlat() -> String {
    let cached = ORIGIN_LONLAT
        .get_or_init(|| RwLock::new(String::new()))
        .read()
        .map(|g| g.clone())
        .unwrap_or_default();
    if !cached.is_empty() {
        return cached;
    }
    std::env::var("MAYPHUS_ORIGIN_LONLAT").unwrap_or_default()
}

pub fn set_amap_key(val: &str) {
    let slot = AMAP_KEY.get_or_init(|| RwLock::new(String::new()));
    if let Ok(mut g) = slot.write() {
        *g = val.trim().to_string();
    }
}

pub fn get_amap_key() -> String {
    let cached = AMAP_KEY
        .get_or_init(|| RwLock::new(String::new()))
        .read()
        .map(|g| g.clone())
        .unwrap_or_default();
    if !cached.is_empty() {
        return cached;
    }
    std::env::var("MAYPHUS_AMAP_KEY").unwrap_or_default()
}

pub fn haversine_m(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    let r = 6_371_000.0_f64;
    let dlat = (lat2 - lat1).to_radians();
    let dlon = (lon2 - lon1).to_radians();
    let a = (dlat / 2.0).sin().powi(2)
        + lat1.to_radians().cos() * lat2.to_radians().cos() * (dlon / 2.0).sin().powi(2);
    2.0 * r * a.sqrt().atan2((1.0 - a).sqrt())
}

fn parse_lon_lat(raw: &str) -> Option<(f64, f64)> {
    let (a, b) = raw.split_once(',')?;
    let lon = a.trim().parse::<f64>().ok()?;
    let lat = b.trim().parse::<f64>().ok()?;
    if (-180.0..=180.0).contains(&lon) && (-90.0..=90.0).contains(&lat) {
        Some((lon, lat))
    } else {
        None
    }
}

fn in_china(lat: f64, lon: f64) -> bool {
    (0.8293..=55.8271).contains(&lat) && (72.004..=137.8347).contains(&lon)
}

fn gcj_delta_lat(x: f64, y: f64) -> f64 {
    let pi = std::f64::consts::PI;
    let mut ret = -100.0 + 2.0 * x + 3.0 * y + 0.2 * y * y + 0.1 * x * y + 0.2 * x.abs().sqrt();
    ret += (20.0 * (6.0 * x * pi).sin() + 20.0 * (2.0 * x * pi).sin()) * 2.0 / 3.0;
    ret += (20.0 * (y * pi).sin() + 40.0 * (y / 3.0 * pi).sin()) * 2.0 / 3.0;
    ret += (160.0 * (y / 12.0 * pi).sin() + 320.0 * (y * pi / 30.0).sin()) * 2.0 / 3.0;
    ret
}

fn gcj_delta_lon(x: f64, y: f64) -> f64 {
    let pi = std::f64::consts::PI;
    let mut ret = 300.0 + x + 2.0 * y + 0.1 * x * x + 0.1 * x * y + 0.1 * x.abs().sqrt();
    ret += (20.0 * (6.0 * x * pi).sin() + 20.0 * (2.0 * x * pi).sin()) * 2.0 / 3.0;
    ret += (20.0 * (x * pi).sin() + 40.0 * (x / 3.0 * pi).sin()) * 2.0 / 3.0;
    ret += (150.0 * (x / 12.0 * pi).sin() + 300.0 * (x / 30.0 * pi).sin()) * 2.0 / 3.0;
    ret
}

pub fn wgs84_to_gcj02(lat: f64, lon: f64) -> (f64, f64) {
    if !in_china(lat, lon) {
        return (lat, lon);
    }
    const A: f64 = 6_378_245.0;
    const EE: f64 = 0.006_693_421_622_965_943;
    let pi = std::f64::consts::PI;
    let mut dlat = gcj_delta_lat(lon - 105.0, lat - 35.0);
    let mut dlon = gcj_delta_lon(lon - 105.0, lat - 35.0);
    let rad_lat = lat / 180.0 * pi;
    let mut magic = rad_lat.sin();
    magic = 1.0 - EE * magic * magic;
    let sqrt_magic = magic.sqrt();
    dlat = (dlat * 180.0) / ((A * (1.0 - EE)) / (magic * sqrt_magic) * pi);
    dlon = (dlon * 180.0) / (A / sqrt_magic * rad_lat.cos() * pi);
    (lat + dlat, lon + dlon)
}

async fn amap_regeo_city(client: &Client, key: &str, gcj_lonlat: &str) -> Option<String> {
    let body: Value = client
        .get("https://restapi.amap.com/v3/geocode/regeo")
        .query(&[("key", key), ("location", gcj_lonlat)])
        .send()
        .await
        .ok()?
        .json()
        .await
        .ok()?;
    let city = body.pointer("/regeocode/addressComponent/city");
    if let Some(s) = city.and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
        return Some(s.to_string());
    }
    body.pointer("/regeocode/addressComponent/province")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(String::from)
}

#[derive(Debug, Clone, PartialEq)]
struct ResolvedPlace {
    lon: f64,
    lat: f64,
    name: String,
    city: String,
    address: String,
}

fn non_empty_str(v: Option<&Value>) -> String {
    v.and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("")
        .to_string()
}

fn normalize_place_text(s: &str) -> String {
    s.chars()
        .filter(|c| {
            !c.is_whitespace()
                && !matches!(
                    c,
                    '(' | ')' | '（' | '）' | '·' | ',' | '，' | '-' | '—' | '_' | '/'
                )
        })
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn poi_strongly_matches(query: &str, poi_name: &str) -> bool {
    let nq = normalize_place_text(query);
    if nq.is_empty() {
        return false;
    }
    let np = normalize_place_text(poi_name);
    np.contains(&nq)
}

fn parse_amap_poi(poi: &Value) -> Option<ResolvedPlace> {
    let loc = poi.get("location").and_then(|v| v.as_str())?;
    let (lon, lat) = parse_lon_lat(loc)?;
    let name = non_empty_str(poi.get("name"));
    let mut city = non_empty_str(poi.get("cityname"));
    if city.is_empty() {
        city = non_empty_str(poi.get("pname"));
    }
    let address = non_empty_str(poi.get("address"));
    Some(ResolvedPlace {
        lon,
        lat,
        name,
        city,
        address,
    })
}

fn pick_best_poi(query: &str, pois: &[Value], require_strong: bool) -> Option<ResolvedPlace> {
    let parsed: Vec<ResolvedPlace> = pois.iter().filter_map(parse_amap_poi).collect();
    if let Some(m) = parsed
        .iter()
        .find(|p| poi_strongly_matches(query, &p.name))
        .cloned()
    {
        return Some(m);
    }
    if require_strong {
        None
    } else {
        parsed.into_iter().next()
    }
}

fn strip_admin_suffix(s: &str) -> &str {
    s.trim()
        .trim_end_matches('市')
        .trim_end_matches('省')
}

fn format_destination_label(
    query: &str,
    resolved: &ResolvedPlace,
    origin_city: Option<&str>,
) -> String {
    let base_name = if !resolved.name.trim().is_empty() {
        resolved.name.trim()
    } else {
        query.trim()
    };
    let dest_city = resolved.city.trim();
    if dest_city.is_empty() {
        return base_name.to_string();
    }
    let dest_short = strip_admin_suffix(dest_city);
    let same_city = origin_city
        .map(strip_admin_suffix)
        .filter(|s| !s.is_empty())
        .map(|orig_short| orig_short == dest_short)
        .unwrap_or(false);
    if same_city || (!dest_short.is_empty() && base_name.contains(dest_short)) {
        base_name.to_string()
    } else {
        format!("{base_name} ({dest_city})")
    }
}

pub fn format_eta(mins: u64) -> String {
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

fn scale_eta_min(initial_eta_min: u32, total_distance_m: f64, remaining_m: f64) -> u32 {
    if total_distance_m <= 0.0 || initial_eta_min == 0 {
        return initial_eta_min;
    }
    let ratio = (remaining_m / total_distance_m).clamp(0.0, 2.0);
    let scaled = (initial_eta_min as f64 * ratio).round() as u32;
    scaled.max(1)
}

async fn amap_place_search(
    client: &Client,
    key: &str,
    query: &str,
    city_hint: Option<&str>,
    require_strong: bool,
) -> Option<ResolvedPlace> {
    let mut q = vec![("key", key), ("keywords", query.trim()), ("offset", "5")];
    if let Some(c) = city_hint.filter(|s| !s.trim().is_empty()) {
        q.push(("city", c.trim()));
        if require_strong {
            q.push(("citylimit", "true"));
        }
    }
    let body: Value = client
        .get("https://restapi.amap.com/v3/place/text")
        .query(&q)
        .send()
        .await
        .ok()?
        .json()
        .await
        .ok()?;
    let pois = body.get("pois").and_then(|v| v.as_array())?;
    pick_best_poi(query, pois, require_strong)
}

async fn amap_geocode_geo(
    client: &Client,
    key: &str,
    address: &str,
    city_hint: Option<&str>,
) -> Result<ResolvedPlace, String> {
    let mut q = vec![("key", key), ("address", address.trim())];
    if let Some(c) = city_hint.filter(|s| !s.trim().is_empty()) {
        q.push(("city", c.trim()));
    }
    let resp = client
        .get("https://restapi.amap.com/v3/geocode/geo")
        .query(&q)
        .send()
        .await
        .map_err(|e| format!("amap geocode: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("amap geocode HTTP {}", resp.status()));
    }
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("amap geocode json: {e}"))?;
    let entry = body
        .pointer("/geocodes/0")
        .ok_or_else(|| format!("amap geocode not found: {address}"))?;
    let loc = entry
        .get("location")
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("amap geocode not found: {address}"))?;
    let (lon, lat) = parse_lon_lat(loc).ok_or_else(|| format!("amap bad location: {loc}"))?;
    let formatted = non_empty_str(entry.get("formatted_address"));
    let mut city = non_empty_str(entry.get("city"));
    if city.is_empty() {
        city = non_empty_str(entry.get("province"));
    }
    Ok(ResolvedPlace {
        lon,
        lat,
        name: if formatted.is_empty() {
            address.trim().to_string()
        } else {
            formatted.clone()
        },
        city,
        address: formatted,
    })
}

async fn amap_geocode(
    client: &Client,
    key: &str,
    address: &str,
    city_hint: Option<&str>,
) -> Result<ResolvedPlace, String> {
    if let Some((lon, lat)) = parse_lon_lat(address) {
        let (glat, glon) = wgs84_to_gcj02(lat, lon);
        return Ok(ResolvedPlace {
            lon: glon,
            lat: glat,
            name: address.trim().to_string(),
            city: String::new(),
            address: String::new(),
        });
    }
    // Try strong local POI match first so generic local places (e.g. "星巴克") stay in-city,
    // while cross-city queries (e.g. "长沙学院", "湖北武穴") fall through to nationwide search.
    if city_hint.is_some() {
        if let Some(place) = amap_place_search(client, key, address, city_hint, true).await {
            return Ok(place);
        }
    }
    if let Some(place) = amap_place_search(client, key, address, None, false).await {
        return Ok(place);
    }
    match amap_geocode_geo(client, key, address, None).await {
        Ok(place) => Ok(place),
        Err(err) => {
            if city_hint.is_some() {
                amap_geocode_geo(client, key, address, city_hint).await
            } else {
                Err(err)
            }
        }
    }
}

pub async fn plan_trip(
    client: &Client,
    origin: &str,
    destination: &str,
    amap_key: &str,
) -> Result<Value, String> {
    let dest = destination.trim();
    if dest.is_empty() {
        return Err("destination is required".into());
    }
    let key = amap_key.trim();
    if !key.is_empty() {
        let orig_str = if origin.trim().is_empty() {
            "Hangzhou"
        } else {
            origin.trim()
        };
        let orig_place = amap_geocode(client, key, orig_str, None).await?;
        let orig_param = format!("{:.6},{:.6}", orig_place.lon, orig_place.lat);
        let city_hint = amap_regeo_city(client, key, &orig_param).await;
        let dest_place = amap_geocode(client, key, dest, city_hint.as_deref()).await?;
        let display_dest = format_destination_label(dest, &dest_place, city_hint.as_deref());
        let dest_param = format!("{:.6},{:.6}", dest_place.lon, dest_place.lat);
        let dir_resp = client
            .get("https://restapi.amap.com/v3/direction/driving")
            .query(&[
                ("key", key),
                ("origin", orig_param.as_str()),
                ("destination", dest_param.as_str()),
                ("strategy", "0"),
                ("extensions", "base"),
            ])
            .send()
            .await
            .map_err(|e| format!("amap direction: {e}"))?;
        if !dir_resp.status().is_success() {
            return Err(format!("amap direction HTTP {}", dir_resp.status()));
        }
        let resp: Value = dir_resp
            .json()
            .await
            .map_err(|e| format!("amap direction json: {e}"))?;
        let path = resp
            .pointer("/route/paths/0")
            .ok_or_else(|| "amap returned no driving route".to_string())?;
        let dist_m = path
            .get("distance")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(0.0);
        let dur_s = path
            .get("duration")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(0.0);
        let lights = path
            .get("traffic_lights")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        let mut route_steps: Vec<RouteStep> = Vec::new();
        let steps: Vec<String> = path
            .get("steps")
            .and_then(|v| v.as_array())
            .map(|arr| {
                for s in arr {
                    let instr = s
                        .get("instruction")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let dist_step = s
                        .get("distance")
                        .and_then(|v| v.as_str())
                        .and_then(|x| x.parse::<f64>().ok())
                        .unwrap_or(0.0);
                    let end_ll = s
                        .get("polyline")
                        .and_then(|v| v.as_str())
                        .and_then(|pl| pl.rsplit(';').next())
                        .and_then(parse_lon_lat);
                    if let Some((elon, elat)) = end_ll {
                        route_steps.push(RouteStep {
                            instruction: instr.clone(),
                            end_lat: elat,
                            end_lon: elon,
                            distance_m: dist_step,
                        });
                    }
                }
                arr.iter()
                    .take(3)
                    .filter_map(|s| s.get("instruction").and_then(|v| v.as_str()).map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let weather_label = if !dest_place.city.is_empty() {
            dest_place.city.as_str()
        } else {
            display_dest.as_str()
        };
        let weather = fetch_weather_by_coords(client, dest_place.lat, dest_place.lon, weather_label)
            .await
            .ok();
        let eta_min = (dur_s / 60.0).round() as u32;
        let dist_km = (dist_m / 100.0).round() / 10.0;
        let summary = format!(
            "{dist_km:.1} km · ~{} · {lights} lights",
            format_eta(eta_min as u64)
        );
        let active = ActiveTrip {
            destination: display_dest.clone(),
            steps: route_steps,
            current_step: 0,
            last_announced_step: None,
            initial_eta_min: eta_min,
            eta_min,
            total_distance_m: dist_m,
            remaining_m: dist_m,
        };
        set_active_trip(Some(active));
        return Ok(json!({
            "ok": true,
            "provider": "amap",
            "origin": orig_str,
            "destination": display_dest,
            "resolved_name": dest_place.name,
            "destination_city": dest_place.city,
            "destination_address": dest_place.address,
            "distance_km": dist_km,
            "eta_min": eta_min,
            "traffic_lights": lights,
            "summary": summary,
            "next_steps": steps,
            "weather": weather,
        }));
    }

    let weather = fetch_weather(client, dest).await.ok();
    Ok(json!({
        "ok": true,
        "provider": "fallback",
        "destination": dest,
        "summary": "Set MAYPHUS_AMAP_KEY for live driving ETA & traffic.",
        "next_steps": [],
        "weather": weather,
    }))
}

fn turn_arrow(instruction: &str) -> &'static str {
    let low = instruction.to_ascii_lowercase();
    if instruction.contains("掉头") || low.contains("u-turn") {
        "↺"
    } else if instruction.contains("左") || low.contains("left") {
        "↰"
    } else if instruction.contains("右") || low.contains("right") {
        "↱"
    } else if instruction.contains("到达") || low.contains("arrive") {
        "◎"
    } else {
        "↑"
    }
}

pub fn build_nav_card(res: &Value) -> Value {
    let data = res.get("result").unwrap_or(res);
    let dest = data
        .get("destination")
        .and_then(|v| v.as_str())
        .unwrap_or("Route");
    let eta = data.get("eta_min").and_then(|v| v.as_u64());
    let active = data.get("active").and_then(|v| v.as_bool()).unwrap_or(true);
    let first_step = data
        .get("next_steps")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let arrow = turn_arrow(first_step);
    let step_dist = data.get("step_distance_m").and_then(|v| v.as_u64());
    let title = if let Some(d) = step_dist {
        if d >= 1000 {
            format!("{arrow}  {:.1} km", d as f64 / 1000.0)
        } else {
            format!("{arrow}  {d} m")
        }
    } else if let Some(m) = eta {
        format!("{arrow}  {dest} · {}", format_eta(m))
    } else {
        dest.to_string()
    };
    let body = if !first_step.is_empty() && step_dist.is_some() {
        first_step.to_string()
    } else {
        data.get("summary")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    let mut items = Vec::new();
    if step_dist.is_some() {
        if let Some(m) = eta {
            let rem = data
                .get("remaining_km")
                .and_then(|v| v.as_f64())
                .map(|k| format!("{k:.1} km · "))
                .unwrap_or_default();
            items.push(format!("{rem}~{} to {dest}", format_eta(m)));
        }
    } else if let Some(steps) = data.get("next_steps").and_then(|v| v.as_array()) {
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
            w.get("condition").and_then(|v| v.as_str()),
            w.get("temperature_c").and_then(|v| v.as_f64()),
        ) {
            items.push(format!("Destination: {cond} {t:.0}°C"));
        }
    }
    build_nav_surface(&title, &body, &items, active)
}

fn build_nav_surface(title: &str, body: &str, items: &[String], active: bool) -> Value {
    let accent = "#34D399";
    let mut components = vec![json!({
        "id": "title",
        "component": "Text",
        "text": title,
        "variant": "hero",
        "color": "#FFFFFF"
    })];
    let mut root_children = vec!["title".to_string()];
    if !body.trim().is_empty() {
        components.push(json!({
            "id": "body",
            "component": "Text",
            "text": body,
            "variant": "h2",
            "color": "#D1D5DB"
        }));
        root_children.push("body".to_string());
    }
    for (i, line) in items.iter().take(6).enumerate() {
        let id = format!("it{i}");
        components.push(json!({
            "id": id,
            "component": "Text",
            "text": line,
            "variant": "body",
            "color": "#9CA3AF"
        }));
        root_children.push(id);
    }
    if active {
        components.push(json!({
            "id": "btn_stop",
            "component": "Button",
            "label": "Stop",
            "variant": "danger",
            "action": { "name": "copilot_stop", "context": {} }
        }));
        components.push(json!({
            "id": "actions",
            "component": "Row",
            "children": ["btn_stop"],
            "gap": "md",
            "wrap": false
        }));
        root_children.push("actions".to_string());
    }
    components.push(json!({
        "id": "root",
        "component": "Column",
        "children": root_children,
        "gap": "md"
    }));

    json!({
        "type": "show_card",
        "kind": "nav",
        "sticky": active,
        "ttlSecs": if active { 0 } else { 10 },
        "a2ui": {
            "version": "1.0",
            "createSurface": {
                "surfaceId": "main",
                "catalogId": "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json",
                "dataModel": { "accent": accent },
                "components": components
            }
        }
    })
}

pub fn copilot_tool_decls() -> Vec<Value> {
    vec![
        json!({
            "name": "copilot_trip",
            "description": "Plan a driving trip: ETA, distance, traffic lights, next steps, and destination weather (uses Amap when MAYPHUS_AMAP_KEY is set). Live GPS origin is filled in automatically. Shows a minimal glanceable A2UI nav card.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "destination": { "type": "STRING", "description": "Destination address, place, or 'lon,lat'" },
                    "origin": { "type": "STRING", "description": "Optional origin address or 'lon,lat' (leave empty to use live GPS)" }
                },
                "required": ["destination"]
            }
        }),
        json!({
            "name": "get_location",
            "description": "Get the user's current live GPS location (coordinates and street address via Amap when configured).",
            "parameters": { "type": "OBJECT", "properties": {} }
        }),
        json!({
            "name": "copilot_status",
            "description": "Check live progress on the active driving trip using current GPS and return an updated nav card.",
            "parameters": { "type": "OBJECT", "properties": {} }
        }),
        json!({
            "name": "copilot_stop",
            "description": "Cancel active driving navigation and clear the nav card back to pure black.",
            "parameters": { "type": "OBJECT", "properties": {} }
        }),
    ]
}

pub fn copilot_tool_executor() -> mayphus::node::ToolExecutor {
    let http = Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .unwrap_or_else(|_| Client::new());
    std::sync::Arc::new(move |name, args| {
        let http = http.clone();
        Box::pin(async move {
            match name.as_str() {
                "copilot_trip" => {
                    let dest = args.get("destination").and_then(|v| v.as_str()).unwrap_or("");
                    let origin_arg = args.get("origin").and_then(|v| v.as_str()).unwrap_or("").trim();
                    let live_gps = get_origin_lonlat();
                    let use_live = origin_arg.is_empty()
                        || matches!(
                            origin_arg.to_ascii_lowercase().as_str(),
                            "current" | "here" | "my location" | "current location" | "gps"
                        )
                        || (!live_gps.trim().is_empty() && origin_arg.contains(','));
                    let origin = if use_live && !live_gps.trim().is_empty() {
                        live_gps
                    } else {
                        origin_arg.to_string()
                    };
                    let amap_key = get_amap_key();
                    let r = plan_trip(&http, &origin, dest, &amap_key).await?;
                    let card = build_nav_card(&r);
                    Ok(json!({ "ok": true, "result": r, "a2uiCard": card }))
                }
                "get_location" => {
                    let origin = get_origin_lonlat();
                    let amap_key = get_amap_key();
                    let r = describe_location(&http, &origin, &amap_key).await?;
                    Ok(json!({ "ok": true, "result": r }))
                }
                "copilot_status" => {
                    let origin = get_origin_lonlat();
                    let r = check_active_trip_status(&origin)?;
                    let card = build_nav_card(&r);
                    Ok(json!({ "ok": true, "result": r, "a2uiCard": card }))
                }
                "copilot_stop" => {
                    set_active_trip(None);
                    Ok(json!({ "ok": true, "active": false, "clearCard": true }))
                }
                other => Err(format!("Unknown copilot tool: {other}")),
            }
        })
    })
}

#[derive(Debug, Clone)]
pub struct RouteStep {
    pub instruction: String,
    pub end_lat: f64,
    pub end_lon: f64,
    pub distance_m: f64,
}

#[derive(Debug, Clone)]
pub struct ActiveTrip {
    pub destination: String,
    pub steps: Vec<RouteStep>,
    pub current_step: usize,
    pub last_announced_step: Option<usize>,
    pub initial_eta_min: u32,
    pub eta_min: u32,
    pub total_distance_m: f64,
    pub remaining_m: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TripEvent {
    Quiet,
    Approaching {
        step_idx: usize,
        distance_m: f64,
        instruction: String,
    },
    Advance {
        step_idx: usize,
        instruction: String,
    },
    OffRoute {
        distance_m: f64,
    },
    Arrived {
        destination: String,
    },
}

static ACTIVE_TRIP: std::sync::OnceLock<std::sync::Mutex<Option<ActiveTrip>>> =
    std::sync::OnceLock::new();

fn trip_slot() -> &'static std::sync::Mutex<Option<ActiveTrip>> {
    ACTIVE_TRIP.get_or_init(|| std::sync::Mutex::new(None))
}

pub fn set_active_trip(trip: Option<ActiveTrip>) {
    if let Ok(mut guard) = trip_slot().lock() {
        *guard = trip;
    }
}

pub fn update_trip(trip: &mut ActiveTrip, cur_lat: f64, cur_lon: f64) -> TripEvent {
    const CAPTURE_RADIUS_M: f64 = 60.0;

    if trip.current_step >= trip.steps.len() {
        trip.remaining_m = 0.0;
        trip.eta_min = 0;
        return TripEvent::Arrived {
            destination: trip.destination.clone(),
        };
    }

    let step = &trip.steps[trip.current_step];
    let dist_to_end = haversine_m(cur_lat, cur_lon, step.end_lat, step.end_lon);
    let tail_m: f64 = trip.steps[trip.current_step + 1..]
        .iter()
        .map(|s| s.distance_m)
        .sum();
    trip.remaining_m = dist_to_end + tail_m;
    trip.eta_min = scale_eta_min(trip.initial_eta_min, trip.total_distance_m, trip.remaining_m);

    if dist_to_end <= CAPTURE_RADIUS_M {
        let next_idx = trip.current_step + 1;
        trip.current_step = next_idx;
        trip.last_announced_step = None;
        if next_idx >= trip.steps.len() {
            trip.remaining_m = 0.0;
            trip.eta_min = 0;
            return TripEvent::Arrived {
                destination: trip.destination.clone(),
            };
        }
        trip.remaining_m = trip.steps[next_idx..].iter().map(|s| s.distance_m).sum();
        trip.eta_min = scale_eta_min(trip.initial_eta_min, trip.total_distance_m, trip.remaining_m);
        return TripEvent::Advance {
            step_idx: next_idx,
            instruction: trip.steps[next_idx].instruction.clone(),
        };
    }

    // Lookahead catch-up if a turn endpoint was skipped (e.g. GPS jitter or ramp).
    let lookahead_end = (trip.current_step + 4).min(trip.steps.len());
    for k in (trip.current_step + 1)..lookahead_end {
        let s = &trip.steps[k];
        if haversine_m(cur_lat, cur_lon, s.end_lat, s.end_lon) <= CAPTURE_RADIUS_M {
            let next_idx = k + 1;
            trip.current_step = next_idx;
            trip.last_announced_step = None;
            if next_idx >= trip.steps.len() {
                trip.remaining_m = 0.0;
                trip.eta_min = 0;
                return TripEvent::Arrived {
                    destination: trip.destination.clone(),
                };
            }
            trip.remaining_m = trip.steps[next_idx..].iter().map(|st| st.distance_m).sum();
            trip.eta_min =
                scale_eta_min(trip.initial_eta_min, trip.total_distance_m, trip.remaining_m);
            return TripEvent::Advance {
                step_idx: next_idx,
                instruction: trip.steps[next_idx].instruction.clone(),
            };
        }
    }

    let margin = (step.distance_m * 0.25).clamp(250.0, 1000.0);
    if step.distance_m > 0.0 && dist_to_end > step.distance_m + margin {
        return TripEvent::OffRoute {
            distance_m: dist_to_end - step.distance_m,
        };
    }

    if dist_to_end <= 350.0 && trip.last_announced_step != Some(trip.current_step) {
        trip.last_announced_step = Some(trip.current_step);
        return TripEvent::Approaching {
            step_idx: trip.current_step,
            distance_m: dist_to_end,
            instruction: step.instruction.clone(),
        };
    }

    TripEvent::Quiet
}

pub fn fallback_cue(ev: &TripEvent) -> Option<String> {
    match ev {
        TripEvent::Quiet => None,
        TripEvent::Approaching {
            distance_m,
            instruction,
            ..
        } => {
            let rounded = ((distance_m / 50.0).round() * 50.0).max(50.0) as u32;
            Some(format!("In about {rounded} meters, {instruction}."))
        }
        TripEvent::Advance { instruction, .. } => Some(format!("Next: {instruction}.")),
        TripEvent::OffRoute { .. } => Some("You appear off route. Say reroute to update.".into()),
        TripEvent::Arrived { destination } => Some(format!("You've arrived at {destination}.")),
    }
}

pub async fn describe_location(
    client: &Client,
    origin_lonlat: &str,
    amap_key: &str,
) -> Result<Value, String> {
    let (lon, lat) = parse_lon_lat(origin_lonlat)
        .ok_or_else(|| "current GPS location not available yet".to_string())?;
    let (glat, glon) = wgs84_to_gcj02(lat, lon);
    let gcj_str = format!("{glon:.6},{glat:.6}");
    let mut address = String::new();
    let key = amap_key.trim();
    if !key.is_empty() {
        if let Ok(resp) = client
            .get("https://restapi.amap.com/v3/geocode/regeo")
            .query(&[("key", key), ("location", gcj_str.as_str())])
            .send()
            .await
        {
            if let Ok(body) = resp.json::<Value>().await {
                if let Some(addr) = body
                    .pointer("/regeocode/formatted_address")
                    .and_then(|v| v.as_str())
                {
                    address = addr.to_string();
                }
            }
        }
    }
    Ok(json!({
        "ok": true,
        "address": address,
        "lat": lat,
        "lon": lon,
    }))
}

pub fn check_active_trip_status(origin_lonlat: &str) -> Result<Value, String> {
    let mut guard = trip_slot().lock().map_err(|_| "trip lock poisoned")?;
    let Some(trip) = guard.as_mut() else {
        return Ok(json!({ "ok": true, "active": false, "summary": "No active trip." }));
    };
    let (lon, lat) = parse_lon_lat(origin_lonlat)
        .ok_or_else(|| "current GPS location not available yet".to_string())?;
    let (glat, glon) = wgs84_to_gcj02(lat, lon);
    let ev = update_trip(trip, glat, glon);
    let cue = fallback_cue(&ev);
    let rem_km = (trip.remaining_m / 100.0).round() / 10.0;
    let step_dist_m = trip
        .steps
        .get(trip.current_step)
        .map(|s| haversine_m(glat, glon, s.end_lat, s.end_lon).round() as u64);
    let next_instr = trip
        .steps
        .get(trip.current_step)
        .map(|s| s.instruction.clone())
        .unwrap_or_default();
    let arrived = matches!(ev, TripEvent::Arrived { .. });
    let dest = trip.destination.clone();
    let eta = trip.eta_min;
    if arrived {
        *guard = None;
    }
    Ok(json!({
        "ok": true,
        "active": !arrived,
        "destination": dest,
        "remaining_km": rem_km,
        "step_distance_m": step_dist_m,
        "eta_min": eta,
        "cue": cue,
        "summary": format!("{rem_km:.1} km left"),
        "next_steps": if next_instr.is_empty() { vec![] } else { vec![next_instr] },
    }))
}

pub fn has_active_trip() -> bool {
    trip_slot()
        .lock()
        .map(|g| g.is_some())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn haversine_and_lon_lat_parse_work() {
        let d = haversine_m(30.2741, 120.1551, 30.2841, 120.1551);
        assert!(d > 1050.0 && d < 1150.0, "expected ~1.11km, got {d}");
        assert_eq!(parse_lon_lat("120.1551,30.2741"), Some((120.1551, 30.2741)));
        assert_eq!(parse_lon_lat("bad"), None);
    }

    #[test]
    fn converts_wgs84_to_gcj02_inside_china_and_skips_outside() {
        let (glat, glon) = wgs84_to_gcj02(30.2741, 120.1551);
        assert!(glat < 30.2741 && (30.2741 - glat) < 0.005, "glat={glat}");
        assert!(glon > 120.1551 && (glon - 120.1551) < 0.008, "glon={glon}");
        assert_eq!(wgs84_to_gcj02(37.7749, -122.4194), (37.7749, -122.4194));
    }

    #[test]
    fn tracks_step_approach_advance_offroute_and_arrival() {
        let mut trip = ActiveTrip {
            destination: "West Lake".into(),
            steps: vec![
                RouteStep {
                    instruction: "Turn right onto Hubin Rd".into(),
                    end_lat: 30.2500,
                    end_lon: 120.1600,
                    distance_m: 500.0,
                },
                RouteStep {
                    instruction: "Arrive at West Lake".into(),
                    end_lat: 30.2550,
                    end_lon: 120.1600,
                    distance_m: 550.0,
                },
            ],
            current_step: 0,
            last_announced_step: None,
            initial_eta_min: 5,
            eta_min: 5,
            total_distance_m: 1050.0,
            remaining_m: 1050.0,
        };

        // ~220 m away -> Approaching (ETA decreases proportionally)
        let ev1 = update_trip(&mut trip, 30.2480, 120.1600);
        assert!(matches!(ev1, TripEvent::Approaching { step_idx: 0, .. }));
        assert!(fallback_cue(&ev1).unwrap().contains("Turn right"));
        assert!(trip.eta_min < 5 && trip.eta_min >= 1, "eta_min={}", trip.eta_min);

        // Repeat at ~200 m -> Quiet (already announced)
        assert_eq!(update_trip(&mut trip, 30.2482, 120.1600), TripEvent::Quiet);

        // Drift >750 m from step 0 end -> OffRoute (margin clamped at 250 m)
        assert!(matches!(update_trip(&mut trip, 30.2400, 120.1600), TripEvent::OffRoute { .. }));

        // Reach step 0 end -> Advance to step 1
        assert!(matches!(update_trip(&mut trip, 30.2500, 120.1600), TripEvent::Advance { step_idx: 1, .. }));

        // Reach step 1 end -> Arrived (ETA becomes 0)
        let ev_arr = update_trip(&mut trip, 30.2550, 120.1600);
        assert!(matches!(ev_arr, TripEvent::Arrived { .. }));
        assert_eq!(trip.eta_min, 0);
        assert!(fallback_cue(&ev_arr).unwrap().contains("West Lake"));
    }

    #[test]
    fn poi_matching_prevents_cross_city_hijack_and_handles_array_fields() {
        let pois = vec![
            json!({
                "name": "长沙臭豆腐(学院路店)",
                "location": "120.1300,30.2800",
                "cityname": "杭州市",
                "address": []
            }),
            json!({
                "name": "星巴克(湖滨店)",
                "location": "120.1620,30.2530",
                "cityname": "杭州市",
                "pname": "浙江省",
                "address": "延安路"
            }),
        ];
        assert!(!poi_strongly_matches("长沙学院", "长沙臭豆腐(学院路店)"));
        assert!(pick_best_poi("长沙学院", &pois, true).is_none());
        let sb = pick_best_poi("星巴克", &pois, true).expect("local strong match");
        assert_eq!(sb.name, "星巴克(湖滨店)");
        assert_eq!(sb.city, "杭州市");

        // Nationwide search allows fallback to top POI when not strongly matching.
        let top = pick_best_poi("湖北武穴", &pois, false).expect("nationwide fallback");
        assert_eq!(top.address, "");
    }

    #[test]
    fn formats_destination_label_and_eta() {
        let same_city = ResolvedPlace {
            lon: 120.16,
            lat: 30.25,
            name: "西湖".into(),
            city: "杭州市".into(),
            address: "".into(),
        };
        assert_eq!(format_destination_label("西湖", &same_city, Some("杭州市")), "西湖");

        let cross_city = ResolvedPlace {
            lon: 113.03,
            lat: 28.25,
            name: "长沙学院".into(),
            city: "长沙市".into(),
            address: "洪山路98号".into(),
        };
        assert_eq!(
            format_destination_label("长沙学院", &cross_city, Some("杭州市")),
            "长沙学院"
        );

        let cross_no_city_in_name = ResolvedPlace {
            lon: 115.54,
            lat: 29.84,
            name: "武穴北站".into(),
            city: "黄冈市".into(),
            address: "".into(),
        };
        assert_eq!(
            format_destination_label("武穴北站", &cross_no_city_in_name, Some("杭州市")),
            "武穴北站 (黄冈市)"
        );

        assert_eq!(format_eta(18), "18 min");
        assert_eq!(format_eta(60), "1h");
        assert_eq!(format_eta(512), "8h 32m");
    }

    #[test]
    fn lookahead_catches_up_skipped_step() {
        let mut trip = ActiveTrip {
            destination: "Station".into(),
            steps: vec![
                RouteStep {
                    instruction: "Step 0".into(),
                    end_lat: 30.2500,
                    end_lon: 120.1600,
                    distance_m: 400.0,
                },
                RouteStep {
                    instruction: "Step 1".into(),
                    end_lat: 30.2540,
                    end_lon: 120.1600,
                    distance_m: 450.0,
                },
                RouteStep {
                    instruction: "Step 2".into(),
                    end_lat: 30.2580,
                    end_lon: 120.1600,
                    distance_m: 450.0,
                },
            ],
            current_step: 0,
            last_announced_step: None,
            initial_eta_min: 10,
            eta_min: 10,
            total_distance_m: 1300.0,
            remaining_m: 1300.0,
        };
        let ev = update_trip(&mut trip, 30.2540, 120.1600);
        assert!(matches!(ev, TripEvent::Advance { step_idx: 2, .. }));
        assert_eq!(trip.current_step, 2);
        assert!(trip.eta_min < 10 && trip.eta_min >= 1);
    }

    #[test]
    fn builds_nav_card_from_wrapped_trip_result() {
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
        let card = build_nav_card(&wrapped);
        assert_eq!(card["type"], "show_card");
        assert_eq!(card["kind"], "nav");
        assert_eq!(card["sticky"], true);
        assert!(card.get("title").is_none());
        assert_eq!(card["a2ui"]["version"], "1.0");
        let comps = card
            .pointer("/a2ui/createSurface/components")
            .and_then(Value::as_array)
            .unwrap();
        assert!(comps.iter().any(|c| c["id"] == "title" && c["component"] == "Text" && c["text"] == "↑  West Lake · 18 min"));
        assert!(comps.iter().any(|c| c["id"] == "it2"));
        assert!(comps
            .iter()
            .any(|c| c["component"] == "Button" && c["action"]["name"] == "copilot_stop"));
        assert_eq!(turn_arrow("前方右转进入湖滨路"), "↱");
        assert_eq!(turn_arrow("左转"), "↰");
        assert_eq!(turn_arrow("掉头"), "↺");

        let idle = build_nav_surface("Station", "Summary", &[], false);
        assert_eq!(idle["sticky"], false);
        assert!(!idle
            .pointer("/a2ui/createSurface/components")
            .and_then(Value::as_array)
            .unwrap()
            .iter()
            .any(|c| c["component"] == "Button" && c["action"]["name"] == "copilot_stop"));
    }
}
