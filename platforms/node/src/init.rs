use mayphus_core::scm::DEFAULT_MAYPHUS_SCM;
use serde_json::json;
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

fn set_mode_600(path: &PathBuf) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    let _ = path;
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
    let role_raw = prompt("Role (standalone | home)", "standalone").to_lowercase();
    let role = if role_raw == "home" {
        "home"
    } else {
        "standalone"
    };
    let listen = prompt("Listen address", "127.0.0.1:9123");
    let gemini_key = prompt("Gemini API key (optional)", "");
    let (ha_url, ha_token, tv_url, leader) = if role == "home" {
        (
            prompt("Home Assistant URL (optional)", ""),
            prompt("Home Assistant Token (optional)", ""),
            prompt("Pi TV URL (optional)", ""),
            "1",
        )
    } else {
        (String::new(), String::new(), String::new(), "0")
    };

    let admin_token = generate_token();
    let mut env_lines = vec![
        format!("MAYPHUS_NODE_ID={node_id}"),
        format!("MAYPHUS_LISTEN={listen}"),
        format!("MAYPHUS_ROLE={role}"),
        format!("MAYPHUS_ADMIN_TOKEN={admin_token}"),
        format!("MAYPHUS_AUTOMATION_LEADER={leader}"),
        "MAYPHUS_VOICE_DEV_TOOLS=0".to_string(),
    ];
    if !ha_url.is_empty() {
        env_lines.push(format!("MAYPHUS_HA_URL={ha_url}"));
    }
    if !ha_token.is_empty() {
        env_lines.push(format!("MAYPHUS_HA_TOKEN={ha_token}"));
    }
    if !tv_url.is_empty() {
        env_lines.push(format!("MAYPHUS_TV_URL={tv_url}"));
    }
    let env_path = data_dir.join("node.env");
    fs::write(&env_path, env_lines.join("\n") + "\n")
        .map_err(|e| format!("write node.env: {e}"))?;
    set_mode_600(&env_path);

    if !gemini_key.is_empty() {
        let auth_path = data_dir.join("auth.json");
        let auth = json!({
            "google": { "key": gemini_key }
        });
        fs::write(&auth_path, serde_json::to_string_pretty(&auth).unwrap_or_default())
            .map_err(|e| format!("write auth.json: {e}"))?;
        set_mode_600(&auth_path);
    }

    let scm_path = data_dir.join("mayphus.scm");
    if !scm_path.exists() {
        fs::write(&scm_path, DEFAULT_MAYPHUS_SCM)
            .map_err(|e| format!("write mayphus.scm: {e}"))?;
    }

    println!("\nWrote:");
    println!("  {} (chmod 600)", env_path.display());
    if !gemini_key.is_empty() {
        println!("  {} (chmod 600)", data_dir.join("auth.json").display());
    }
    println!("  {}", scm_path.display());
    println!("\nStart with: set -a && . {} && set +a && mayphus-node", env_path.display());
    Ok(())
}
