use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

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

fn parse_env_file(content: &str) -> HashMap<String, String> {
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
    let path = data_dir.join("node.env");
    std::fs::read_to_string(path)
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

fn parse_url_json_args(args: &[String], usage: &str) -> Result<(Option<String>, bool), String> {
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

fn parse_status_args(args: &[String]) -> Result<(Option<String>, bool), String> {
    parse_url_json_args(args, "mayphus status [--json] [URL]")
}

pub(crate) fn resolve_status_url(arg_url: Option<&str>, file_env: &HashMap<String, String>) -> String {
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

pub fn format_fleet_status(health: &Value, nodes: &Value, base_url: &str, now_ms: i64) -> String {
    let mut out = String::new();
    let node_id = health
        .get("nodeId")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown");
    let hub_rev = health
        .get("brainRev")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let ha_connected = health
        .get("haWsConnected")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let ha_err = health
        .get("haWsLastError")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());
    let voice_active = health
        .get("activeVoiceSessions")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let memories = health
        .get("memoriesCount")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let auto_rules = health
        .get("autoRulesCount")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let gates = health
        .get("gatesCount")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);

    let ha_label = if ha_connected {
        "connected".to_string()
    } else if let Some(err) = ha_err {
        format!("disconnected ({err})")
    } else {
        "disconnected".to_string()
    };

    let profile_badge = health
        .get("profile")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty() && *s != "default")
        .map(|s| format!("   profile: {s}"))
        .unwrap_or_default();
    out.push_str(&format!("Mayphus Node: {node_id} ({base_url})\n"));
    out.push_str(&format!(
        "  brain: {}{profile_badge}   ha_ws: {ha_label}   voice_active: {voice_active}\n",
        if hub_rev.is_empty() { "-" } else { short_rev(hub_rev) }
    ));
    let mut counts = format!("  memories: {memories}   auto_rules: {auto_rules}   gates: {gates}");
    if let Some(pending) = health.get("pendingDecisions").and_then(|v| v.as_u64()) {
        counts.push_str(&format!("   pending_decisions: {pending}"));
    }
    if let Some(eps) = health.get("episodes24h").and_then(|v| v.as_u64()) {
        let fric = health
            .get("avgFriction24h")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        counts.push_str(&format!("   episodes(24h): {eps} (friction {fric:.2})"));
    }
    out.push_str(&counts);
    out.push('\n');
    if health
        .get("pendingDecisions")
        .and_then(|v| v.as_u64())
        .unwrap_or(0)
        > 0
    {
        out.push_str("  -> run 'mayphus decisions' to review pending approvals\n");
    }

    let peers = nodes
        .get("peers")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    out.push('\n');
    if peers.is_empty() {
        out.push_str("Peers: (none connected)\n");
    } else {
        out.push_str(&format!(
            "{:<18} {:<16} {:<10} {:<24} {}\n",
            "NODE", "BRAIN", "SEEN", "ROUTE", "FEATURES"
        ));
        for p in peers {
            let pid = p.get("nodeId").and_then(|v| v.as_str()).unwrap_or("?");
            let prev = p.get("brainRev").and_then(|v| v.as_str()).unwrap_or("");
            let brain_badge = if prev.is_empty() {
                "-".to_string()
            } else if !hub_rev.is_empty() && prev == hub_rev {
                "sync".to_string()
            } else {
                format!("drift({})", short_rev(prev))
            };
            let seen = format_age(p.get("lastSeenMs").and_then(|v| v.as_i64()), now_ms);
            let route = match p.get("via").and_then(|v| v.as_str()) {
                Some(via) if !via.is_empty() => format!("via {via}"),
                _ => "direct".to_string(),
            };
            let features = p
                .get("features")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str())
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .unwrap_or_default();
            out.push_str(&format!(
                "{pid:<18} {brain_badge:<16} {seen:<10} {route:<24} {features}\n"
            ));
        }
    }

    if let Some(runs) = health.get("lastAutomationRuns").and_then(|v| v.as_array()) {
        if !runs.is_empty() {
            out.push_str("\nRecent automations:\n");
            for r in runs.iter().rev().take(5) {
                let rid = r.get("ruleId").and_then(|v| v.as_str()).unwrap_or("?");
                let ok = r.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                let reason = r.get("reason").and_then(|v| v.as_str()).unwrap_or("");
                let age = format_age(r.get("tsMs").and_then(|v| v.as_i64()), now_ms);
                let status_str = if ok { "ok" } else { "err" };
                let err_suffix = r
                    .get("error")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|e| format!(" ({e})"))
                    .unwrap_or_default();
                out.push_str(&format!("  [{status_str}] {rid} · {reason} · {age}{err_suffix}\n"));
            }
        }
    }

    out
}

