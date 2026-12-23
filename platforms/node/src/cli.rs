pub(crate) use mayphus_core::node::now_unix_ms as now_ms;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(crate) fn default_data_dir() -> PathBuf {
    std::env::var("MAYPHUS_DATA_DIR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
            PathBuf::from(home).join(".mayphus")
        })
}

pub(crate) fn parse_env_file(content: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for raw in content.lines() {
        let mut line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("export ") {
            line = rest.trim();
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        if key.is_empty() {
            continue;
        }
        let mut val = v.trim();
        if val.len() >= 2
            && ((val.starts_with('"') && val.ends_with('"'))
                || (val.starts_with('\'') && val.ends_with('\'')))
        {
            val = &val[1..val.len() - 1];
        }
        map.insert(key.to_string(), val.to_string());
    }
    map
}

pub(crate) fn load_node_env_fallbacks(data_dir: &Path) -> HashMap<String, String> {
    std::fs::read_to_string(data_dir.join("node.env"))
        .map(|s| parse_env_file(&s))
        .unwrap_or_default()
}

pub(crate) fn env_or_fallback(key: &str, file_env: &HashMap<String, String>) -> Option<String> {
    if let Ok(v) = std::env::var(key) {
        let t = v.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    file_env
        .get(key)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub(crate) fn resolve_status_url(
    arg_url: Option<&str>,
    file_env: &HashMap<String, String>,
) -> String {
    if let Some(u) = arg_url.map(str::trim).filter(|s| !s.is_empty()) {
        return u.trim_end_matches('/').to_string();
    }
    if let Some(u) = env_or_fallback("MAYPHUS_STATUS_URL", file_env) {
        return u.trim_end_matches('/').to_string();
    }
    if let Some(peers) = env_or_fallback("MAYPHUS_PEERS", file_env) {
        if let Some(first) = peers.split(',').map(str::trim).find(|s| !s.is_empty()) {
            return first.trim_end_matches('/').to_string();
        }
    }
    let listen =
        env_or_fallback("MAYPHUS_LISTEN", file_env).unwrap_or_else(|| "127.0.0.1:9123".into());
    let port = listen.rsplit(':').next().unwrap_or("9123").trim();
    format!("http://127.0.0.1:{port}")
}

pub(crate) fn extract_url_flags(
    args: &[String],
    usage: &str,
) -> Result<(Vec<String>, Option<String>), String> {
    let mut rest = Vec::new();
    let mut url: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--url" {
            let Some(next) = args.get(i + 1) else {
                return Err(format!("missing value for --url\n{usage}"));
            };
            if url.is_some() {
                return Err(format!("duplicate --url flag\n{usage}"));
            }
            url = Some(next.clone());
            i += 2;
        } else if let Some(val) = arg.strip_prefix("--url=") {
            if val.is_empty() {
                return Err(format!("empty value for --url\n{usage}"));
            }
            if url.is_some() {
                return Err(format!("duplicate --url flag\n{usage}"));
            }
            url = Some(val.to_string());
            i += 1;
        } else {
            rest.push(arg.clone());
            i += 1;
        }
    }
    Ok((rest, url))
}

pub(crate) fn parse_url_json_args(
    args: &[String],
    usage: &str,
) -> Result<(Option<String>, bool), String> {
    let mut url: Option<String> = None;
    let mut json_mode = false;
    for arg in args {
        if arg == "--json" {
            json_mode = true;
        } else if arg.starts_with('-') {
            return Err(format!("unknown flag: {arg} (usage: {usage})"));
        } else if url.is_none() {
            url = Some(arg.clone());
        } else {
            return Err(format!("unexpected argument: {arg} (usage: {usage})"));
        }
    }
    Ok((url, json_mode))
}

pub(crate) fn split_json_and_terms(
    args: &[String],
    usage: &str,
) -> Result<(Vec<String>, bool), String> {
    let mut json_mode = false;
    let mut terms = Vec::new();
    for arg in args {
        if arg == "--json" {
            json_mode = true;
        } else if arg.starts_with('-') {
            return Err(format!("unknown flag: {arg}\n{usage}"));
        } else {
            terms.push(arg.clone());
        }
    }
    Ok((terms, json_mode))
}

pub(crate) fn short_rev(rev: &str) -> &str {
    if rev.len() > 8 {
        &rev[..8]
    } else {
        rev
    }
}

pub(crate) fn format_age(ts_ms: Option<i64>, now_ms: i64) -> String {
    let Some(ts) = ts_ms else {
        return "-".into();
    };
    let diff_s = (now_ms - ts).max(0) / 1000;
    if diff_s < 5 {
        "just now".into()
    } else if diff_s < 60 {
        format!("{diff_s}s ago")
    } else if diff_s < 3600 {
        format!("{}m ago", diff_s / 60)
    } else {
        format!("{}h ago", diff_s / 3600)
    }
}

pub(crate) fn truncate_chars(s: &str, max_chars: usize) -> String {
    let clean = s.replace('\n', " ");
    let mut chars = clean.chars();
    let out: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{out}...")
    } else {
        out
    }
}

pub(crate) struct CliClient {
    pub(crate) http: reqwest::Client,
    pub(crate) base_url: String,
    pub(crate) token: String,
}

impl CliClient {
    pub(crate) fn resolve(arg_url: Option<&str>, timeout_secs: u64) -> Result<Self, String> {
        let data_dir = default_data_dir();
        let file_env = load_node_env_fallbacks(&data_dir);
        let token = env_or_fallback("MAYPHUS_ADMIN_TOKEN", &file_env).unwrap_or_default();
        let base_url = resolve_status_url(arg_url, &file_env);
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(timeout_secs))
            .build()
            .map_err(|e| format!("http client: {e}"))?;
        Ok(Self {
            http,
            base_url,
            token,
        })
    }

    fn apply_auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if self.token.is_empty() {
            req
        } else {
            req.bearer_auth(&self.token)
        }
    }

    pub(crate) async fn get_json(&self, path: &str) -> Result<Value, String> {
        let url = format!("{}{path}", self.base_url);
        let res = self
            .apply_auth(self.http.get(&url))
            .send()
            .await
            .map_err(|e| format!("GET {url} failed: {e}"))?;
        let status = res.status();
        if !status.is_success() {
            return Err(format!("GET {url} HTTP {status}"));
        }
        res.json()
            .await
            .map_err(|e| format!("invalid {path} JSON: {e}"))
    }

    pub(crate) async fn post_json(&self, path: &str, body: Option<&Value>) -> Result<Value, String> {
        let url = format!("{}{path}", self.base_url);
        let mut req = self.apply_auth(self.http.post(&url));
        if let Some(b) = body {
            req = req.json(b);
        }
        let res = req
            .send()
            .await
            .map_err(|e| format!("POST {url} failed: {e}"))?;
        let status = res.status();
        let text = res.text().await.unwrap_or_default();
        if !status.is_success() {
            let detail = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(String::from))
                .unwrap_or(text);
            return Err(format!("POST {url} HTTP {status}: {detail}"));
        }
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).map_err(|e| format!("invalid {path} JSON: {e}"))
    }
}
