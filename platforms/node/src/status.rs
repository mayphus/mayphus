use serde_json::Value;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn resolve_status_url(arg_url: Option<&str>) -> String {
    if let Some(u) = arg_url.map(str::trim).filter(|s| !s.is_empty()) {
        return u.trim_end_matches('/').to_string();
    }
    if let Ok(u) = std::env::var("MAYPHUS_STATUS_URL") {
        let t = u.trim();
        if !t.is_empty() {
            return t.trim_end_matches('/').to_string();
        }
    }
    if let Ok(peers) = std::env::var("MAYPHUS_PEERS") {
        if let Some(first) = peers.split(',').map(str::trim).find(|s| !s.is_empty()) {
            return first.trim_end_matches('/').to_string();
        }
    }
    let listen = std::env::var("MAYPHUS_LISTEN").unwrap_or_else(|_| "127.0.0.1:9123".into());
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

pub async fn run_status_cli(arg_url: Option<&str>) -> Result<(), String> {
    let base = resolve_status_url(arg_url);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let tok = std::env::var("MAYPHUS_ADMIN_TOKEN")
        .unwrap_or_default()
        .trim()
        .to_string();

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

    print!("{}", format_fleet_status(&health, &nodes, &base, now_ms()));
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
}
