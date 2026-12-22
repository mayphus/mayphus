use crate::config::NodeConfig;
use crate::gemini::synthesize_gemini_tts_wav;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::Mutex;

static ACTIVE_AUDIO_PID: Mutex<Option<u32>> = Mutex::const_new(None);
static ACTIVE_MEDIA_PID: Mutex<Option<u32>> = Mutex::const_new(None);
static ACTIVE_MEDIA_TITLE: Mutex<Option<String>> = Mutex::const_new(None);
static ACTIVE_MEDIA_KIND: Mutex<Option<&'static str>> = Mutex::const_new(None);
static ACTIVE_MEDIA_PATH: Mutex<Option<String>> = Mutex::const_new(None);
static ACTIVE_MEDIA_COLLECTION: Mutex<Option<String>> = Mutex::const_new(None);
static ACTIVE_MEDIA_POS: Mutex<(f64, f64)> = Mutex::const_new((0.0, 0.0));
static MEDIA_PROGRESS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static TTS_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MediaProgressEntry {
    pub collection_key: Option<String>,
    pub path: String,
    pub title: String,
    pub media_kind: String,
    pub position_sec: f64,
    pub duration_sec: f64,
    pub completed: bool,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MediaProgressStore {
    #[serde(default)]
    pub last_played: Option<MediaProgressEntry>,
    #[serde(default)]
    pub collections: HashMap<String, MediaProgressEntry>,
    #[serde(default)]
    pub files: HashMap<String, MediaProgressEntry>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LocalMediaSelection {
    pub path: String,
    pub title: String,
    pub media_kind: &'static str,
    pub collection_key: Option<String>,
    pub resume_sec: f64,
    pub advanced_next: bool,
}

pub fn media_progress_path() -> PathBuf {
    if let Ok(p) = std::env::var("MAYPHUS_MEDIA_PROGRESS_PATH") {
        let p = p.trim();
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    if let Ok(dir) = std::env::var("MAYPHUS_DATA_DIR") {
        let dir = dir.trim();
        if !dir.is_empty() {
            return PathBuf::from(dir).join("media-progress.json");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let home = home.trim();
        if !home.is_empty() {
            return PathBuf::from(home).join(".mayphus").join("media-progress.json");
        }
    }
    PathBuf::from("/tmp/mayphus-media-progress.json")
}

pub fn load_media_progress_from(path: &Path) -> MediaProgressStore {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return MediaProgressStore::default();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

pub fn load_media_progress() -> MediaProgressStore {
    load_media_progress_from(&media_progress_path())
}

pub fn save_media_progress_to(path: &Path, store: &MediaProgressStore) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    let tmp = path.with_extension("json.tmp");
    let data = serde_json::to_string_pretty(store).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, data).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    Ok(())
}

fn now_unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn is_media_completed(position_sec: f64, duration_sec: f64, force_completed: bool) -> bool {
    if force_completed {
        return true;
    }
    duration_sec > 10.0 && ((position_sec / duration_sec) >= 0.90 || (duration_sec - position_sec) <= 15.0)
}

fn record_media_progress_at(
    store_path: &Path,
    media_path: &str,
    title: &str,
    collection_key: Option<&str>,
    media_kind: &str,
    position_sec: f64,
    duration_sec: f64,
    force_completed: bool,
) {
    let _guard = MEDIA_PROGRESS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut store = load_media_progress_from(store_path);
    let existing = store.files.get(media_path);
    let eff_dur = if duration_sec > 0.0 {
        duration_sec
    } else {
        existing.map(|e| e.duration_sec).unwrap_or(0.0)
    };
    let eff_pos = if position_sec.is_finite() && position_sec >= 0.0 {
        position_sec
    } else {
        0.0
    };
    let completed = is_media_completed(eff_pos, eff_dur, force_completed);
    let entry = MediaProgressEntry {
        collection_key: collection_key.map(String::from),
        path: media_path.to_string(),
        title: title.to_string(),
        media_kind: media_kind.to_string(),
        position_sec: eff_pos,
        duration_sec: eff_dur,
        completed,
        updated_at_ms: now_unix_ms(),
    };
    store.files.insert(entry.path.clone(), entry.clone());
    if let Some(ref ck) = entry.collection_key {
        store.collections.insert(ck.clone(), entry.clone());
    }
    store.last_played = Some(entry);
    if let Err(err) = save_media_progress_to(store_path, &store) {
        tracing::warn!("failed to save media progress to {}: {err}", store_path.display());
    }
}

pub fn record_media_progress(
    media_path: &str,
    title: &str,
    collection_key: Option<&str>,
    media_kind: &str,
    position_sec: f64,
    duration_sec: f64,
    force_completed: bool,
) {
    let path = media_progress_path();
    record_media_progress_at(
        &path,
        media_path,
        title,
        collection_key,
        media_kind,
        position_sec,
        duration_sec,
        force_completed,
    );
}

pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ai = a.chars().peekable();
    let mut bi = b.chars().peekable();
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ac), Some(bc)) if ac.is_ascii_digit() && bc.is_ascii_digit() => {
                let mut as_str = String::new();
                while let Some(c) = ai.peek().copied() {
                    if c.is_ascii_digit() {
                        as_str.push(c);
                        ai.next();
                    } else {
                        break;
                    }
                }
                let mut bs_str = String::new();
                while let Some(c) = bi.peek().copied() {
                    if c.is_ascii_digit() {
                        bs_str.push(c);
                        bi.next();
                    } else {
                        break;
                    }
                }
                let an = as_str.parse::<u64>().unwrap_or(0);
                let bn = bs_str.parse::<u64>().unwrap_or(0);
                match an.cmp(&bn) {
                    Ordering::Equal => match as_str.len().cmp(&bs_str.len()) {
                        Ordering::Equal => continue,
                        other => return other,
                    },
                    other => return other,
                }
            }
            (Some(ac), Some(bc)) => {
                ai.next();
                bi.next();
                let al = ac.to_lowercase().to_string();
                let bl = bc.to_lowercase().to_string();
                match al.cmp(&bl) {
                    Ordering::Equal => continue,
                    other => return other,
                }
            }
        }
    }
}

pub fn collection_key_for(dirs: &[PathBuf], file_path: &Path) -> Option<String> {
    for dir in dirs {
        if let Ok(rel) = file_path.strip_prefix(dir) {
            let category = dir.file_name()?.to_str()?.to_lowercase();
            let top = rel.components().next()?.as_os_str().to_str()?.to_lowercase();
            if !category.is_empty() && !top.is_empty() {
                return Some(format!("{category}/{top}"));
            }
        }
    }
    None
}

const VIDEO_EXTS: &[&str] = &["mp4", "mkv", "webm", "avi", "mov", "m4v", "ts"];
const AUDIO_EXTS: &[&str] = &["mp3", "flac", "m4a", "ogg", "opus", "wav", "aac"];
const DEFAULT_MPV_YTDL_FORMAT: &str =
    "bestvideo[height<=1080][vcodec^=avc1]+bestaudio/bestvideo[height<=1080]+bestaudio/best[height<=1080]/best";
const MAX_MEDIA_SCAN_DEPTH: usize = 4;
const MAX_MEDIA_SCAN_FILES: usize = 10_000;
const MPV_LOG_PATH: &str = "/tmp/mayphus-mpv.log";

pub fn media_dirs() -> Vec<PathBuf> {
    std::env::var("MAYPHUS_MEDIA_DIRS")
        .unwrap_or_default()
        .split(':')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .collect()
}

