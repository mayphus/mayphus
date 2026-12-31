//! Local Apple Photos bridge (`photos_show` & `photos_control`) powered by `osxphotos`.
//! Attached on nodes advertising `"photos"` (e.g. MacBook peer connected to `pb62`).
//! Uses Apple's pre-rendered JPEG derivatives first (falling back to macOS `sips` HEIC->JPEG)
//! so Photo #1 appears on TV/OLED immediately while subsequent slides convert in the background.

use crate::a2ui::build_picture_surface;
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use mayphus::client::NodeClient;
use mayphus::node::ToolExecutor;
use mayphus::NodeRunOptions;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::{mpsc, Mutex};
use tracing::{info, warn};

const MAX_INLINE_JPEG_BYTES: usize = 450 * 1024;
const MIN_DERIVATIVE_BYTES: u64 = 10 * 1024;
const MAX_DERIVATIVE_BYTES: u64 = 480 * 1024;

static SLIDE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub struct PhotoItem {
    pub uuid: String,
    pub path: Option<String>,
    pub path_edited: Option<String>,
    pub derivatives: Vec<String>,
    pub date_label: String,
    pub place_label: String,
    pub persons: Vec<String>,
    pub title: String,
}

#[derive(Debug)]
enum SlideCmd {
    Next,
    Prev,
    Pause,
    Resume,
    Stop,
}

struct ActiveSlideshow {
    cmd_tx: mpsc::UnboundedSender<SlideCmd>,
    total: usize,
    interval_secs: u64,
    query_summary: String,
    index: Arc<AtomicU64>,
    paused: Arc<std::sync::atomic::AtomicBool>,
}

struct PhotosController {
    hub_url: Option<String>,
    admin_token: String,
    active: Mutex<Option<ActiveSlideshow>>,
}

impl PhotosController {
    fn new(hub_url: Option<String>, admin_token: String) -> Self {
        Self {
            hub_url,
            admin_token,
            active: Mutex::new(None),
        }
    }

    fn hub_client(&self) -> Option<NodeClient> {
        let base = self.hub_url.as_deref()?.trim();
        if base.is_empty() {
            return None;
        }
        NodeClient::new(base.to_string(), self.admin_token.clone(), 15).ok()
    }

    async fn stop_active(&self) -> bool {
        let prev = self.active.lock().await.take();
        if let Some(s) = prev {
            let _ = s.cmd_tx.send(SlideCmd::Stop);
            true
        } else {
            false
        }
    }
}

pub fn resolve_osxphotos_bin() -> PathBuf {
    if let Ok(explicit) = std::env::var("MAYPHUS_OSXPHOTOS_BIN") {
        let p = PathBuf::from(explicit.trim());
        if p.is_file() {
            return p;
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let local = PathBuf::from(&home).join(".local/bin/osxphotos");
        if local.is_file() {
            return local;
        }
    }
    let brew = PathBuf::from("/opt/homebrew/bin/osxphotos");
    if brew.is_file() {
        return brew;
    }
    PathBuf::from("osxphotos")
}

pub fn build_osxphotos_query_args(args: &Value) -> Vec<String> {
    let mut cli = vec![
        "query".to_string(),
        "--json".to_string(),
        "--only-photos".to_string(),
        "--not-hidden".to_string(),
        "--not-missing".to_string(),
    ];
    let push_opt = |cli: &mut Vec<String>, flag: &str, key: &str| {
        if let Some(val) = args.get(key) {
            if let Some(s) = val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                cli.push(flag.to_string());
                cli.push(s.to_string());
            } else if let Some(n) = val.as_i64() {
                cli.push(flag.to_string());
                cli.push(n.to_string());
            } else if let Some(arr) = val.as_array() {
                for item in arr {
                    if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        cli.push(flag.to_string());
                        cli.push(s.to_string());
                    }
                }
            }
        }
    };
    push_opt(&mut cli, "--person", "person");
    push_opt(&mut cli, "--year", "year");
    push_opt(&mut cli, "--place", "place");
    push_opt(&mut cli, "--album", "album");
    push_opt(&mut cli, "--label", "label");
    push_opt(&mut cli, "--keyword", "keyword");
    push_opt(&mut cli, "--from-date", "fromDate");
    push_opt(&mut cli, "--to-date", "toDate");
    if args.get("favorite").and_then(Value::as_bool) == Some(true) {
        cli.push("--favorite".to_string());
    }
    cli
}

