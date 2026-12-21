use crate::web::{is_private_or_local_host, truncate_chars_utf8};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::sync::{atomic::{AtomicBool, Ordering}, OnceLock};
use std::time::{Duration, Instant};
use tokio::process::Command;
use tokio::sync::Mutex;

const DEFAULT_SESSION: &str = "mayphus";
const CMD_TIMEOUT_SECS: u64 = 35;

#[derive(Default)]
struct BrowserState {
    last_used: Option<Instant>,
    last_snapshot: String,
    profile_dir: Option<PathBuf>,
    last_state_mtime: Option<std::time::SystemTime>,
}

static STATE: OnceLock<Mutex<BrowserState>> = OnceLock::new();
static REAPER_STARTED: AtomicBool = AtomicBool::new(false);

fn state_mutex() -> &'static Mutex<BrowserState> {
    STATE.get_or_init(|| Mutex::new(BrowserState::default()))
}

fn session_name() -> String {
    std::env::var("MAYPHUS_BROWSER_SESSION")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_SESSION.to_string())
}

fn allow_local_browser_urls() -> bool {
    matches!(
        std::env::var("MAYPHUS_BROWSER_ALLOW_LOCAL")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes"
    )
}

fn headed_mode() -> bool {
    matches!(
        std::env::var("MAYPHUS_BROWSER_HEADED")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes"
    )
}

fn browser_idle_secs() -> u64 {
    std::env::var("MAYPHUS_BROWSER_IDLE_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map(|s| s.clamp(30, 3600))
        .unwrap_or(300)
}

pub fn browser_profile_dir(data_dir: &Path) -> PathBuf {
    if let Ok(raw) = std::env::var("MAYPHUS_BROWSER_PROFILE") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    data_dir.join("browser-profile")
}

pub fn browser_state_path(data_dir: &Path) -> PathBuf {
    data_dir.join("browser-state.json")
}

fn no_sandbox_mode() -> bool {
    matches!(
        std::env::var("MAYPHUS_BROWSER_NO_SANDBOX")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes"
    )
}

fn find_in_path(bin: &str) -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

pub fn find_agent_browser_binary() -> Result<String, String> {
    if let Ok(raw) = std::env::var("MAYPHUS_AGENT_BROWSER_BIN") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            if Path::new(trimmed).is_file() {
                return Ok(trimmed.to_string());
            }
            if let Some(found) = find_in_path(trimmed) {
                return Ok(found);
            }
            return Err(format!("MAYPHUS_AGENT_BROWSER_BIN not found: {trimmed}"));
        }
    }
    if let Some(found) = find_in_path("agent-browser") {
        return Ok(found);
    }
    for path in ["/opt/homebrew/bin/agent-browser", "/usr/local/bin/agent-browser"] {
        if Path::new(path).is_file() {
            return Ok(path.to_string());
        }
    }
    Err("agent-browser CLI not found. Install via `brew install agent-browser` or set MAYPHUS_AGENT_BROWSER_BIN.".into())
}

pub fn find_chrome_binary() -> Option<String> {
    if let Ok(raw) = std::env::var("MAYPHUS_BROWSER_BIN") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            if Path::new(trimmed).is_file() {
                return Some(trimmed.to_string());
            }
            if let Some(found) = find_in_path(trimmed) {
                return Some(found);
            }
        }
    }

    #[cfg(target_os = "macos")]
    for mac_path in [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
    ] {
        if Path::new(mac_path).is_file() {
            return Some(mac_path.to_string());
        }
    }

    for candidate in ["chromium", "chromium-browser", "google-chrome", "google-chrome-stable"] {
        if let Some(found) = find_in_path(candidate) {
            return Some(found);
        }
    }
    None
}

pub fn validate_browser_url(url: &str) -> Result<String, String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("url is required".into());
    }
    let parsed = reqwest::Url::parse(trimmed).map_err(|e| format!("invalid url: {e}"))?;
    match parsed.scheme() {
        "http" | "https" => {}
        other => return Err(format!("disallowed browser URL scheme '{other}'")),
    }
    let Some(host) = parsed.host_str() else {
        return Err("url is missing host".into());
    };
    if !allow_local_browser_urls() && is_private_or_local_host(host) {
        return Err(format!(
            "blocked private or local host '{host}' (set MAYPHUS_BROWSER_ALLOW_LOCAL=1 to override)"
        ));
    }
    Ok(parsed.to_string())
}