pub fn ytdlp_bin() -> String {
    std::env::var("MAYPHUS_YTDLP_BIN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "yt-dlp".into())
}

pub fn ytdlp_cookies_path() -> Option<String> {
    std::env::var("MAYPHUS_YTDLP_COOKIES")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && std::path::Path::new(s).is_file())
}

pub fn mpv_ytdl_format() -> String {
    std::env::var("MAYPHUS_MPV_YTDL_FORMAT")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_MPV_YTDL_FORMAT.into())
}

pub fn mpv_hwdec() -> String {
    std::env::var("MAYPHUS_MPV_HWDEC")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if cfg!(target_os = "linux") {
                "v4l2m2m,drm,v4l2m2m-copy,drm-copy,auto-safe".into()
            } else {
                "auto-safe".into()
            }
        })
}

fn path_ext_lower(path: &str) -> String {
    std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default()
}

pub fn is_audio_file(path: &str) -> bool {
    let clean = path.split('?').next().unwrap_or(path);
    let ext = path_ext_lower(clean);
    AUDIO_EXTS.contains(&ext.as_str())
}

pub fn is_video_file(path: &str) -> bool {
    let clean = path.split('?').next().unwrap_or(path);
    let ext = path_ext_lower(clean);
    VIDEO_EXTS.contains(&ext.as_str())
}

pub fn is_media_file(path: &str) -> bool {
    is_video_file(path) || is_audio_file(path)
}

fn is_hidden_name(name: &std::ffi::OsStr) -> bool {
    name.to_string_lossy().starts_with('.')
}

fn collect_media_files(
    dir: &std::path::Path,
    base: &std::path::Path,
    depth: usize,
    out: &mut Vec<(PathBuf, String, &'static str)>,
) {
    if depth > MAX_MEDIA_SCAN_DEPTH || out.len() >= MAX_MEDIA_SCAN_FILES {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        if out.len() >= MAX_MEDIA_SCAN_FILES {
            break;
        }
        let name = entry.file_name();
        if is_hidden_name(&name) {
            continue;
        }
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            collect_media_files(&path, base, depth + 1, out);
        } else if ft.is_file() {
            let p_str = path.to_string_lossy();
            let kind = if is_audio_file(&p_str) {
                "audio"
            } else if is_video_file(&p_str) {
                "video"
            } else {
                continue;
            };
            let rel = path
                .strip_prefix(base)
                .unwrap_or(&path)
                .to_string_lossy()
                .to_string();
            out.push((path, rel, kind));
        }
    }
}

