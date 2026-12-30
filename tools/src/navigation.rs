use serde_json::{json, Value};
#[cfg(feature = "server")]
use std::sync::{Mutex, OnceLock, RwLock};

#[cfg(feature = "server")]
use crate::weather::{fetch_weather, fetch_weather_by_coords};
#[cfg(feature = "server")]
use mayphus::display::spawn_display_forward;
#[cfg(feature = "server")]
use mayphus::node::AppState;

#[cfg(feature = "server")]
static ORIGIN_LONLAT: OnceLock<RwLock<String>> = OnceLock::new();
#[cfg(feature = "server")]
static AMAP_KEY: OnceLock<RwLock<String>> = OnceLock::new();
#[cfg(feature = "server")]
static ACTIVE_TRIP: OnceLock<Mutex<Option<ActiveTrip>>> = OnceLock::new();

#[cfg(feature = "server")]
fn trip_slot() -> &'static Mutex<Option<ActiveTrip>> {
    ACTIVE_TRIP.get_or_init(|| Mutex::new(None))
}

#[cfg(feature = "server")]
pub fn set_origin_lonlat(val: &str) {
    let slot = ORIGIN_LONLAT.get_or_init(|| RwLock::new(String::new()));
    if let Ok(mut g) = slot.write() {
        *g = val.trim().to_string();
    }
}

#[cfg(feature = "server")]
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

#[cfg(feature = "server")]
pub fn set_amap_key(val: &str) {
    let slot = AMAP_KEY.get_or_init(|| RwLock::new(String::new()));
    if let Ok(mut g) = slot.write() {
        *g = val.trim().to_string();
    }
}

#[cfg(feature = "server")]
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

#[cfg(feature = "server")]
pub fn is_configured() -> bool {
    !get_amap_key().trim().is_empty()
}

#[cfg(feature = "server")]
pub fn set_active_trip(trip: Option<ActiveTrip>) {
    if let Ok(mut guard) = trip_slot().lock() {
        *guard = trip;
    }
}

#[cfg(feature = "server")]
pub fn has_active_trip() -> bool {
    trip_slot()
        .lock()
        .map(|g| g.is_some())
        .unwrap_or(false)
}

pub fn navigate_tool_decl() -> Value {
    json!({
        "name": "navigate",
        "voice": false,
        "description": "Driving navigation and location: plan a route (ETA, distance, traffic lights, turn steps, destination weather via Amap when MAYPHUS_AMAP_KEY is set), check active trip status, stop active navigation, or look up current GPS location.",
        "parameters": {
            "type": "OBJECT",
            "properties": {
                "action": {
                    "type": "STRING",
                    "description": "Operation: 'plan' (start/plan a route; default when destination is given), 'status' (live progress on active trip), 'stop' (cancel active navigation and clear nav card), or 'location' (current GPS coordinates and street address)"
                },
                "destination": {
                    "type": "STRING",
                    "description": "Destination address, place name, or 'lon,lat' (for action='plan')"
                },
                "origin": {
                    "type": "STRING",
                    "description": "Optional origin address or 'lon,lat' (leave empty to use live GPS or configured default city)"
                }
            }
        }
    })
}

pub fn haversine_m(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    let r = 6_371_000.0_f64;
    let dlat = (lat2 - lat1).to_radians();
    let dlon = (lon2 - lon1).to_radians();
    let a = (dlat / 2.0).sin().powi(2)
        + lat1.to_radians().cos() * lat2.to_radians().cos() * (dlon / 2.0).sin().powi(2);
    2.0 * r * a.sqrt().atan2((1.0 - a).sqrt())
}