pub fn parse_osxphotos_json(raw: &str) -> Result<Vec<PhotoItem>, String> {
    let arr: Vec<Value> =
        serde_json::from_str(raw).map_err(|e| format!("failed to parse osxphotos JSON: {e}"))?;
    let mut items = Vec::with_capacity(arr.len());
    for obj in arr {
        let uuid = obj
            .get("uuid")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if uuid.is_empty() {
            continue;
        }
        let path = obj
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let path_edited = obj
            .get("path_edited")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let derivatives: Vec<String> = obj
            .get("path_derivatives")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();
        if path.is_none() && path_edited.is_none() && derivatives.is_empty() {
            continue;
        }
        let raw_date = obj
            .get("date")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let date_label = raw_date
            .split('T')
            .next()
            .unwrap_or(raw_date)
            .trim()
            .to_string();
        let place_label = obj
            .pointer("/place/name")
            .and_then(Value::as_str)
            .or_else(|| obj.pointer("/place/names/city/0").and_then(Value::as_str))
            .or_else(|| obj.pointer("/place/names/area_of_interest/0").and_then(Value::as_str))
            .unwrap_or("")
            .trim()
            .to_string();
        let persons: Vec<String> = obj
            .get("persons")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && *s != "_UNKNOWN_")
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();
        let title = obj
            .get("title")
            .and_then(Value::as_str)
            .or_else(|| obj.get("description").and_then(Value::as_str))
            .unwrap_or("")
            .trim()
            .to_string();
        items.push(PhotoItem {
            uuid,
            path,
            path_edited,
            derivatives,
            date_label,
            place_label,
            persons,
            title,
        });
    }
    // Sort newest first by ISO date string.
    items.sort_by(|a, b| b.date_label.cmp(&a.date_label));
    Ok(items)
}

/// Prefer Apple's pre-generated JPEG derivatives (instant read, zero HEIC transcoding).
pub fn pick_fast_jpeg_derivative(derivatives: &[String]) -> Option<PathBuf> {
    let mut best: Option<(u64, PathBuf)> = None;
    for raw in derivatives {
        let p = PathBuf::from(raw);
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(ext.as_str(), "jpg" | "jpeg") {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&p) else {
            continue;
        };
        let sz = meta.len();
        if (MIN_DERIVATIVE_BYTES..=MAX_DERIVATIVE_BYTES).contains(&sz)
            && best.as_ref().map(|(b, _)| sz > *b).unwrap_or(true)
        {
            best = Some((sz, p));
        }
    }
    best.map(|(_, p)| p)
}

async fn transcode_to_jpeg_sips(src: &Path, max_px: u32, quality: u32) -> Result<Vec<u8>, String> {
    let seq = SLIDE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = std::env::temp_dir().join(format!("mayphus-photo-{}-{seq}.jpg", std::process::id()));
    let out = Command::new("/usr/bin/sips")
        .arg("-s")
        .arg("format")
        .arg("jpeg")
        .arg("-s")
        .arg("formatOptions")
        .arg(quality.to_string())
        .arg("-Z")
        .arg(max_px.to_string())
        .arg(src)
        .arg("--out")
        .arg(&tmp)
        .output()
        .await
        .map_err(|e| format!("sips failed: {e}"))?;
    let bytes = std::fs::read(&tmp);
    let _ = std::fs::remove_file(&tmp);
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("sips exit {}: {}", out.status, stderr.trim()));
    }
    bytes.map_err(|e| format!("read transcoded jpeg failed: {e}"))
}

