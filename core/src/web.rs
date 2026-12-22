use crate::gemini::DEFAULT_GEMINI_TTS_BASE;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::net::IpAddr;
use std::time::Duration;

const MAX_FETCH_BYTES: usize = 512 * 1024;
const USER_AGENT: &str = "Mozilla/5.0 (compatible; Mayphus/0.1)";
const SEARCH_CACHE_TTL: Duration = Duration::from_secs(120);
const SEARCH_CACHE_MAX_ENTRIES: usize = 32;

fn search_cache() -> &'static std::sync::Mutex<std::collections::HashMap<String, (std::time::Instant, Value)>> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, (std::time::Instant, Value)>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn normalize_search_cache_key(query: &str, max_results: usize) -> String {
    let norm = query
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    format!("{limit}:{norm}", limit = max_results.clamp(1, 10))
}

fn search_cache_get(key: &str) -> Option<Value> {
    let mut map = search_cache().lock().ok()?;
    let (ts, val) = map.get(key)?;
    if ts.elapsed() <= SEARCH_CACHE_TTL {
        return Some(val.clone());
    }
    map.remove(key);
    None
}

fn search_cache_put(key: String, val: Value) {
    let Ok(mut map) = search_cache().lock() else {
        return;
    };
    let now = std::time::Instant::now();
    map.retain(|_, (ts, _)| now.duration_since(*ts) <= SEARCH_CACHE_TTL);
    if map.len() >= SEARCH_CACHE_MAX_ENTRIES {
        if let Some(oldest_key) = map
            .iter()
            .min_by_key(|(_, (ts, _))| *ts)
            .map(|(k, _)| k.clone())
        {
            map.remove(&oldest_key);
        }
    }
    map.insert(key, (now, val));
}

pub fn is_private_or_local_host(host: &str) -> bool {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    if h.is_empty()
        || h == "localhost"
        || h.ends_with(".localhost")
        || h.ends_with(".local")
        || h == "metadata.google.internal"
    {
        return true;
    }
    if let Ok(ip) = h.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => {
                v4.is_loopback()
                    || v4.is_private()
                    || v4.is_link_local()
                    || v4.is_unspecified()
                    || v4.is_broadcast()
                    || v4.is_multicast()
            }
            IpAddr::V6(v6) => {
                if let Some(mapped) = v6.to_ipv4_mapped() {
                    return mapped.is_loopback()
                        || mapped.is_private()
                        || mapped.is_link_local()
                        || mapped.is_unspecified();
                }
                let seg0 = v6.segments()[0];
                v6.is_loopback()
                    || v6.is_unspecified()
                    || v6.is_multicast()
                    || (seg0 & 0xfe00) == 0xfc00 // fc00::/7 unique local
                    || (seg0 & 0xffc0) == 0xfe80 // fe80::/10 link-local
            }
        };
    }
    false
}

pub fn validate_public_http_url(url: &str, allow_local: bool) -> Result<reqwest::Url, String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("url is required".into());
    }
    let parsed = reqwest::Url::parse(trimmed).map_err(|e| format!("invalid url: {e}"))?;
    match parsed.scheme() {
        "http" | "https" => {}
        other => return Err(format!("disallowed URL scheme '{other}' (only http/https allowed)")),
    }
    let Some(host) = parsed.host_str() else {
        return Err("url is missing host".into());
    };
    if !allow_local && is_private_or_local_host(host) {
        return Err(format!("blocked private or local host '{host}'"));
    }
    Ok(parsed)
}

pub fn truncate_chars_utf8(s: &str, max_chars: usize) -> (String, bool) {
    let mut chars = s.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    let truncated = chars.next().is_some();
    (collected, truncated)
}