pub fn parse_lon_lat(raw: &str) -> Option<(f64, f64)> {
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

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedPlace {
    pub lon: f64,
    pub lat: f64,
    pub name: String,
    pub city: String,
    pub address: String,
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

pub fn poi_strongly_matches(query: &str, poi_name: &str) -> bool {
    let nq = normalize_place_text(query);
    if nq.is_empty() {
        return false;
    }
    let np = normalize_place_text(poi_name);
    np.contains(&nq)
}

pub fn parse_amap_poi(poi: &Value) -> Option<ResolvedPlace> {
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

pub fn pick_best_poi(query: &str, pois: &[Value], require_strong: bool) -> Option<ResolvedPlace> {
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
        .trim_end_matches(" City")
        .trim_end_matches(" Province")
}

pub fn format_destination_label(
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

#[cfg(feature = "server")]
async fn amap_regeo_city(client: &reqwest::Client, key: &str, gcj_lonlat: &str) -> Option<String> {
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

#[cfg(feature = "server")]
async fn amap_place_search(
    client: &reqwest::Client,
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

#[cfg(feature = "server")]
async fn amap_geocode_geo(
    client: &reqwest::Client,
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

#[cfg(feature = "server")]
async fn amap_geocode(
    client: &reqwest::Client,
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
    // Try strong local POI match first so generic local places stay in-city,
    // while cross-city queries fall through to nationwide search.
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

#[cfg(feature = "server")]
pub async fn plan_trip(
    client: &reqwest::Client,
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
        let orig_str = origin.trim();
        if orig_str.is_empty() {
            return Err("origin is required when live GPS or MAYPHUS_WEATHER_CITY is not set".into());
        }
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
            "active": true,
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
        "active": false,
        "provider": "fallback",
        "destination": dest,
        "summary": "Set MAYPHUS_AMAP_KEY for live driving ETA & traffic.",
        "next_steps": [],
        "weather": weather,
    }))
}

#[cfg(feature = "server")]
pub async fn describe_location(
    client: &reqwest::Client,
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

#[cfg(feature = "server")]
pub fn active_trip_snapshot() -> Value {
    let Ok(guard) = trip_slot().lock() else {
        return json!({ "ok": false, "error": "trip lock poisoned" });
    };
    let Some(trip) = guard.as_ref() else {
        return json!({ "ok": true, "active": false, "summary": "No active trip." });
    };
    let rem_km = (trip.remaining_m / 100.0).round() / 10.0;
    let next_instr = trip
        .steps
        .get(trip.current_step)
        .map(|s| s.instruction.clone())
        .unwrap_or_default();
    json!({
        "ok": true,
        "active": true,
        "destination": trip.destination,
        "remaining_km": rem_km,
        "eta_min": trip.eta_min,
        "summary": format!("{rem_km:.1} km left"),
        "next_steps": if next_instr.is_empty() { vec![] } else { vec![next_instr] },
    })
}

#[cfg(feature = "server")]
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

#[cfg(feature = "server")]
pub fn record_location_fix(lon_lat: &str) -> Option<Value> {
    let trimmed = lon_lat.trim();
    if trimmed.is_empty() || parse_lon_lat(trimmed).is_none() {
        return None;
    }
    set_origin_lonlat(trimmed);
    if has_active_trip() {
        check_active_trip_status(trimmed).ok()
    } else {
        None
    }
}

#[cfg(feature = "server")]
pub struct NavigationModule;

#[cfg(feature = "server")]
impl mayphus::node::Module for NavigationModule {
    fn tool_decls(&self) -> Vec<Value> {
        vec![navigate_tool_decl()]
    }

    fn handles(&self, tool_name: &str) -> bool {
        tool_name == "navigate"
    }

    fn execute(
        &self,
        state: &AppState,
        _tool_name: &str,
        args: &Value,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Value> + Send>> {
        let state = state.clone();
        let args = args.clone();
        Box::pin(async move { execute_navigate_tool(&state, &args).await })
    }

    fn routes(&self) -> axum::Router<AppState> {
        routes()
    }
}

#[cfg(feature = "server")]
pub async fn execute_navigate_tool(state: &AppState, args: &Value) -> Value {
    let dest = args
        .get("destination")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let raw_action = args
        .get("action")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let action = match raw_action.as_deref() {
        Some(a) => a,
        None if !dest.is_empty() => "plan",
        None => "status",
    };

    match action {
        "plan" | "start" | "trip" | "route" => {
            let origin_arg = args
                .get("origin")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let live_gps = get_origin_lonlat();
            let use_live = origin_arg.is_empty()
                || matches!(
                    origin_arg.to_ascii_lowercase().as_str(),
                    "current" | "here" | "my location" | "current location" | "gps"
                )
                || (!live_gps.trim().is_empty() && origin_arg.contains(','));
            let origin = if use_live && !live_gps.trim().is_empty() {
                live_gps
            } else if !origin_arg.is_empty()
                && !matches!(
                    origin_arg.to_ascii_lowercase().as_str(),
                    "current" | "here" | "my location" | "current location" | "gps"
                )
            {
                origin_arg.to_string()
            } else {
                state.config.weather_city.clone().unwrap_or_default()
            };
            let amap_key = get_amap_key();
            match plan_trip(&state.http, &origin, dest, &amap_key).await {
                Ok(v) => v,
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        "location" | "where" => {
            let origin = get_origin_lonlat();
            let amap_key = get_amap_key();
            match describe_location(&state.http, &origin, &amap_key).await {
                Ok(v) => v,
                Err(e) => json!({ "ok": false, "error": e }),
            }
        }
        "status" => {
            let origin = get_origin_lonlat();
            if origin.trim().is_empty() {
                active_trip_snapshot()
            } else {
                match check_active_trip_status(&origin) {
                    Ok(v) => v,
                    Err(e) => json!({ "ok": false, "error": e }),
                }
            }
        }
        "stop" | "cancel" => {
            set_active_trip(None);
            json!({ "ok": true, "active": false, "clearCard": true })
        }
        other => json!({
            "ok": false,
            "error": format!("unknown navigate action '{other}' (use plan, status, stop, or location)")
        }),
    }
}

#[cfg(feature = "server")]
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocationPushRequest {
    pub lon_lat: Option<String>,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
}

#[cfg(feature = "server")]
pub fn routes() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/api/navigation/status", axum::routing::get(handle_nav_status))
        .route(
            "/api/navigation/location",
            axum::routing::post(handle_nav_location),
        )
        .route("/api/navigation/stop", axum::routing::post(handle_nav_stop))
}

#[cfg(feature = "server")]
async fn handle_nav_status() -> impl axum::response::IntoResponse {
    use axum::{http::StatusCode, Json};
    let mut snap = active_trip_snapshot();
    if let Some(obj) = snap.as_object_mut() {
        let origin = get_origin_lonlat();
        if !origin.is_empty() {
            obj.insert("origin".into(), json!(origin));
        }
        obj.insert("configured".into(), json!(is_configured()));
    }
    (StatusCode::OK, Json(snap))
}

#[cfg(feature = "server")]
async fn handle_nav_location(
    axum::extract::State(state): axum::extract::State<AppState>,
    axum::Json(req): axum::Json<LocationPushRequest>,
) -> impl axum::response::IntoResponse {
    use axum::{http::StatusCode, response::IntoResponse, Json};
    let lon_lat = if let Some(raw) = req.lon_lat.as_deref().map(str::trim).filter(|s| !s.is_empty())
    {
        raw.to_string()
    } else if let (Some(lat), Some(lon)) = (req.lat, req.lon) {
        format!("{lon:.6},{lat:.6}")
    } else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "lonLat or lat+lon is required" })),
        )
            .into_response();
    };
    if parse_lon_lat(&lon_lat).is_none() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "invalid coordinates; expected 'lon,lat'" })),
        )
            .into_response();
    }
    let status = record_location_fix(&lon_lat);
    let mut out = json!({
        "ok": true,
        "active": has_active_trip(),
        "origin": lon_lat,
    });
    if let Some(st) = status {
        if let Some(cue) = st.get("cue").cloned().filter(|v| !v.is_null()) {
            out["cue"] = cue;
        }
        if let Some(card) = state.ui.build_tool_card("navigate", &st) {
            spawn_display_forward(&state, "display_show_card", card.clone());
            out["card"] = card;
        }
        out["status"] = st;
    }
    (StatusCode::OK, Json(out)).into_response()
}

