use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

const USER_AGENT: &str = "Mayphus/1.0 (personal-assistant)";
pub const DEFAULT_IMAGE_GEN_MODEL: &str = "gemini-3.1-flash-image";
const MAX_DOWNLOAD_BYTES: usize = 3 * 1024 * 1024;
const MAX_DATA_URI_BYTES: usize = 120 * 1024;
const MAX_GENERATED_DATA_URI_BYTES: usize = 600 * 1024;
const THUMB_TARGET_PX: u32 = 500;
const THUMB_COMPACT_PX: u32 = 330;
const ALLOWED_MIMES: &[&str] = &["image/jpeg", "image/png", "image/webp"];
const SKIP_TITLE_TOKENS: &[&str] = &[
    "icon",
    "logo",
    "diagram",
    "map",
    "flag",
    "coat of arms",
    "locator",
    "emblem",
    "symbol",
    "seal",
    "stamp",
    "coin",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedPicture {
    pub url: String,
    pub image_src: String,
    pub alt: String,
    pub attribution: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedPictureMeta {
    url: String,
    mime: String,
    alt: String,
    #[serde(default)]
    attribution: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CandidateImage {
    url: String,
    fallback_url: Option<String>,
    alt: String,
    attribution: Option<String>,
}

pub fn normalize_query(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn cache_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("cache").join("visuals")
}

fn cache_paths(data_dir: &Path, norm_key: &str) -> (PathBuf, PathBuf) {
    let hash = mayphus::prompt::fnv1a_hex(norm_key);
    let dir = cache_dir(data_dir);
    (dir.join(format!("{hash}.json")), dir.join(format!("{hash}.bin")))
}

fn build_image_src(bytes: &[u8], mime: &str, url: &str) -> String {
    if bytes.len() <= MAX_DATA_URI_BYTES && ALLOWED_MIMES.contains(&mime) {
        format!("data:{mime};base64,{}", B64.encode(bytes))
    } else {
        url.to_string()
    }
}

pub fn has_cached_picture(data_dir: &Path, query: &str) -> bool {
    let norm = normalize_query(query);
    if norm.is_empty() {
        return false;
    }
    let (meta_path, bin_path) = cache_paths(data_dir, &norm);
    meta_path.is_file() && bin_path.is_file()
}

pub fn has_cached_generated_picture(data_dir: &Path, prompt: &str) -> bool {
    let norm = normalize_query(&format!("gen:{prompt}"));
    if norm.is_empty() {
        return false;
    }
    let (meta_path, bin_path) = cache_paths(data_dir, &norm);
    meta_path.is_file() && bin_path.is_file()
}

fn read_cached_picture(data_dir: &Path, norm_key: &str) -> Option<FetchedPicture> {
    let (meta_path, bin_path) = cache_paths(data_dir, norm_key);
    let meta_raw = fs::read_to_string(&meta_path).ok()?;
    let meta: CachedPictureMeta = serde_json::from_str(&meta_raw).ok()?;
    let bytes = fs::read(&bin_path).ok()?;
    if bytes.is_empty() {
        return None;
    }
    if meta.url.starts_with("generated://") {
        if bytes.len() > MAX_GENERATED_DATA_URI_BYTES || !ALLOWED_MIMES.contains(&meta.mime.as_str()) {
            return None;
        }
        return Some(FetchedPicture {
            image_src: format!("data:{};base64,{}", meta.mime, B64.encode(&bytes)),
            url: meta.url,
            alt: meta.alt,
            attribution: meta.attribution,
        });
    }
    if bytes.len() > MAX_DATA_URI_BYTES
        && rewrite_wikimedia_thumb_width(&meta.url, THUMB_TARGET_PX).is_some()
    {
        return None;
    }
    Some(FetchedPicture {
        image_src: build_image_src(&bytes, &meta.mime, &meta.url),
        url: meta.url,
        alt: meta.alt,
        attribution: meta.attribution,
    })
}

fn write_cached_picture(data_dir: &Path, norm_key: &str, meta: &CachedPictureMeta, bytes: &[u8]) {
    let (meta_path, bin_path) = cache_paths(data_dir, norm_key);
    if let Some(parent) = meta_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(encoded) = serde_json::to_string(meta) {
        let _ = fs::write(&meta_path, encoded);
        let _ = fs::write(&bin_path, bytes);
    }
}

fn is_raster_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    let path = lower.split('?').next().unwrap_or(&lower);
    !path.ends_with(".svg") && !path.ends_with(".gif") && !path.ends_with(".tif") && !path.ends_with(".tiff")
}

/// Rewrite a Wikimedia `/NNNpx-` thumbnail URL to `target_px` width.
pub fn rewrite_wikimedia_thumb_width(thumb_url: &str, target_px: u32) -> Option<String> {
    let bytes = thumb_url.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'/' {
            let start = i + 1;
            let mut j = start;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > start && thumb_url[j..].starts_with("px-") {
                let mut out = String::with_capacity(thumb_url.len() + 8);
                out.push_str(&thumb_url[..start]);
                out.push_str(&target_px.to_string());
                out.push_str(&thumb_url[j..]);
                return Some(out);
            }
        }
        i += 1;
    }
    None
}

fn title_case_wiki(query: &str) -> String {
    let trimmed = query.trim();
    let mut chars = trimmed.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => {
            let mut s = first.to_uppercase().collect::<String>();
            s.push_str(chars.as_str());
            s.replace(' ', "_")
        }
    }
}