pub fn format_nodes_list(nodes: &Value, now_ms: i64) -> String {
    let mut out = String::new();
    let self_node = nodes.get("self");
    let hub_rev = self_node
        .and_then(|s| s.get("brainRev"))
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let features_str = |v: &Value| -> String {
        v.get("features")
            .and_then(|x| x.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|i| i.as_str())
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .unwrap_or_default()
    };

    out.push_str(&format!(
        "{:<18} {:<16} {:<10} {:<24} {}\n",
        "NODE", "BRAIN", "SEEN", "ROUTE", "FEATURES"
    ));

    if let Some(s) = self_node {
        let nid = s.get("nodeId").and_then(|v| v.as_str()).unwrap_or("?");
        let brain = if hub_rev.is_empty() {
            "-".to_string()
        } else {
            short_rev(hub_rev).to_string()
        };
        out.push_str(&format!(
            "{nid:<18} {brain:<16} {:<10} {:<24} {}\n",
            "self",
            "local",
            features_str(s)
        ));
    }

    let mut peers = nodes
        .get("peers")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    peers.sort_by(|a, b| {
        let ka = a.get("nodeId").and_then(|v| v.as_str()).unwrap_or("");
        let kb = b.get("nodeId").and_then(|v| v.as_str()).unwrap_or("");
        ka.cmp(kb)
    });

    for p in peers {
        let pid = p.get("nodeId").and_then(|v| v.as_str()).unwrap_or("?");
        let prev = p.get("brainRev").and_then(|v| v.as_str()).unwrap_or("");
        let brain_badge = if prev.is_empty() {
            "-".to_string()
        } else if !hub_rev.is_empty() && prev == hub_rev {
            "sync".to_string()
        } else {
            format!("drift({})", short_rev(prev))
        };
        let seen = format_age(p.get("lastSeenMs").and_then(|v| v.as_i64()), now_ms);
        let route = match p.get("via").and_then(|v| v.as_str()) {
            Some(via) if !via.is_empty() => format!("via {via}"),
            _ => "direct".to_string(),
        };
        out.push_str(&format!(
            "{pid:<18} {brain_badge:<16} {seen:<10} {route:<24} {}\n",
            features_str(&p)
        ));
    }

    out
}

pub async fn run_nodes_cli(args: &[String]) -> Result<(), String> {
    let (arg_url, json_mode) = parse_url_json_args(args, "mayphus nodes [--json] [URL]")?;
    let data_dir = default_data_dir();
    let file_env = load_node_env_fallbacks(&data_dir);
    let base = resolve_status_url(arg_url.as_deref(), &file_env);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let tok = env_or_fallback("MAYPHUS_ADMIN_TOKEN", &file_env).unwrap_or_default();

    let mut req = client.get(format!("{base}/api/nodes"));
    if !tok.is_empty() {
        req = req.bearer_auth(&tok);
    }
    let res = req
        .send()
        .await
        .map_err(|e| format!("GET {base}/api/nodes failed: {e}"))?;
    if !res.status().is_success() {
        return Err(format!("GET {base}/api/nodes HTTP {}", res.status()));
    }
    let nodes: Value = res
        .json()
        .await
        .map_err(|e| format!("invalid /api/nodes JSON: {e}"))?;

    if json_mode {
        println!("{}", serde_json::to_string_pretty(&nodes).unwrap_or_default());
    } else {
        print!("{}", format_nodes_list(&nodes, now_ms()));
    }
    Ok(())
}