#[cfg(feature = "server")]
async fn handle_nav_stop(
    axum::extract::State(state): axum::extract::State<AppState>,
) -> impl axum::response::IntoResponse {
    use axum::{http::StatusCode, Json};
    set_active_trip(None);
    spawn_display_forward(&state, "display_clear_card", json!({}));
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "active": false, "clearCard": true })),
    )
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
        assert!(matches!(
            update_trip(&mut trip, 30.2400, 120.1600),
            TripEvent::OffRoute { .. }
        ));

        // Reach step 0 end -> Advance to step 1
        assert!(matches!(
            update_trip(&mut trip, 30.2500, 120.1600),
            TripEvent::Advance { step_idx: 1, .. }
        ));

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
                "name": "Changsha Stinky Tofu (College Rd)",
                "location": "120.1300,30.2800",
                "cityname": "Hangzhou City",
                "address": []
            }),
            json!({
                "name": "Starbucks (Lakeside)",
                "location": "120.1620,30.2530",
                "cityname": "Hangzhou City",
                "pname": "Zhejiang Province",
                "address": "Yan'an Rd"
            }),
        ];
        assert!(!poi_strongly_matches("Changsha University", "Changsha Stinky Tofu (College Rd)"));
        assert!(pick_best_poi("Changsha University", &pois, true).is_none());
        let sb = pick_best_poi("Starbucks", &pois, true).expect("local strong match");
        assert_eq!(sb.name, "Starbucks (Lakeside)");
        assert_eq!(sb.city, "Hangzhou City");

        // Nationwide search allows fallback to top POI when not strongly matching.
        let top = pick_best_poi("Wuxue Hubei", &pois, false).expect("nationwide fallback");
        assert_eq!(top.address, "");
    }

    #[test]
    fn formats_destination_label_and_eta() {
        let same_city = ResolvedPlace {
            lon: 120.16,
            lat: 30.25,
            name: "West Lake".into(),
            city: "Hangzhou City".into(),
            address: "".into(),
        };
        assert_eq!(
            format_destination_label("West Lake", &same_city, Some("Hangzhou City")),
            "West Lake"
        );

        let cross_city = ResolvedPlace {
            lon: 113.03,
            lat: 28.25,
            name: "Changsha University".into(),
            city: "Changsha City".into(),
            address: "98 Hongshan Rd".into(),
        };
        assert_eq!(
            format_destination_label("Changsha University", &cross_city, Some("Hangzhou City")),
            "Changsha University"
        );

        let cross_no_city_in_name = ResolvedPlace {
            lon: 115.54,
            lat: 29.84,
            name: "Wuxue North Station".into(),
            city: "Huanggang City".into(),
            address: "".into(),
        };
        assert_eq!(
            format_destination_label("Wuxue North Station", &cross_no_city_in_name, Some("Hangzhou City")),
            "Wuxue North Station (Huanggang City)"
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

    #[cfg(feature = "server")]
    #[tokio::test]
    async fn navigation_skill_stop_and_status_work() {
        use mayphus::node::Module;

        let dir =
            std::env::temp_dir().join(format!("mayphus-nav-skill-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store =
            std::sync::Arc::new(mayphus::store::NodeStore::open(&dir).expect("store"));
        let mut cfg = mayphus::config::NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        let state = mayphus::node::AppState::new(cfg, store);

        set_active_trip(None);
        let st = NavigationModule
            .execute(&state, "navigate", &json!({ "action": "status" }))
            .await;
        assert_eq!(st["ok"], true);
        assert_eq!(st["active"], false);

        set_active_trip(Some(ActiveTrip {
            destination: "West Lake".into(),
            steps: vec![RouteStep {
                instruction: "Head north".into(),
                end_lat: 30.26,
                end_lon: 120.16,
                distance_m: 500.0,
            }],
            current_step: 0,
            last_announced_step: None,
            initial_eta_min: 4,
            eta_min: 4,
            total_distance_m: 500.0,
            remaining_m: 500.0,
        }));
        assert!(has_active_trip());

        let stop = NavigationModule
            .execute(&state, "navigate", &json!({ "action": "stop" }))
            .await;
        assert_eq!(stop["ok"], true);
        assert_eq!(stop["active"], false);
        assert_eq!(stop["clearCard"], true);
        assert!(!has_active_trip());

        let bad = NavigationModule
            .execute(&state, "navigate", &json!({ "action": "bogus" }))
            .await;
        assert_eq!(bad["ok"], false);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
