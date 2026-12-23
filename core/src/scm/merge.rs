use super::parse::{parse_sexp, Sexp};
use super::{read_custom_scm_source, scm_rev_hash};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub fn parse_top_level_heads(proposal: &str) -> Result<Vec<String>, String> {
    let exprs = parse_sexp(proposal)?;
    let mut heads = Vec::new();
    for expr in &exprs {
        if let Some((head, _)) = form_head_and_key(expr) {
            heads.push(head.to_string());
        } else {
            return Err("top-level form must be a list starting with a symbol".into());
        }
    }
    Ok(heads)
}

const ALLOWED_EVOLUTION_HEADS: &[&str] = &[
    "prompt",
    "rule",
    "principle",
    "fact",
    "tool",
    "on",
    "every",
    "gate",
    "reflex",
    "quiet-hours",
    "define",
    "defmacro",
];

fn extract_top_level_spans(source: &str) -> Vec<(usize, usize)> {
    let bytes = source.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0usize;
    let mut in_comment = false;
    let mut in_str = false;
    let mut esc = false;
    let mut depth = 0i32;
    let mut start = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if in_comment {
            if b == b'\n' {
                in_comment = false;
            }
            i += 1;
            continue;
        }
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if b == b';' {
            in_comment = true;
            i += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
            i += 1;
            continue;
        }
        if b == b'(' {
            if depth == 0 {
                start = i;
            }
            depth += 1;
        } else if b == b')' && depth > 0 {
            depth -= 1;
            if depth == 0 {
                spans.push((start, i + 1));
            }
        }
        i += 1;
    }
    spans
}

fn form_head_and_key(sexp: &Sexp) -> Option<(&str, Option<&str>)> {
    let Sexp::List(items) = sexp else {
        return None;
    };
    let Sexp::Atom(head) = items.first()? else {
        return None;
    };
    let key = match items.get(1) {
        Some(Sexp::Atom(k) | Sexp::Str(k)) => Some(k.as_str()),
        _ => None,
    };
    Some((head.as_str(), key))
}

pub fn remove_top_level_form(source: &str, head: &str, key: &str) -> String {
    let spans = extract_top_level_spans(source);
    let mut out = String::with_capacity(source.len());
    let mut cursor = 0usize;
    let bytes = source.as_bytes();

    for (start, end) in spans {
        let slice = &source[start..end];
        let should_remove = parse_sexp(slice)
            .ok()
            .and_then(|exprs| {
                let first = exprs.first()?;
                let (h, k) = form_head_and_key(first)?;
                Some(h == head && (key.is_empty() || k == Some(key)))
            })
            .unwrap_or(false);
        if should_remove {
            out.push_str(&source[cursor..start]);
            let mut next = end;
            while next < bytes.len() && (bytes[next] == b'\r' || bytes[next] == b'\n') {
                next += 1;
            }
            cursor = next;
        }
    }
    out.push_str(&source[cursor..]);
    out
}

pub fn upsert_top_level_form(source: &str, head: &str, key: &str, sexp: &str) -> String {
    let cleaned = remove_top_level_form(source, head, key);
    let trimmed = cleaned.trim_end();
    if trimmed.is_empty() {
        format!("{}\n", sexp.trim())
    } else {
        format!("{trimmed}\n\n{}\n", sexp.trim())
    }
}

pub fn merge_scm_evolution(current_custom: &str, proposal: &str) -> Result<String, String> {
    let trimmed = proposal.trim();
    if trimmed.is_empty() {
        return Ok(current_custom.to_string());
    }
    let exprs = parse_sexp(trimmed)?;
    let spans = extract_top_level_spans(trimmed);
    if exprs.is_empty() || exprs.len() != spans.len() {
        return Err("proposal must contain only top-level parenthesized Scheme forms".into());
    }

    let mut merged = current_custom.to_string();
    for (expr, (start, end)) in exprs.iter().zip(spans.iter()) {
        let (head, key) = form_head_and_key(expr)
            .ok_or_else(|| "evolution form must be a list starting with a symbol".to_string())?;
        if !ALLOWED_EVOLUTION_HEADS.contains(&head) {
            return Err(format!("disallowed evolution form: ({head} ...)"));
        }
        let raw_form = trimmed[*start..*end].trim();
        match head {
            "rule" | "principle" | "prompt" | "fact" | "tool" | "gate" | "reflex" => {
                let k = key.ok_or_else(|| format!("({head} ...) requires a name/key"))?;
                merged = upsert_top_level_form(&merged, head, k, raw_form);
            }
            "quiet-hours" => {
                merged = upsert_top_level_form(&merged, "quiet-hours", "", raw_form);
            }
            _ => {
                let already_present = merged.contains(raw_form);
                if !already_present {
                    let t = merged.trim_end();
                    if t.is_empty() {
                        merged = format!("{raw_form}\n");
                    } else {
                        merged = format!("{t}\n\n{raw_form}\n");
                    }
                }
            }
        }
    }

    parse_sexp(&merged)?;
    Ok(merged)
}