fn parse_wikipedia_summary(json: &Value, fallback_alt: &str) -> Option<CandidateImage> {
    if json.get("type").and_then(Value::as_str) == Some("disambiguation") {
        return None;
    }
    let thumb = json
        .pointer("/thumbnail/source")
        .and_then(Value::as_str)?
        .trim();
    if thumb.is_empty() || !is_raster_url(thumb) {
        return None;
    }
    let orig_w = json
        .pointer("/originalimage/width")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let title = json
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or(fallback_alt)
        .trim()
        .to_string();
    let (url, fallback_url) = if orig_w >= THUMB_TARGET_PX as u64 {
        match rewrite_wikimedia_thumb_width(thumb, THUMB_TARGET_PX) {
            Some(hi) if hi != thumb => (hi, Some(thumb.to_string())),
            _ => (thumb.to_string(), None),
        }
    } else {
        (thumb.to_string(), None)
    };
    Some(CandidateImage {
        url,
        fallback_url,
        alt: title.clone(),
        attribution: Some(format!("Wikipedia: {title}")),
    })
}

fn has_skipped_title_token(title: &str) -> bool {
    let lower = title.to_ascii_lowercase();
    SKIP_TITLE_TOKENS.iter().any(|tok| lower.contains(tok))
}

fn parse_commons_search(json: &Value, fallback_alt: &str) -> Option<CandidateImage> {
    let pages = json.pointer("/query/pages")?.as_object()?;
    let mut ranked: Vec<(i64, CandidateImage)> = Vec::new();
    for page in pages.values() {
        let title = page.get("title").and_then(Value::as_str).unwrap_or("");
        if title.is_empty() || has_skipped_title_token(title) {
            continue;
        }
        let Some(info) = page
            .get("imageinfo")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
        else {
            continue;
        };
        let mime = info.get("mime").and_then(Value::as_str).unwrap_or("");
        if !ALLOWED_MIMES.contains(&mime) {
            continue;
        }
        let width = info.get("width").and_then(Value::as_f64).unwrap_or(0.0);
        let height = info.get("height").and_then(Value::as_f64).unwrap_or(0.0);
        if width < 250.0 || height < 200.0 {
            continue;
        }
        let aspect = width / height;
        if !(0.4..=2.8).contains(&aspect) {
            continue;
        }
        let thumb_url = info
            .get("thumburl")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let raw_url = info
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let Some(chosen) = thumb_url.or(raw_url) else {
            continue;
        };
        let idx = page.get("index").and_then(Value::as_i64).unwrap_or(99);
        let fallback = if thumb_url.is_some() && raw_url != thumb_url {
            raw_url.map(String::from)
        } else {
            None
        };
        ranked.push((
            idx,
            CandidateImage {
                url: chosen.to_string(),
                fallback_url: fallback,
                alt: fallback_alt.to_string(),
                attribution: Some(format!("Wikimedia Commons: {title}")),
            },
        ));
    }
    ranked.sort_by_key(|(idx, _)| *idx);
    ranked.into_iter().next().map(|(_, c)| c)
}