async fn prepare_photo_data_uri(item: &PhotoItem) -> Result<String, String> {
    // 1. Instant path: existing Apple JPEG derivative.
    if let Some(deriv) = pick_fast_jpeg_derivative(&item.derivatives) {
        if let Ok(bytes) = std::fs::read(&deriv) {
            if !bytes.is_empty() && bytes.len() <= MAX_INLINE_JPEG_BYTES {
                return Ok(format!("data:image/jpeg;base64,{}", B64.encode(&bytes)));
            }
        }
    }
    // 2. Direct small JPEG original/edited file.
    let source = item
        .path_edited
        .as_deref()
        .or(item.path.as_deref())
        .or_else(|| item.derivatives.first().map(String::as_str))
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .ok_or_else(|| format!("photo {} file not found on disk", item.uuid))?;

    let ext = source
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(ext.as_str(), "jpg" | "jpeg") {
        if let Ok(meta) = std::fs::metadata(&source) {
            if meta.len() > 0 && meta.len() as usize <= MAX_INLINE_JPEG_BYTES {
                if let Ok(bytes) = std::fs::read(&source) {
                    return Ok(format!("data:image/jpeg;base64,{}", B64.encode(&bytes)));
                }
            }
        }
    }

    // 3. Hardware-accelerated ImageIO transcode via macOS `sips`.
    let mut bytes = transcode_to_jpeg_sips(&source, 1600, 78).await?;
    if bytes.len() > MAX_INLINE_JPEG_BYTES {
        bytes = transcode_to_jpeg_sips(&source, 1200, 68).await?;
    }
    if bytes.is_empty() {
        return Err("empty transcoded JPEG".into());
    }
    Ok(format!("data:image/jpeg;base64,{}", B64.encode(&bytes)))
}

fn build_slide_card(item: &PhotoItem, idx: usize, total: usize, data_uri: &str) -> Value {
    let title = if !item.title.is_empty() {
        item.title.clone()
    } else if !item.place_label.is_empty() {
        item.place_label.clone()
    } else if !item.persons.is_empty() {
        item.persons.join(" · ")
    } else if !item.date_label.is_empty() {
        item.date_label.clone()
    } else {
        "Apple Photos".to_string()
    };

    let mut sub_parts = vec![format!("{} / {}", idx + 1, total)];
    if !item.date_label.is_empty() && item.date_label != title {
        sub_parts.push(item.date_label.clone());
    }
    if !item.place_label.is_empty() && item.place_label != title {
        sub_parts.push(item.place_label.clone());
    }
    if !item.persons.is_empty() {
        let joined = item.persons.join(", ");
        if joined != title {
            sub_parts.push(joined);
        }
    }
    let subtitle = sub_parts.join(" · ");
    let seq = SLIDE_SEQ.fetch_add(1, Ordering::Relaxed);
    let cid = format!("photos-slide-{seq}");
    let mut card = build_picture_surface(
        &title,
        &subtitle,
        Some(data_uri),
        &title,
        "#F59E0B",
        60,
        Some(&cid),
    );
    card["sticky"] = json!(total > 1);
    card["ttlSecs"] = json!(if total > 1 { 0 } else { 60 });
    card
}

async fn run_osxphotos_query(args: &Value) -> Result<Vec<PhotoItem>, String> {
    let bin = resolve_osxphotos_bin();
    let cli_args = build_osxphotos_query_args(args);
    let mut cmd = Command::new(&bin);
    cmd.args(&cli_args).kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(20), cmd.output())
        .await
        .map_err(|_| {
            "osxphotos query timed out (check macOS Privacy & Security -> Photos / Full Disk Access for mayphus)"
                .to_string()
        })?
        .map_err(|e| format!("failed to run osxphotos ({}): {e}", bin.display()))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let msg = stderr.trim();
        if msg.contains("Error copying") || msg.contains("Operation not permitted") {
            return Err(
                "MacBook Photos library access denied by macOS privacy (grant Full Disk Access to mayphus in System Settings -> Privacy & Security -> Full Disk Access)".into(),
            );
        }
        return Err(format!(
            "osxphotos failed ({}): {}",
            out.status,
            msg.chars().take(240).collect::<String>()
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    parse_osxphotos_json(&stdout)
}

async fn run_osxphotos_people() -> Result<Value, String> {
    let bin = resolve_osxphotos_bin();
    let mut cmd = Command::new(&bin);
    cmd.args(["persons", "--json"]).kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(20), cmd.output())
        .await
        .map_err(|_| {
            "osxphotos persons timed out (check macOS Privacy & Security -> Photos / Full Disk Access for mayphus)"
                .to_string()
        })?
        .map_err(|e| format!("failed to run osxphotos: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let msg = stderr.trim();
        if msg.contains("Error copying") || msg.contains("Operation not permitted") {
            return Err(
                "MacBook Photos library access denied by macOS privacy (grant Full Disk Access to mayphus in System Settings -> Privacy & Security -> Full Disk Access)".into(),
            );
        }
        return Err(format!("osxphotos persons failed: {msg}"));
    }
    let val: Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| format!("parse persons json failed: {e}"))?;
    Ok(val)
}

