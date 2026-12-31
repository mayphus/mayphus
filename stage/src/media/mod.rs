mod cec;
mod library;
mod yield_ctrl;

pub use cec::hdmi_cec_power;
pub use library::*;
pub use yield_ctrl::{
    clear_yielded_media, has_yielded_media, restore_yielded_media, yield_media_for_card,
};
use yield_ctrl::YIELDED_MEDIA;
#[cfg(test)]
use yield_ctrl::YieldedMedia;

use mayphus::types::now_unix_ms;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::Mutex;

static ACTIVE_MEDIA_PID: Mutex<Option<u32>> = Mutex::const_new(None);
static ACTIVE_MEDIA_TITLE: Mutex<Option<String>> = Mutex::const_new(None);
static ACTIVE_MEDIA_KIND: Mutex<Option<&'static str>> = Mutex::const_new(None);
static ACTIVE_MEDIA_PATH: Mutex<Option<String>> = Mutex::const_new(None);
static ACTIVE_MEDIA_COLLECTION: Mutex<Option<String>> = Mutex::const_new(None);
static ACTIVE_MEDIA_POS: Mutex<(f64, f64)> = Mutex::const_new((0.0, 0.0));
static ACTIVE_MEDIA_STARTED_MS: Mutex<i64> = Mutex::const_new(0);

pub async fn is_video_playing() -> bool {
    ACTIVE_MEDIA_PID.lock().await.is_some()
        && *ACTIVE_MEDIA_KIND.lock().await == Some("video")
}

pub async fn is_media_playing() -> bool {
    ACTIVE_MEDIA_PID.lock().await.is_some()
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
    let live_pos = tokio::time::timeout(Duration::from_millis(300), query_mpv_pos_duration())
        .await
        .ok()
        .flatten();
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

async fn try_switch_running_mpv(
    url: &str,
    title: Option<&str>,
    collection_key: Option<String>,
    start_sec: f64,
    media_kind: &'static str,
) -> bool {
    if ACTIVE_MEDIA_PID.lock().await.is_none() {
        return false;
    }
    if *ACTIVE_MEDIA_KIND.lock().await != Some(media_kind) {
        return false;
    }
    if ACTIVE_MEDIA_PATH.lock().await.as_deref() == Some(url) {
        let started = *ACTIVE_MEDIA_STARTED_MS.lock().await;
        if started > 0 && now_unix_ms().saturating_sub(started) < 8_000 {
            return true;
        }
        if mpv_ipc_timeout(
            json!(["set_property", "pause", false]),
            Duration::from_millis(250),
            Duration::from_millis(400),
        )
        .await
        .is_ok()
        {
            return true;
        }
    }
    if mpv_ipc(json!(["loadfile", url, "replace"])).await.is_err() {
        return false;
    }
    let _ = mpv_ipc(json!(["set_property", "pause", false])).await;
    if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
        let _ = mpv_ipc(json!(["set_property", "force-media-title", t])).await;
    }
    let eff_start = if start_sec.is_finite() && start_sec >= 2.0 {
        let _ = mpv_ipc(json!(["seek", start_sec, "absolute"])).await;
        start_sec
    } else {
        0.0
    };
    let display_title = title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(url)
        .to_string();
    *ACTIVE_MEDIA_TITLE.lock().await = Some(display_title.clone());
    *ACTIVE_MEDIA_KIND.lock().await = Some(media_kind);
    *ACTIVE_MEDIA_PATH.lock().await = Some(url.to_string());
    *ACTIVE_MEDIA_COLLECTION.lock().await = collection_key.clone();
    *ACTIVE_MEDIA_POS.lock().await = (eff_start, 0.0);
    *ACTIVE_MEDIA_STARTED_MS.lock().await = now_unix_ms();
    record_media_progress(
        url,
        &display_title,
        collection_key.as_deref(),
        media_kind,
        eff_start,
        0.0,
        false,
    );
    true
}

