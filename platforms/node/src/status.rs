use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn default_data_dir() -> PathBuf {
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

fn load_node_env_fallbacks(data_dir: &Path) -> HashMap<String, String> {
    let path = data_dir.join("node.env");
    std::fs::read_to_string(path)
        .map(|s| parse_env_file(&s))
        .unwrap_or_default()
}

fn env_or_fallback(key: &str, file_env: &HashMap<String, String>) -> Option<String> {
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

fn resolve_status_url(arg_url: Option<&str>, file_env: &HashMap<String, String>) -> String {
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

fn short_rev(rev: &str) -> &str {
    if rev.len() > 8 {
        &rev[..8]
    } else {
        rev
    }
}

fn format_age(ts_ms: Option<i64>, now_ms: i64) -> String {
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

    out.push_str(&format!("Mayphus Node: {node_id} ({base_url})\n"));
    out.push_str(&format!(
        "  brain: {}   ha_ws: {ha_label}   voice_active: {voice_active}\n",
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
        assert!(rendered.contains("sync"));
        assert!(rendered.contains("drift(99998888)"));
        assert!(rendered.contains("just now"));
        assert!(rendered.contains("2m ago"));
        assert!(rendered.contains("via http://pb62:9123"));
        assert!(rendered.contains("[ok] sunset-lamp"));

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
}
