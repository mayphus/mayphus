use crate::web::{is_private_or_local_host, truncate_chars_utf8};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{atomic::{AtomicBool, Ordering}, OnceLock};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio_tungstenite::{connect_async, tungstenite::Message, MaybeTlsStream, WebSocketStream};

type CdpWs = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct BrowserSession {
    child: Child,
    ws: CdpWs,
    next_id: u64,
    last_used: Instant,
    profile_dir: PathBuf,
}

static MANAGER: OnceLock<Mutex<Option<BrowserSession>>> = OnceLock::new();
static REAPER_STARTED: AtomicBool = AtomicBool::new(false);

fn session_mutex() -> &'static Mutex<Option<BrowserSession>> {
    MANAGER.get_or_init(|| Mutex::new(None))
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

fn pid_file_path(profile_dir: &Path) -> PathBuf {
    profile_dir.join(".cdp-pid")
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

pub fn find_browser_binary() -> Result<String, String> {
    if let Ok(raw) = std::env::var("MAYPHUS_BROWSER_BIN") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            if Path::new(trimmed).is_file() {
                return Ok(trimmed.to_string());
            }
            if let Some(found) = find_in_path(trimmed) {
                return Ok(found);
            }
            return Err(format!("MAYPHUS_BROWSER_BIN not found: {trimmed}"));
        }
    }

    #[cfg(target_os = "macos")]
    for mac_path in [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
    ] {
        if Path::new(mac_path).is_file() {
            return Ok(mac_path.to_string());
        }
    }

    for candidate in ["chromium", "chromium-browser", "google-chrome", "google-chrome-stable"] {
        if let Some(found) = find_in_path(candidate) {
            return Ok(found);
        }
    }

    Err("No Chromium/Chrome binary found. Install Chrome/Chromium or set MAYPHUS_BROWSER_BIN.".into())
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
        return Err(format!("blocked private or local host '{host}' (set MAYPHUS_BROWSER_ALLOW_LOCAL=1 to override)"));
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
    let text_l = text_snippet.chars().take(1200).collect::<String>().to_ascii_lowercase();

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

fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn pick_free_port() -> Result<u16, String> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("bind ephemeral port: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    drop(listener);
    Ok(port)
}

fn stop_session(mut session: BrowserSession) {
    let _ = session.child.kill();
    let _ = session.child.wait();
    let _ = std::fs::remove_file(pid_file_path(&session.profile_dir));
}

fn spawn_idle_reaper() {
    if REAPER_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        loop {
            interval.tick().await;
            let mut guard = session_mutex().lock().await;
            let expired = guard
                .as_ref()
                .map(|s| s.last_used.elapsed() > Duration::from_secs(browser_idle_secs()))
                .unwrap_or(false);
            if expired {
                if let Some(session) = guard.take() {
                    tracing::info!("closing idle headless browser");
                    stop_session(session);
                }
            }
        }
    });
}