async fn handle_photos_show(ctrl: Arc<PhotosController>, args: Value) -> Result<Value, String> {
    let mut query_args = args.clone();
    // If caller passed a free-form `query` without specific fields, try `--label` first, then `--place` / `--keyword`.
    let free_query = args
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);

    let mut items = if let Some(ref fq) = free_query {
        let has_specific = ["person", "year", "place", "album", "label", "keyword"]
            .iter()
            .any(|k| args.get(*k).is_some());
        if has_specific {
            run_osxphotos_query(&query_args).await?
        } else {
            let mut found = Vec::new();
            for field in ["place", "person", "label", "keyword", "album"] {
                if let Some(obj) = query_args.as_object_mut() {
                    for f in ["place", "person", "label", "keyword", "album"] {
                        obj.remove(f);
                    }
                    obj.insert(field.to_string(), json!(fq));
                }
                if let Ok(res) = run_osxphotos_query(&query_args).await {
                    if !res.is_empty() {
                        found = res;
                        break;
                    }
                }
            }
            found
        }
    } else {
        run_osxphotos_query(&query_args).await?
    };

    if items.is_empty() {
        return Ok(json!({
            "ok": false,
            "count": 0,
            "error": "No matching local Apple Photos found for that query"
        }));
    }

    let shuffle = args.get("shuffle").and_then(Value::as_bool).unwrap_or(false);
    if shuffle && items.len() > 1 {
        let seed = mayphus::node::now_unix_ms() as u64;
        for i in (1..items.len()).rev() {
            let j = (seed.wrapping_mul(6364136223846793005).wrapping_add(i as u64) as usize)
                % (i + 1);
            items.swap(i, j);
        }
    }

    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(12)
        .clamp(1, 30) as usize;
    items.truncate(limit);
    let total = items.len();
    let interval_secs = args
        .get("intervalSecs")
        .and_then(Value::as_u64)
        .unwrap_or(8)
        .clamp(4, 30);

    let return_image_only = args
        .get("returnImageOnly")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if return_image_only {
        let first_uri = prepare_photo_data_uri(&items[0]).await?;
        let item = &items[0];
        return Ok(json!({
            "ok": true,
            "count": total,
            "imageUrl": first_uri,
            "title": item.title,
            "dateLabel": item.date_label,
            "placeLabel": item.place_label,
        }));
    }

    // Stop any previous slideshow before starting the new one.
    ctrl.stop_active().await;

    // Immediately convert and display Photo #1 for instant visual feedback.
    let first_uri = prepare_photo_data_uri(&items[0]).await?;
    let first_card = build_slide_card(&items[0], 0, total, &first_uri);

    let summary_parts: Vec<String> = ["person", "year", "place", "label", "album", "keyword", "query"]
        .iter()
        .filter_map(|k| {
            args.get(*k).and_then(|v| {
                v.as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .or_else(|| v.as_i64().map(|n| n.to_string()))
            })
        })
        .collect();
    let query_summary = if summary_parts.is_empty() {
        "recent photos".to_string()
    } else {
        summary_parts.join(" ")
    };

    if total > 1 {
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<SlideCmd>();
        let index_atomic = Arc::new(AtomicU64::new(0));
        let paused_atomic = Arc::new(std::sync::atomic::AtomicBool::new(false));
        *ctrl.active.lock().await = Some(ActiveSlideshow {
            cmd_tx,
            total,
            interval_secs,
            query_summary: query_summary.clone(),
            index: index_atomic.clone(),
            paused: paused_atomic.clone(),
        });

        let hub_client = ctrl.hub_client();
        let slides = items.clone();
        tokio::spawn(async move {
            let mut idx: usize = 0;
            let mut paused = false;
            loop {
                let next_idx_preview = (idx + 1) % slides.len();
                let pre_uri = prepare_photo_data_uri(&slides[next_idx_preview]).await.ok();

                let cmd = if paused {
                    cmd_rx.recv().await
                } else {
                    match tokio::time::timeout(Duration::from_secs(interval_secs), cmd_rx.recv())
                        .await
                    {
                        Ok(c) => c,
                        Err(_) => Some(SlideCmd::Next),
                    }
                };

                let advance_to = match cmd {
                    Some(SlideCmd::Stop) | None => break,
                    Some(SlideCmd::Pause) => {
                        paused = true;
                        paused_atomic.store(true, Ordering::Relaxed);
                        continue;
                    }
                    Some(SlideCmd::Resume) => {
                        paused = false;
                        paused_atomic.store(false, Ordering::Relaxed);
                        continue;
                    }
                    Some(SlideCmd::Next) => (idx + 1) % slides.len(),
                    Some(SlideCmd::Prev) => (idx + slides.len() - 1) % slides.len(),
                };

                idx = advance_to;
                index_atomic.store(idx as u64, Ordering::Relaxed);
                let uri = if idx == next_idx_preview {
                    match pre_uri {
                        Some(u) => Ok(u),
                        None => prepare_photo_data_uri(&slides[idx]).await,
                    }
                } else {
                    prepare_photo_data_uri(&slides[idx]).await
                };
                match uri {
                    Ok(u) => {
                        let card = build_slide_card(&slides[idx], idx, slides.len(), &u);
                        if let Some(ref client) = hub_client {
                            if let Err(err) = client.post_json("/api/display/card", Some(&card)).await {
                                warn!("photos slideshow push slide {}/{} failed: {err}", idx + 1, slides.len());
                            }
                        }
                    }
                    Err(err) => {
                        warn!("photos slideshow prepare slide {} failed: {err}", idx + 1);
                    }
                }
            }
            info!("photos slideshow stopped");
        });
    }

    info!(
        "photos_show: matched {total} photo(s) for '{query_summary}' (interval={interval_secs}s)"
    );
    Ok(json!({
        "ok": true,
        "count": total,
        "shown": 1,
        "slideshow": total > 1,
        "intervalSecs": interval_secs,
        "query": query_summary,
        "a2uiCard": first_card
    }))
}