fn strip_tag_block(input: &str, tag: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let open_pat = format!("<{tag}");
    let close_pat = format!("</{tag}");
    let mut out = String::with_capacity(input.len());
    let mut pos = 0;

    while pos < input.len() {
        let Some(rel_start) = lower[pos..].find(&open_pat) else {
            out.push_str(&input[pos..]);
            break;
        };
        let start = pos + rel_start;
        // Ensure tag boundary (e.g. `<script>` or `<script ...>`, not `<scripting>`)
        let after_idx = start + open_pat.len();
        let next_ch = lower[after_idx..].chars().next();
        if !matches!(next_ch, Some('>' | ' ' | '\t' | '\n' | '\r' | '/')) {
            out.push_str(&input[pos..after_idx]);
            pos = after_idx;
            continue;
        }
        out.push_str(&input[pos..start]);
        let Some(rel_open_end) = lower[after_idx..].find('>') else {
            break;
        };
        let open_end = after_idx + rel_open_end;
        if input[..=open_end].ends_with("/>") {
            pos = open_end + 1;
            continue;
        }
        let body_start = open_end + 1;
        let Some(rel_close) = lower[body_start..].find(&close_pat) else {
            break;
        };
        let close_start = body_start + rel_close;
        let Some(rel_close_end) = lower[close_start..].find('>') else {
            break;
        };
        pos = close_start + rel_close_end + 1;
    }
    out
}

fn strip_html_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut pos = 0;
    while pos < input.len() {
        let Some(rel_start) = input[pos..].find("<!--") else {
            out.push_str(&input[pos..]);
            break;
        };
        let start = pos + rel_start;
        out.push_str(&input[pos..start]);
        let Some(rel_end) = input[start + 4..].find("-->") else {
            break;
        };
        pos = start + 4 + rel_end + 3;
    }
    out
}

