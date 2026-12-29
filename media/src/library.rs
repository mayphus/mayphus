use mayphus::types::now_unix_ms;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

static MEDIA_PROGRESS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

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


pub(super) fn is_media_completed(position_sec: f64, duration_sec: f64, force_completed: bool) -> bool {
    if force_completed {
        return true;
    }
    duration_sec > 10.0 && ((position_sec / duration_sec) >= 0.90 || (duration_sec - position_sec) <= 15.0)
}

pub(super) struct MediaProgressUpdate<'a> {
    pub media_path: &'a str,
    pub title: &'a str,
    pub collection_key: Option<&'a str>,
    pub media_kind: &'a str,
    pub position_sec: f64,
    pub duration_sec: f64,
    pub force_completed: bool,
}

pub(super) fn record_media_progress_at(store_path: &Path, update: MediaProgressUpdate<'_>) {
    let _guard = MEDIA_PROGRESS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut store = load_media_progress_from(store_path);
    let existing = store.files.get(update.media_path);
    let eff_dur = if update.duration_sec > 0.0 {
        update.duration_sec
    } else {
        existing.map(|e| e.duration_sec).unwrap_or(0.0)
    };
    let eff_pos = if update.position_sec.is_finite() && update.position_sec >= 0.0 {
        update.position_sec
    } else {
        0.0
    };
    let completed = is_media_completed(eff_pos, eff_dur, update.force_completed);
    let entry = MediaProgressEntry {
        collection_key: update.collection_key.map(String::from),
        path: update.media_path.to_string(),
        title: update.title.to_string(),
        media_kind: update.media_kind.to_string(),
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
        MediaProgressUpdate {
            media_path,
            title,
            collection_key,
            media_kind,
            position_sec,
            duration_sec,
            force_completed,
        },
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
pub(super) const MPV_LOG_PATH: &str = "/tmp/mayphus-mpv.log";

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
        .unwrap_or_else(|| "auto-safe".into())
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

fn is_hidden_name(name: &std::ffi::OsStr) -> bool {
    name.to_string_lossy().starts_with('.')
}

pub(super) fn collect_media_files(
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

pub(super) fn clean_media_title(path: &std::path::Path) -> String {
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
        subdirs.sort_by_key(|a| a.0.to_lowercase());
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

pub(super) fn next_in_collection(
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

pub(super) fn resume_or_advance_entry(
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

    let mut norm = query.trim().to_lowercase();
    for suffix in [" on the television", " on television", " on the tv", " on tv", " on screen"] {
        if let Some(stripped) = norm.strip_suffix(suffix) {
            norm = stripped.trim().to_string();
        }
    }
    for prefix in ["play ", "watch ", "put on "] {
        if let Some(stripped) = norm.strip_prefix(prefix) {
            norm = stripped.trim().to_string();
        }
    }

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
        ""
            | "something"
            | "anything"
            | "video"
            | "videos"
            | "show"
            | "shows"
            | "tv"
            | "tv show"
            | "tv shows"
            | "television"
            | "media"
            | "movie"
            | "movies"
            | "cartoon"
            | "电视"
            | "视频"
            | "动画"
            | "动画片"
            | "看电视"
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
        let music_pool: Vec<_> = files
            .iter()
            .filter(|f| f.2 == "audio" && f.0.to_string_lossy().to_lowercase().contains("music"))
            .collect();
        let pool: Vec<_> = if !music_pool.is_empty() {
            music_pool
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

#[cfg(test)]
pub fn search_local_media_in(
    dirs: &[PathBuf],
    query: &str,
) -> Option<(String, String, &'static str)> {
    select_local_media_in(dirs, query, &MediaProgressStore::default())
        .map(|s| (s.path, s.title, s.media_kind))
}

pub(super) fn parse_ytdlp_output_line(line: &str) -> Option<(String, String)> {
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

pub(super) async fn resolve_ytdlp_search(query: &str) -> Result<(String, String), String> {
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

pub(super) fn is_direct_media_url(raw: &str) -> bool {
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