pub fn is_sensitive_action_label(label: &str) -> bool {
    let lower = label.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    const PATTERNS: &[&str] = &[
        "pay now",
        "confirm payment",
        "place order",
        "submit order",
        "buy now",
        "purchase",
        "checkout",
        "send money",
        "wire transfer",
        "transfer",
        "delete account",
        "delete",
        "unsubscribe",
        "authorize",
        "pay",
        "支付",
        "立即购买",
        "提交订单",
        "确认付款",
        "转账",
        "删除",
    ];
    for pat in PATTERNS {
        if pat.is_ascii() {
            if pat.contains(' ') {
                if lower.contains(pat) {
                    return true;
                }
            } else if lower
                .split(|c: char| !c.is_alphanumeric())
                .any(|word| word == *pat)
            {
                return true;
            }
        } else if label.contains(pat) {
            return true;
        }
    }
    false
}

pub fn detect_login_or_captcha(
    url: &str,
    title: &str,
    has_password_input: bool,
    text_snippet: &str,
) -> (bool, Option<String>) {
    let url_l = url.to_ascii_lowercase();
    let title_l = title.to_ascii_lowercase();
    let text_l = text_snippet
        .chars()
        .take(1600)
        .collect::<String>()
        .to_ascii_lowercase();

    for marker in ["verify you are human", "recaptcha", "hcaptcha", "turnstile", "captcha"] {
        if title_l.contains(marker) || text_l.contains(marker) {
            return (true, Some(format!("captcha_or_bot_check:{marker}")));
        }
    }
    if has_password_input {
        return (true, Some("password_input_visible".into()));
    }
    for url_pat in ["/login", "/signin", "/sign-in", "/auth", "accounts.google.", "/passport"] {
        if url_l.contains(url_pat) {
            return (true, Some(format!("login_url:{url_pat}")));
        }
    }
    for title_pat in ["sign in", "log in", "login", "登录", "登入"] {
        if title_l.contains(title_pat) {
            return (true, Some(format!("login_title:{title_pat}")));
        }
    }
    (false, None)
}

fn snapshot_has_password_hint(snapshot: &str) -> bool {
    snapshot.lines().any(|line| {
        let l = line.to_ascii_lowercase();
        (l.contains("textbox") || l.contains("input"))
            && (l.contains("password") || line.contains("密码"))
    })
}

pub fn extract_ref_label_from_snapshot(snapshot: &str, target_ref: &str) -> Option<String> {
    let norm = target_ref.trim().trim_start_matches('@');
    if norm.is_empty() {
        return None;
    }
    let needle = format!("[ref={norm}]");
    let line = snapshot.lines().find(|l| l.contains(&needle))?;
    let trimmed = line.trim().trim_start_matches('-').trim();
    if let Some(first_q) = trimmed.find('"') {
        let rest = &trimmed[first_q + 1..];
        if let Some(end_q) = rest.find('"') {
            let label = rest[..end_q].trim();
            if !label.is_empty() {
                return Some(label.to_string());
            }
        }
    }
    Some(trimmed.to_string())
}

fn normalize_target(args: &Value) -> Result<String, String> {
    if let Some(r) = args
        .get("ref")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(if r.starts_with('@') {
            r.to_string()
        } else {
            format!("@{r}")
        });
    }
    if let Some(s) = args
        .get("selector")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(s.to_string());
    }
    Err("ref or selector is required".into())
}

fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn spawn_idle_reaper() {
    if REAPER_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        loop {
            interval.tick().await;
            let should_close = {
                let st = state_mutex().lock().await;
                st.last_used
                    .map(|t| t.elapsed() > Duration::from_secs(browser_idle_secs()))
                    .unwrap_or(false)
            };
            if should_close {
                tracing::info!("closing idle agent-browser session");
                if let Ok(bin) = find_agent_browser_binary() {
                    let _ = Command::new(&bin)
                        .args(["--session", &session_name(), "close"])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .await;
                }
                let mut st = state_mutex().lock().await;
                st.last_used = None;
                st.last_snapshot.clear();
            }
        }
    });
}