fn pseudo_random_index(len: usize) -> usize {
    if len <= 1 {
        return 0;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    (nanos as usize) % len
}

fn clean_media_title(path: &std::path::Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Media")
        .replace(['_', '.'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn tokenize_media_query(raw: &str) -> Vec<String> {
    raw.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

fn has_episode_marker(query: &str) -> bool {
    let lower = query.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    for i in 0..bytes.len().saturating_sub(1) {
        if (bytes[i] == b's' || bytes[i] == b'e') && bytes[i + 1].is_ascii_digit() {
            return true;
        }
    }
    false
}

pub fn list_media_library_in(dirs: &[PathBuf]) -> Value {
    let mut collections = Vec::new();
    for dir in dirs {
        let category = dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("media")
            .to_string();
        let Ok(rd) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut subdirs: Vec<(String, PathBuf)> = Vec::new();
        for entry in rd.flatten() {
            let fname = entry.file_name();
            if is_hidden_name(&fname) {
                continue;
            }
            if entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                subdirs.push((fname.to_string_lossy().to_string(), entry.path()));
            }
        }
        subdirs.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
        for (name, path) in subdirs {
            let mut files = Vec::new();
            collect_media_files(&path, &path, 0, &mut files);
            if !files.is_empty() {
                collections.push(json!({
                    "category": category,
                    "name": name,
                    "count": files.len(),
                }));
            }
        }
    }
    let mut result = json!({ "ok": true, "collections": collections });
    if let Some(last) = load_media_progress().last_played {
        result["lastPlayed"] = serde_json::to_value(last).unwrap_or(Value::Null);
    }
    result
}

pub fn list_media_library() -> Value {
    list_media_library_in(&media_dirs())
}

fn build_selection(
    dirs: &[PathBuf],
    item: &(PathBuf, String, &'static str),
    resume_sec: f64,
    advanced_next: bool,
) -> LocalMediaSelection {
    let path_str = item.0.to_string_lossy().to_string();
    let collection_key = collection_key_for(dirs, &item.0);
    LocalMediaSelection {
        path: path_str,
        title: clean_media_title(&item.0),
        media_kind: item.2,
        collection_key,
        resume_sec: if resume_sec >= 2.0 { resume_sec } else { 0.0 },
        advanced_next,
    }
}

fn next_in_collection(
    dirs: &[PathBuf],
    files: &[(PathBuf, String, &'static str)],
    entry: &MediaProgressEntry,
) -> Option<LocalMediaSelection> {
    let ck = entry
        .collection_key
        .clone()
        .or_else(|| collection_key_for(dirs, Path::new(&entry.path)));
    let col_items: Vec<&(PathBuf, String, &'static str)> = match ck {
        Some(ref key) => files
            .iter()
            .filter(|(p, _, _)| collection_key_for(dirs, p).as_deref() == Some(key.as_str()))
            .collect(),
        None => files.iter().collect(),
    };
    if col_items.is_empty() {
        return None;
    }
    let idx = col_items
        .iter()
        .position(|(p, _, _)| p.to_string_lossy() == entry.path)
        .map(|i| (i + 1) % col_items.len())
        .unwrap_or(0);
    Some(build_selection(dirs, col_items[idx], 0.0, true))
}

fn resume_or_advance_entry(
    dirs: &[PathBuf],
    files: &[(PathBuf, String, &'static str)],
    entry: &MediaProgressEntry,
) -> Option<LocalMediaSelection> {
    if !entry.completed {
        if let Some(item) = files.iter().find(|(p, _, _)| p.to_string_lossy() == entry.path) {
            return Some(build_selection(dirs, item, entry.position_sec.max(0.0), false));
        }
        if Path::new(&entry.path).is_file() {
            let kind = if is_audio_file(&entry.path) {
                "audio"
            } else {
                "video"
            };
            return Some(LocalMediaSelection {
                path: entry.path.clone(),
                title: entry.title.clone(),
                media_kind: kind,
                collection_key: entry.collection_key.clone(),
                resume_sec: if entry.position_sec >= 2.0 {
                    entry.position_sec
                } else {
                    0.0
                },
                advanced_next: false,
            });
        }
    }
    next_in_collection(dirs, files, entry)
}

pub fn select_local_media_in(
    dirs: &[PathBuf],
    query: &str,
    progress: &MediaProgressStore,
) -> Option<LocalMediaSelection> {
    if dirs.is_empty() {
        return None;
    }
    let mut files = Vec::new();
    for dir in dirs {
        collect_media_files(dir, dir, 0, &mut files);
    }
    if files.is_empty() {
        return None;
    }
    files.sort_by(|a, b| natural_cmp(&a.1, &b.1));

    let norm = query.trim().to_lowercase();

    if matches!(
        norm.as_str(),
        "resume"
            | "continue"
            | "continue watching"
            | "last"
            | "where i left off"
            | "继续"
            | "接着看"
            | "继续播放"
    ) {
        if let Some(ref last) = progress.last_played {
            return resume_or_advance_entry(dirs, &files, last);
        }
        return None;
    }

    if matches!(
        norm.as_str(),
        "next" | "next episode" | "next video" | "next track" | "下一集" | "下一个"
    ) {
        if let Some(ref last) = progress.last_played {
            return next_in_collection(dirs, &files, last);
        }
        return None;
    }

    if norm == "random" {
        let pool: Vec<_> = files.iter().filter(|f| f.2 == "video").collect();
        let chosen = if !pool.is_empty() {
            pool[pseudo_random_index(pool.len())]
        } else {
            &files[pseudo_random_index(files.len())]
        };
        return Some(build_selection(dirs, chosen, 0.0, false));
    }

    let is_generic = matches!(
        norm.as_str(),
        "" | "something" | "anything" | "video" | "show" | "tv" | "cartoon"
    );
    if is_generic {
        if let Some(ref last) = progress.last_played {
            if last.media_kind == "video" {
                if let Some(sel) = resume_or_advance_entry(dirs, &files, last) {
                    return Some(sel);
                }
            }
        }
        let pool: Vec<_> = files.iter().filter(|f| f.2 == "video").collect();
        let chosen = if !pool.is_empty() {
            pool[pseudo_random_index(pool.len())]
        } else {
            &files[pseudo_random_index(files.len())]
        };
        return Some(build_selection(dirs, chosen, 0.0, false));
    }

    if matches!(norm.as_str(), "music" | "song" | "songs") {
        let pool: Vec<_> = files.iter().filter(|f| f.2 == "audio").collect();
        if pool.is_empty() {
            return None;
        }
        if let Some(ref last) = progress.last_played {
            if let Some(pos) = pool.iter().position(|(p, _, _)| p.to_string_lossy() == last.path) {
                return if !last.completed {
                    Some(build_selection(dirs, pool[pos], last.position_sec.max(0.0), false))
                } else {
                    let next = pool[(pos + 1) % pool.len()];
                    Some(build_selection(dirs, next, 0.0, true))
                };
            }
        }
        return Some(build_selection(dirs, pool[pseudo_random_index(pool.len())], 0.0, false));
    }

    if matches!(norm.as_str(), "story" | "stories") {
        let story_pool: Vec<_> = files
            .iter()
            .filter(|f| f.0.to_string_lossy().to_lowercase().contains("stories"))
            .collect();
        let pool: Vec<_> = if !story_pool.is_empty() {
            story_pool
        } else {
            files.iter().filter(|f| f.2 == "audio").collect()
        };
        if pool.is_empty() {
            return None;
        }
        if let Some(ref last) = progress.last_played {
            if let Some(pos) = pool.iter().position(|(p, _, _)| p.to_string_lossy() == last.path) {
                return if !last.completed {
                    Some(build_selection(dirs, pool[pos], last.position_sec.max(0.0), false))
                } else {
                    let next = pool[(pos + 1) % pool.len()];
                    Some(build_selection(dirs, next, 0.0, true))
                };
            }
        }
        return Some(build_selection(dirs, pool[0], 0.0, false));
    }

    let tokens = tokenize_media_query(&norm);
    if tokens.is_empty() {
        return None;
    }
    let matches: Vec<&(PathBuf, String, &'static str)> = files
        .iter()
        .filter(|(_, rel, _)| {
            let rel_lower = rel.to_lowercase();
            tokens.iter().all(|t| rel_lower.contains(t.as_str()))
        })
        .collect();
    if matches.is_empty() {
        return None;
    }
    if has_episode_marker(&norm) {
        let item = matches[0];
        let p_str = item.0.to_string_lossy();
        let resume = progress
            .files
            .get(p_str.as_ref())
            .filter(|e| !e.completed)
            .map(|e| e.position_sec.max(0.0))
            .unwrap_or(0.0);
        return Some(build_selection(dirs, item, resume, false));
    }

    let mut best_entry: Option<&MediaProgressEntry> = None;
    for item in &matches {
        if let Some(ck) = collection_key_for(dirs, &item.0) {
            if let Some(e) = progress.collections.get(&ck) {
                if best_entry
                    .map(|cur| e.updated_at_ms > cur.updated_at_ms)
                    .unwrap_or(true)
                {
                    best_entry = Some(e);
                }
            }
        }
    }
    if best_entry.is_none() {
        for item in &matches {
            let p_str = item.0.to_string_lossy();
            if let Some(e) = progress.files.get(p_str.as_ref()) {
                if best_entry
                    .map(|cur| e.updated_at_ms > cur.updated_at_ms)
                    .unwrap_or(true)
                {
                    best_entry = Some(e);
                }
            }
        }
    }

    if let Some(entry) = best_entry {
        if let Some(idx) = matches.iter().position(|(p, _, _)| p.to_string_lossy() == entry.path) {
            return if !entry.completed {
                Some(build_selection(dirs, matches[idx], entry.position_sec.max(0.0), false))
            } else {
                let next = matches[(idx + 1) % matches.len()];
                Some(build_selection(dirs, next, 0.0, true))
            };
        }
    }

    Some(build_selection(dirs, matches[0], 0.0, false))
}

pub fn search_local_media_in(
    dirs: &[PathBuf],
    query: &str,
) -> Option<(String, String, &'static str)> {
    select_local_media_in(dirs, query, &MediaProgressStore::default())
        .map(|s| (s.path, s.title, s.media_kind))
}

pub fn search_local_media(query: &str) -> Option<(String, String, &'static str)> {
    select_local_media_in(&media_dirs(), query, &load_media_progress())
        .map(|s| (s.path, s.title, s.media_kind))
}

fn parse_ytdlp_output_line(line: &str) -> Option<(String, String)> {
    let parts: Vec<&str> = line.trim().split('\t').collect();
    if parts.is_empty() {
        return None;
    }
    let title = parts[0].trim();
    let id = parts.get(1).map(|s| s.trim()).unwrap_or("");
    let url = parts
        .iter()
        .skip(2)
        .map(|s| s.trim())
        .find(|s| s.starts_with("http://") || s.starts_with("https://"))
        .map(String::from)
        .or_else(|| {
            if !id.is_empty() && id != "NA" {
                Some(format!("https://www.youtube.com/watch?v={id}"))
            } else {
                None
            }
        })?;
    let final_title = if !title.is_empty() && title != "NA" {
        title.to_string()
    } else {
        url.clone()
    };
    Some((url, final_title))
}

async fn resolve_ytdlp_search(query: &str) -> Result<(String, String), String> {
    let bin = ytdlp_bin();
    let mut cmd = tokio::process::Command::new(&bin);
    if let Some(cookies) = ytdlp_cookies_path() {
        cmd.args(["--cookies", &cookies]);
    }
    cmd.args([
        "--no-playlist",
        "--flat-playlist",
        "--no-warnings",
        "--print",
        "%(title)s\t%(id)s\t%(webpage_url)s\t%(url)s",
        &format!("ytsearch1:{query}"),
    ])
    .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(15), cmd.output())
        .await
        .map_err(|_| format!("yt-dlp search timed out for '{query}'"))?
        .map_err(|e| format!("failed to run {bin}: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let snippet: String = stderr.trim().chars().take(300).collect();
        return Err(format!("yt-dlp search failed: {snippet}"));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    stdout
        .lines()
        .find(|l| !l.trim().is_empty())
        .and_then(parse_ytdlp_output_line)
        .ok_or_else(|| format!("no YouTube results found for '{query}'"))
}

fn is_direct_media_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("ytdl://")
        || lower.starts_with("file://")
        || std::path::Path::new(trimmed).is_file()
}

pub fn mpv_socket_path() -> PathBuf {
    if let Ok(p) = std::env::var("MAYPHUS_MPV_SOCKET") {
        let p = p.trim();
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    PathBuf::from("/tmp/mayphus-mpv.sock")
}

pub async fn play_tts_locally(
    config: &NodeConfig,
    text: &str,
    voice: Option<&str>,
) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;
    play_tts_locally_with_client(&client, config, text, voice).await
}

const TTS_CACHE_MAX_TEXT_LEN: usize = 200;
const TTS_CACHE_MAX_FILES: usize = 64;

fn tts_cache_dir(data_dir: &std::path::Path) -> PathBuf {
    data_dir.join("tts-cache")
}

fn tts_cache_key(model: &str, voice: &str, text: &str) -> String {
    crate::scm::scm_rev_hash(&format!("{}:{}:{}", model.trim(), voice.trim(), text.trim()))
}

async fn write_tts_cache_entry(dir: &std::path::Path, key: &str, wav: &[u8]) {
    if wav.len() <= 44 {
        return;
    }
    if tokio::fs::create_dir_all(dir).await.is_err() {
        return;
    }
    let tmp = dir.join(format!("{key}.tmp"));
    let dst = dir.join(format!("{key}.wav"));
    if tokio::fs::write(&tmp, wav).await.is_ok() {
        let _ = tokio::fs::rename(&tmp, &dst).await;
    }
    prune_tts_cache(dir, TTS_CACHE_MAX_FILES).await;
}

async fn prune_tts_cache(dir: &std::path::Path, max_files: usize) {
    let Ok(mut rd) = tokio::fs::read_dir(dir).await else {
        return;
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    while let Ok(Some(entry)) = rd.next_entry().await {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("wav") {
            continue;
        }
        let mtime = entry
            .metadata()
            .await
            .and_then(|m| m.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        files.push((mtime, path));
    }
    if files.len() <= max_files {
        return;
    }
    files.sort_by_key(|(t, _)| *t);
    let drop_n = files.len() - max_files;
    for (_, path) in files.into_iter().take(drop_n) {
        let _ = tokio::fs::remove_file(path).await;
    }
}

pub async fn cached_tts_wav(
    client: &reqwest::Client,
    config: &NodeConfig,
    text: &str,
    voice: Option<&str>,
) -> Result<(Vec<u8>, bool), String> {
    let trimmed = text.trim();
    let eff_voice = voice.unwrap_or(&config.voice);
    let cacheable = !trimmed.is_empty() && trimmed.len() <= TTS_CACHE_MAX_TEXT_LEN;
    let dir = tts_cache_dir(&config.data_dir);
    let key = tts_cache_key(&config.gemini_tts_model, eff_voice, trimmed);

    if cacheable {
        let path = dir.join(format!("{key}.wav"));
        if let Ok(bytes) = tokio::fs::read(&path).await {
            if bytes.len() > 44 {
                return Ok((bytes, true));
            }
        }
    }

    let wav = if !config.gemini_api_key.trim().is_empty() {
        synthesize_gemini_tts_wav(
            client,
            &config.gemini_api_key,
            &config.gemini_tts_model,
            eff_voice,
            text,
        )
        .await?
    } else if let Some(peer) = config.peers.first() {
        let base = peer.trim().trim_end_matches('/');
        let mut req = client
            .post(format!("{base}/api/voice/tts"))
            .json(&json!({ "text": text, "voice": eff_voice }));
        let tok = config.admin_token.trim();
        if !tok.is_empty() {
            req = req.bearer_auth(tok);
        }
        let res = req.send().await.map_err(|e| e.to_string())?;
        if !res.status().is_success() {
            return Err(format!("peer TTS HTTP {}", res.status()));
        }
        res.bytes().await.map_err(|e| e.to_string())?.to_vec()
    } else {
        return Err("no GEMINI_API_KEY or peer TTS available".into());
    };

    if cacheable {
        write_tts_cache_entry(&dir, &key, &wav).await;
    }
    Ok((wav, false))
}

pub async fn play_tts_locally_with_client(
    client: &reqwest::Client,
    config: &NodeConfig,
    text: &str,
    voice: Option<&str>,
) -> Result<(), String> {
    stop_local_audio().await;
    let (wav, _cache_hit) = cached_tts_wav(client, config, text, voice).await?;

    let seq = TTS_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
    let tmp = std::env::temp_dir().join(format!("mayphus-tts-{}-{seq}.wav", std::process::id()));
    tokio::fs::write(&tmp, &wav)
        .await
        .map_err(|e| e.to_string())?;

    let mut child = if cfg!(target_os = "macos") {
        tokio::process::Command::new("afplay").arg(&tmp).spawn()
    } else {
        tokio::process::Command::new("aplay")
            .args(["-q", &tmp.to_string_lossy()])
            .spawn()
    }
    .map_err(|e| e.to_string())?;

    let child_id = child.id();
    *ACTIVE_AUDIO_PID.lock().await = child_id;
    let _ = child.wait().await;
    let mut guard = ACTIVE_AUDIO_PID.lock().await;
    if *guard == child_id {
        *guard = None;
    }
    drop(guard);
    let _ = tokio::fs::remove_file(&tmp).await;
    Ok(())
}

pub async fn stop_local_audio() {
    if let Some(pid) = ACTIVE_AUDIO_PID.lock().await.take() {
        let _ = tokio::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status()
            .await;
    }
}

pub fn mpv_watch_later_dir() -> PathBuf {
    if let Ok(p) = std::env::var("MAYPHUS_MPV_WATCH_LATER_DIR") {
        let p = p.trim();
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let home = home.trim();
        if !home.is_empty() {
            return PathBuf::from(home).join(".mayphus").join("mpv-watch-later");
        }
    }
    PathBuf::from("/tmp/mayphus-mpv-watch-later")
}

pub async fn play_media_url(url: &str) -> Result<(), String> {
    play_media_url_full(url, None, None, 0.0).await
}

pub async fn play_media_url_with_title(url: &str, title: Option<&str>) -> Result<(), String> {
    play_media_url_full(url, title, None, 0.0).await
}

async fn query_mpv_pos_duration() -> Option<(f64, f64)> {
    let cmds = [
        json!(["get_property", "time-pos"]),
        json!(["get_property", "duration"]),
    ];
    let results = mpv_ipc_batch(&cmds).await.ok()?;
    let time_sec = results[0]
        .as_ref()
        .and_then(|v| v.get("data").and_then(|d| d.as_f64()))?;
    let dur_sec = results[1]
        .as_ref()
        .and_then(|v| v.get("data").and_then(|d| d.as_f64()))
        .unwrap_or(0.0);
    Some((time_sec, dur_sec))
}

async fn snapshot_active_media_progress(force_completed: bool) {
    let has_pid = ACTIVE_MEDIA_PID.lock().await.is_some();
    if !has_pid {
        return;
    }
    let live_pos = query_mpv_pos_duration().await;
    let path = ACTIVE_MEDIA_PATH.lock().await.clone();
    let title = ACTIVE_MEDIA_TITLE.lock().await.clone();
    let col = ACTIVE_MEDIA_COLLECTION.lock().await.clone();
    let kind = ACTIVE_MEDIA_KIND.lock().await.unwrap_or("video");
    let cached_pos = *ACTIVE_MEDIA_POS.lock().await;
    let (pos, dur) = match live_pos {
        Some((p, d)) => {
            *ACTIVE_MEDIA_POS.lock().await = (p, if d > 0.0 { d } else { cached_pos.1 });
            (p, if d > 0.0 { d } else { cached_pos.1 })
        }
        None => cached_pos,
    };
    if let Some(p) = path {
        let t = title.unwrap_or_else(|| p.clone());
        record_media_progress(&p, &t, col.as_deref(), kind, pos, dur, force_completed);
    }
}

pub async fn play_media_url_full(
    url: &str,
    title: Option<&str>,
    collection_key: Option<String>,
    start_sec: f64,
) -> Result<(), String> {
    stop_local_media().await;

    #[cfg(target_os = "linux")]
    if std::path::Path::new("/dev/cec0").exists() {
        tokio::spawn(async {
            let _ = tokio::process::Command::new("cec-ctl")
                .args(["-d", "/dev/cec0", "--to", "0", "--image-view-on"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .await;
        });
    }

    let sock = mpv_socket_path();
    let _ = tokio::fs::remove_file(&sock).await;
    let watch_dir = mpv_watch_later_dir();
    let _ = tokio::fs::create_dir_all(&watch_dir).await;
    let ipc_arg = format!("--input-ipc-server={}", sock.display());
    let watch_arg = format!("--watch-later-directory={}", watch_dir.display());
    let ytdl_fmt_arg = format!("--ytdl-format={}", mpv_ytdl_format());

    let log_stdio = std::fs::File::create(MPV_LOG_PATH)
        .map(std::process::Stdio::from)
        .unwrap_or_else(|_| std::process::Stdio::null());

    let eff_start = if start_sec.is_finite() && start_sec >= 2.0 {
        start_sec
    } else {
        0.0
    };

    let mut cmd = tokio::process::Command::new("mpv");
    let hwdec_arg = format!("--hwdec={}", mpv_hwdec());
    cmd.args([
        "--fs",
        "--no-terminal",
        "--profile=fast",
        "--vo=gpu",
        &hwdec_arg,
        &ytdl_fmt_arg,
        "--save-position-on-quit",
        &watch_arg,
        &ipc_arg,
    ]);
    if eff_start >= 2.0 {
        cmd.arg("--no-resume-playback");
        cmd.arg(format!("--start=+{eff_start:.1}"));
    } else {
        cmd.arg("--no-resume-playback");
    }
    if let Some(cookies) = ytdlp_cookies_path() {
        cmd.arg(format!("--ytdl-raw-options=cookies={cookies}"));
    }
    if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.arg(format!("--force-media-title={t}"));
    }
    cmd.arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(log_stdio);

    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let pid = child.id();
    let media_kind: &'static str = if is_audio_file(url) { "audio" } else { "video" };
    let display_title = title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(url)
        .to_string();

    *ACTIVE_MEDIA_PID.lock().await = pid;
    *ACTIVE_MEDIA_TITLE.lock().await = Some(display_title.clone());
    *ACTIVE_MEDIA_KIND.lock().await = Some(media_kind);
    *ACTIVE_MEDIA_PATH.lock().await = Some(url.to_string());
    *ACTIVE_MEDIA_COLLECTION.lock().await = collection_key.clone();
    *ACTIVE_MEDIA_POS.lock().await = (eff_start, 0.0);

    tokio::time::sleep(Duration::from_millis(350)).await;
    if let Ok(Some(status)) = child.try_wait() {
        let mut guard = ACTIVE_MEDIA_PID.lock().await;
        if *guard == pid {
            *guard = None;
            drop(guard);
            *ACTIVE_MEDIA_TITLE.lock().await = None;
            *ACTIVE_MEDIA_KIND.lock().await = None;
            *ACTIVE_MEDIA_PATH.lock().await = None;
            *ACTIVE_MEDIA_COLLECTION.lock().await = None;
            *ACTIVE_MEDIA_POS.lock().await = (0.0, 0.0);
        }
        if !status.success() {
            let log_tail = tokio::fs::read_to_string(MPV_LOG_PATH)
                .await
                .unwrap_or_default();
            let chars: Vec<char> = log_tail.trim().chars().collect();
            let tail: String = if chars.len() > 500 {
                chars[chars.len() - 500..].iter().collect()
            } else {
                chars.into_iter().collect()
            };
            return Err(format!("mpv exited immediately ({status}): {tail}"));
        }
        return Ok(());
    }

    record_media_progress(
        url,
        &display_title,
        collection_key.as_deref(),
        media_kind,
        eff_start,
        0.0,
        false,
    );

    let bg_path = url.to_string();
    let bg_title = display_title;
    let bg_col = collection_key;
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        tick.tick().await;
        let wait_fut = child.wait();
        tokio::pin!(wait_fut);
        let exit_status = loop {
            tokio::select! {
                res = &mut wait_fut => break res,
                _ = tick.tick() => {
                    if *ACTIVE_MEDIA_PID.lock().await != pid {
                        continue;
                    }
                    if let Some((pos, dur)) = query_mpv_pos_duration().await {
                        if *ACTIVE_MEDIA_PID.lock().await == pid && pos > 0.0 {
                            let prev_dur = ACTIVE_MEDIA_POS.lock().await.1;
                            let eff_dur = if dur > 0.0 { dur } else { prev_dur };
                            *ACTIVE_MEDIA_POS.lock().await = (pos, eff_dur);
                            record_media_progress(
                                &bg_path,
                                &bg_title,
                                bg_col.as_deref(),
                                media_kind,
                                pos,
                                eff_dur,
                                false,
                            );
                        }
                    }
                }
            }
        };
        let mut guard = ACTIVE_MEDIA_PID.lock().await;
        if *guard == pid {
            *guard = None;
            drop(guard);
            let (last_pos, last_dur) = *ACTIVE_MEDIA_POS.lock().await;
            *ACTIVE_MEDIA_TITLE.lock().await = None;
            *ACTIVE_MEDIA_KIND.lock().await = None;
            *ACTIVE_MEDIA_PATH.lock().await = None;
            *ACTIVE_MEDIA_COLLECTION.lock().await = None;
            *ACTIVE_MEDIA_POS.lock().await = (0.0, 0.0);
            if matches!(exit_status, Ok(s) if s.success()) && (last_dur > 0.0 || last_pos > 0.0) {
                record_media_progress(
                    &bg_path,
                    &bg_title,
                    bg_col.as_deref(),
                    media_kind,
                    if last_dur > 0.0 { last_dur } else { last_pos },
                    last_dur,
                    true,
                );
            }
        }
    });
    Ok(())
}

pub async fn resume_last_media() -> Result<Value, String> {
    let dirs = media_dirs();
    let progress = load_media_progress();
    let Some(ref last) = progress.last_played else {
        return Err("no previous media playback to resume".into());
    };
    let mut files = Vec::new();
    for dir in &dirs {
        collect_media_files(dir, dir, 0, &mut files);
    }
    files.sort_by(|a, b| natural_cmp(&a.1, &b.1));

    let Some(sel) = resume_or_advance_entry(&dirs, &files, last) else {
        return Err("previous media file is no longer available".into());
    };
    play_media_url_full(&sel.path, Some(&sel.title), sel.collection_key, sel.resume_sec).await?;
    Ok(json!({
        "ok": true,
        "playing": sel.path,
        "title": sel.title,
        "source": "local",
        "mediaKind": sel.media_kind,
        "resumedFromSec": sel.resume_sec,
        "nextEpisode": sel.advanced_next,
    }))
}

pub async fn play_next_media() -> Result<Value, String> {
    let dirs = media_dirs();
    let active_path = ACTIVE_MEDIA_PATH.lock().await.clone();
    let active_title = ACTIVE_MEDIA_TITLE.lock().await.clone();
    let active_col = ACTIVE_MEDIA_COLLECTION.lock().await.clone();
    let active_kind = ACTIVE_MEDIA_KIND.lock().await.unwrap_or("video");
    let (active_pos, active_dur) = *ACTIVE_MEDIA_POS.lock().await;

    let current_entry = if let Some(path) = active_path {
        let title = active_title.unwrap_or_else(|| path.clone());
        let entry = MediaProgressEntry {
            collection_key: active_col.clone().or_else(|| collection_key_for(&dirs, Path::new(&path))),
            path: path.clone(),
            title: title.clone(),
            media_kind: active_kind.to_string(),
            position_sec: active_pos,
            duration_sec: active_dur,
            completed: true,
            updated_at_ms: now_unix_ms(),
        };
        record_media_progress(&path, &title, entry.collection_key.as_deref(), active_kind, active_pos, active_dur, true);
        entry
    } else if let Some(last) = load_media_progress().last_played {
        record_media_progress(
            &last.path,
            &last.title,
            last.collection_key.as_deref(),
            &last.media_kind,
            last.position_sec,
            last.duration_sec,
            true,
        );
        last
    } else {
        return Err("no active or previous TV show to advance".into());
    };

    let mut files = Vec::new();
    for dir in &dirs {
        collect_media_files(dir, dir, 0, &mut files);
    }
    files.sort_by(|a, b| natural_cmp(&a.1, &b.1));

    let Some(sel) = next_in_collection(&dirs, &files, &current_entry) else {
        return Err("no next episode found in local library".into());
    };
    play_media_url_full(&sel.path, Some(&sel.title), sel.collection_key, 0.0).await?;
    Ok(json!({
        "ok": true,
        "playing": sel.path,
        "title": sel.title,
        "source": "local",
        "mediaKind": sel.media_kind,
        "resumedFromSec": 0.0,
        "nextEpisode": true,
    }))
}

pub async fn play_media_target(url: &str, query: &str) -> Result<Value, String> {
    let raw_url = url.trim();
    let dirs = media_dirs();
    let progress = load_media_progress();
    if is_direct_media_url(raw_url) {
        let resume_sec = progress
            .files
            .get(raw_url)
            .filter(|e| !e.completed && e.position_sec >= 2.0)
            .map(|e| e.position_sec)
            .unwrap_or(0.0);
        let col_key = collection_key_for(&dirs, Path::new(raw_url));
        play_media_url_full(raw_url, None, col_key, resume_sec).await?;
        let kind = if is_audio_file(raw_url) {
            "audio"
        } else {
            "video"
        };
        return Ok(json!({
            "ok": true,
            "playing": raw_url,
            "title": raw_url,
            "source": "url",
            "mediaKind": kind,
            "resumedFromSec": resume_sec,
        }));
    }

    let effective_query = if !query.trim().is_empty() {
        query.trim()
    } else {
        raw_url
    };

    if let Some(sel) = select_local_media_in(&dirs, effective_query, &progress) {
        play_media_url_full(&sel.path, Some(&sel.title), sel.collection_key, sel.resume_sec).await?;
        return Ok(json!({
            "ok": true,
            "playing": sel.path,
            "title": sel.title,
            "source": "local",
            "mediaKind": sel.media_kind,
            "resumedFromSec": sel.resume_sec,
            "nextEpisode": sel.advanced_next,
        }));
    }

    let yt_query = if effective_query.is_empty() {
        "relaxing 4k nature"
    } else {
        effective_query
    };
    let (resolved_url, title) = match resolve_ytdlp_search(yt_query).await {
        Ok(res) => res,
        Err(err) => {
            return Err(format_media_search_error(effective_query, &err, &list_media_library()));
        }
    };
    play_media_url_full(&resolved_url, Some(&title), None, 0.0).await?;
    Ok(json!({
        "ok": true,
        "playing": resolved_url,
        "title": title,
        "source": "youtube",
        "mediaKind": "video",
        "resumedFromSec": 0.0,
    }))
}

fn format_media_search_error(query: &str, yt_err: &str, library: &Value) -> String {
    let lower = yt_err.to_ascii_lowercase();
    let needs_cookies = lower.contains("403")
        || lower.contains("sign in")
        || lower.contains("bot")
        || lower.contains("cookies");
    let mut parts = Vec::new();
    if query.trim().is_empty() {
        parts.push("no local media matched".to_string());
    } else {
        parts.push(format!("no local media matched '{query}'"));
    }
    if needs_cookies {
        parts.push("YouTube search requires MAYPHUS_YTDLP_COOKIES".to_string());
    } else {
        parts.push(yt_err.to_string());
    }
    if let Some(cols) = library.get("collections").and_then(|v| v.as_array()) {
        let names: Vec<&str> = cols
            .iter()
            .filter_map(|c| c.get("name").and_then(|v| v.as_str()))
            .take(25)
            .collect();
        if !names.is_empty() {
            parts.push(format!("Available local library: {}", names.join(", ")));
        }
    }
    parts.join("; ")
}

pub async fn stop_local_media() {
    snapshot_active_media_progress(false).await;
    let pid = ACTIVE_MEDIA_PID.lock().await.take();
    if pid.is_some() {
        // Ask mpv to persist watch-later position cleanly before falling back to SIGTERM.
        if mpv_ipc(json!(["quit-watch-later"])).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
    if let Some(pid) = pid {
        let _ = tokio::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status()
            .await;
    }
    *ACTIVE_MEDIA_TITLE.lock().await = None;
    *ACTIVE_MEDIA_KIND.lock().await = None;
    *ACTIVE_MEDIA_PATH.lock().await = None;
    *ACTIVE_MEDIA_COLLECTION.lock().await = None;
    *ACTIVE_MEDIA_POS.lock().await = (0.0, 0.0);
    let _ = tokio::fs::remove_file(mpv_socket_path()).await;
}

pub async fn mpv_ipc(command: Value) -> Result<Value, String> {
    let sock = mpv_socket_path();
    let stream = tokio::time::timeout(Duration::from_millis(800), UnixStream::connect(&sock))
        .await
        .map_err(|_| "mpv IPC connect timed out".to_string())?
        .map_err(|e| format!("mpv IPC unavailable: {e}"))?;

    let (reader, mut writer) = stream.into_split();
    let payload = format!("{}\n", json!({ "command": command }));
    writer
        .write_all(payload.as_bytes())
        .await
        .map_err(|e| format!("mpv IPC write: {e}"))?;
    writer
        .flush()
        .await
        .map_err(|e| format!("mpv IPC flush: {e}"))?;

    let mut lines = BufReader::new(reader).lines();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(1200);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err("mpv IPC read timed out".into());
        }
        let line = tokio::time::timeout(remaining, lines.next_line())
            .await
            .map_err(|_| "mpv IPC read timed out".to_string())?
            .map_err(|e| format!("mpv IPC read: {e}"))?
            .ok_or_else(|| "mpv IPC closed".to_string())?;
        if let Ok(val) = serde_json::from_str::<Value>(&line) {
            if val.get("error").is_some() {
                if val.get("error").and_then(|v| v.as_str()) == Some("success") {
                    return Ok(val);
                }
                return Err(format!("mpv error: {}", val["error"]));
            }
        }
    }
}

pub fn mpv_action_command(action: &str) -> Result<Option<Value>, String> {
    match action.trim().to_ascii_lowercase().as_str() {
        "play_pause" | "toggle" => Ok(Some(json!(["cycle", "pause"]))),
        "pause" => Ok(Some(json!(["set_property", "pause", true]))),
        "resume" | "play" => Ok(Some(json!(["set_property", "pause", false]))),
        "stop" => Ok(None),
        "mute" | "toggle_mute" => Ok(Some(json!(["cycle", "mute"]))),
        "volume_up" | "vol_up" => Ok(Some(json!(["add", "volume", 10]))),
        "volume_down" | "vol_down" => Ok(Some(json!(["add", "volume", -10]))),
        "seek_forward" | "ff" => Ok(Some(json!(["seek", 15, "relative"]))),
        "seek_back" | "rew" => Ok(Some(json!(["seek", -15, "relative"]))),
        other => Err(format!("unknown media action: {other}")),
    }
}

pub async fn mpv_control(action: &str) -> Result<Value, String> {
    let norm = action.trim().to_ascii_lowercase();
    if matches!(norm.as_str(), "resume" | "play" | "play_pause" | "toggle") {
        let has_pid = ACTIVE_MEDIA_PID.lock().await.is_some();
        if !has_pid {
            return resume_last_media().await;
        }
    }
    match mpv_action_command(action)? {
        None => {
            stop_local_media().await;
            Ok(json!({ "ok": true, "action": "stop" }))
        }
        Some(cmd) => {
            let res = mpv_ipc(cmd).await?;
            if matches!(norm.as_str(), "pause" | "play_pause" | "toggle") {
                snapshot_active_media_progress(false).await;
            }
            Ok(json!({ "ok": true, "action": action, "data": res.get("data") }))
        }
    }
}

pub async fn mpv_ipc_batch(commands: &[Value]) -> Result<Vec<Option<Value>>, String> {
    if commands.is_empty() {
        return Ok(vec![]);
    }
    let sock = mpv_socket_path();
    let stream = tokio::time::timeout(Duration::from_millis(800), UnixStream::connect(&sock))
        .await
        .map_err(|_| "mpv IPC connect timed out".to_string())?
        .map_err(|e| format!("mpv IPC unavailable: {e}"))?;

    let (reader, mut writer) = stream.into_split();
    let mut payload = String::new();
    for (idx, cmd) in commands.iter().enumerate() {
        let req_id = idx + 1;
        payload.push_str(&json!({ "command": cmd, "request_id": req_id }).to_string());
        payload.push('\n');
    }
    writer
        .write_all(payload.as_bytes())
        .await
        .map_err(|e| format!("mpv IPC write: {e}"))?;
    writer
        .flush()
        .await
        .map_err(|e| format!("mpv IPC flush: {e}"))?;

    let mut results: Vec<Option<Value>> = vec![None; commands.len()];
    let mut remaining_count = commands.len();
    let mut lines = BufReader::new(reader).lines();
    let deadline = tokio::time::Instant::now() + Duration::from_millis(1200);
    while remaining_count > 0 {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        let Ok(Ok(Some(line))) = tokio::time::timeout(remaining, lines.next_line()).await else {
            break;
        };
        if let Ok(val) = serde_json::from_str::<Value>(&line) {
            if let Some(rid) = val.get("request_id").and_then(|v| v.as_u64()) {
                let idx = rid.saturating_sub(1) as usize;
                if idx < results.len() && results[idx].is_none() && val.get("error").is_some() {
                    if val.get("error").and_then(|v| v.as_str()) == Some("success") {
                        results[idx] = Some(val);
                    }
                    remaining_count -= 1;
                }
            }
        }
    }
    Ok(results)
}

pub async fn mpv_status() -> Value {
    let fallback_title = ACTIVE_MEDIA_TITLE.lock().await.clone().unwrap_or_default();
    let has_pid = ACTIVE_MEDIA_PID.lock().await.is_some();
    if !has_pid {
        return json!({ "active": false });
    }
    let cmds = [
        json!(["get_property", "pause"]),
        json!(["get_property", "time-pos"]),
        json!(["get_property", "duration"]),
        json!(["get_property", "media-title"]),
    ];
    let Ok(results) = mpv_ipc_batch(&cmds).await else {
        return json!({ "active": false });
    };
    let Some(ref paused) = results[0] else {
        return json!({ "active": false });
    };
    let is_paused = paused
        .get("data")
        .and_then(|d| d.as_bool())
        .unwrap_or(false);
    let time_sec = results[1]
        .as_ref()
        .and_then(|v| v.get("data").and_then(|d| d.as_f64()))
        .unwrap_or(0.0);
    let duration_sec = results[2]
        .as_ref()
        .and_then(|v| v.get("data").and_then(|d| d.as_f64()))
        .unwrap_or(0.0);
    let title = results[3]
        .as_ref()
        .and_then(|v| v.get("data").and_then(|d| d.as_str()).map(String::from))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(fallback_title);
    let media_kind = ACTIVE_MEDIA_KIND.lock().await.unwrap_or("video");
    json!({
        "active": true,
        "mediaKind": media_kind,
        "title": title,
        "playing": !is_paused,
        "timeSec": time_sec,
        "durationSec": duration_sec,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mpv_action_command_maps_known_actions() {
        assert_eq!(
            mpv_action_command("play_pause").unwrap(),
            Some(json!(["cycle", "pause"]))
        );
        assert_eq!(
            mpv_action_command("pause").unwrap(),
            Some(json!(["set_property", "pause", true]))
        );
        assert_eq!(
            mpv_action_command("resume").unwrap(),
            Some(json!(["set_property", "pause", false]))
        );
        assert_eq!(
            mpv_action_command("mute").unwrap(),
            Some(json!(["cycle", "mute"]))
        );
        assert_eq!(
            mpv_action_command("volume_up").unwrap(),
            Some(json!(["add", "volume", 10]))
        );
        assert_eq!(
            mpv_action_command("volume_down").unwrap(),
            Some(json!(["add", "volume", -10]))
        );
        assert_eq!(mpv_action_command("stop").unwrap(), None);
        assert!(mpv_action_command("bogus").is_err());
    }

    #[tokio::test]
    async fn tts_cache_key_hit_and_prune() {
        let k1 = tts_cache_key("gemini-3.8-flash-tts", "Charon", "Hello");
        let k2 = tts_cache_key("gemini-3.8-flash-tts", "Charon", "  Hello  ");
        let k3 = tts_cache_key("gemini-3.8-flash-tts", "Puck", "Hello");
        assert_eq!(k1, k2);
        assert_ne!(k1, k3);

        let dir = std::env::temp_dir().join(format!("mayphus-tts-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cache_dir = tts_cache_dir(&dir);
        let fake_wav = vec![0u8; 64];
        write_tts_cache_entry(&cache_dir, &k1, &fake_wav).await;

        let mut cfg = NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        cfg.gemini_tts_model = "gemini-3.8-flash-tts".into();
        cfg.voice = "Charon".into();
        cfg.gemini_api_key.clear();
        cfg.peers.clear();

        let (bytes, hit) = cached_tts_wav(&reqwest::Client::new(), &cfg, "Hello", None)
            .await
            .expect("disk cache hit without api key");
        assert!(hit);
        assert_eq!(bytes.len(), 64);

        for i in 0..70u32 {
            let p = cache_dir.join(format!("item-{i:03}.wav"));
            let _ = tokio::fs::write(&p, &fake_wav).await;
        }
        prune_tts_cache(&cache_dir, TTS_CACHE_MAX_FILES).await;
        let remaining = std::fs::read_dir(&cache_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("wav"))
            .count();
        assert_eq!(remaining, TTS_CACHE_MAX_FILES);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn media_library_list_search_and_url_detection() {
        let base = std::env::temp_dir().join(format!("mayphus-media-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let videos = base.join("Videos");
        let music = base.join("Music");
        let stories = base.join("Stories");
        let bluey_s01 = videos.join("Bluey").join("Season 01");
        let hidden = videos.join(".trash");
        let raffi = music.join("Raffi");
        let pooh = stories.join("Winnie the Pooh");
        for d in [&bluey_s01, &hidden, &raffi, &pooh] {
            std::fs::create_dir_all(d).expect("mkdir");
        }
        std::fs::write(bluey_s01.join("Bluey.S01E01.Magic.Xylophone.mp4"), b"v").unwrap();
        std::fs::write(bluey_s01.join("Bluey.S01E02.Hospital.mkv"), b"v").unwrap();
        std::fs::write(hidden.join("ignored.mp4"), b"v").unwrap();
        std::fs::write(raffi.join("Baby_Beluga.mp3"), b"a").unwrap();
        std::fs::write(pooh.join("Chapter01.m4a"), b"a").unwrap();

        let dirs = vec![videos, music, stories];
        let lib = list_media_library_in(&dirs);
        assert_eq!(lib["ok"], true);
        let cols = lib["collections"].as_array().expect("collections");
        assert_eq!(cols.len(), 3);
        assert!(cols.iter().any(|c| c["name"] == "Bluey" && c["count"] == 2 && c["category"] == "Videos"));
        assert!(cols.iter().any(|c| c["name"] == "Raffi" && c["count"] == 1 && c["category"] == "Music"));
        assert!(cols.iter().any(|c| c["name"] == "Winnie the Pooh" && c["count"] == 1 && c["category"] == "Stories"));

        let (ep_path, ep_title, ep_kind) =
            search_local_media_in(&dirs, "bluey s01e01").expect("bluey s01e01");
        assert!(ep_path.ends_with("Bluey.S01E01.Magic.Xylophone.mp4"));
        assert_eq!(ep_title, "Bluey S01E01 Magic Xylophone");
        assert_eq!(ep_kind, "video");

        let (song_path, _, song_kind) = search_local_media_in(&dirs, "music").expect("music");
        assert!(song_path.ends_with("Baby_Beluga.mp3"));
        assert_eq!(song_kind, "audio");

        let (story_path, _, story_kind) = search_local_media_in(&dirs, "stories").expect("stories");
        assert!(story_path.ends_with("Chapter01.m4a"));
        assert_eq!(story_kind, "audio");

        let (_, _, any_kind) = search_local_media_in(&dirs, "something").expect("something");
        assert_eq!(any_kind, "video");

        assert!(search_local_media_in(&dirs, "nonexistent show xyz").is_none());

        assert!(is_audio_file("/mnt/media/Music/song.mp3"));
        assert!(is_video_file("/mnt/media/Videos/show.mkv"));
        assert!(!is_audio_file("/mnt/media/Videos/show.mkv"));
        assert!(is_direct_media_url("https://www.youtube.com/watch?v=abc"));
        assert!(is_direct_media_url("http://example.com/v.mp4"));
        assert!(!is_direct_media_url("Bluey"));
        assert!(!is_direct_media_url("lofi hip hop"));

        let parsed = parse_ytdlp_output_line("Lofi Girl\tabc123\thttps://www.youtube.com/watch?v=abc123\tNA")
            .expect("ytdlp parse");
        assert_eq!(parsed.0, "https://www.youtube.com/watch?v=abc123");
        assert_eq!(parsed.1, "Lofi Girl");

        let fallback = parse_ytdlp_output_line("Test Video\txyz789\tNA\tNA").expect("id fallback");
        assert_eq!(fallback.0, "https://www.youtube.com/watch?v=xyz789");
        assert_eq!(fallback.1, "Test Video");

        let enriched = format_media_search_error(
            "jazz",
            "yt-dlp search failed: HTTP Error 403: Forbidden",
            &lib,
        );
        assert!(enriched.contains("MAYPHUS_YTDLP_COOKIES"));
        assert!(enriched.contains("Bluey"));
        assert!(enriched.contains("Raffi"));

        assert!(!mpv_hwdec().is_empty());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn natural_sort_and_progress_resume_next_logic() {
        assert_eq!(natural_cmp("S01E02.mp4", "S01E10.mp4"), Ordering::Less);
        assert_eq!(natural_cmp("S01E9.mp4", "S01E10.mp4"), Ordering::Less);
        assert_eq!(natural_cmp("第2集.mp4", "第10集.mp4"), Ordering::Less);

        let base = std::env::temp_dir().join(format!("mayphus-progress-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let videos = base.join("Videos");
        let bluey = videos.join("Bluey").join("Season 01");
        std::fs::create_dir_all(&bluey).unwrap();
        let e1 = bluey.join("S01E01 Magic.mp4");
        let e2 = bluey.join("S01E02 Hospital.mp4");
        let e10 = bluey.join("S01E10 Hotel.mp4");
        std::fs::write(&e1, b"1").unwrap();
        std::fs::write(&e2, b"2").unwrap();
        std::fs::write(&e10, b"10").unwrap();
        let dirs = vec![videos];

        // Never-watched show starts at Episode 1.
        let empty = MediaProgressStore::default();
        let first = select_local_media_in(&dirs, "Bluey", &empty).expect("first");
        assert!(first.path.ends_with("S01E01 Magic.mp4"));
        assert_eq!(first.resume_sec, 0.0);
        assert!(!first.advanced_next);
        assert_eq!(first.collection_key.as_deref(), Some("videos/bluey"));

        // Save/load roundtrip with unfinished Episode 2 at 123.5s.
        let store_path = base.join("media-progress.json");
        let e2_str = e2.to_string_lossy().to_string();
        record_media_progress_at(
            &store_path,
            &e2_str,
            "S01E02 Hospital",
            Some("videos/bluey"),
            "video",
            123.5,
            420.0,
            false,
        );
        let loaded = load_media_progress_from(&store_path);
        assert_eq!(loaded.last_played.as_ref().unwrap().position_sec, 123.5);
        assert!(!loaded.last_played.as_ref().unwrap().completed);

        // Querying "Bluey", "something", or "continue" resumes S01E02 at 123.5s.
        for q in ["Bluey", "something", "continue", "继续"] {
            let sel = select_local_media_in(&dirs, q, &loaded).expect(q);
            assert_eq!(sel.path, e2_str, "query={q}");
            assert_eq!(sel.resume_sec, 123.5, "query={q}");
            assert!(!sel.advanced_next, "query={q}");
        }

        // Next advances to S01E10 (natural sort: after E02, before E10 would be wrong if lex).
        let nxt = select_local_media_in(&dirs, "next", &loaded).expect("next");
        assert!(nxt.path.ends_with("S01E10 Hotel.mp4"));
        assert_eq!(nxt.resume_sec, 0.0);
        assert!(nxt.advanced_next);

        // Completed S01E02 advances "Bluey" to S01E10 automatically.
        record_media_progress_at(
            &store_path,
            &e2_str,
            "S01E02 Hospital",
            Some("videos/bluey"),
            "video",
            415.0,
            420.0,
            false,
        );
        let done_e2 = load_media_progress_from(&store_path);
        assert!(done_e2.last_played.as_ref().unwrap().completed);
        let auto_next = select_local_media_in(&dirs, "Bluey", &done_e2).expect("auto_next");
        assert!(auto_next.path.ends_with("S01E10 Hotel.mp4"));
        assert_eq!(auto_next.resume_sec, 0.0);
        assert!(auto_next.advanced_next);

        // Completed last episode wraps around to S01E01.
        let e10_str = e10.to_string_lossy().to_string();
        record_media_progress_at(
            &store_path,
            &e10_str,
            "S01E10 Hotel",
            Some("videos/bluey"),
            "video",
            420.0,
            420.0,
            true,
        );
        let wrapped = select_local_media_in(&dirs, "next", &load_media_progress_from(&store_path))
            .expect("wrap");
        assert!(wrapped.path.ends_with("S01E01 Magic.mp4"));
        assert!(wrapped.advanced_next);

        assert!(!mpv_hwdec().is_empty());

        let _ = std::fs::remove_dir_all(&base);
    }
}