async fn ensure_session<'a>(
    guard: &'a mut Option<BrowserSession>,
    data_dir: &Path,
) -> Result<&'a mut BrowserSession, String> {
    let alive = guard
        .as_mut()
        .map(|s| matches!(s.child.try_wait(), Ok(None)))
        .unwrap_or(false);
    if !alive {
        if let Some(dead) = guard.take() {
            stop_session(dead);
        }
    }
    if guard.is_none() {
        spawn_idle_reaper();
        let bin = find_browser_binary()?;
        let profile_dir = browser_profile_dir(data_dir);
        ensure_private_dir(&profile_dir)?;
        let port = pick_free_port()?;
        let headed = matches!(
            std::env::var("MAYPHUS_BROWSER_HEADED")
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "1" | "true" | "yes"
        );
        let mut cmd = Command::new(&bin);
        cmd.arg(format!("--remote-debugging-port={port}"))
            .arg("--remote-debugging-address=127.0.0.1")
            .arg(format!("--user-data-dir={}", profile_dir.display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--disable-background-networking")
            .arg("--disable-sync")
            .arg("--window-size=1280,900")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if !headed {
            cmd.arg("--headless=new");
        }
        cmd.arg("about:blank");

        let mut child = cmd.spawn().map_err(|e| format!("spawn browser '{bin}': {e}"))?;
        let pid = child.id();
        let _ = std::fs::write(pid_file_path(&profile_dir), format!("{pid}\n"));

        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
            .map_err(|e| e.to_string())?;
        let list_url = format!("http://127.0.0.1:{port}/json/list");
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut ws_url = None;
        while Instant::now() < deadline {
            if let Ok(Some(status)) = child.try_wait() {
                let _ = std::fs::remove_file(pid_file_path(&profile_dir));
                return Err(format!("browser exited prematurely ({status})"));
            }
            if let Ok(res) = http.get(&list_url).send().await {
                if let Ok(items) = res.json::<Value>().await {
                    if let Some(arr) = items.as_array() {
                        ws_url = arr.iter().find_map(|item| {
                            if item.get("type").and_then(|v| v.as_str()) == Some("page") {
                                item.get("webSocketDebuggerUrl")
                                    .and_then(|v| v.as_str())
                                    .map(String::from)
                            } else {
                                None
                            }
                        });
                        if ws_url.is_some() {
                            break;
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        let Some(ws_url) = ws_url else {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(pid_file_path(&profile_dir));
            return Err("timed out waiting for CDP /json/list".into());
        };
        let (ws, _) = connect_async(&ws_url)
            .await
            .map_err(|e| format!("CDP websocket connect failed: {e}"))?;
        *guard = Some(BrowserSession {
            child,
            ws,
            next_id: 1,
            last_used: Instant::now(),
            profile_dir,
        });
    }
    let session = guard.as_mut().unwrap();
    session.last_used = Instant::now();
    Ok(session)
}

async fn cdp_call(
    guard: &mut Option<BrowserSession>,
    data_dir: &Path,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    let session = ensure_session(guard, data_dir).await?;
    let id = session.next_id;
    session.next_id += 1;
    let msg = json!({ "id": id, "method": method, "params": params });
    if let Err(e) = session.ws.send(Message::Text(msg.to_string().into())).await {
        if let Some(dead) = guard.take() {
            stop_session(dead);
        }
        return Err(format!("CDP send failed: {e}"));
    }

    let wait = async {
        while let Some(frame) = session.ws.next().await {
            let frame = frame.map_err(|e| format!("CDP recv failed: {e}"))?;
            let text = match frame {
                Message::Text(t) => t.to_string(),
                Message::Close(_) => return Err("CDP connection closed".into()),
                _ => continue,
            };
            let parsed: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            if parsed.get("id").and_then(|v| v.as_u64()) == Some(id) {
                if let Some(err) = parsed.get("error") {
                    return Err(format!("CDP error: {err}"));
                }
                return Ok(parsed.get("result").cloned().unwrap_or_else(|| json!({})));
            }
        }
        Err("CDP socket ended".into())
    };

    match tokio::time::timeout(Duration::from_secs(20), wait).await {
        Ok(Ok(val)) => {
            if let Some(s) = guard.as_mut() {
                s.last_used = Instant::now();
            }
            Ok(val)
        }
        Ok(Err(e)) => {
            if let Some(dead) = guard.take() {
                stop_session(dead);
            }
            Err(e)
        }
        Err(_) => {
            if let Some(dead) = guard.take() {
                stop_session(dead);
            }
            Err(format!("CDP call '{method}' timed out"))
        }
    }
}

async fn eval_js(
    guard: &mut Option<BrowserSession>,
    data_dir: &Path,
    expression: &str,
) -> Result<Value, String> {
    let res = cdp_call(
        guard,
        data_dir,
        "Runtime.evaluate",
        json!({
            "expression": expression,
            "returnByValue": true,
            "awaitPromise": true
        }),
    )
    .await?;
    if let Some(exc) = res.get("exceptionDetails") {
        return Err(format!("JS exception: {exc}"));
    }
    Ok(res.pointer("/result/value").cloned().unwrap_or(Value::Null))
}

async fn snapshot_locked(
    guard: &mut Option<BrowserSession>,
    data_dir: &Path,
    max_chars: usize,
) -> Result<Value, String> {
    let cap = max_chars.clamp(500, 16_000);
    let js = format!(
        r#"(() => {{
  const isVis = (el) => {{
    const r = el.getBoundingClientRect();
    const s = getComputedStyle(el);
    return r.width > 0 && r.height > 0 && s.visibility !== 'hidden' && s.display !== 'none';
  }};
  document.querySelectorAll('[data-mayphus-ref]').forEach(el => el.removeAttribute('data-mayphus-ref'));
  const els = [];
  let idx = 1;
  for (const el of document.querySelectorAll('a[href],button,input,textarea,select,[role="button"],[role="link"]')) {{
    if (els.length >= 40) break;
    if (!isVis(el)) continue;
    const ref = 'e' + idx++;
    el.setAttribute('data-mayphus-ref', ref);
    const label = (el.innerText || el.value || el.getAttribute('aria-label') || el.getAttribute('placeholder') || el.getAttribute('title') || '').replace(/\s+/g, ' ').trim().slice(0, 80);
    els.push({{
      ref,
      tag: el.tagName.toLowerCase(),
      role: el.getAttribute('role') || '',
      text: label,
      href: el.tagName.toLowerCase() === 'a' ? (el.href || '') : '',
      inputType: (el.getAttribute('type') || '').toLowerCase(),
      placeholder: (el.getAttribute('placeholder') || '').slice(0, 60)
    }});
  }}
  const hasPasswordInput = Array.from(document.querySelectorAll('input[type="password"]')).some(isVis);
  const bodyText = ((document.body && document.body.innerText) || '').replace(/\n{{3,}}/g, '\n\n').trim();
  return {{
    url: location.href || '',
    title: document.title || '',
    hasPasswordInput,
    text: bodyText.slice(0, {cap}),
    totalChars: bodyText.length,
    elements: els
  }};
}})()"#
    );
    let raw = eval_js(guard, data_dir, &js).await?;
    let url = raw.get("url").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let title = raw.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let has_pw = raw.get("hasPasswordInput").and_then(|v| v.as_bool()).unwrap_or(false);
    let text_raw = raw.get("text").and_then(|v| v.as_str()).unwrap_or("");
    let total_chars = raw.get("totalChars").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let (text, truncated_flag) = truncate_chars_utf8(text_raw, cap);
    let (needs_login, auth_hint) = detect_login_or_captcha(&url, &title, has_pw, &text);
    Ok(json!({
        "ok": true,
        "url": url,
        "title": title,
        "needsLogin": needs_login,
        "authHint": auth_hint,
        "text": text,
        "truncated": truncated_flag || total_chars > cap,
        "elements": raw.get("elements").cloned().unwrap_or_else(|| json!([]))
    }))
}

pub async fn browser_open(data_dir: &Path, url: &str, wait_ms: u64) -> Result<Value, String> {
    let valid = validate_browser_url(url)?;
    let wait = Duration::from_millis(wait_ms.clamp(200, 10_000));
    let mut guard = session_mutex().lock().await;
    let _ = cdp_call(&mut guard, data_dir, "Page.navigate", json!({ "url": valid })).await?;
    drop(guard);
    tokio::time::sleep(wait).await;
    let mut guard = session_mutex().lock().await;
    snapshot_locked(&mut guard, data_dir, 4_000).await
}

pub async fn browser_snapshot(data_dir: &Path, max_chars: usize) -> Result<Value, String> {
    let mut guard = session_mutex().lock().await;
    snapshot_locked(&mut guard, data_dir, max_chars).await
}

fn target_selector(args: &Value) -> Result<String, String> {
    if let Some(r) = args.get("ref").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
        let escaped = r.replace('"', "");
        return Ok(format!(r#"[data-mayphus-ref="{escaped}"]"#));
    }
    if let Some(s) = args.get("selector").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(s.to_string());
    }
    Err("ref or selector is required".into())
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
            let sel = target_selector(args)?;
            let sel_json = serde_json::to_string(&sel).unwrap_or_else(|_| "\"\"".into());
            let mut guard = session_mutex().lock().await;
            let inspect_js = format!(
                r#"(() => {{
  const el = document.querySelector({sel_json});
  if (!el) return null;
  const label = (el.innerText || el.value || el.getAttribute('aria-label') || el.getAttribute('title') || '').replace(/\s+/g, ' ').trim();
  return {{ label }};
}})()"#
            );
            let info = eval_js(&mut guard, data_dir, &inspect_js).await?;
            if info.is_null() {
                return Err(format!("element not found for {sel}"));
            }
            let label = info.get("label").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if is_sensitive_action_label(&label) && !confirmed {
                return Ok(json!({
                    "ok": false,
                    "requiresApproval": true,
                    "action": "click",
                    "target": label,
                    "reason": format!("Sensitive browser action requires human approval: {label}")
                }));
            }
            let click_js = format!(
                r#"(() => {{
  const el = document.querySelector({sel_json});
  if (!el) return false;
  el.scrollIntoView({{ block: 'center' }});
  el.click();
  return true;
}})()"#
            );
            let _ = eval_js(&mut guard, data_dir, &click_js).await?;
            drop(guard);
            tokio::time::sleep(Duration::from_millis(800)).await;
            let mut guard = session_mutex().lock().await;
            snapshot_locked(&mut guard, data_dir, 4_000).await
        }
        "type" => {
            let sel = target_selector(args)?;
            let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let submit = args.get("submit").and_then(|v| v.as_bool()).unwrap_or(false);
            let sel_json = serde_json::to_string(&sel).unwrap_or_else(|_| "\"\"".into());
            let text_json = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into());
            let mut guard = session_mutex().lock().await;
            if submit && !confirmed {
                let form_js = format!(
                    r#"(() => {{
  const el = document.querySelector({sel_json});
  if (!el) return '';
  const form = el.closest('form');
  if (!form) return '';
  const btn = form.querySelector('button[type="submit"],input[type="submit"]');
  return btn ? (btn.innerText || btn.value || '').trim() : '';
}})()"#
                );
                let btn_label = eval_js(&mut guard, data_dir, &form_js)
                    .await?
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                if is_sensitive_action_label(&btn_label) {
                    return Ok(json!({
                        "ok": false,
                        "requiresApproval": true,
                        "action": "type_submit",
                        "target": btn_label,
                        "reason": format!("Sensitive form submit requires human approval: {btn_label}")
                    }));
                }
            }
            let type_js = format!(
                r#"(() => {{
  const el = document.querySelector({sel_json});
  if (!el) return false;
  el.scrollIntoView({{ block: 'center' }});
  el.focus();
  const proto = el.tagName === 'TEXTAREA' ? window.HTMLTextAreaElement.prototype : window.HTMLInputElement.prototype;
  const setter = Object.getOwnPropertyDescriptor(proto, 'value');
  if (setter && setter.set) {{ setter.set.call(el, {text_json}); }} else {{ el.value = {text_json}; }}
  el.dispatchEvent(new Event('input', {{ bubbles: true }}));
  el.dispatchEvent(new Event('change', {{ bubbles: true }}));
  return true;
}})()"#
            );
            let ok = eval_js(&mut guard, data_dir, &type_js).await?.as_bool().unwrap_or(false);
            if !ok {
                return Err(format!("element not found for {sel}"));
            }
            if submit {
                let _ = cdp_call(
                    &mut guard,
                    data_dir,
                    "Input.dispatchKeyEvent",
                    json!({ "type": "rawKeyDown", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13 }),
                )
                .await;
                let _ = cdp_call(
                    &mut guard,
                    data_dir,
                    "Input.dispatchKeyEvent",
                    json!({ "type": "keyUp", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13 }),
                )
                .await;
            }
            drop(guard);
            tokio::time::sleep(Duration::from_millis(if submit { 800 } else { 400 })).await;
            let mut guard = session_mutex().lock().await;
            snapshot_locked(&mut guard, data_dir, 4_000).await
        }
        "press" => {
            let key = args.get("key").and_then(|v| v.as_str()).unwrap_or("Enter").trim();
            let vk = match key {
                "Enter" => 13,
                "Escape" => 27,
                "Tab" => 9,
                "Backspace" => 8,
                "ArrowDown" => 40,
                "ArrowUp" => 38,
                _ => 0,
            };
            let mut guard = session_mutex().lock().await;
            let _ = cdp_call(
                &mut guard,
                data_dir,
                "Input.dispatchKeyEvent",
                json!({ "type": "rawKeyDown", "key": key, "code": key, "windowsVirtualKeyCode": vk }),
            )
            .await?;
            let _ = cdp_call(
                &mut guard,
                data_dir,
                "Input.dispatchKeyEvent",
                json!({ "type": "keyUp", "key": key, "code": key, "windowsVirtualKeyCode": vk }),
            )
            .await?;
            drop(guard);
            tokio::time::sleep(Duration::from_millis(500)).await;
            let mut guard = session_mutex().lock().await;
            snapshot_locked(&mut guard, data_dir, 4_000).await
        }
        "scroll" => {
            let dy = args.get("scrollY").and_then(|v| v.as_i64()).unwrap_or(600);
            let mut guard = session_mutex().lock().await;
            let _ = eval_js(&mut guard, data_dir, &format!("window.scrollBy(0, {dy})")).await?;
            drop(guard);
            tokio::time::sleep(Duration::from_millis(300)).await;
            let mut guard = session_mutex().lock().await;
            snapshot_locked(&mut guard, data_dir, 4_000).await
        }
        "back" => {
            let mut guard = session_mutex().lock().await;
            let _ = eval_js(&mut guard, data_dir, "history.back()").await?;
            drop(guard);
            tokio::time::sleep(Duration::from_millis(900)).await;
            let mut guard = session_mutex().lock().await;
            snapshot_locked(&mut guard, data_dir, 4_000).await
        }
        "reload" => {
            let mut guard = session_mutex().lock().await;
            let _ = cdp_call(&mut guard, data_dir, "Page.reload", json!({})).await?;
            drop(guard);
            tokio::time::sleep(Duration::from_millis(900)).await;
            let mut guard = session_mutex().lock().await;
            snapshot_locked(&mut guard, data_dir, 4_000).await
        }
        other => Err(format!("Unsupported browser action: {other}")),
    }
}