pub fn save_mayphus_scm(data_dir: &Path, content: &str) -> Result<PathBuf, String> {
    parse_sexp(content)?;
    std::fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
    let path = data_dir.join("mayphus.scm");
    if path.exists() {
        let bak = data_dir.join("mayphus.scm.bak");
        let _ = std::fs::copy(&path, &bak);
    }
    let tmp = data_dir.join("mayphus.scm.tmp");
    std::fs::write(&tmp, content).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    #[cfg(not(target_os = "android"))]
    if data_dir.join(".git").exists() {
        let _ = std::process::Command::new("git")
            .args(["-C", &data_dir.to_string_lossy(), "add", "mayphus.scm"])
            .status();
        let _ = std::process::Command::new("git")
            .args([
                "-C",
                &data_dir.to_string_lossy(),
                "commit",
                "-m",
                "mayphus: update mayphus.scm",
            ])
            .status();
    }
    Ok(path)
}


#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScmMergeOutcome {
    Unchanged,
    UseRemote(String),
    KeepLocalAndPush(String),
    MergedAndPush(String),
}

fn is_keyed_scm_head(head: &str) -> bool {
    matches!(
        head,
        "rule" | "principle" | "prompt" | "fact" | "tool" | "gate" | "reflex" | "quiet-hours"
    )
}

fn index_top_level_forms(
    source: &str,
) -> Result<(HashMap<(String, String), String>, Vec<String>), String> {
    let mut keyed = HashMap::new();
    let mut unkeyed = Vec::new();
    if source.trim().is_empty() {
        return Ok((keyed, unkeyed));
    }
    let exprs = parse_sexp(source)?;
    let spans = extract_top_level_spans(source);
    for (expr, (start, end)) in exprs.iter().zip(spans.iter()) {
        let raw = source[*start..*end].trim().to_string();
        if let Some((head, key_opt)) = form_head_and_key(expr) {
            if is_keyed_scm_head(head) {
                let k = if head == "quiet-hours" {
                    String::new()
                } else {
                    key_opt.unwrap_or("").to_string()
                };
                keyed.insert((head.to_string(), k), raw);
                continue;
            }
        }
        if !unkeyed.contains(&raw) {
            unkeyed.push(raw);
        }
    }
    Ok((keyed, unkeyed))
}

pub fn merge_scm_three_way(
    base: Option<&str>,
    local: &str,
    remote: &str,
) -> Result<ScmMergeOutcome, String> {
    let local_hash = scm_rev_hash(local);
    let remote_hash = scm_rev_hash(remote);
    if local_hash == remote_hash {
        return Ok(ScmMergeOutcome::Unchanged);
    }
    let Some(b) = base else {
        return Ok(ScmMergeOutcome::UseRemote(remote.to_string()));
    };
    let base_hash = scm_rev_hash(b);
    if local_hash == base_hash {
        return Ok(ScmMergeOutcome::UseRemote(remote.to_string()));
    }
    if remote_hash == base_hash {
        return Ok(ScmMergeOutcome::KeepLocalAndPush(local.to_string()));
    }

    let (base_keyed, base_unkeyed) = index_top_level_forms(b)?;
    let (local_keyed, local_unkeyed) = index_top_level_forms(local)?;
    let (remote_keyed, remote_unkeyed) = index_top_level_forms(remote)?;

    let mut merged = remote.to_string();
    let mut keys: Vec<&(String, String)> = local_keyed.keys().collect();
    keys.sort();
    for key in keys {
        let raw_local = &local_keyed[key];
        let base_val = base_keyed.get(key);
        let remote_val = remote_keyed.get(key);
        if base_val != Some(raw_local) && remote_val == base_val {
            merged = upsert_top_level_form(&merged, &key.0, &key.1, raw_local);
        }
    }
    for form in local_unkeyed {
        if !base_unkeyed.contains(&form) && !remote_unkeyed.contains(&form) {
            let t = merged.trim_end();
            if t.is_empty() {
                merged = format!("{form}\n");
            } else {
                merged = format!("{t}\n\n{form}\n");
            }
        }
    }

    parse_sexp(&merged)?;
    Ok(ScmMergeOutcome::MergedAndPush(merged))
}