async fn fetch_wikipedia_candidate(
    http: &reqwest::Client,
    query: &str,
) -> Option<CandidateImage> {
    let encoded = mayphus::types::url_encode_component(&title_case_wiki(query));
    let url = format!("https://en.wikipedia.org/api/rest_v1/page/summary/{encoded}");
    let resp = http
        .get(&url)
        .timeout(Duration::from_secs(4))
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = resp.json().await.ok()?;
    parse_wikipedia_summary(&body, query)
}

async fn fetch_commons_candidate(http: &reqwest::Client, query: &str) -> Option<CandidateImage> {
    let encoded = mayphus::types::url_encode_component(query.trim());
    let url = format!(
        "https://commons.wikimedia.org/w/api.php?action=query&generator=search&gsrnamespace=6&gsrsearch={encoded}&gsrlimit=6&prop=imageinfo&iiprop=url|mime|size&iiurlwidth={THUMB_TARGET_PX}&format=json"
    );
    let resp = http
        .get(&url)
        .timeout(Duration::from_secs(4))
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = resp.json().await.ok()?;
    parse_commons_search(&body, query)
}

async fn download_image_bytes(http: &reqwest::Client, url: &str) -> Result<(String, Vec<u8>), String> {
    let resp = http
        .get(url)
        .timeout(Duration::from_secs(6))
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .send()
        .await
        .map_err(|e| format!("image download failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("image HTTP {}", resp.status()));
    }
    let mime = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(';').next().unwrap_or("").trim().to_ascii_lowercase())
        .unwrap_or_default();
    if !ALLOWED_MIMES.contains(&mime.as_str()) {
        return Err(format!("unsupported image mime: {mime}"));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("image body failed: {e}"))?;
    if bytes.is_empty() || bytes.len() > MAX_DOWNLOAD_BYTES {
        return Err(format!("image size out of range: {}", bytes.len()));
    }
    Ok((mime, bytes.to_vec()))
}

pub async fn fetch_real_picture(
    http: &reqwest::Client,
    data_dir: &Path,
    query: &str,
) -> Result<FetchedPicture, String> {
    let norm = normalize_query(query);
    if norm.is_empty() {
        return Err("empty picture query".into());
    }
    if let Some(cached) = read_cached_picture(data_dir, &norm) {
        return Ok(cached);
    }

    let candidate = match fetch_wikipedia_candidate(http, query).await {
        Some(c) => c,
        None => fetch_commons_candidate(http, query)
            .await
            .ok_or_else(|| format!("no real picture found for '{query}'"))?,
    };

    let (mut used_url, mut mime, mut bytes) = match download_image_bytes(http, &candidate.url).await {
        Ok((m, b)) => (candidate.url.clone(), m, b),
        Err(first_err) => {
            if let Some(ref fb) = candidate.fallback_url {
                let (m, b) = download_image_bytes(http, fb).await?;
                (fb.clone(), m, b)
            } else {
                return Err(first_err);
            }
        }
    };

    if bytes.len() > MAX_DATA_URI_BYTES {
        if let Some(small_url) = rewrite_wikimedia_thumb_width(&used_url, THUMB_COMPACT_PX) {
            if small_url != used_url {
                if let Ok((m, b)) = download_image_bytes(http, &small_url).await {
                    if b.len() < bytes.len() {
                        used_url = small_url;
                        mime = m;
                        bytes = b;
                    }
                }
            }
        }
    }

    let meta = CachedPictureMeta {
        url: used_url.clone(),
        mime: mime.clone(),
        alt: candidate.alt.clone(),
        attribution: candidate.attribution.clone(),
    };
    write_cached_picture(data_dir, &norm, &meta, &bytes);

    Ok(FetchedPicture {
        image_src: build_image_src(&bytes, &mime, &used_url),
        url: used_url,
        alt: candidate.alt,
        attribution: candidate.attribution,
    })
}

