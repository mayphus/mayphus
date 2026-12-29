use crate::cli::{extract_url_flags, CliClient};
use serde_json::{json, Value};

const PERSONA_USAGE: &str = "\
Usage:
  mayphus persona [list] [--json] [--url URL] [URL]
  mayphus persona set <ROLE> [--param key=val]... [--json] [--url URL]
  mayphus persona tune --param key=val... [--json] [--url URL]
  mayphus persona reset [--json] [--url URL]";

pub(crate) fn format_persona_list(body: &Value) -> String {
    let active_id = body
        .pointer("/active/id")
        .and_then(Value::as_str)
        .unwrap_or("default");
    let active_name = body
        .pointer("/active/name")
        .and_then(Value::as_str)
        .unwrap_or("Mayphus");
    let active_voice = body
        .pointer("/active/voice")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut out = format!("Active: {active_id} ({active_name}, voice={active_voice})\n");
    if let Some(pobj) = body.pointer("/active/params").and_then(Value::as_object) {
        if !pobj.is_empty() {
            let pairs: Vec<String> = pobj
                .iter()
                .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or("")))
                .collect();
            out.push_str(&format!("Params: {}\n", pairs.join(", ")));
        }
    }
    if let Some(list) = body.get("personas").and_then(Value::as_array) {
        out.push('\n');
        for p in list {
            let id = p.get("id").and_then(Value::as_str).unwrap_or("");
            let name = p.get("name").and_then(Value::as_str).unwrap_or("");
            let voice = p.get("voice").and_then(Value::as_str).unwrap_or("");
            let accent = p.get("accent").and_then(Value::as_str).unwrap_or("");
            let mark = if id == active_id { "*" } else { " " };
            out.push_str(&format!(
                "{mark} {id:<10} {name:<14} voice={voice:<8} accent={accent}\n"
            ));
        }
    }
    out
}

pub(crate) fn format_persona_switch(body: &Value) -> String {
    let id = body
        .pointer("/active/id")
        .and_then(Value::as_str)
        .unwrap_or("default");
    let name = body
        .pointer("/active/name")
        .and_then(Value::as_str)
        .unwrap_or("");
    let voice = body
        .pointer("/active/voice")
        .and_then(Value::as_str)
        .unwrap_or("");
    let changed = body.get("changed").and_then(Value::as_bool).unwrap_or(false);
    format!(
        "{}: {id} ({name}, voice={voice})\n",
        if changed {
            "Switched persona"
        } else {
            "Persona unchanged"
        }
    )
}

pub async fn run_persona_cli(args: &[String]) -> Result<(), String> {
    let (rest, mut url) = extract_url_flags(args, PERSONA_USAGE)?;
    let first = rest.first().map(String::as_str).unwrap_or("list");
    if matches!(first, "--help" | "-h") {
        println!("{PERSONA_USAGE}");
        return Ok(());
    }

    let mut json_mode = false;
    let mut params = serde_json::Map::new();
    let mut role: Option<String> = None;
    let mut reset = false;
    let is_get = matches!(first, "list" | "get" | "status")
        || first.starts_with('-')
        || first.starts_with("http");

    if is_get {
        let start = if matches!(first, "list" | "get" | "status") {
            1
        } else {
            0
        };
        for arg in &rest[start..] {
            if arg == "--json" {
                json_mode = true;
            } else if arg.starts_with('-') {
                return Err(format!("unknown flag: {arg}\n{PERSONA_USAGE}"));
            } else if url.is_none() {
                url = Some(arg.clone());
            } else {
                return Err(format!("unexpected argument: {arg}\n{PERSONA_USAGE}"));
            }
        }
        let client = CliClient::resolve(url.as_deref(), 15)?;
        let body = client.get_json("/api/persona").await?;
        if json_mode {
            println!("{}", serde_json::to_string_pretty(&body).unwrap_or_default());
            return Ok(());
        }
        print!("{}", format_persona_list(&body));
        return Ok(());
    }

    let mut i = 1;
    match first {
        "set" | "switch" | "tune" => {}
        "reset" => {
            role = Some("default".into());
            reset = true;
        }
        other => {
            return Err(format!("unknown persona subcommand '{other}'\n{PERSONA_USAGE}"));
        }
    }
    while i < rest.len() {
        match rest[i].as_str() {
            "--json" => {
                json_mode = true;
                i += 1;
            }
            "--reset" => {
                reset = true;
                i += 1;
            }
            "--param" => {
                let kv = rest
                    .get(i + 1)
                    .ok_or_else(|| format!("missing key=val for --param\n{PERSONA_USAGE}"))?;
                let (k, v) = kv
                    .split_once('=')
                    .ok_or_else(|| format!("--param expects key=val, got '{kv}'"))?;
                params.insert(k.trim().to_string(), json!(v.trim()));
                i += 2;
            }
            arg if arg.starts_with('-') => {
                return Err(format!("unknown flag: {arg}\n{PERSONA_USAGE}"));
            }
            arg => {
                if first != "tune" && role.is_none() {
                    role = Some(arg.to_string());
                } else {
                    return Err(format!("unexpected argument: {arg}\n{PERSONA_USAGE}"));
                }
                i += 1;
            }
        }
    }
    if matches!(first, "set" | "switch") && role.is_none() {
        return Err(format!("set requires a role id or alias\n{PERSONA_USAGE}"));
    }
    if first == "tune" && params.is_empty() && !reset {
        return Err(format!(
            "tune requires at least one --param key=val\n{PERSONA_USAGE}"
        ));
    }
    let mut payload = serde_json::Map::new();
    if let Some(r) = role {
        payload.insert("role".into(), json!(r));
    }
    if !params.is_empty() {
        payload.insert("params".into(), Value::Object(params));
    }
    if reset {
        payload.insert("reset".into(), json!(true));
    }
    let client = CliClient::resolve(url.as_deref(), 15)?;
    let body = client
        .post_json("/api/persona", Some(&Value::Object(payload)))
        .await?;
    if json_mode {
        println!("{}", serde_json::to_string_pretty(&body).unwrap_or_default());
        return Ok(());
    }
    print!("{}", format_persona_switch(&body));
    Ok(())
}