pub async fn run_status_cli(args: &[String]) -> Result<(), String> {
    let (arg_url, json_mode) = parse_status_args(args)?;
    let data_dir = default_data_dir();
    let file_env = load_node_env_fallbacks(&data_dir);
    let base = resolve_status_url(arg_url.as_deref(), &file_env);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let tok = env_or_fallback("MAYPHUS_ADMIN_TOKEN", &file_env).unwrap_or_default();

    let mut health_req = client.get(format!("{base}/health"));
    let mut nodes_req = client.get(format!("{base}/api/nodes"));
    if !tok.is_empty() {
        health_req = health_req.bearer_auth(&tok);
        nodes_req = nodes_req.bearer_auth(&tok);
    }

    let health_res = health_req
        .send()
        .await
        .map_err(|e| format!("GET {base}/health failed: {e}"))?;
    if !health_res.status().is_success() {
        return Err(format!("GET {base}/health HTTP {}", health_res.status()));
    }
    let health: Value = health_res
        .json()
        .await
        .map_err(|e| format!("invalid /health JSON: {e}"))?;

    let nodes_res = nodes_req
        .send()
        .await
        .map_err(|e| format!("GET {base}/api/nodes failed: {e}"))?;
    let nodes: Value = if nodes_res.status().is_success() {
        nodes_res.json().await.unwrap_or_else(|_| Value::Null)
    } else {
        Value::Null
    };

    if json_mode {
        let payload = json!({
            "url": base,
            "health": health,
            "nodes": nodes,
        });
        println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
    } else {
        print!("{}", format_fleet_status(&health, &nodes, &base, now_ms()));
    }
    Ok(())
}