async fn run_ab(data_dir: &Path, subargs: &[&str], with_profile: bool) -> Result<String, String> {
    let bin = find_agent_browser_binary()?;
    let profile_dir = browser_profile_dir(data_dir);
    if with_profile {
        ensure_private_dir(&profile_dir)?;
    }

    let mut cmd = Command::new(&bin);
    cmd.kill_on_drop(true);
    cmd.arg("--session").arg(session_name());
    if with_profile {
        cmd.arg("--profile").arg(&profile_dir);
        if headed_mode() {
            cmd.arg("--headed");
        }
        if no_sandbox_mode() {
            cmd.arg("--args").arg("--no-sandbox");
        }
    }
    if let Some(chrome) = find_chrome_binary() {
        cmd.env("AGENT_BROWSER_EXECUTABLE_PATH", chrome);
    }
    cmd.args(subargs);

    let out = tokio::time::timeout(Duration::from_secs(CMD_TIMEOUT_SECS), cmd.output())
        .await
        .map_err(|_| format!("agent-browser timed out after {CMD_TIMEOUT_SECS}s"))?
        .map_err(|e| format!("failed to run agent-browser '{bin}': {e}"))?;

    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if !out.status.success() {
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(format!("agent-browser failed: {detail}"));
    }
    Ok(stdout)
}

async fn touch_state(profile_dir: &Path, snapshot: Option<String>) {
    spawn_idle_reaper();
    let mut st = state_mutex().lock().await;
    st.last_used = Some(Instant::now());
    st.profile_dir = Some(profile_dir.to_path_buf());
    if let Some(s) = snapshot {
        st.last_snapshot = s;
    }
}

pub async fn browser_open(data_dir: &Path, url: &str, wait_ms: u64) -> Result<Value, String> {
    let valid = validate_browser_url(url)?;
    let state_path = browser_state_path(data_dir);
    if let Ok(meta) = std::fs::metadata(&state_path) {
        let mtime = meta.modified().ok();
        let should_load = {
            let st = state_mutex().lock().await;
            mtime.is_some() && mtime != st.last_state_mtime
        };
        if should_load {
            let sp = state_path.to_string_lossy().to_string();
            match run_ab(data_dir, &["state", "load", &sp], true).await {
                Ok(_) => {
                    let mut st = state_mutex().lock().await;
                    st.last_state_mtime = mtime;
                }
                Err(err) => {
                    tracing::warn!("browser state load failed ({}): {err}", state_path.display());
                }
            }
        }
    }
    let _ = run_ab(data_dir, &["open", &valid], true).await?;
    if wait_ms > 0 {
        tokio::time::sleep(Duration::from_millis(wait_ms.min(5_000))).await;
    }
    browser_snapshot(data_dir, 6_000).await
}

pub async fn browser_snapshot(data_dir: &Path, max_chars: usize) -> Result<Value, String> {
    let cap = max_chars.clamp(500, 16_000);
    let url = run_ab(data_dir, &["get", "url"], true).await.unwrap_or_default();
    let title = run_ab(data_dir, &["get", "title"], true).await.unwrap_or_default();
    let mut raw_snap = run_ab(data_dir, &["snapshot", "-c"], true)
        .await
        .unwrap_or_default();
    if raw_snap.trim().is_empty() {
        raw_snap = run_ab(data_dir, &["snapshot"], true).await?;
    }
    let profile_dir = browser_profile_dir(data_dir);
    touch_state(&profile_dir, Some(raw_snap.clone())).await;

    let has_pw = snapshot_has_password_hint(&raw_snap);
    let (needs_login, auth_hint) = detect_login_or_captcha(&url, &title, has_pw, &raw_snap);
    let (snapshot, truncated) = truncate_chars_utf8(&raw_snap, cap);

    Ok(json!({
        "ok": true,
        "url": url,
        "title": title,
        "needsLogin": needs_login,
        "authHint": auth_hint,
        "snapshot": snapshot,
        "truncated": truncated
    }))
}