pub fn parse_gemini_generated_image(body: &Value) -> Result<(String, Vec<u8>), String> {
    let parts = body
        .pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
        .ok_or_else(|| "gemini image response missing parts".to_string())?;
    for part in parts {
        let Some(inline) = part.get("inlineData").or_else(|| part.get("inline_data")) else {
            continue;
        };
        let mime = inline
            .get("mimeType")
            .or_else(|| inline.get("mime_type"))
            .and_then(Value::as_str)
            .unwrap_or("image/jpeg")
            .trim()
            .to_ascii_lowercase();
        if !ALLOWED_MIMES.contains(&mime.as_str()) {
            continue;
        }
        let Some(data_b64) = inline.get("data").and_then(Value::as_str) else {
            continue;
        };
        let bytes = B64
            .decode(data_b64.trim())
            .map_err(|e| format!("gemini image base64 decode failed: {e}"))?;
        if bytes.is_empty() || bytes.len() > MAX_GENERATED_DATA_URI_BYTES {
            return Err(format!("gemini generated image size out of range: {}", bytes.len()));
        }
        return Ok((mime, bytes));
    }
    Err("gemini response contained no inline image".into())
}

pub async fn generate_picture(
    http: &reqwest::Client,
    data_dir: &Path,
    api_key: &str,
    prompt: &str,
) -> Result<FetchedPicture, String> {
    generate_picture_with_aspect(http, data_dir, api_key, prompt, "1:1").await
}