pub async fn browser_close(_data_dir: &Path) -> Result<Value, String> {
    let mut guard = session_mutex().lock().await;
    if let Some(session) = guard.take() {
        stop_session(session);
        Ok(json!({ "ok": true, "closed": true }))
    } else {
        Ok(json!({ "ok": true, "closed": false, "note": "no active browser session" }))
    }
}

pub fn run_browser_login(data_dir: &Path, url: Option<&str>) -> Result<(), String> {
    let bin = find_browser_binary()?;
    let profile_dir = browser_profile_dir(data_dir);
    ensure_private_dir(&profile_dir)?;

    let pid_path = pid_file_path(&profile_dir);
    if let Ok(raw) = std::fs::read_to_string(&pid_path) {
        if let Ok(pid) = raw.trim().parse::<u32>() {
            let _ = Command::new("kill")
                .args(["-TERM", &pid.to_string()])
                .status();
            std::thread::sleep(Duration::from_millis(500));
        }
        let _ = std::fs::remove_file(&pid_path);
    }

    let start_url = match url.map(str::trim).filter(|s| !s.is_empty()) {
        Some(u) => validate_browser_url(u)?,
        None => "about:blank".to_string(),
    };

    println!("Opening dedicated Mayphus browser profile: {}", profile_dir.display());
    println!("Sign in to your sites in the browser window, then close it to save the session for Mayphus.");

    let mut child = Command::new(&bin)
        .arg(format!("--user-data-dir={}", profile_dir.display()))
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--disable-sync")
        .arg(&start_url)
        .spawn()
        .map_err(|e| format!("failed to launch '{bin}': {e}"))?;

    let status = child.wait().map_err(|e| format!("browser wait failed: {e}"))?;
    if !status.success() {
        return Err(format!("browser exited with status {status}"));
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
        let (cap, hint) =
            detect_login_or_captcha("https://example.com", "Checking", false, "Please verify you are human");
        assert!(cap);
        assert!(hint.unwrap_or_default().contains("captcha"));
        assert_eq!(
            detect_login_or_captcha("https://example.com/docs", "Docs", false, "Hello world"),
            (false, None)
        );
    }

    #[tokio::test]
    #[ignore]
    async fn live_chrome_cdp_smoke_test() {
        let dir = std::env::temp_dir().join(format!("mayphus-cdp-smoke-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let snap = browser_open(&dir, "https://example.com", 1500)
            .await
            .expect("browser_open should succeed");
        assert_eq!(snap["ok"], true);
        assert!(
            snap["title"].as_str().unwrap_or("").contains("Example"),
            "unexpected title: {snap}"
        );
        assert_eq!(snap["needsLogin"], false);
        let closed = browser_close(&dir).await.expect("browser_close should succeed");
        assert_eq!(closed["closed"], true);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