pub async fn play_media_url_full(
    url: &str,
    title: Option<&str>,
    collection_key: Option<String>,
    start_sec: f64,
) -> Result<(), String> {
    clear_yielded_media().await;
    let media_kind: &'static str = if is_audio_file(url) { "audio" } else { "video" };
    if try_switch_running_mpv(url, title, collection_key.clone(), start_sec, media_kind).await {
        return Ok(());
    }
    stop_mpv_process_only().await;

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
    if media_kind == "audio" {
        cmd.args([
            "--no-video",
            "--no-terminal",
            "--save-position-on-quit",
            &watch_arg,
            &ipc_arg,
        ]);
    } else {
        cmd.args([
            "--fs",
            "--no-osc",
            "--no-osd-bar",
            "--osd-level=0",
            "--no-terminal",
            "--profile=fast",
            "--vo=gpu",
        ]);
        if std::env::var("WAYLAND_DISPLAY")
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
        {
            cmd.arg("--gpu-context=wayland");
        }
        cmd.args([
            &hwdec_arg,
            &ytdl_fmt_arg,
            "--save-position-on-quit",
            &watch_arg,
            &ipc_arg,
        ]);
    }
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
    let display_title = title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(url)
        .to_string();

    *ACTIVE_MEDIA_PID.lock().await = pid;
    *ACTIVE_MEDIA_STARTED_MS.lock().await = now_unix_ms();
    *ACTIVE_MEDIA_TITLE.lock().await = Some(display_title.clone());
    *ACTIVE_MEDIA_KIND.lock().await = Some(media_kind);
    *ACTIVE_MEDIA_PATH.lock().await = Some(url.to_string());
    *ACTIVE_MEDIA_COLLECTION.lock().await = collection_key.clone();
    *ACTIVE_MEDIA_POS.lock().await = (eff_start, 0.0);

    let is_remote = url.starts_with("http://") || url.starts_with("https://");
    let poll_attempts = if is_remote { 30 } else { 3 };
    for attempt in 0..poll_attempts {
        tokio::time::sleep(Duration::from_millis(if is_remote { 100 } else { 50 })).await;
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
                *ACTIVE_MEDIA_STARTED_MS.lock().await = 0;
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
        // For remote streams, stop waiting as soon as mpv reports a loaded time-pos or duration.
        if is_remote && attempt >= 4 && query_mpv_pos_duration().await.is_some() {
            break;
        }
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
                            let cur_path = ACTIVE_MEDIA_PATH.lock().await.clone();
                            let cur_title = ACTIVE_MEDIA_TITLE.lock().await.clone();
                            let cur_col = ACTIVE_MEDIA_COLLECTION.lock().await.clone();
                            let cur_kind = ACTIVE_MEDIA_KIND.lock().await.unwrap_or("video");
                            if let Some(p) = cur_path {
                                let t = cur_title.unwrap_or_else(|| p.clone());
                                record_media_progress(
                                    &p,
                                    &t,
                                    cur_col.as_deref(),
                                    cur_kind,
                                    pos,
                                    eff_dur,
                                    false,
                                );
                            }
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
            let last_path = ACTIVE_MEDIA_PATH.lock().await.take().unwrap_or_else(|| bg_path.clone());
            let last_title = ACTIVE_MEDIA_TITLE.lock().await.take().unwrap_or_else(|| bg_title.clone());
            let last_col = ACTIVE_MEDIA_COLLECTION.lock().await.take().or_else(|| bg_col.clone());
            let last_kind = ACTIVE_MEDIA_KIND.lock().await.take().unwrap_or(media_kind);
            *ACTIVE_MEDIA_POS.lock().await = (0.0, 0.0);
            *ACTIVE_MEDIA_STARTED_MS.lock().await = 0;
            if matches!(exit_status, Ok(s) if s.success()) && (last_dur > 0.0 || last_pos > 0.0) {
                record_media_progress(
                    &last_path,
                    &last_title,
                    last_col.as_deref(),
                    last_kind,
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

    if !youtube_search_enabled() {
        return Err(format_media_search_error(
            effective_query,
            "YouTube search is disabled (set MAYPHUS_MEDIA_YOUTUBE=1 to enable)",
            &list_media_library(),
        ));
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

fn youtube_search_enabled() -> bool {
    std::env::var("MAYPHUS_MEDIA_YOUTUBE")
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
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

async fn stop_mpv_process_only() {
    snapshot_active_media_progress(false).await;
    let pid = ACTIVE_MEDIA_PID.lock().await.take();
    if let Some(pid) = pid {
        // Ask mpv to persist watch-later position cleanly with tight timeouts before SIGTERM.
        let _ = mpv_ipc_timeout(
            json!(["quit-watch-later"]),
            Duration::from_millis(150),
            Duration::from_millis(200),
        )
        .await;
        let pid_str = pid.to_string();
        let mut still_alive = true;
        for _ in 0..3 {
            tokio::time::sleep(Duration::from_millis(30)).await;
            let alive = tokio::process::Command::new("kill")
                .args(["-0", &pid_str])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .await
                .map(|s| s.success())
                .unwrap_or(false);
            if !alive {
                still_alive = false;
                break;
            }
        }
        if still_alive {
            let _ = tokio::process::Command::new("kill")
                .args(["-TERM", &pid_str])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .await;
        }
    }
    *ACTIVE_MEDIA_TITLE.lock().await = None;
    *ACTIVE_MEDIA_KIND.lock().await = None;
    *ACTIVE_MEDIA_PATH.lock().await = None;
    *ACTIVE_MEDIA_COLLECTION.lock().await = None;
    *ACTIVE_MEDIA_POS.lock().await = (0.0, 0.0);
    *ACTIVE_MEDIA_STARTED_MS.lock().await = 0;
    let _ = tokio::fs::remove_file(mpv_socket_path()).await;
}

pub async fn stop_local_media() {
    clear_yielded_media().await;
    stop_mpv_process_only().await;
}

pub async fn mpv_ipc(command: Value) -> Result<Value, String> {
    mpv_ipc_timeout(command, Duration::from_millis(800), Duration::from_millis(1200)).await
}

pub async fn mpv_ipc_timeout(
    command: Value,
    connect_timeout: Duration,
    read_timeout: Duration,
) -> Result<Value, String> {
    let sock = mpv_socket_path();
    let stream = tokio::time::timeout(connect_timeout, UnixStream::connect(&sock))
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
    let deadline = tokio::time::Instant::now() + read_timeout;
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
            if let Some(res) = restore_yielded_media(None).await? {
                return Ok(res);
            }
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
        if let Some(y) = YIELDED_MEDIA.lock().await.clone() {
            return json!({
                "active": false,
                "yielded": true,
                "title": y.title.unwrap_or(y.url),
                "positionSec": y.start_sec
            });
        }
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
    use std::cmp::Ordering;

    static TEST_MEDIA_LOCK: Mutex<()> = Mutex::const_new(());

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
        for q in ["media", "television", "media on television", "play media on tv"] {
            let (_, _, k) = search_local_media_in(&dirs, q).expect(q);
            assert_eq!(k, "video", "query={q}");
        }
        let (bluey_tv_path, _, _) = search_local_media_in(&dirs, "Bluey on television").expect("Bluey on television");
        assert!(bluey_tv_path.contains("Bluey"));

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
        assert_eq!(natural_cmp("Episode 2.mp4", "Episode 10.mp4"), Ordering::Less);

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
            MediaProgressUpdate {
                media_path: &e2_str,
                title: "S01E02 Hospital",
                collection_key: Some("videos/bluey"),
                media_kind: "video",
                position_sec: 123.5,
                duration_sec: 420.0,
                force_completed: false,
            },
        );
        let loaded = load_media_progress_from(&store_path);
        assert_eq!(loaded.last_played.as_ref().unwrap().position_sec, 123.5);
        assert!(!loaded.last_played.as_ref().unwrap().completed);

        // Querying "Bluey", "something", or "continue" resumes S01E02 at 123.5s.
        for q in ["Bluey", "something", "continue", "resume"] {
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
            MediaProgressUpdate {
                media_path: &e2_str,
                title: "S01E02 Hospital",
                collection_key: Some("videos/bluey"),
                media_kind: "video",
                position_sec: 415.0,
                duration_sec: 420.0,
                force_completed: false,
            },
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
            MediaProgressUpdate {
                media_path: &e10_str,
                title: "S01E10 Hotel",
                collection_key: Some("videos/bluey"),
                media_kind: "video",
                position_sec: 420.0,
                duration_sec: 420.0,
                force_completed: true,
            },
        );
        let wrapped = select_local_media_in(&dirs, "next", &load_media_progress_from(&store_path))
            .expect("wrap");
        assert!(wrapped.path.ends_with("S01E01 Magic.mp4"));
        assert!(wrapped.advanced_next);

        assert!(!mpv_hwdec().is_empty());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn yielded_media_tracks_generation_and_clears_cleanly() {
        let _guard = TEST_MEDIA_LOCK.lock().await;
        clear_yielded_media().await;
        assert!(!has_yielded_media().await);
        assert!(!yield_media_for_card(1).await);

        *YIELDED_MEDIA.lock().await = Some(YieldedMedia {
            url: "/tmp/nonexistent-video.mp4".into(),
            title: Some("Bluey".into()),
            collection_key: Some("videos/bluey".into()),
            start_sec: 42.5,
            card_generation: 1,
        });
        assert!(has_yielded_media().await);

        // Status reports inactive+yielded so voice ducking won't prematurely resume.
        let st = mpv_status().await;
        assert_eq!(st["active"], false);
        assert_eq!(st["yielded"], true);
        assert_eq!(st["title"], "Bluey");

        // A second foreground card bumps the generation that owns restoration.
        assert!(yield_media_for_card(2).await);
        assert!(restore_yielded_media(Some(1)).await.unwrap().is_none());
        assert!(has_yielded_media().await);

        // Clearing discards pending auto-resume.
        clear_yielded_media().await;
        assert!(!has_yielded_media().await);
        assert!(restore_yielded_media(None).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn play_media_target_fails_fast_when_youtube_disabled() {
        std::env::remove_var("MAYPHUS_MEDIA_YOUTUBE");
        let started = std::time::Instant::now();
        let err = play_media_target("", "mayphus_nonexistent_test_query_999")
            .await
            .expect_err("unmatched query must fail fast when YouTube disabled");
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(err.contains("YouTube search is disabled"), "unexpected err: {err}");
    }

    #[tokio::test]
    async fn try_switch_running_mpv_is_idempotent_during_startup_window() {
        let _guard = TEST_MEDIA_LOCK.lock().await;
        let test_path = "/tmp/mayphus-idempotent-test.mp4";
        *ACTIVE_MEDIA_PID.lock().await = Some(999_999);
        *ACTIVE_MEDIA_KIND.lock().await = Some("video");
        *ACTIVE_MEDIA_PATH.lock().await = Some(test_path.to_string());
        *ACTIVE_MEDIA_STARTED_MS.lock().await = now_unix_ms();

        let started = std::time::Instant::now();
        let ok = try_switch_running_mpv(test_path, Some("Test"), None, 0.0, "video").await;
        assert!(ok, "repeat play of freshly launched file must return true immediately");
        assert!(started.elapsed() < Duration::from_millis(100));

        *ACTIVE_MEDIA_PID.lock().await = None;
        *ACTIVE_MEDIA_KIND.lock().await = None;
        *ACTIVE_MEDIA_PATH.lock().await = None;
        *ACTIVE_MEDIA_STARTED_MS.lock().await = 0;
    }
}