pub async fn generate_picture_with_aspect(
    http: &reqwest::Client,
    data_dir: &Path,
    api_key: &str,
    prompt: &str,
    aspect_ratio: &str,
) -> Result<FetchedPicture, String> {
    let key = api_key.trim();
    if key.is_empty() {
        return Err("missing GEMINI_API_KEY for image generation".into());
    }
    let clean_prompt = prompt.trim();
    if clean_prompt.is_empty() {
        return Err("empty image generation prompt".into());
    }
    let aspect = match aspect_ratio.trim() {
        "16:9" | "9:16" | "4:3" | "3:4" | "1:1" => aspect_ratio.trim(),
        _ => "1:1",
    };
    let norm = if aspect == "1:1" {
        normalize_query(&format!("gen:{clean_prompt}"))
    } else {
        normalize_query(&format!("gen:{aspect}:{clean_prompt}"))
    };
    if let Some(cached) = read_cached_picture(data_dir, &norm) {
        return Ok(cached);
    }

    let model = std::env::var("MAYPHUS_GEMINI_IMAGE_MODEL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_IMAGE_GEN_MODEL.to_string());
    let styled_prompt = format!(
        "{clean_prompt}. Clean, crisp composition on a dark #000000-friendly background, rich lighting, no text or watermarks."
    );
    let url = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"
    );
    let payload = serde_json::json!({
        "contents": [{ "parts": [{ "text": styled_prompt }] }],
        "generationConfig": {
            "responseModalities": ["IMAGE"],
            "imageConfig": { "imageSize": "512px", "aspectRatio": aspect }
        }
    });

    let resp = http
        .post(&url)
        .header("x-goog-api-key", key)
        .timeout(Duration::from_secs(18))
        .json(&payload)
        .send()
        .await
        .map_err(|e| format!("gemini image request failed: {e}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        let snippet: String = body.chars().take(180).collect();
        return Err(format!("gemini image HTTP {status}: {snippet}"));
    }
    let body: Value = resp
        .json()
        .await
        .map_err(|e| format!("gemini image json failed: {e}"))?;
    let (mime, bytes) = parse_gemini_generated_image(&body)?;
    let hash = mayphus::prompt::fnv1a_hex(&norm);
    let fake_url = format!("generated://{hash}");
    let meta = CachedPictureMeta {
        url: fake_url.clone(),
        mime: mime.clone(),
        alt: clean_prompt.to_string(),
        attribution: Some(format!("Generated ({model})")),
    };
    write_cached_picture(data_dir, &norm, &meta, &bytes);
    let image_src = format!("data:{mime};base64,{}", B64.encode(&bytes));
    Ok(FetchedPicture {
        image_src,
        url: fake_url,
        alt: clean_prompt.to_string(),
        attribution: meta.attribution,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalizes_queries_consistently() {
        assert_eq!(normalize_query("  Domestic   Cat\n"), "domestic cat");
        assert_eq!(normalize_query("APPLE"), "apple");
    }

    #[test]
    fn rewrites_wikimedia_thumbnail_width() {
        let src = "https://thumb.wikimedia.org/wikipedia/commons/thumb/2/25/Siam_lilacpoint.jpg/330px-Siam_lilacpoint.jpg?utm_source=en.wikipedia.org";
        let hi = rewrite_wikimedia_thumb_width(src, 800).expect("rewrite");
        assert!(hi.contains("/800px-Siam_lilacpoint.jpg?"));
        assert!(!hi.contains("/330px-"));
        assert!(rewrite_wikimedia_thumb_width("https://example.com/cat.jpg", 800).is_none());
    }

    #[test]
    fn parses_wikipedia_summary_and_skips_disambiguation_or_svg() {
        let disambig = json!({
            "type": "disambiguation",
            "title": "Cat",
            "thumbnail": { "source": "https://upload.wikimedia.org/foo/320px-Cat.jpg" }
        });
        assert!(parse_wikipedia_summary(&disambig, "Cat").is_none());

        let svg = json!({
            "type": "standard",
            "title": "Cat icon",
            "thumbnail": { "source": "https://upload.wikimedia.org/foo/320px-Cat.svg" }
        });
        assert!(parse_wikipedia_summary(&svg, "Cat").is_none());

        let ok = json!({
            "type": "standard",
            "title": "Cat",
            "originalimage": { "source": "https://upload.wikimedia.org/a/Cat.jpg", "width": 1600, "height": 1200 },
            "thumbnail": { "source": "https://thumb.wikimedia.org/a/330px-Cat.jpg", "width": 330, "height": 247 }
        });
        let parsed = parse_wikipedia_summary(&ok, "cat").expect("cat candidate");
        assert_eq!(parsed.alt, "Cat");
        assert!(parsed.url.contains("/500px-Cat.jpg"));
        assert!(parsed.fallback_url.as_deref().unwrap().contains("/330px-Cat.jpg"));
    }

    #[test]
    fn filters_commons_search_results_for_real_photos() {
        let body = json!({
            "query": {
                "pages": {
                    "1": {
                        "index": 1,
                        "title": "File:Cat icon.svg",
                        "imageinfo": [{ "url": "https://x/cat.svg", "mime": "image/svg+xml", "width": 500, "height": 500 }]
                    },
                    "2": {
                        "index": 2,
                        "title": "File:Cat distribution map.png",
                        "imageinfo": [{ "url": "https://x/map.png", "mime": "image/png", "width": 900, "height": 600 }]
                    },
                    "3": {
                        "index": 3,
                        "title": "File:Cat logo.jpg",
                        "imageinfo": [{ "url": "https://x/logo.jpg", "mime": "image/jpeg", "width": 900, "height": 600 }]
                    },
                    "4": {
                        "index": 4,
                        "title": "File:Tiny cat.jpg",
                        "imageinfo": [{ "url": "https://x/tiny.jpg", "mime": "image/jpeg", "width": 120, "height": 100 }]
                    },
                    "5": {
                        "index": 5,
                        "title": "File:Tabby cat sitting.jpg",
                        "imageinfo": [{
                            "url": "https://x/full.jpg",
                            "thumburl": "https://x/800px-Tabby_cat.jpg",
                            "mime": "image/jpeg",
                            "width": 2000,
                            "height": 1500
                        }]
                    }
                }
            }
        });
        let c = parse_commons_search(&body, "cat").expect("tabby photo");
        assert_eq!(c.url, "https://x/800px-Tabby_cat.jpg");
        assert_eq!(c.fallback_url.as_deref(), Some("https://x/full.jpg"));
    }

    #[test]
    fn disk_cache_round_trips_small_image_as_data_uri() {
        let dir = std::env::temp_dir().join(format!("mayphus-visuals-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let norm = normalize_query("Cat");
        let meta = CachedPictureMeta {
            url: "https://example.com/cat.jpg".into(),
            mime: "image/jpeg".into(),
            alt: "Cat".into(),
            attribution: Some("Wikipedia: Cat".into()),
        };
        assert!(!has_cached_picture(&dir, "cat"));
        write_cached_picture(&dir, &norm, &meta, b"\xff\xd8\xff\xe0test");
        assert!(has_cached_picture(&dir, "  CAT "));
        let hit = read_cached_picture(&dir, &norm).expect("cache hit");
        assert_eq!(hit.url, "https://example.com/cat.jpg");
        assert!(hit.image_src.starts_with("data:image/jpeg;base64,"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn oversized_wikimedia_cache_entry_is_rejected_for_refresh() {
        let dir =
            std::env::temp_dir().join(format!("mayphus-visuals-big-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let norm = normalize_query("Bird");
        let meta = CachedPictureMeta {
            url: "https://thumb.wikimedia.org/wikipedia/commons/thumb/a/ab/Bird.jpg/800px-Bird.jpg"
                .into(),
            mime: "image/jpeg".into(),
            alt: "Bird".into(),
            attribution: Some("Wikipedia: Bird".into()),
        };
        let big = vec![0u8; MAX_DATA_URI_BYTES + 1024];
        write_cached_picture(&dir, &norm, &meta, &big);
        assert!(read_cached_picture(&dir, &norm).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_gemini_generated_image_and_caches_above_120k() {
        let sample = b"\xff\xd8\xff\xe0cat-astronaut";
        let b64 = B64.encode(sample);
        let resp_camel = json!({
            "candidates": [{
                "content": {
                    "parts": [{ "inlineData": { "mimeType": "image/jpeg", "data": b64 } }]
                }
            }]
        });
        let (mime, bytes) = parse_gemini_generated_image(&resp_camel).expect("camel");
        assert_eq!(mime, "image/jpeg");
        assert_eq!(bytes, sample);

        let resp_snake = json!({
            "candidates": [{
                "content": {
                    "parts": [{ "inline_data": { "mime_type": "image/png", "data": b64 } }]
                }
            }]
        });
        let (mime2, bytes2) = parse_gemini_generated_image(&resp_snake).expect("snake");
        assert_eq!(mime2, "image/png");
        assert_eq!(bytes2, sample);

        assert!(parse_gemini_generated_image(&json!({ "candidates": [] })).is_err());

        let dir =
            std::env::temp_dir().join(format!("mayphus-visuals-gen-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let norm = normalize_query("gen:orange cat astronaut");
        let meta = CachedPictureMeta {
            url: "generated://abc123".into(),
            mime: "image/jpeg".into(),
            alt: "orange cat astronaut".into(),
            attribution: Some("Generated".into()),
        };
        let big = vec![0x42u8; MAX_DATA_URI_BYTES + 20_000];
        write_cached_picture(&dir, &norm, &meta, &big);
        let hit = read_cached_picture(&dir, &norm).expect("generated cache hit");
        assert!(hit.image_src.starts_with("data:image/jpeg;base64,"));
        let _ = fs::remove_dir_all(&dir);
    }
}