pub async fn run_doctor_cli(args: &[String]) -> Result<(), String> {
    if args.len() > 1 || args.first().map(|s| s.starts_with('-')).unwrap_or(false) {
        return Err("usage: mayphus doctor [URL]".into());
    }
    let arg_url = args.first().map(String::as_str);
    let data_dir = default_data_dir();
    let file_env = load_node_env_fallbacks(&data_dir);
    let base = resolve_status_url(arg_url, &file_env);
    let mut failed = false;

    println!("Mayphus Doctor");
    println!(
        "  [{}] data_dir: {}",
        if data_dir.exists() { "ok" } else { "warn" },
        data_dir.display()
    );

    let env_path = data_dir.join("node.env");
    if env_path.exists() {
        let node_id = env_or_fallback("MAYPHUS_NODE_ID", &file_env).unwrap_or_else(|| "-".into());
        let has_tok = env_or_fallback("MAYPHUS_ADMIN_TOKEN", &file_env).is_some();
        println!(
            "  [ok] node.env: {} (node_id={node_id}, admin_token={})",
            env_path.display(),
            if has_tok { "set" } else { "unset" }
        );
    } else {
        println!(
            "  [warn] node.env: missing at {} (run `mayphus init`)",
            env_path.display()
        );
    }

    let auth_path = data_dir.join("auth.json");
    if auth_path.exists() {
        match std::fs::read_to_string(&auth_path)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        {
            Some(val) => {
                let providers: Vec<&str> = val
                    .as_object()
                    .map(|m| m.keys().map(String::as_str).collect())
                    .unwrap_or_default();
                let summary = if providers.is_empty() {
                    "no providers".to_string()
                } else {
                    providers.join(", ")
                };
                println!("  [ok] auth.json: valid JSON ({summary})");
            }
            None => {
                failed = true;
                println!("  [fail] auth.json: invalid or unreadable JSON");
            }
        }
    } else {
        println!("  [warn] auth.json: missing at {}", auth_path.display());
    }

    let scm_path = mayphus_core::scm::resolve_scm_path(&data_dir);
    let custom_scm = mayphus_core::scm::read_custom_scm_source(&data_dir);
    let effective_scm = mayphus_core::scm::read_effective_scm_source(&data_dir);
    let rev = mayphus_core::scm::scm_rev_hash(&effective_scm);
    match mayphus_core::scm::parse_top_level_heads(&custom_scm) {
        Ok(_) => {
            let label = if scm_path.exists() {
                format!("{}", scm_path.display())
            } else {
                format!("built-in defaults ({} missing)", scm_path.display())
            };
            println!("  [ok] brain: {label} (rev {})", short_rev(&rev));
        }
        Err(e) => {
            failed = true;
            println!("  [fail] brain: parse error in {}: {e}", scm_path.display());
        }
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let mut req = client.get(format!("{base}/health"));
    if let Some(tok) = env_or_fallback("MAYPHUS_ADMIN_TOKEN", &file_env) {
        req = req.bearer_auth(tok);
    }
    match req.send().await {
        Ok(res) if res.status().is_success() => match res.json::<Value>().await {
            Ok(h) => {
                let nid = h.get("nodeId").and_then(|v| v.as_str()).unwrap_or("unknown");
                let hrev = h.get("brainRev").and_then(|v| v.as_str()).unwrap_or("");
                let ha = h.get("haWsConnected").and_then(|v| v.as_bool()).unwrap_or(false);
                println!(
                    "  [ok] daemon: {base} (node={nid}, brain={}, ha_ws={ha})",
                    if hrev.is_empty() { "-" } else { short_rev(hrev) }
                );
            }
            Err(e) => println!("  [warn] daemon: {base} returned invalid JSON ({e})"),
        },
        Ok(res) => println!("  [warn] daemon: {base}/health HTTP {}", res.status()),
        Err(e) => println!("  [warn] daemon: unreachable at {base} ({e})"),
    }

    if failed {
        return Err("one or more checks failed".into());
    }
    Ok(())
}

pub fn run_eval_cli(proposal_path: Option<&str>) -> Result<(), String> {
    let cfg = mayphus_core::config::NodeConfig::from_env();
    let current = mayphus_core::scm::read_custom_scm_source(&cfg.data_dir);
    let since_48h = mayphus_core::node::now_unix_ms().saturating_sub(2 * 86_400_000);
    let recent_eps = mayphus_core::store::NodeStore::open(&cfg.data_dir)
        .ok()
        .and_then(|s| s.list_episodes(since_48h, 100).ok())
        .unwrap_or_default();
    let (base_for_eval, proposal) = match proposal_path {
        Some(p) => (
            current.as_str(),
            std::fs::read_to_string(p).map_err(|e| format!("read {p}: {e}"))?,
        ),
        // With no proposal file, verify the currently loaded brain's safety & reflex invariants.
        None => (current.as_str(), "(fact _eval_check true)".to_string()),
    };
    let report = mayphus_core::rsi::evaluate_scm_candidate(base_for_eval, &proposal, &recent_eps);
    println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
    if !report.passed {
        return Err("evaluation failed".into());
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DecisionsCmd {
    List {
        url: Option<String>,
        json_mode: bool,
    },
    Review {
        url: Option<String>,
    },
    Resolve {
        id: i64,
        approved: bool,
        answer: String,
        url: Option<String>,
    },
}

const DECISIONS_USAGE: &str = "\
Usage:
  mayphus decisions [list] [--json] [--url URL] [URL]
  mayphus decisions review [--url URL] [URL]
  mayphus decisions approve <id> [NOTE...] [--url URL]
  mayphus decisions reject <id> [REASON...] [--url URL]";

fn extract_url_flags(args: &[String]) -> Result<(Vec<String>, Option<String>), String> {
    let mut rest = Vec::new();
    let mut url: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--url" {
            let Some(next) = args.get(i + 1) else {
                return Err(format!("missing value for --url\n{DECISIONS_USAGE}"));
            };
            if url.is_some() {
                return Err(format!("duplicate --url flag\n{DECISIONS_USAGE}"));
            }
            url = Some(next.clone());
            i += 2;
        } else if let Some(val) = arg.strip_prefix("--url=") {
            if val.is_empty() {
                return Err(format!("empty value for --url\n{DECISIONS_USAGE}"));
            }
            if url.is_some() {
                return Err(format!("duplicate --url flag\n{DECISIONS_USAGE}"));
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

fn parse_decisions_args(args: &[String]) -> Result<DecisionsCmd, String> {
    let (rest, mut url) = extract_url_flags(args)?;
    let Some(first) = rest.first().map(String::as_str) else {
        return Ok(DecisionsCmd::List {
            url,
            json_mode: false,
        });
    };

    match first {
        "list" => {
            let mut json_mode = false;
            for arg in &rest[1..] {
                if arg == "--json" {
                    json_mode = true;
                } else if arg.starts_with('-') {
                    return Err(format!("unknown flag: {arg}\n{DECISIONS_USAGE}"));
                } else if url.is_none() {
                    url = Some(arg.clone());
                } else {
                    return Err(format!("unexpected argument: {arg}\n{DECISIONS_USAGE}"));
                }
            }
            Ok(DecisionsCmd::List { url, json_mode })
        }
        "review" => {
            for arg in &rest[1..] {
                if arg.starts_with('-') {
                    return Err(format!("unknown flag: {arg}\n{DECISIONS_USAGE}"));
                } else if url.is_none() {
                    url = Some(arg.clone());
                } else {
                    return Err(format!("unexpected argument: {arg}\n{DECISIONS_USAGE}"));
                }
            }
            Ok(DecisionsCmd::Review { url })
        }
        "approve" | "reject" => {
            let approved = first == "approve";
            let Some(id_raw) = rest.get(1) else {
                return Err(format!("missing decision id for '{first}'\n{DECISIONS_USAGE}"));
            };
            let id = id_raw
                .parse::<i64>()
                .map_err(|_| format!("invalid decision id '{id_raw}'\n{DECISIONS_USAGE}"))?;
            let mut note_parts = Vec::new();
            for arg in &rest[2..] {
                if arg.starts_with('-') {
                    return Err(format!("unknown flag: {arg}\n{DECISIONS_USAGE}"));
                }
                note_parts.push(arg.as_str());
            }
            let answer = if note_parts.is_empty() {
                if approved {
                    "approved via cli".to_string()
                } else {
                    "rejected via cli".to_string()
                }
            } else {
                note_parts.join(" ")
            };
            Ok(DecisionsCmd::Resolve {
                id,
                approved,
                answer,
                url,
            })
        }
        _ => {
            let mut json_mode = false;
            for arg in &rest {
                if arg == "--json" {
                    json_mode = true;
                } else if arg.starts_with('-') {
                    return Err(format!("unknown flag: {arg}\n{DECISIONS_USAGE}"));
                } else if url.is_none() {
                    url = Some(arg.clone());
                } else {
                    return Err(format!("unexpected argument: {arg}\n{DECISIONS_USAGE}"));
                }
            }
            Ok(DecisionsCmd::List { url, json_mode })
        }
    }
}

fn format_single_decision(d: &Value, now_ms: i64) -> String {
    let mut out = String::new();
    let id = d.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
    let job_id = d.get("jobId").and_then(|v| v.as_i64()).unwrap_or(0);
    let age = format_age(d.get("createdAtMs").and_then(|v| v.as_i64()), now_ms);
    let question = d.get("question").and_then(|v| v.as_str()).unwrap_or("");
    out.push_str(&format!("Decision #{id}  (job #{job_id}, {age})\n"));
    for line in question.lines() {
        out.push_str(&format!("  {line}\n"));
    }
    out
}

pub fn format_decisions_list(decisions: &[Value], now_ms: i64) -> String {
    if decisions.is_empty() {
        return "No pending decisions.\n".into();
    }
    let mut out = String::new();
    for (i, d) in decisions.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(&format_single_decision(d, now_ms));
    }
    out.push_str("\nUse 'mayphus decisions review' or 'mayphus decisions approve|reject <id>'.\n");
    out
}

async fn fetch_decisions(
    client: &reqwest::Client,
    base: &str,
    tok: &str,
) -> Result<Value, String> {
    let mut req = client.get(format!("{base}/api/decisions"));
    if !tok.is_empty() {
        req = req.bearer_auth(tok);
    }
    let res = req
        .send()
        .await
        .map_err(|e| format!("GET {base}/api/decisions failed: {e}"))?;
    if res.status() == reqwest::StatusCode::NOT_FOUND {
        return Err(format!(
            "GET {base}/api/decisions HTTP 404 (target node may not be built with --features jobs)"
        ));
    }
    if !res.status().is_success() {
        return Err(format!("GET {base}/api/decisions HTTP {}", res.status()));
    }
    res.json()
        .await
        .map_err(|e| format!("invalid /api/decisions JSON: {e}"))
}

async fn post_decision(
    client: &reqwest::Client,
    base: &str,
    tok: &str,
    id: i64,
    approved: bool,
    answer: &str,
) -> Result<Value, String> {
    let mut req = client
        .post(format!("{base}/api/decisions/{id}"))
        .json(&json!({ "approved": approved, "answer": answer }));
    if !tok.is_empty() {
        req = req.bearer_auth(tok);
    }
    let res = req
        .send()
        .await
        .map_err(|e| format!("POST {base}/api/decisions/{id} failed: {e}"))?;
    if res.status() == reqwest::StatusCode::NOT_FOUND {
        return Err(format!(
            "POST {base}/api/decisions/{id} HTTP 404 (target node may not be built with --features jobs)"
        ));
    }
    if !res.status().is_success() {
        let status = res.status();
        let body = res.text().await.unwrap_or_default();
        return Err(format!(
            "POST {base}/api/decisions/{id} HTTP {status}: {body}"
        ));
    }
    res.json()
        .await
        .map_err(|e| format!("invalid /api/decisions/{id} JSON: {e}"))
}

pub async fn run_decisions_cli(args: &[String]) -> Result<(), String> {
    use std::io::{self, BufRead, Write};

    let cmd = parse_decisions_args(args)?;
    let arg_url = match &cmd {
        DecisionsCmd::List { url, .. }
        | DecisionsCmd::Review { url }
        | DecisionsCmd::Resolve { url, .. } => url.as_deref(),
    };
    let data_dir = default_data_dir();
    let file_env = load_node_env_fallbacks(&data_dir);
    let base = resolve_status_url(arg_url, &file_env);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let tok = env_or_fallback("MAYPHUS_ADMIN_TOKEN", &file_env).unwrap_or_default();

    match cmd {
        DecisionsCmd::List { json_mode, .. } => {
            let body = fetch_decisions(&client, &base, &tok).await?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&body).unwrap_or_default());
            } else {
                let list = body
                    .get("decisions")
                    .and_then(|v| v.as_array())
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                print!("{}", format_decisions_list(list, now_ms()));
            }
        }
        DecisionsCmd::Resolve {
            id,
            approved,
            answer,
            ..
        } => {
            let body = post_decision(&client, &base, &tok, id, approved, &answer).await?;
            let job_id = body.get("jobId").and_then(|v| v.as_i64()).unwrap_or(0);
            let verb = if approved { "approved" } else { "rejected" };
            println!("Decision #{id} {verb} (job #{job_id}).");
        }
        DecisionsCmd::Review { .. } => {
            let body = fetch_decisions(&client, &base, &tok).await?;
            let list = body
                .get("decisions")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            if list.is_empty() {
                print!("No pending decisions.\n");
                return Ok(());
            }
            let stdin = io::stdin();
            let mut reader = stdin.lock();
            for (idx, d) in list.iter().enumerate() {
                if idx > 0 {
                    println!();
                }
                let id = d.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
                print!("{}", format_single_decision(d, now_ms()));
                print!("Action for decision #{id} [a=approve / r=reject / s=skip / q=quit]: ");
                io::stdout().flush().map_err(|e| format!("flush stdout: {e}"))?;
                let mut line = String::new();
                let n = reader
                    .read_line(&mut line)
                    .map_err(|e| format!("read stdin: {e}"))?;
                if n == 0 {
                    break;
                }
                match line.trim().to_ascii_lowercase().as_str() {
                    "a" | "approve" | "y" | "yes" => {
                        let res = post_decision(&client, &base, &tok, id, true, "approved via cli")
                            .await?;
                        let job_id = res.get("jobId").and_then(|v| v.as_i64()).unwrap_or(0);
                        println!("Decision #{id} approved (job #{job_id}).");
                    }
                    "r" | "reject" | "n" | "no" => {
                        let res = post_decision(&client, &base, &tok, id, false, "rejected via cli")
                            .await?;
                        let job_id = res.get("jobId").and_then(|v| v.as_i64()).unwrap_or(0);
                        println!("Decision #{id} rejected (job #{job_id}).");
                    }
                    "q" | "quit" => {
                        println!("Stopped review.");
                        break;
                    }
                    _ => {
                        println!("Skipped decision #{id}.");
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn formats_fleet_status_with_sync_drift_and_automations() {
        let now = 1_700_000_060_000i64;
        let health = json!({
            "nodeId": "pb62",
            "brainRev": "abcdef1234567890",
            "haWsConnected": true,
            "activeVoiceSessions": 1,
            "memoriesCount": 14,
            "autoRulesCount": 3,
            "gatesCount": 2,
            "pendingDecisions": 1,
            "lastAutomationRuns": [
                { "ruleId": "sunset-lamp", "reason": "sun.sun sunset", "ok": true, "tsMs": now - 12_000 }
            ]
        });
        let nodes = json!({
            "peers": [
                {
                    "nodeId": "pi-tv",
                    "brainRev": "abcdef1234567890",
                    "lastSeenMs": now - 2_000,
                    "features": ["display", "media"]
                },
                {
                    "nodeId": "echo-dot",
                    "brainRev": "9999888877776666",
                    "lastSeenMs": now - 120_000,
                    "via": "http://pb62:9123",
                    "features": ["speaker", "led"]
                }
            ]
        });
        let rendered = format_fleet_status(&health, &nodes, "http://pb62:9123", now);
        assert!(rendered.contains("Mayphus Node: pb62 (http://pb62:9123)"));
        assert!(rendered.contains("brain: abcdef12"));
        assert!(rendered.contains("ha_ws: connected"));
        assert!(rendered.contains("pending_decisions: 1"));
        assert!(rendered.contains("run 'mayphus decisions' to review pending approvals"));
        assert!(rendered.contains("sync"));
        assert!(rendered.contains("drift(99998888)"));
        assert!(rendered.contains("just now"));
        assert!(rendered.contains("2m ago"));
        assert!(rendered.contains("via http://pb62:9123"));
        assert!(rendered.contains("[ok] sunset-lamp"));

        let mut no_pending = health.clone();
        no_pending["pendingDecisions"] = json!(0);
        let rendered_zero = format_fleet_status(&no_pending, &nodes, "http://pb62:9123", now);
        assert!(!rendered_zero.contains("run 'mayphus decisions'"));

        let mut profiled = health.clone();
        profiled["profile"] = json!("niece");
        let rendered_profiled = format_fleet_status(&profiled, &nodes, "http://pb62:9123", now);
        assert!(rendered_profiled.contains("brain: abcdef12   profile: niece"));

        let mut default_profile = health.clone();
        default_profile["profile"] = json!("default");
        let rendered_default =
            format_fleet_status(&default_profile, &nodes, "http://pb62:9123", now);
        assert!(!rendered_default.contains("profile:"));

        let empty = format_fleet_status(&health, &json!({ "peers": [] }), "http://pb62:9123", now);
        assert!(empty.contains("Peers: (none connected)"));
    }

    #[test]
    fn parses_env_file_and_status_args() {
        let env = parse_env_file(
            "# comment\nexport MAYPHUS_ADMIN_TOKEN=\"mnd_secret\"\nMAYPHUS_LISTEN='0.0.0.0:9200'\n\nINVALID\n",
        );
        assert_eq!(env.get("MAYPHUS_ADMIN_TOKEN").map(String::as_str), Some("mnd_secret"));
        assert_eq!(env.get("MAYPHUS_LISTEN").map(String::as_str), Some("0.0.0.0:9200"));
        assert_eq!(resolve_status_url(None, &env), "http://127.0.0.1:9200");
        assert_eq!(
            resolve_status_url(Some("http://pb62:9123/"), &env),
            "http://pb62:9123"
        );

        let args = vec!["--json".to_string(), "http://pb62:9123".to_string()];
        assert_eq!(
            parse_status_args(&args).unwrap(),
            (Some("http://pb62:9123".to_string()), true)
        );
        assert!(parse_status_args(&["--bogus".to_string()]).is_err());
        assert!(parse_status_args(&["a".to_string(), "b".to_string()]).is_err());
    }

    #[test]
    fn formats_nodes_list_including_self_and_sorted_peers() {
        let now = 1_700_000_060_000i64;
        let nodes = json!({
            "self": {
                "nodeId": "pb62",
                "brainRev": "abcdef1234567890",
                "features": ["voice", "mesh"]
            },
            "peers": [
                {
                    "nodeId": "pi-tv",
                    "brainRev": "abcdef1234567890",
                    "lastSeenMs": now - 5_000,
                    "features": ["display", "media"]
                },
                {
                    "nodeId": "echo-dot",
                    "brainRev": "1111222233334444",
                    "lastSeenMs": now - 10_000,
                    "via": "http://pb62:9123",
                    "features": ["speaker", "led"]
                }
            ]
        });
        let rendered = format_nodes_list(&nodes, now);
        assert!(rendered.contains("pb62"));
        assert!(rendered.contains("self"));
        assert!(rendered.contains("local"));
        assert!(rendered.contains("abcdef12"));
        assert!(rendered.contains("echo-dot"));
        assert!(rendered.contains("pi-tv"));
        assert!(rendered.find("echo-dot").unwrap() < rendered.find("pi-tv").unwrap());
    }

    #[test]
    fn parses_decisions_cli_args_and_formats_proposals() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();

        assert_eq!(
            parse_decisions_args(&s(&[])).unwrap(),
            DecisionsCmd::List {
                url: None,
                json_mode: false,
            }
        );
        assert_eq!(
            parse_decisions_args(&s(&["--json", "http://pb62:9123"])).unwrap(),
            DecisionsCmd::List {
                url: Some("http://pb62:9123".into()),
                json_mode: true,
            }
        );
        assert_eq!(
            parse_decisions_args(&s(&["list", "--url", "http://pb62:9123", "--json"])).unwrap(),
            DecisionsCmd::List {
                url: Some("http://pb62:9123".into()),
                json_mode: true,
            }
        );
        assert_eq!(
            parse_decisions_args(&s(&["review", "http://pb62:9123"])).unwrap(),
            DecisionsCmd::Review {
                url: Some("http://pb62:9123".into()),
            }
        );
        assert_eq!(
            parse_decisions_args(&s(&["approve", "7", "looks", "good", "--url", "http://pb62:9123"])).unwrap(),
            DecisionsCmd::Resolve {
                id: 7,
                approved: true,
                answer: "looks good".into(),
                url: Some("http://pb62:9123".into()),
            }
        );
        assert_eq!(
            parse_decisions_args(&s(&["reject", "8", "--url=http://pb62:9123"])).unwrap(),
            DecisionsCmd::Resolve {
                id: 8,
                approved: false,
                answer: "rejected via cli".into(),
                url: Some("http://pb62:9123".into()),
            }
        );
        assert!(parse_decisions_args(&s(&["approve", "not-a-number"])).is_err());
        assert!(parse_decisions_args(&s(&["approve"])).is_err());
        assert!(parse_decisions_args(&s(&["--bogus"])).is_err());
        assert!(parse_decisions_args(&s(&["review", "--bogus"])).is_err());

        let now = 1_700_000_060_000i64;
        assert_eq!(format_decisions_list(&[], now), "No pending decisions.\n");
        let list = vec![json!({
            "id": 7,
            "jobId": 42,
            "question": "Approve mayphus.scm evolution #7 (require_decision)?\n(rule desk-lamp\n  (at sunset))",
            "createdAtMs": now - 120_000
        })];
        let out = format_decisions_list(&list, now);
        assert!(out.contains("Decision #7  (job #42, 2m ago)"));
        assert!(out.contains("  Approve mayphus.scm evolution #7 (require_decision)?"));
        assert!(out.contains("  (rule desk-lamp"));
        assert!(out.contains("    (at sunset))"));
        assert!(out.contains("mayphus decisions review"));
    }
}
