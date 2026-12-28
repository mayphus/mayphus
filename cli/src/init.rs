use mayphus::config::{set_mode_600, DEFAULT_LLM_BASE_URL, DEFAULT_LLM_MODEL};
use serde_json::{json, Map, Value};
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn prompt(label: &str, default: &str) -> String {
    if default.is_empty() {
        print!("{label}: ");
    } else {
        print!("{label} [{default}]: ");
    }
    let _ = io::stdout().flush();
    let mut line = String::new();
    let _ = io::stdin().read_line(&mut line);
    let trimmed = line.trim();
    if trimmed.is_empty() {
        default.to_string()
    } else {
        trimmed.to_string()
    }
}

fn generate_token() -> String {
    let mut buf = [0u8; 24];
    if let Ok(mut f) = fs::File::open("/dev/urandom") {
        use std::io::Read;
        let _ = f.read_exact(&mut buf);
    } else {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        for (i, b) in buf.iter_mut().enumerate() {
            *b = ((nanos >> ((i % 16) * 4)) ^ (i as u128 * 37)) as u8;
        }
    }
    let mut hex = String::with_capacity(buf.len() * 2 + 4);
    hex.push_str("mnd_");
    for b in buf {
        use std::fmt::Write;
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

fn display_url_for_listen(listen: &str, token: &str) -> String {
    let addr = listen.trim();
    let display_host_port = if let Some(port) = addr.strip_prefix("0.0.0.0:") {
        format!("127.0.0.1:{port}")
    } else if let Some(port) = addr.strip_prefix("[::]:") {
        format!("127.0.0.1:{port}")
    } else {
        addr.to_string()
    };
    format!("http://{display_host_port}/display?token={token}")
}

pub fn run_init_wizard() -> Result<(), String> {
    let data_dir = std::env::var("MAYPHUS_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
            PathBuf::from(home).join(".mayphus")
        });
    fs::create_dir_all(&data_dir).map_err(|e| format!("create {}: {e}", data_dir.display()))?;

    println!("Mayphus Node Setup ({})", data_dir.display());
    println!("Press Enter to accept defaults.\n");

    let node_id = prompt("Node name", "mayphus-node");
    let listen = prompt("Listen address", "127.0.0.1:9123");
    let peers = prompt("Peer hub URLs, comma-separated (optional)", "");
    let llm_base_url = prompt(
        "Text LLM base URL (OpenAI-compatible / Ollama)",
        DEFAULT_LLM_BASE_URL,
    );
    let llm_model = prompt("Text LLM model", DEFAULT_LLM_MODEL);
    let llm_key = prompt("Text LLM API key (optional; use 'ollama' for local Ollama)", "");
    let gemini_key = prompt(
        "Gemini API key (optional, for realtime voice / visual director)",
        "",
    );
    let leader_raw = prompt("Automation leader (0 | 1)", "0");
    let leader = if leader_raw == "1" { "1" } else { "0" };

    let admin_token = generate_token();
    let mut env_lines = vec![
        format!("MAYPHUS_NODE_ID={node_id}"),
        format!("MAYPHUS_LISTEN={listen}"),
        format!("MAYPHUS_ADMIN_TOKEN={admin_token}"),
        format!("MAYPHUS_LLM_BASE_URL={llm_base_url}"),
        format!("MAYPHUS_LLM_MODEL={llm_model}"),
        format!("MAYPHUS_AUTOMATION_LEADER={leader}"),
        "MAYPHUS_VOICE_DEV_TOOLS=0".to_string(),
    ];
    if !peers.is_empty() {
        env_lines.push(format!("MAYPHUS_PEERS={peers}"));
    }
    let env_path = data_dir.join("node.env");
    fs::write(&env_path, env_lines.join("\n") + "\n")
        .map_err(|e| format!("write node.env: {e}"))?;
    set_mode_600(&env_path);

    let mut auth_map = Map::new();
    if !llm_key.is_empty() {
        auth_map.insert("llm".to_string(), json!({ "key": llm_key }));
    }
    if !gemini_key.is_empty() {
        auth_map.insert("google".to_string(), json!({ "key": gemini_key }));
    }
    let wrote_auth = !auth_map.is_empty();
    if wrote_auth {
        let auth_path = data_dir.join("auth.json");
        let auth = Value::Object(auth_map);
        fs::write(&auth_path, serde_json::to_string_pretty(&auth).unwrap_or_default())
            .map_err(|e| format!("write auth.json: {e}"))?;
        set_mode_600(&auth_path);
    }

    let display_url = display_url_for_listen(&listen, &admin_token);
    println!("\nWrote:");
    println!("  {} (chmod 600)", env_path.display());
    if wrote_auth {
        println!("  {} (chmod 600)", data_dir.join("auth.json").display());
    }
    println!("\nStart with:");
    println!("  set -a && . {} && set +a && mayphus", env_path.display());
    println!("\nOpen canvas:");
    println!("  {display_url}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_tokenized_display_url() {
        assert_eq!(
            display_url_for_listen("127.0.0.1:9123", "mnd_abc"),
            "http://127.0.0.1:9123/display?token=mnd_abc"
        );
        assert_eq!(
            display_url_for_listen("0.0.0.0:9123", "mnd_abc"),
            "http://127.0.0.1:9123/display?token=mnd_abc"
        );
        assert_eq!(
            display_url_for_listen("[::]:9123", "mnd_abc"),
            "http://127.0.0.1:9123/display?token=mnd_abc"
        );
    }
}