pub fn decode_html_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.char_indices().peekable();
    while let Some((i, ch)) = chars.next() {
        if ch != '&' {
            out.push(ch);
            continue;
        }
        let rest = &input[i + 1..];
        let Some(semi) = rest.find(';').filter(|&n| n <= 12) else {
            out.push('&');
            continue;
        };
        let entity = &rest[..semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            s if s.starts_with("#x") || s.starts_with("#X") => {
                u32::from_str_radix(&s[2..], 16).ok().and_then(char::from_u32)
            }
            s if s.starts_with('#') => s[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        if let Some(c) = decoded {
            out.push(c);
            for _ in 0..=semi {
                chars.next();
            }
        } else {
            out.push('&');
        }
    }
    out
}

fn extract_tag_inner_text(html: &str, tag: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let Some(start) = lower.find(&open) else {
        return String::new();
    };
    let Some(rel_end) = lower[start..].find('>') else {
        return String::new();
    };
    let body_start = start + rel_end + 1;
    let Some(rel_close) = lower[body_start..].find(&close) else {
        return String::new();
    };
    decode_html_entities(html[body_start..body_start + rel_close].trim())
}

pub fn extract_readable_html(html: &str) -> (String, String) {
    let title = extract_tag_inner_text(html, "title");
    let mut cleaned = strip_html_comments(html);
    for tag in ["script", "style", "noscript", "svg"] {
        cleaned = strip_tag_block(&cleaned, tag);
    }

    let mut out = String::with_capacity(cleaned.len() / 2);
    let mut in_tag = false;
    let mut tag_buf = String::new();
    for ch in cleaned.chars() {
        if ch == '<' {
            in_tag = true;
            tag_buf.clear();
            continue;
        }
        if in_tag {
            if ch == '>' {
                in_tag = false;
                let t = tag_buf.trim().to_ascii_lowercase();
                let is_block = t.starts_with("br")
                    || t.starts_with("/p")
                    || t.starts_with("/div")
                    || t.starts_with("/li")
                    || t.starts_with("/tr")
                    || t.starts_with("/h1")
                    || t.starts_with("/h2")
                    || t.starts_with("/h3")
                    || t.starts_with("/h4")
                    || t.starts_with("/h5")
                    || t.starts_with("/h6")
                    || t.starts_with("li ")
                    || t == "li"
                    || t == "p"
                    || t.starts_with("p ");
                if is_block {
                    out.push('\n');
                } else {
                    out.push(' ');
                }
            } else if tag_buf.len() < 32 {
                tag_buf.push(ch);
            }
            continue;
        }
        out.push(ch);
    }

    let decoded = decode_html_entities(&out);
    let mut lines = Vec::new();
    for line in decoded.lines() {
        let collapsed: String = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if !collapsed.is_empty() {
            lines.push(collapsed);
        }
    }
    (title, lines.join("\n"))
}

pub async fn web_fetch(
    client: &reqwest::Client,
    url: &str,
    max_chars: usize,
) -> Result<Value, String> {
    let parsed = validate_public_http_url(url, false)?;
    let max_c = max_chars.clamp(500, 24_000);
    let res = client
        .get(parsed.clone())
        .header("User-Agent", USER_AGENT)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| format!("web_fetch failed: {e}"))?;
    let status = res.status().as_u16();
    let final_url = res.url().to_string();
    let content_type = res
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let raw_bytes = res
        .bytes()
        .await
        .map_err(|e| format!("web_fetch read failed: {e}"))?;
    let slice = if raw_bytes.len() > MAX_FETCH_BYTES {
        &raw_bytes[..MAX_FETCH_BYTES]
    } else {
        &raw_bytes[..]
    };
    let body = String::from_utf8_lossy(slice);
    let (title, readable) = if content_type.contains("html") || body.contains("<html") || body.contains("<body") {
        extract_readable_html(&body)
    } else {
        (String::new(), body.trim().to_string())
    };
    let (text, truncated_chars) = truncate_chars_utf8(&readable, max_c);
    let truncated = truncated_chars || raw_bytes.len() > MAX_FETCH_BYTES;
    Ok(json!({
        "ok": (200..400).contains(&status),
        "url": parsed.as_str(),
        "finalUrl": final_url,
        "status": status,
        "title": title,
        "text": text,
        "truncated": truncated
    }))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (from_hex(bytes[i + 1]), from_hex(bytes[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn from_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(10 + b - b'a'),
        b'A'..=b'F' => Some(10 + b - b'A'),
        _ => None,
    }
}

fn unwrap_ddg_href(href: &str) -> String {
    let decoded_entities = decode_html_entities(href.trim());
    if let Some(pos) = decoded_entities.find("uddg=") {
        let val = &decoded_entities[pos + 5..];
        let end = val.find('&').unwrap_or(val.len());
        return percent_decode(&val[..end]);
    }
    if decoded_entities.starts_with("//") {
        return format!("https:{decoded_entities}");
    }
    decoded_entities
}

pub fn parse_duckduckgo_results(html: &str, max_results: usize) -> Vec<Value> {
    let mut results = Vec::new();
    let mut seen = HashSet::new();
    let mut pos = 0;

    while pos < html.len() && results.len() < max_results {
        let Some(rel_anchor) = html[pos..].find("class=\"result__a\"") else {
            break;
        };
        let marker = pos + rel_anchor;
        let tag_start = html[..marker].rfind("<a").unwrap_or(marker);
        let Some(rel_tag_end) = html[marker..].find('>') else {
            break;
        };
        let tag_end = marker + rel_tag_end;
        let open_tag = &html[tag_start..=tag_end];
        let Some(rel_close) = html[tag_end + 1..].find("</a>") else {
            break;
        };
        let close_pos = tag_end + 1 + rel_close;
        let raw_title = &html[tag_end + 1..close_pos];
        let (_, title) = extract_readable_html(raw_title);
        let href = open_tag
            .find("href=\"")
            .and_then(|i| {
                let s = &open_tag[i + 6..];
                s.find('"').map(|e| unwrap_ddg_href(&s[..e]))
            })
            .unwrap_or_default();

        // Look ahead for snippet before the next result__a marker
        let next_anchor = html[close_pos + 4..]
            .find("class=\"result__a\"")
            .map(|n| close_pos + 4 + n)
            .unwrap_or(html.len());
        let chunk = &html[close_pos + 4..next_anchor];
        let snippet = chunk
            .find("class=\"result__snippet\"")
            .and_then(|i| {
                let rest = &chunk[i..];
                let gt = rest.find('>')?;
                let inner = &rest[gt + 1..];
                let end = inner.find("</a>").or_else(|| inner.find("</div>")).unwrap_or(inner.len());
                Some(extract_readable_html(&inner[..end]).1)
            })
            .unwrap_or_default();

        pos = close_pos + 4;
        if href.is_empty() || title.is_empty() || !seen.insert(href.clone()) {
            continue;
        }
        results.push(json!({
            "title": title,
            "url": href,
            "snippet": snippet
        }));
    }

    results
}

async fn search_gemini_grounded(
    client: &reqwest::Client,
    api_key: &str,
    model: &str,
    query: &str,
    max_results: usize,
) -> Result<Value, String> {
    let clean_model = model.trim().trim_start_matches("models/");
    let url = format!("{DEFAULT_GEMINI_TTS_BASE}/models/{clean_model}:generateContent");
    let res = client
        .post(&url)
        .timeout(Duration::from_secs(10))
        .header("x-goog-api-key", api_key.trim())
        .json(&json!({
            "contents": [{
                "role": "user",
                "parts": [{ "text": format!("Answer in 2 crisp factual sentences using current web search results, with concrete dates or numbers and no markdown or URLs: {query}") }]
            }],
            "tools": [{ "google_search": {} }]
        }))
        .send()
        .await
        .map_err(|e| format!("gemini search request: {e}"))?;
    if !res.status().is_success() {
        return Err(format!("gemini search HTTP {}", res.status()));
    }
    let body: Value = res.json().await.map_err(|e| e.to_string())?;
    let answer = body
        .pointer("/candidates/0/content/parts")
        .and_then(|v| v.as_array())
        .map(|parts| {
            parts
                .iter()
                .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                .collect::<Vec<_>>()
                .join("\n")
                .trim()
                .to_string()
        })
        .unwrap_or_default();
    let mut results = Vec::new();
    let mut seen = HashSet::new();
    if let Some(chunks) = body
        .pointer("/candidates/0/groundingMetadata/groundingChunks")
        .and_then(|v| v.as_array())
    {
        for chunk in chunks {
            if results.len() >= max_results {
                break;
            }
            let Some(web) = chunk.get("web") else { continue };
            let url = web.get("uri").and_then(|v| v.as_str()).unwrap_or("").trim();
            let title = web.get("title").and_then(|v| v.as_str()).unwrap_or(url).trim();
            if url.is_empty() || !seen.insert(url.to_string()) {
                continue;
            }
            results.push(json!({ "title": title, "url": url }));
        }
    }
    if answer.is_empty() && results.is_empty() {
        return Err("gemini search returned empty content".into());
    }
    Ok(json!({
        "ok": true,
        "source": "gemini_google_search",
        "query": query,
        "answer": answer,
        "results": results
    }))
}

pub async fn web_search(
    client: &reqwest::Client,
    gemini_api_key: &str,
    gemini_model: &str,
    query: &str,
    max_results: usize,
) -> Result<Value, String> {
    let q = query.trim();
    if q.is_empty() {
        return Err("query is required".into());
    }
    let limit = max_results.clamp(1, 10);
    let cache_key = normalize_search_cache_key(q, limit);
    if let Some(mut cached) = search_cache_get(&cache_key) {
        if let Some(obj) = cached.as_object_mut() {
            obj.insert("cached".into(), json!(true));
            obj.insert("latencyMs".into(), json!(0));
        }
        return Ok(cached);
    }
    let started = std::time::Instant::now();

    if !gemini_api_key.trim().is_empty() {
        if let Ok(mut grounded) =
            search_gemini_grounded(client, gemini_api_key, gemini_model, q, limit).await
        {
            let elapsed = started.elapsed().as_millis() as u64;
            if let Some(obj) = grounded.as_object_mut() {
                obj.insert("latencyMs".into(), json!(elapsed));
                obj.insert("cached".into(), json!(false));
            }
            search_cache_put(cache_key, grounded.clone());
            return Ok(grounded);
        }
    }

    let res = client
        .get("https://html.duckduckgo.com/html/")
        .query(&[("q", q)])
        .header("User-Agent", USER_AGENT)
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .map_err(|e| format!("duckduckgo search failed: {e}"))?;
    if !res.status().is_success() {
        return Err(format!("duckduckgo HTTP {}", res.status()));
    }
    let html = res.text().await.map_err(|e| e.to_string())?;
    let results = parse_duckduckgo_results(&html, limit);
    let elapsed = started.elapsed().as_millis() as u64;
    let payload = json!({
        "ok": true,
        "source": "duckduckgo",
        "query": q,
        "results": results,
        "latencyMs": elapsed,
        "cached": false
    });
    if !results.is_empty() {
        search_cache_put(cache_key, payload.clone());
    }
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_http_and_private_urls() {
        assert!(validate_public_http_url("file:///etc/passwd", false).is_err());
        assert!(validate_public_http_url("javascript:alert(1)", false).is_err());
        assert!(validate_public_http_url("http://127.0.0.1:9123/health", false).is_err());
        assert!(validate_public_http_url("http://localhost:8080", false).is_err());
        assert!(validate_public_http_url("http://192.168.1.10/api", false).is_err());
        assert!(validate_public_http_url("http://169.254.169.254/latest/meta-data", false).is_err());
        assert!(validate_public_http_url("http://pb62.local/health", false).is_err());
        assert!(validate_public_http_url("http://10.0.0.1", false).is_err());
        assert!(validate_public_http_url("https://example.com/path?a=1", false).is_ok());
        assert!(validate_public_http_url("http://127.0.0.1:9123/health", true).is_ok());
    }

    #[test]
    fn extracts_title_and_readable_text_from_html() {
        let html = r#"
        <html><head><title>Hello &amp; World</title><style>.x{color:red}</style></head>
        <body>
          <!-- secret comment -->
          <script>alert("no")</script>
          <h1>Welcome</h1>
          <p>First &lt;line&gt; &amp; more.</p>
          <p>Second&#32;paragraph.</p>
        </body></html>"#;
        let (title, text) = extract_readable_html(html);
        assert_eq!(title, "Hello & World");
        assert!(text.contains("Welcome"));
        assert!(text.contains("First <line> & more."));
        assert!(text.contains("Second paragraph."));
        assert!(!text.contains("alert"));
        assert!(!text.contains("color:red"));
        assert!(!text.contains("secret comment"));
    }

    #[test]
    fn parses_duckduckgo_html_results() {
        let sample = r#"
        <div class="result">
          <a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fdocs&amp;rut=abc">Example <b>Docs</b></a>
          <a class="result__snippet">Read the &amp; complete guide.</a>
        </div>
        <div class="result">
          <a rel="nofollow" class="result__a" href="https://rust-lang.org">Rust Lang</a>
          <a class="result__snippet">Fast and reliable.</a>
        </div>"#;
        let res = parse_duckduckgo_results(sample, 5);
        assert_eq!(res.len(), 2);
        assert_eq!(res[0]["title"], "Example Docs");
        assert_eq!(res[0]["url"], "https://example.com/docs");
        assert_eq!(res[0]["snippet"], "Read the & complete guide.");
        assert_eq!(res[1]["url"], "https://rust-lang.org");
    }

    #[test]
    fn search_cache_normalizes_and_hits() {
        let k1 = normalize_search_cache_key("  Rust   Release Notes ", 5);
        let k2 = normalize_search_cache_key("rust release notes", 5);
        assert_eq!(k1, k2);
        search_cache_put(k1.clone(), json!({ "ok": true, "query": "rust release notes" }));
        let hit = search_cache_get(&k2).expect("cache hit");
        assert_eq!(hit["ok"], true);
    }
}