pub async fn sync_scm_with_peer_merged(
    client: &reqwest::Client,
    data_dir: &Path,
    store: &crate::store::NodeStore,
    peer_url: &str,
    admin_token: &str,
) -> Result<Option<String>, String> {
    let base_url = peer_url.trim().trim_end_matches('/');
    if base_url.is_empty() {
        return Ok(None);
    }
    let mut req = client
        .get(format!("{base_url}/api/scm"))
        .timeout(std::time::Duration::from_millis(1500));
    let tok = admin_token.trim();
    if !tok.is_empty() {
        req = req.bearer_auth(tok);
    }
    let res = req.send().await.map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("peer /api/scm HTTP {}", res.status()));
    }
    let body: Value = res.json().await.map_err(|e| e.to_string())?;
    let Some(remote) = body.get("custom").and_then(|v| v.as_str()) else {
        return Ok(None);
    };
    if remote.trim().is_empty() {
        return Ok(None);
    }

    let local = read_custom_scm_source(data_dir);
    let base = store.kv_get("scm:last_synced").ok().flatten();
    match merge_scm_three_way(base.as_deref(), &local, remote)? {
        ScmMergeOutcome::Unchanged => {
            if base.as_deref() != Some(local.as_str()) {
                let _ = store.kv_set("scm:last_synced", &local);
            }
            Ok(None)
        }
        ScmMergeOutcome::UseRemote(content) => {
            save_mayphus_scm(data_dir, &content)?;
            let _ = store.kv_set("scm:last_synced", &content);
            Ok(Some(scm_rev_hash(&content)))
        }
        ScmMergeOutcome::KeepLocalAndPush(content) => {
            if push_scm_to_peer(client, data_dir, base_url, admin_token)
                .await
                .is_ok()
            {
                let _ = store.kv_set("scm:last_synced", &content);
            }
            Ok(None)
        }
        ScmMergeOutcome::MergedAndPush(content) => {
            save_mayphus_scm(data_dir, &content)?;
            if push_scm_to_peer(client, data_dir, base_url, admin_token)
                .await
                .is_ok()
            {
                let _ = store.kv_set("scm:last_synced", &content);
            }
            Ok(Some(scm_rev_hash(&content)))
        }
    }
}

pub async fn sync_scm_from_peer(
    client: &reqwest::Client,
    data_dir: &Path,
    peer_url: &str,
    admin_token: &str,
) -> Result<Option<String>, String> {
    let base = peer_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Ok(None);
    }
    let mut req = client
        .get(format!("{base}/api/scm"))
        .timeout(std::time::Duration::from_millis(1500));
    let tok = admin_token.trim();
    if !tok.is_empty() {
        req = req.bearer_auth(tok);
    }
    let res = req.send().await.map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("peer /api/scm HTTP {}", res.status()));
    }
    let body: Value = res.json().await.map_err(|e| e.to_string())?;
    let Some(custom) = body.get("custom").and_then(|v| v.as_str()) else {
        return Ok(None);
    };
    if custom.trim().is_empty() {
        return Ok(None);
    }
    let remote_rev = scm_rev_hash(custom);
    let local_rev = scm_rev_hash(&read_custom_scm_source(data_dir));
    if remote_rev == local_rev {
        return Ok(None);
    }
    save_mayphus_scm(data_dir, custom)?;
    Ok(Some(remote_rev))
}

pub async fn push_scm_to_peer(
    client: &reqwest::Client,
    data_dir: &Path,
    peer_url: &str,
    admin_token: &str,
) -> Result<(), String> {
    let base = peer_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Ok(());
    }
    let custom = read_custom_scm_source(data_dir);
    let mut req = client
        .post(format!("{base}/api/scm"))
        .timeout(std::time::Duration::from_millis(2000))
        .json(&json!({ "content": custom }));
    let tok = admin_token.trim();
    if !tok.is_empty() {
        req = req.bearer_auth(tok);
    }
    let res = req.send().await.map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("peer POST /api/scm HTTP {}", res.status()));
    }
    Ok(())
}

pub fn append_scm_memory(data_dir: &Path, note: &str) -> Result<(), String> {
    let clean = note.trim();
    if clean.is_empty() {
        return Ok(());
    }
    std::fs::create_dir_all(data_dir).map_err(|e| e.to_string())?;
    let path = data_dir.join("mayphus.scm");
    let escaped = clean
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r");
    let mut existing = std::fs::read_to_string(&path).unwrap_or_default();
    if !existing.is_empty() && !existing.ends_with('\n') {
        existing.push('\n');
    }
    existing.push_str(&format!("(memory (fact \"{escaped}\"))\n"));
    let tmp = data_dir.join("mayphus.scm.tmp");
    std::fs::write(&tmp, existing).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