async fn handle_photos_control(ctrl: Arc<PhotosController>, args: Value) -> Result<Value, String> {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("status")
        .trim()
        .to_ascii_lowercase();
    match action.as_str() {
        "people" | "persons" => {
            let people = run_osxphotos_people().await?;
            Ok(json!({ "ok": true, "people": people }))
        }
        "stop" | "close" | "clear" => {
            let stopped = ctrl.stop_active().await;
            if let Some(client) = ctrl.hub_client() {
                let _ = client.post_json("/api/display/clear", None).await;
            }
            Ok(json!({ "ok": true, "stopped": stopped, "clearCard": true }))
        }
        "next" | "prev" | "previous" | "pause" | "resume" => {
            let guard = ctrl.active.lock().await;
            let Some(ref active) = *guard else {
                return Ok(json!({ "ok": false, "error": "No active photo slideshow" }));
            };
            let cmd = match action.as_str() {
                "next" => SlideCmd::Next,
                "prev" | "previous" => SlideCmd::Prev,
                "pause" => SlideCmd::Pause,
                _ => SlideCmd::Resume,
            };
            let _ = active.cmd_tx.send(cmd);
            Ok(json!({
                "ok": true,
                "action": action,
                "total": active.total,
            }))
        }
        _ => {
            let guard = ctrl.active.lock().await;
            match guard.as_ref() {
                Some(active) => Ok(json!({
                    "ok": true,
                    "active": true,
                    "index": active.index.load(Ordering::Relaxed) + 1,
                    "total": active.total,
                    "paused": active.paused.load(Ordering::Relaxed),
                    "intervalSecs": active.interval_secs,
                    "query": active.query_summary,
                })),
                None => Ok(json!({ "ok": true, "active": false })),
            }
        }
    }
}