pub async fn browser_act(data_dir: &Path, args: &Value) -> Result<Value, String> {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let confirmed = args.get("confirmed").and_then(|v| v.as_bool()).unwrap_or(false);

    match action.as_str() {
        "click" => {
            let target = normalize_target(args)?;
            if !confirmed {
                let last = state_mutex().lock().await.last_snapshot.clone();
                if let Some(label) = extract_ref_label_from_snapshot(&last, &target) {
                    if is_sensitive_action_label(&label) {
                        return Ok(json!({
                            "ok": false,
                            "requiresApproval": true,
                            "action": "click",
                            "target": label,
                            "reason": format!("Sensitive browser action requires human approval: {label}")
                        }));
                    }
                }
            }
            let _ = run_ab(data_dir, &["click", &target], true).await?;
            tokio::time::sleep(Duration::from_millis(400)).await;
            browser_snapshot(data_dir, 6_000).await
        }
        "type" | "fill" => {
            let target = normalize_target(args)?;
            let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let submit = args.get("submit").and_then(|v| v.as_bool()).unwrap_or(false);
            let _ = run_ab(data_dir, &["fill", &target, "--", text], true).await?;
            if submit {
                let _ = run_ab(data_dir, &["press", "Enter"], true).await?;
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            browser_snapshot(data_dir, 6_000).await
        }
        "select" => {
            let target = normalize_target(args)?;
            let value = args
                .get("value")
                .or_else(|| args.get("text"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let _ = run_ab(data_dir, &["select", &target, value], true).await?;
            browser_snapshot(data_dir, 6_000).await
        }
        "hover" => {
            let target = normalize_target(args)?;
            let _ = run_ab(data_dir, &["hover", &target], true).await?;
            browser_snapshot(data_dir, 6_000).await
        }
        "press" => {
            let key = args
                .get("key")
                .and_then(|v| v.as_str())
                .unwrap_or("Enter")
                .trim();
            let _ = run_ab(data_dir, &["press", key], true).await?;
            tokio::time::sleep(Duration::from_millis(400)).await;
            browser_snapshot(data_dir, 6_000).await
        }
        "scroll" => {
            let dy = args.get("scrollY").and_then(|v| v.as_i64()).unwrap_or(600);
            let dir = if dy < 0 { "up" } else { "down" };
            let px = dy.unsigned_abs().clamp(100, 4000).to_string();
            let _ = run_ab(data_dir, &["scroll", dir, &px], true).await?;
            browser_snapshot(data_dir, 6_000).await
        }
        "back" => {
            let _ = run_ab(data_dir, &["back"], true).await?;
            browser_snapshot(data_dir, 6_000).await
        }
        "reload" => {
            let _ = run_ab(data_dir, &["reload"], true).await?;
            browser_snapshot(data_dir, 6_000).await
        }
        "tab" => {
            if let Some(idx) = args.get("index").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                let _ = run_ab(data_dir, &["tab", idx], true).await?;
                return browser_snapshot(data_dir, 6_000).await;
            }
            if let Some(num) = args.get("index").and_then(|v| v.as_u64()) {
                let id = format!("t{num}");
                let _ = run_ab(data_dir, &["tab", &id], true).await?;
                return browser_snapshot(data_dir, 6_000).await;
            }
            let out = run_ab(data_dir, &["tab"], true).await?;
            Ok(json!({ "ok": true, "tabs": out }))
        }
        other => Err(format!("Unsupported browser action: {other}")),
    }
}

pub async fn browser_close(data_dir: &Path) -> Result<Value, String> {
    let res = run_ab(data_dir, &["close"], false).await;
    let mut st = state_mutex().lock().await;
    st.last_used = None;
    st.last_snapshot.clear();
    match res {
        Ok(_) => Ok(json!({ "ok": true, "closed": true })),
        Err(e) => Ok(json!({ "ok": true, "closed": false, "note": e })),
    }
}

fn set_mode_600(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    let _ = path;
}

pub fn run_browser_login(
    data_dir: &Path,
    url: Option<&str>,
    sync_host: Option<&str>,
) -> Result<(), String> {
    let profile_dir = browser_profile_dir(data_dir);
    ensure_private_dir(&profile_dir)?;

    // Stop any headless agent-browser session so the profile lock is released.
    if let Ok(ab) = find_agent_browser_binary() {
        let _ = StdCommand::new(&ab)
            .args(["--session", &session_name(), "close"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        std::thread::sleep(Duration::from_millis(400));
    }

    let start_url = match url.map(str::trim).filter(|s| !s.is_empty()) {
        Some(u) => validate_browser_url(u)?,
        None => "about:blank".to_string(),
    };

    if let Some(host) = sync_host.map(str::trim).filter(|s| !s.is_empty()) {
        let ab = find_agent_browser_binary()?;
        let state_path = browser_state_path(data_dir);
        let sess = session_name();

        println!(
            "Opening dedicated Mayphus browser profile: {}",
            profile_dir.display()
        );
        let mut open_cmd = StdCommand::new(&ab);
        open_cmd
            .arg("--session")
            .arg(&sess)
            .arg("--profile")
            .arg(&profile_dir)
            .arg("--headed");
        if let Some(chrome) = find_chrome_binary() {
            open_cmd.env("AGENT_BROWSER_EXECUTABLE_PATH", chrome);
        }
        let open_status = open_cmd
            .args(["open", &start_url])
            .status()
            .map_err(|e| format!("failed to launch agent-browser '{ab}': {e}"))?;
        if !open_status.success() {
            return Err(format!("agent-browser open exited with status {open_status}"));
        }

        print!("Sign in to your sites in the browser window, then press Enter here to save & sync cookies to {host}: ");
        {
            use std::io::Write;
            let _ = std::io::stdout().flush();
        }
        let mut buf = String::new();
        let _ = std::io::stdin().read_line(&mut buf);

        let save_status = StdCommand::new(&ab)
            .args([
                "--session",
                &sess,
                "state",
                "save",
                &state_path.to_string_lossy(),
            ])
            .status()
            .map_err(|e| format!("failed to save browser state: {e}"))?;
        if !save_status.success() {
            return Err(format!("agent-browser state save failed ({save_status})"));
        }
        set_mode_600(&state_path);

        let _ = StdCommand::new(&ab)
            .args(["--session", &sess, "close"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();

        println!("Syncing browser state to {host}:~/.mayphus/browser-state.json ...");
        let scp_status = StdCommand::new("scp")
            .args([
                "-q",
                &state_path.to_string_lossy(),
                &format!("{host}:~/.mayphus/browser-state.json"),
            ])
            .status()
            .map_err(|e| format!("scp failed: {e}"))?;
        if !scp_status.success() {
            return Err(format!("scp to {host} failed ({scp_status})"));
        }
        let ssh_status = StdCommand::new("ssh")
            .args([
                host,
                "chmod 600 ~/.mayphus/browser-state.json && (export PATH=\"$HOME/.local/bin:$PATH\"; agent-browser --session mayphus close >/dev/null 2>&1 || true)",
            ])
            .status()
            .map_err(|e| format!("ssh post-sync failed: {e}"))?;
        if !ssh_status.success() {
            return Err(format!("ssh post-sync on {host} failed ({ssh_status})"));
        }
        println!("Synced browser login state to {host}.");
        return Ok(());
    }

    println!(
        "Opening dedicated Mayphus browser profile: {}",
        profile_dir.display()
    );
    println!(
        "Sign in to your sites in the browser window, then close it to save the session for Mayphus."
    );

    if let Some(chrome) = find_chrome_binary() {
        let mut child = StdCommand::new(&chrome)
            .arg(format!("--user-data-dir={}", profile_dir.display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--disable-sync")
            .arg(&start_url)
            .spawn()
            .map_err(|e| format!("failed to launch '{chrome}': {e}"))?;
        let status = child
            .wait()
            .map_err(|e| format!("browser wait failed: {e}"))?;
        if !status.success() {
            return Err(format!("browser exited with status {status}"));
        }
    } else {
        let ab = find_agent_browser_binary()?;
        let status = StdCommand::new(&ab)
            .args([
                "--session",
                &session_name(),
                "--profile",
                &profile_dir.to_string_lossy(),
                "--headed",
                "open",
                &start_url,
            ])
            .status()
            .map_err(|e| format!("failed to launch agent-browser '{ab}': {e}"))?;
        if !status.success() {
            return Err(format!("agent-browser login exited with status {status}"));
        }
    }

    println!("Session saved in {}.", profile_dir.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_browser_urls_and_blocks_loopback_and_schemes() {
        assert!(validate_browser_url("https://example.com").is_ok());
        assert!(validate_browser_url("http://docs.rs/tokio").is_ok());
        assert!(validate_browser_url("file:///etc/passwd").is_err());
        assert!(validate_browser_url("chrome://settings").is_err());
        assert!(validate_browser_url("http://127.0.0.1:9123/health").is_err());
        assert!(validate_browser_url("http://localhost:3000").is_err());
        assert!(validate_browser_url("http://169.254.169.254/latest").is_err());
    }

    #[test]
    fn detects_sensitive_actions_in_en_and_zh() {
        assert!(is_sensitive_action_label("Pay now"));
        assert!(is_sensitive_action_label("Place Order ($49.00)"));
        assert!(is_sensitive_action_label("Delete account"));
        assert!(is_sensitive_action_label("提交订单"));
        assert!(is_sensitive_action_label("立即购买"));
        assert!(!is_sensitive_action_label("Next page"));
        assert!(!is_sensitive_action_label("Display settings"));
        assert!(!is_sensitive_action_label("Payment history"));
    }

    #[test]
    fn detects_login_walls_and_captcha_hints() {
        assert_eq!(
            detect_login_or_captcha("https://example.com/dashboard", "Dashboard", true, "").0,
            true
        );
        assert_eq!(
            detect_login_or_captcha("https://example.com/login", "Welcome", false, "").0,
            true
        );
        let (cap, hint) = detect_login_or_captcha(
            "https://example.com",
            "Checking",
            false,
            "Please verify you are human",
        );
        assert!(cap);
        assert!(hint.unwrap_or_default().contains("captcha"));
        assert_eq!(
            detect_login_or_captcha("https://example.com/docs", "Docs", false, "Hello world"),
            (false, None)
        );
    }

    #[test]
    fn extracts_ref_labels_from_accessibility_snapshot() {
        let snap = "\
- link \"Learn more\" [ref=e1]
- textbox \"Email\" [ref=e2]
- button \"Place Order\" [ref=e3]
- button \"提交订单\" [ref=e4]";
        assert_eq!(
            extract_ref_label_from_snapshot(snap, "e1").as_deref(),
            Some("Learn more")
        );
        assert_eq!(
            extract_ref_label_from_snapshot(snap, "@e3").as_deref(),
            Some("Place Order")
        );
        assert_eq!(
            extract_ref_label_from_snapshot(snap, "e4").as_deref(),
            Some("提交订单")
        );
        assert_eq!(extract_ref_label_from_snapshot(snap, "e99"), None);
    }

    #[test]
    fn resolves_browser_state_path() {
        let p = browser_state_path(Path::new("/tmp/mayphus-test"));
        assert_eq!(p, PathBuf::from("/tmp/mayphus-test/browser-state.json"));
    }

    #[tokio::test]
    #[ignore]
    async fn live_agent_browser_smoke_test() {
        let dir = std::env::temp_dir().join(format!("mayphus-ab-smoke-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let snap = browser_open(&dir, "https://example.com", 0)
            .await
            .expect("browser_open should succeed");
        assert_eq!(snap["ok"], true);
        assert!(
            snap["title"].as_str().unwrap_or("").contains("Example"),
            "unexpected title: {snap}"
        );
        assert!(
            snap["snapshot"].as_str().unwrap_or("").contains("[ref=e1]"),
            "expected [ref=e1] in snapshot: {snap}"
        );
        assert_eq!(snap["needsLogin"], false);
        let closed = browser_close(&dir)
            .await
            .expect("browser_close should succeed");
        assert_eq!(closed["closed"], true);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
