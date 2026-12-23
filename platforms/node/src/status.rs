use crate::cli::{
    default_data_dir, env_or_fallback, format_age, load_node_env_fallbacks, now_ms,
    parse_url_json_args, resolve_status_url, short_rev, CliClient,
};
use serde_json::{json, Value};
use std::time::Duration;

fn parse_status_args(args: &[String]) -> Result<(Option<String>, bool), String> {
    parse_url_json_args(args, "mayphus status [--json] [URL]")
}

pub fn format_fleet_status(health: &Value, nodes: &Value, base_url: &str, now_ms: i64) -> String {
    let mut out = String::new();
    let node_id = health
        .get("nodeId")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown");
    let hub_rev = health
        .get("profileRev")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let voice_active = health
        .get("activeVoiceSessions")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let memories = health
        .get("memoriesCount")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let mcp_tools = health
        .get("mcpTools")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);

    let profile_name = health
        .get("profile")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("default");
    out.push_str(&format!("Mayphus Node: {node_id} ({base_url})\n"));
    out.push_str(&format!(
        "  profile: {profile_name} ({})   voice_active: {voice_active}\n",
        if hub_rev.is_empty() { "-" } else { short_rev(hub_rev) }
    ));
    out.push_str(&format!(
        "  memories: {memories}   mcp_tools: {mcp_tools}\n"
    ));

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
            "NODE", "PROFILE", "SEEN", "ROUTE", "FEATURES"
        ));
        for p in peers {
            let pid = p.get("nodeId").and_then(|v| v.as_str()).unwrap_or("?");
            let prev = p.get("profileRev").and_then(|v| v.as_str()).unwrap_or("");
            let sync_badge = if prev.is_empty() {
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
                "{pid:<18} {sync_badge:<16} {seen:<10} {route:<24} {features}\n"
            ));
        }
    }

    out
}

pub fn format_nodes_list(nodes: &Value, now_ms: i64) -> String {
    let mut out = String::new();
    let self_node = nodes.get("self");
    let hub_rev = self_node
        .and_then(|s| s.get("profileRev"))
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
        "NODE", "PROFILE", "SEEN", "ROUTE", "FEATURES"
    ));

    if let Some(s) = self_node {
        let nid = s.get("nodeId").and_then(|v| v.as_str()).unwrap_or("?");
        let rev = if hub_rev.is_empty() {
            "-".to_string()
        } else {
            short_rev(hub_rev).to_string()
        };
        out.push_str(&format!(
            "{nid:<18} {rev:<16} {:<10} {:<24} {}\n",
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
        let prev = p.get("profileRev").and_then(|v| v.as_str()).unwrap_or("");
        let sync_badge = if prev.is_empty() {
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
            "{pid:<18} {sync_badge:<16} {seen:<10} {route:<24} {}\n",
            features_str(&p)
        ));
    }

    out
}

pub async fn run_nodes_cli(args: &[String]) -> Result<(), String> {
    let (arg_url, json_mode) = parse_url_json_args(args, "mayphus nodes [--json] [URL]")?;
    let cli = CliClient::resolve(arg_url.as_deref(), 5)?;
    let nodes = cli.get_json("/api/nodes").await?;

    if json_mode {
        println!("{}", serde_json::to_string_pretty(&nodes).unwrap_or_default());
    } else {
        print!("{}", format_nodes_list(&nodes, now_ms()));
    }
    Ok(())
}

pub async fn run_status_cli(args: &[String]) -> Result<(), String> {
    let (arg_url, json_mode) = parse_status_args(args)?;
    let cli = CliClient::resolve(arg_url.as_deref(), 5)?;
    let health = cli.get_json("/health").await?;
    let nodes = cli.get_json("/api/nodes").await.unwrap_or(Value::Null);

    if json_mode {
        let payload = json!({
            "url": cli.base_url,
            "health": health,
            "nodes": nodes,
        });
        println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
    } else {
        print!("{}", format_fleet_status(&health, &nodes, &cli.base_url, now_ms()));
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

    let profile_path = mayphus_core::profile::profile_path(&data_dir);
    let profile = mayphus_core::profile::load_profile(&data_dir);
    if profile_path.exists() {
        match std::fs::read_to_string(&profile_path)
            .ok()
            .and_then(|s| serde_json::from_str::<mayphus_core::profile::ProfilePatch>(&s).ok())
        {
            Some(_) => println!(
                "  [ok] profile: {} (rev {})",
                profile_path.display(),
                short_rev(&profile.rev())
            ),
            None => {
                failed = true;
                println!("  [fail] profile: invalid JSON at {}", profile_path.display());
            }
        }
    } else {
        println!(
            "  [ok] profile: built-in '{}' defaults (rev {})",
            mayphus_core::profile::BUILD_PROFILE,
            short_rev(&profile.rev())
        );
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
                let hrev = h.get("profileRev").and_then(|v| v.as_str()).unwrap_or("");
                println!(
                    "  [ok] daemon: {base} (node={nid}, profile={})",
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn formats_fleet_status_with_sync_and_drift() {
        let now = 1_700_000_060_000i64;
        let health = json!({
            "nodeId": "pb62",
            "profile": "default",
            "profileRev": "abcdef1234567890",
            "activeVoiceSessions": 1,
            "memoriesCount": 14,
            "mcpTools": 14
        });
        let nodes = json!({
            "peers": [
                {
                    "nodeId": "pi-tv",
                    "profileRev": "abcdef1234567890",
                    "lastSeenMs": now - 2_000,
                    "features": ["display", "media"]
                },
                {
                    "nodeId": "echo-dot",
                    "profileRev": "9999888877776666",
                    "lastSeenMs": now - 120_000,
                    "via": "http://pb62:9123",
                    "features": ["speaker", "led"]
                }
            ]
        });
        let rendered = format_fleet_status(&health, &nodes, "http://pb62:9123", now);
        assert!(rendered.contains("Mayphus Node: pb62 (http://pb62:9123)"));
        assert!(rendered.contains("profile: default (abcdef12)"));
        assert!(rendered.contains("memories: 14   mcp_tools: 14"));
        assert!(rendered.contains("sync"));
        assert!(rendered.contains("drift(99998888)"));
        assert!(rendered.contains("via http://pb62:9123"));
    }

    #[test]
    fn parses_env_file_and_status_args() {
        let env = crate::cli::parse_env_file(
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
                "profileRev": "abcdef1234567890",
                "features": ["voice", "mesh"]
            },
            "peers": [
                {
                    "nodeId": "pi-tv",
                    "profileRev": "abcdef1234567890",
                    "lastSeenMs": now - 5_000,
                    "features": ["display", "media"]
                },
                {
                    "nodeId": "echo-dot",
                    "profileRev": "1111222233334444",
                    "lastSeenMs": now - 10_000,
                    "via": "http://pb62:9123",
                    "features": ["speaker", "led"]
                }
            ]
        });
        let rendered = format_nodes_list(&nodes, now);
        assert!(rendered.contains("pb62"));
        assert!(rendered.contains("abcdef12"));
        assert!(rendered.find("echo-dot").unwrap() < rendered.find("pi-tv").unwrap());
    }
}