/// Attach `photos_show` and `photos_control` when `"photos"` is enabled in `config.features`.
pub fn attach(opts: &mut NodeRunOptions) {
    if !opts.config.features.iter().any(|f| f == "photos") {
        return;
    }
    let hub_url = std::env::var("MAYPHUS_STATUS_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| opts.config.peers.first().cloned());
    let ctrl = Arc::new(PhotosController::new(
        hub_url.clone(),
        opts.config.admin_token.clone(),
    ));

    let decls = vec![
        json!({
            "name": "photos_show",
            "description": "Search the MacBook's Apple Photos library via osxphotos and immediately display matching photos on the TV / OLED displays (Photo #1 appears right away, followed by an automatic slideshow). Filter by person, year, place, label (Apple Vision tags like 'dog', 'beach', 'giraffe'), album, keyword, favorite, or free-form query.",
            "parameters": {
                "type": "object",
                "properties": {
                    "person": { "type": "string", "description": "Named person in Apple Photos" },
                    "year": { "type": "string", "description": "4-digit year (e.g. '2025', '2026')" },
                    "place": { "type": "string", "description": "City, country, or landmark name" },
                    "label": { "type": "string", "description": "Apple Photos visual subject label (e.g. 'dog', 'cat', 'beach', 'panda')" },
                    "album": { "type": "string", "description": "Album name" },
                    "keyword": { "type": "string", "description": "Photo keyword" },
                    "query": { "type": "string", "description": "General search term if category is uncertain" },
                    "favorite": { "type": "boolean", "description": "Only favorite photos" },
                    "fromDate": { "type": "string", "description": "Start ISO date (e.g. '2025-01-01')" },
                    "toDate": { "type": "string", "description": "End ISO date (e.g. '2025-12-31')" },
                    "limit": { "type": "integer", "description": "Max slides (default 12, max 30)" },
                    "intervalSecs": { "type": "integer", "description": "Seconds per slide (default 8)" },
                    "shuffle": { "type": "boolean", "description": "Shuffle order instead of newest first" }
                }
            }
        }),
        json!({
            "name": "photos_control",
            "description": "Control an active Apple Photos slideshow (next, prev, pause, resume, stop, status) or list named people ('people') in the library.",
            "parameters": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "description": "next | prev | pause | resume | stop | status | people" }
                },
                "required": ["action"]
            }
        }),
    ];

    for decl in decls {
        if let Some(name) = decl.get("name").and_then(Value::as_str) {
            if !opts
                .local_tools
                .iter()
                .any(|t| t.get("name").and_then(Value::as_str) == Some(name))
            {
                opts.local_tools.push(decl);
            }
        }
    }

    let base_exec = opts.tool_executor.take();
    let ctrl_exec = ctrl.clone();
    let wrapped: ToolExecutor = Arc::new(move |name: String, args: Value| {
        let ctrl_bg = ctrl_exec.clone();
        let base = base_exec.clone();
        Box::pin(async move {
            match name.as_str() {
                "photos_show" => handle_photos_show(ctrl_bg, args).await,
                "photos_control" => handle_photos_control(ctrl_bg, args).await,
                _ => {
                    if let Some(exec) = base {
                        exec(name, args).await
                    } else {
                        Err(format!("Unknown local tool: {name}"))
                    }
                }
            }
        })
    });
    opts.tool_executor = Some(wrapped);
    info!(
        "Apple Photos bridge enabled (osxphotos={}, hub={:?})",
        resolve_osxphotos_bin().display(),
        hub_url
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_osxphotos_query_flags_cleanly() {
        let cli = build_osxphotos_query_args(&json!({
            "person": "Baby",
            "year": 2025,
            "place": "Hangzhou",
            "favorite": true,
        }));
        assert!(cli.contains(&"--json".to_string()));
        assert!(cli.contains(&"--only-photos".to_string()));
        assert!(cli.contains(&"--not-missing".to_string()));
        assert!(cli.contains(&"--person".to_string()));
        assert!(cli.contains(&"Baby".to_string()));
        assert!(cli.contains(&"--year".to_string()));
        assert!(cli.contains(&"2025".to_string()));
        assert!(cli.contains(&"--place".to_string()));
        assert!(cli.contains(&"Hangzhou".to_string()));
        assert!(cli.contains(&"--favorite".to_string()));
    }

    #[test]
    fn parses_osxphotos_json_and_sorts_newest_first() {
        let sample = r#"[
            {
                "uuid": "u1",
                "path": "/tmp/a.heic",
                "path_derivatives": ["/tmp/a_deriv.jpeg"],
                "date": "2024-05-01T10:00:00+08:00",
                "place": { "name": "Tokyo, Japan" },
                "persons": ["_UNKNOWN_", "Mayphus"]
            },
            {
                "uuid": "u2",
                "path": "/tmp/b.heic",
                "path_derivatives": [],
                "date": "2026-12-30T11:00:00+08:00",
                "place": { "name": "Hangzhou, China" },
                "persons": ["Baby"]
            }
        ]"#;
        let items = parse_osxphotos_json(sample).expect("parse");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].uuid, "u2");
        assert_eq!(items[0].date_label, "2026-12-30");
        assert_eq!(items[0].place_label, "Hangzhou, China");
        assert_eq!(items[1].persons, vec!["Mayphus"]);
    }
}
