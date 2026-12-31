//! Minimalist interactive REPL for `mayphus`.
//!
//! When invoked from a TTY with no subcommand, `mayphus` connects to a live node,
//! boots an embedded local node if API keys are present, or runs a 2-step setup.

use crate::cli::{
    default_data_dir, env_or_fallback, extract_url_flags, load_node_env_fallbacks, now_ms,
    CliClient,
};
use mayphus::client::NodeClient;
use mayphus::config::{
    set_mode_600, tz_offset_secs, NodeConfig, DEFAULT_LLM_BASE_URL, DEFAULT_LLM_MODEL,
};
use mayphus::EmbeddedNode;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::time::{Duration, Instant};

const REPL_USAGE: &str = "\
Usage:
  mayphus [--url URL]
  mayphus chat [--url URL]";

struct Style {
    color: bool,
}

impl Style {
    fn detect() -> Self {
        let no_color = std::env::var_os("NO_COLOR").is_some();
        Self {
            color: io::stdout().is_terminal() && !no_color,
        }
    }

    fn dim(&self, s: &str) -> String {
        if self.color {
            format!("\x1b[2m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }

    fn bold(&self, s: &str) -> String {
        if self.color {
            format!("\x1b[1m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }

    fn red(&self, s: &str) -> String {
        if self.color {
            format!("\x1b[31m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }

    fn prompt(&self) -> &'static str {
        if self.color {
            "\x1b[1m›\x1b[0m "
        } else {
            "> "
        }
    }
}

const SLASH_COMMANDS: &[&str] = &[
    "help", "status", "nodes", "memory", "timers", "persona", "standby", "sense", "call", "reset",
    "setup", "exit", "quit",
];

#[cfg(any(feature = "readline", test))]
const SLASH_WITH_ARGS: &[&str] = &["memory", "timers", "persona", "standby", "sense", "call"];

pub(crate) fn resolve_slash_command(raw: &str) -> Result<&'static str, String> {
    let low = raw.trim().to_ascii_lowercase();
    match low.as_str() {
        "h" | "?" => return Ok("help"),
        "q" => return Ok("quit"),
        _ => {}
    }
    if let Some(&exact) = SLASH_COMMANDS.iter().find(|&&c| c == low) {
        return Ok(exact);
    }
    let matches: Vec<&'static str> = SLASH_COMMANDS
        .iter()
        .copied()
        .filter(|c| c.starts_with(low.as_str()))
        .collect();
    match matches.len() {
        1 => Ok(matches[0]),
        0 => Err(format!("unknown command '/{raw}' (type /help)")),
        _ => {
            let list = matches
                .iter()
                .map(|m| format!("/{m}"))
                .collect::<Vec<_>>()
                .join(", ");
            Err(format!("ambiguous command '/{raw}' (matches: {list})"))
        }
    }
}

#[cfg(any(feature = "readline", test))]
fn persona_completion_ids() -> Vec<String> {
    mayphus::persona::builtin_personas()
        .into_iter()
        .map(|p| p.id)
        .collect()
}

/// Pure slash-command completion returning `(replace_start_byte, Vec<(display, replacement)>)`.
#[cfg(any(feature = "readline", test))]
pub(crate) fn complete_slash_input(line: &str) -> Option<(usize, Vec<(String, String)>)> {
    let trimmed_start = line.len() - line.trim_start().len();
    let body = line.get(trimmed_start..)?.strip_prefix('/')?;
    let slash_pos = trimmed_start;

    // First token: `/<cmd>`
    if !body.contains(char::is_whitespace) {
        let prefix = body.to_ascii_lowercase();
        let mut items = Vec::new();
        for &cmd in SLASH_COMMANDS {
            if cmd == "quit" && !prefix.starts_with('q') {
                continue;
            }
            if cmd.starts_with(prefix.as_str()) {
                let display = format!("/{cmd}");
                let replacement = if SLASH_WITH_ARGS.contains(&cmd) {
                    format!("/{cmd} ")
                } else {
                    display.clone()
                };
                items.push((display, replacement));
            }
        }
        return Some((slash_pos, items));
    }

    // Second / third token completion for commands with known subcommands/values.
    let (raw_cmd, rest) = body.split_once(char::is_whitespace)?;
    let cmd = resolve_slash_command(raw_cmd).ok()?;
    let arg = rest.trim_start();
    let arg_start = line.len() - arg.len();

    let (token_start, token_prefix, candidates): (usize, &str, Vec<String>) =
        if let Some((sub, tail)) = arg.split_once(char::is_whitespace) {
            // Third token (e.g. `/persona set <id>`)
            let tail_trimmed = tail.trim_start();
            if cmd == "persona"
                && matches!(sub, "set" | "switch")
                && !tail_trimmed.contains(char::is_whitespace)
            {
                (line.len() - tail_trimmed.len(), tail_trimmed, persona_completion_ids())
            } else {
                return None;
            }
        } else {
            let list: Vec<String> = match cmd {
                "memory" => ["list", "search", "add", "forget"].into_iter().map(String::from).collect(),
                "timers" => ["list", "set", "cancel"].into_iter().map(String::from).collect(),
                "standby" => ["clock", "atmosphere", "gallery", "next"].into_iter().map(String::from).collect(),
                "sense" => ["status", "judge", "reload"].into_iter().map(String::from).collect(),
                "persona" => {
                    let mut v: Vec<String> = ["list", "set", "reset"].into_iter().map(String::from).collect();
                    v.extend(persona_completion_ids());
                    v
                }
                _ => return None,
            };
            (arg_start, arg, list)
        };

    let low = token_prefix.to_ascii_lowercase();
    let items: Vec<(String, String)> = candidates
        .into_iter()
        .filter(|c| c.to_ascii_lowercase().starts_with(low.as_str()))
        .map(|c| {
            let repl = if matches!(c.as_str(), "search" | "add" | "forget" | "set" | "cancel") {
                format!("{c} ")
            } else {
                c.clone()
            };
            (c, repl)
        })
        .collect();
    Some((token_start, items))
}

#[cfg(feature = "readline")]
mod readline_support {
    use super::complete_slash_input;
    use rustyline::completion::{Completer, Pair};
    use rustyline::highlight::Highlighter;
    use rustyline::hint::{Hinter, HistoryHinter};
    use rustyline::validate::Validator;
    use rustyline::{Context, Helper};
    use std::borrow::Cow;

    pub(super) struct ReplHelper {
        history_hinter: HistoryHinter,
        color: bool,
    }

    impl ReplHelper {
        pub(super) fn new(color: bool) -> Self {
            Self {
                history_hinter: HistoryHinter::new(),
                color,
            }
        }
    }

    impl Completer for ReplHelper {
        type Candidate = Pair;

        fn complete(
            &self,
            line: &str,
            pos: usize,
            _ctx: &Context<'_>,
        ) -> rustyline::Result<(usize, Vec<Pair>)> {
            let slice = &line[..pos];
            let Some((start, items)) = complete_slash_input(slice) else {
                return Ok((pos, Vec::new()));
            };
            let pairs = items
                .into_iter()
                .map(|(display, replacement)| Pair {
                    display,
                    replacement,
                })
                .collect();
            Ok((start, pairs))
        }
    }

    impl Hinter for ReplHelper {
        type Hint = String;

        fn hint(&self, line: &str, pos: usize, ctx: &Context<'_>) -> Option<String> {
            if pos < line.len() || line.trim().is_empty() {
                return None;
            }
            if line.trim_start().starts_with('/') {
                let (start, items) = complete_slash_input(line)?;
                let typed = &line[start..pos];
                if typed.is_empty() || typed == "/" {
                    return None;
                }
                let first = items.first()?;
                return first
                    .0
                    .strip_prefix(typed)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
            }
            self.history_hinter.hint(line, pos, ctx)
        }
    }

    impl Highlighter for ReplHelper {
        fn highlight_hint<'h>(&self, hint: &'h str) -> Cow<'h, str> {
            if self.color {
                Cow::Owned(format!("\x1b[2m{hint}\x1b[0m"))
            } else {
                Cow::Borrowed(hint)
            }
        }
    }

    impl Validator for ReplHelper {}
    impl Helper for ReplHelper {}
}

pub(crate) fn parse_repl_args(args: &[String]) -> Result<Option<String>, String> {
    let (rest, url) = extract_url_flags(args, REPL_USAGE)?;
    if let Some(arg) = rest.first() {
        return Err(format!("unexpected argument: {arg}\n{REPL_USAGE}"));
    }
    Ok(url)
}

pub(crate) fn parse_slash_command(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim();
    let body = trimmed.strip_prefix('/')?;
    if body.is_empty() {
        return Some(("help", ""));
    }
    match body.split_once(char::is_whitespace) {
        Some((cmd, rest)) => Some((cmd, rest.trim())),
        None => Some((body, "")),
    }
}

pub(crate) fn parse_call_args(rest: &str) -> Result<(Option<String>, String, Value), String> {
    let trimmed = rest.trim();
    if trimmed.is_empty() {
        return Err("Usage: /call [node:]<tool> [json]".into());
    }
    let (target_raw, json_raw) = match trimmed.split_once(char::is_whitespace) {
        Some((t, j)) => (t.trim(), j.trim()),
        None => (trimmed, ""),
    };
    let (node_id, tool) = match target_raw.split_once(':') {
        Some((n, t)) if !n.trim().is_empty() && !t.trim().is_empty() => {
            (Some(n.trim().to_string()), t.trim().to_string())
        }
        _ => (None, target_raw.to_string()),
    };
    let args = if json_raw.is_empty() {
        json!({})
    } else {
        let parsed: Value =
            serde_json::from_str(json_raw).map_err(|e| format!("invalid JSON args: {e}"))?;
        if !parsed.is_object() {
            return Err("tool args must be a JSON object".into());
        }
        parsed
    };
    Ok((node_id, tool, args))
}

pub(crate) fn format_header_line(health: &Value, embedded: bool) -> String {
    let node_id = if embedded {
        "local".to_string()
    } else {
        health
            .get("nodeId")
            .and_then(Value::as_str)
            .unwrap_or("node")
            .to_string()
    };
    let peers = health.get("peers").and_then(Value::as_u64).unwrap_or(0);
    let persona = health
        .get("persona")
        .and_then(Value::as_str)
        .unwrap_or("default");
    let mems = health
        .get("memoriesCount")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let mem_label = if mems == 1 {
        "1 memory".to_string()
    } else {
        format!("{mems} memories")
    };

    let mut parts = vec!["mayphus".to_string(), node_id];
    if !embedded || peers > 0 {
        let peer_label = if peers == 1 {
            "1 peer".to_string()
        } else {
            format!("{peers} peers")
        };
        parts.push(peer_label);
    }
    parts.push(persona.to_string());
    parts.push(mem_label);
    parts.join(" · ")
}

pub(crate) fn format_step_line(step: &Value) -> Option<String> {
    let tool = step
        .get("tool")
        .or_else(|| step.get("name"))
        .and_then(Value::as_str)?
        .trim();
    if tool.is_empty() {
        return None;
    }
    let ok = step.get("ok").and_then(Value::as_bool).unwrap_or(true);
    let action = step
        .get("action")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut line = format!("  ↳ {tool}");
    if let Some(a) = action {
        line.push_str(&format!(" ({a})"));
    }
    if !ok {
        line.push_str(" [failed]");
    }
    Some(line)
}

pub(crate) fn upsert_env_file(path: &Path, pairs: &[(&str, &str)]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let existing = fs::read_to_string(path).unwrap_or_default();
    let mut lines: Vec<String> = existing.lines().map(String::from).collect();
    for (key, val) in pairs {
        let prefix = format!("{key}=");
        let new_line = format!("{key}={val}");
        let mut replaced = false;
        for line in &mut lines {
            let trimmed = line.trim_start();
            let stripped = trimmed.strip_prefix("export ").unwrap_or(trimmed);
            if stripped.starts_with(&prefix) {
                *line = new_line.clone();
                replaced = true;
                break;
            }
        }
        if !replaced {
            lines.push(new_line);
        }
    }
    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    fs::write(path, out).map_err(|e| format!("write {}: {e}", path.display()))?;
    set_mode_600(path);
    Ok(())
}

fn read_auth_json(data_dir: &Path) -> Option<Value> {
    let raw = fs::read_to_string(data_dir.join("auth.json")).ok()?;
    serde_json::from_str(&raw).ok()
}

fn has_auth_key(auth: Option<&Value>, pointers: &[&str]) -> bool {
    let Some(v) = auth else { return false };
    pointers.iter().any(|ptr| {
        v.pointer(ptr)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
    })
}

pub(crate) fn has_local_api_key(data_dir: &Path, file_env: &HashMap<String, String>) -> bool {
    if env_or_fallback("GEMINI_API_KEY", file_env).is_some()
        || env_or_fallback("MAYPHUS_LLM_API_KEY", file_env).is_some()
        || env_or_fallback("DASHSCOPE_API_KEY", file_env).is_some()
    {
        return true;
    }
    let auth = read_auth_json(data_dir);
    has_auth_key(
        auth.as_ref(),
        &[
            "/google/key",
            "/gemini/key",
            "/llm/key",
            "/deepinfra/key",
            "/dashscope/key",
            "/qwen/key",
        ],
    )
}

pub(crate) fn apply_file_env_to_config(cfg: &mut NodeConfig, file_env: &HashMap<String, String>) {
    let env_unset = |k: &str| std::env::var(k).map(|v| v.trim().is_empty()).unwrap_or(true);
    if env_unset("MAYPHUS_NODE_ID") {
        if let Some(v) = file_env.get("MAYPHUS_NODE_ID").map(String::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            cfg.node_id = v.to_string();
        }
    }
    if env_unset("MAYPHUS_ADMIN_TOKEN") {
        if let Some(v) = file_env.get("MAYPHUS_ADMIN_TOKEN").map(String::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            cfg.admin_token = v.to_string();
        }
    }
    if env_unset("GEMINI_API_KEY") && cfg.gemini_api_key.trim().is_empty() {
        if let Some(v) = file_env.get("GEMINI_API_KEY").map(String::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            cfg.gemini_api_key = v.to_string();
        }
    }
    if env_unset("MAYPHUS_LLM_API_KEY") && cfg.llm_api_key.trim().is_empty() {
        if let Some(v) = file_env.get("MAYPHUS_LLM_API_KEY").map(String::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            cfg.llm_api_key = v.to_string();
        }
    }
    if env_unset("DASHSCOPE_API_KEY") && cfg.dashscope_api_key.trim().is_empty() {
        if let Some(v) = file_env.get("DASHSCOPE_API_KEY").map(String::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            cfg.dashscope_api_key = v.to_string();
        }
    }
    if env_unset("MAYPHUS_LLM_BASE_URL") {
        if let Some(v) = file_env.get("MAYPHUS_LLM_BASE_URL").map(String::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            cfg.llm_base_url = v.trim_end_matches('/').to_string();
        }
    }
    if env_unset("MAYPHUS_LLM_MODEL") {
        if let Some(v) = file_env.get("MAYPHUS_LLM_MODEL").map(String::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            cfg.llm_model = v.to_string();
        }
    }
    if env_unset("MAYPHUS_PEERS") {
        if let Some(v) = file_env.get("MAYPHUS_PEERS").map(String::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            cfg.peers = v
                .split(',')
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty())
                .collect();
        }
    }
}

fn merge_auth_key(data_dir: &Path, provider: &str, key: &str) -> Result<(), String> {
    fs::create_dir_all(data_dir).map_err(|e| format!("create {}: {e}", data_dir.display()))?;
    let auth_path = data_dir.join("auth.json");
    let mut obj = read_auth_json(data_dir)
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    obj.insert(provider.to_string(), json!({ "key": key }));
    let encoded = serde_json::to_string_pretty(&Value::Object(obj)).unwrap_or_default();
    fs::write(&auth_path, encoded).map_err(|e| format!("write auth.json: {e}"))?;
    set_mode_600(&auth_path);
    Ok(())
}

fn prompt_line(label: &str, default: &str) -> Result<Option<String>, String> {
    if default.is_empty() {
        print!("{label}: ");
    } else {
        print!("{label} [{default}]: ");
    }
    let _ = io::stdout().flush();
    let mut line = String::new();
    let n = io::stdin()
        .read_line(&mut line)
        .map_err(|e| format!("read stdin: {e}"))?;
    if n == 0 {
        return Ok(None);
    }
    let trimmed = line.trim();
    if trimmed.is_empty() {
        Ok(Some(default.to_string()))
    } else {
        Ok(Some(trimmed.to_string()))
    }
}

async fn boot_embedded_local() -> Result<(NodeClient, Value, EmbeddedNode), String> {
    let data_dir = default_data_dir();
    let file_env = load_node_env_fallbacks(&data_dir);
    let mut cfg = NodeConfig::from_env();
    cfg.data_dir = data_dir;
    apply_file_env_to_config(&mut cfg, &file_env);
    cfg.automation_leader = false;
    let token = cfg.admin_token.clone();
    let opts = crate::build_node_options(cfg).await;
    let embedded = mayphus::start_embedded_node(opts).await?;
    let url = format!("http://127.0.0.1:{}", embedded.addr.port());
    let client = NodeClient::new(url, token, 90)?;
    let health = client.get_json("/health").await.unwrap_or_else(|_| json!({}));
    Ok((client, health, embedded))
}

async fn run_onboarding() -> Result<(NodeClient, Value, Option<EmbeddedNode>), String> {
    let data_dir = default_data_dir();
    let env_path = data_dir.join("node.env");
    println!("No Mayphus node found. Quick setup:\n");
    println!("  1) Local agent (paste an API key to start here)");
    println!("  2) Connect to an existing hub (URL + token)\n");
    let choice = prompt_line("Choose", "1")?.ok_or_else(|| "setup cancelled".to_string())?;
    if choice == "2" {
        let raw_url = prompt_line("Hub URL (e.g. http://192.168.1.10:9123)", "")?
            .ok_or_else(|| "setup cancelled".to_string())?;
        let trimmed = raw_url.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            return Err("hub URL is required".into());
        }
        let url = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            trimmed.to_string()
        } else {
            format!("http://{trimmed}")
        };
        let token = prompt_line("Admin token (optional)", "")?
            .ok_or_else(|| "setup cancelled".to_string())?;
        let probe = NodeClient::new(url.clone(), token.clone(), 4)?;
        let health = probe
            .get_json("/health")
            .await
            .map_err(|e| format!("could not reach {url}: {e}"))?;
        let mut pairs = vec![("MAYPHUS_STATUS_URL", url.as_str())];
        if !token.is_empty() {
            pairs.push(("MAYPHUS_ADMIN_TOKEN", token.as_str()));
        }
        upsert_env_file(&env_path, &pairs)?;
        let client = NodeClient::new(url, token, 90)?;
        return Ok((client, health, None));
    }

    let key = prompt_line("API key (Gemini or OpenAI-compatible)", "")?
        .ok_or_else(|| "setup cancelled".to_string())?;
    let key = key.trim();
    if key.is_empty() {
        return Err("API key is required".into());
    }
    if key.starts_with("AIza") {
        merge_auth_key(&data_dir, "google", key)?;
    } else {
        let base_url = prompt_line("Base URL", DEFAULT_LLM_BASE_URL)?
            .ok_or_else(|| "setup cancelled".to_string())?;
        let model = prompt_line("Model", DEFAULT_LLM_MODEL)?
            .ok_or_else(|| "setup cancelled".to_string())?;
        merge_auth_key(&data_dir, "llm", key)?;
        upsert_env_file(
            &env_path,
            &[
                ("MAYPHUS_LLM_BASE_URL", base_url.trim()),
                ("MAYPHUS_LLM_MODEL", model.trim()),
            ],
        )?;
    }
    let (client, health, embedded) = boot_embedded_local().await?;
    Ok((client, health, Some(embedded)))
}

async fn connect_or_bootstrap(
    url_override: Option<&str>,
) -> Result<(NodeClient, Value, Option<EmbeddedNode>), String> {
    let probe = CliClient::resolve(url_override, 2)?;
    if let Ok(health) = probe.get_json("/health").await {
        let client = NodeClient::new(probe.base_url.clone(), probe.token.clone(), 90)?;
        return Ok((client, health, None));
    }
    if let Some(u) = url_override {
        return Err(format!("could not reach node at {u}"));
    }

    let data_dir = default_data_dir();
    let file_env = load_node_env_fallbacks(&data_dir);
    if has_local_api_key(&data_dir, &file_env) {
        let (client, health, embedded) = boot_embedded_local().await?;
        return Ok((client, health, Some(embedded)));
    }
    run_onboarding().await
}

async fn run_turn(client: &NodeClient, task: &str, style: &Style) {
    let start = Instant::now();
    let spinner = if style.color {
        Some(tokio::spawn(async move {
            let frames = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
            let mut idx = 0usize;
            loop {
                print!("\r\x1b[2K\x1b[2m{} thinking…\x1b[0m", frames[idx % frames.len()]);
                let _ = io::stdout().flush();
                idx += 1;
                tokio::time::sleep(Duration::from_millis(80)).await;
            }
        }))
    } else {
        None
    };

    let res = client
        .post_json("/api/agent", Some(&json!({ "task": task })))
        .await;
    if let Some(handle) = spinner {
        handle.abort();
        let _ = handle.await;
        print!("\r\x1b[2K");
        let _ = io::stdout().flush();
    }

    let elapsed_ms = start.elapsed().as_millis();
    match res {
        Ok(body) => {
            let steps = body
                .get("steps")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if !steps.is_empty() {
                for (i, step) in steps.iter().enumerate() {
                    if let Some(mut line) = format_step_line(step) {
                        if i + 1 == steps.len() {
                            line.push_str(&format!(" ({elapsed_ms}ms)"));
                        }
                        println!("{}", style.dim(&line));
                    }
                }
            }
            if let Some(reply) = body.get("reply").and_then(Value::as_str) {
                println!("{reply}");
            } else if let Some(err) = body.get("error").and_then(Value::as_str) {
                println!("{}", style.red(&format!("error: {err}")));
            } else {
                println!("{body}");
            }
        }
        Err(err) => {
            println!("{}", style.red(&format!("error: {err}")));
        }
    }
}

fn print_help() {
    println!(
        "\
  /status                 node health & summary
  /nodes                  list self and connected peers
  /memory [search|add|forget]   manage living memories
  /timers [set|cancel]    manage timers & reminders
  /persona [id|set|reset] view or switch fleet persona
  /standby [clock|atmosphere|gallery|next]  standby display mode
  /sense [judge|reload]   view sensory timeline & triggers
  /call [node:]<tool> [json]    invoke a tool directly
  /reset                  clear conversation context
  /setup                  reconfigure key or hub URL
  /help                   show this list
  /exit                   quit"
    );
}

async fn handle_slash(
    client: &NodeClient,
    is_embedded: bool,
    cmd: &str,
    rest: &str,
    style: &Style,
) -> Result<(), String> {
    match cmd {
        "help" | "h" | "?" => print_help(),
        "status" => {
            let h = client.get_json("/health").await?;
            println!("{}", style.bold(&format_header_line(&h, is_embedded)));
            let target = if is_embedded {
                "embedded".to_string()
            } else {
                client.base_url.clone()
            };
            let voice = h.get("voice").and_then(Value::as_str).unwrap_or("-");
            let mcp = h.get("mcpTools").and_then(Value::as_u64).unwrap_or(0);
            let sessions = h
                .get("activeVoiceSessions")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            println!(
                "{}",
                style.dim(&format!(
                    "  url={target}  voice={voice}  mcp={mcp}  voiceSessions={sessions}"
                ))
            );
        }
        "nodes" => {
            let body = client.get_json("/api/nodes").await?;
            print!("{}", crate::cmd::status::format_nodes_list(&body, now_ms()));
        }
        "memory" => {
            let (sub, arg) = match rest.split_once(char::is_whitespace) {
                Some((s, a)) => (s, a.trim()),
                None => (rest, ""),
            };
            match sub {
                "" | "list" => {
                    let body = client.get_json("/api/memory").await?;
                    let recs: Vec<mayphus::memory::MemoryRecord> = body
                        .get("records")
                        .cloned()
                        .and_then(|v| serde_json::from_value(v).ok())
                        .unwrap_or_default();
                    print!(
                        "{}",
                        crate::cmd::memory::format_memory_table(&recs, false, None, now_ms())
                    );
                }
                "search" => {
                    let body = client.get_json("/api/memory").await?;
                    let recs: Vec<mayphus::memory::MemoryRecord> = body
                        .get("records")
                        .cloned()
                        .and_then(|v| serde_json::from_value(v).ok())
                        .unwrap_or_default();
                    let query = if arg.is_empty() { None } else { Some(arg) };
                    print!(
                        "{}",
                        crate::cmd::memory::format_memory_table(&recs, true, query, now_ms())
                    );
                }
                "add" => {
                    if arg.is_empty() {
                        return Err("Usage: /memory add <note>".into());
                    }
                    let body = client
                        .post_json("/api/memory", Some(&json!({ "note": arg })))
                        .await?;
                    if body.get("inserted").and_then(Value::as_bool) == Some(true) {
                        println!("Saved.");
                    } else {
                        println!("Already present (reinforced).");
                    }
                }
                "forget" => {
                    if arg.is_empty() {
                        return Err("Usage: /memory forget <query>".into());
                    }
                    let body = client
                        .post_json("/api/memory/forget", Some(&json!({ "query": arg })))
                        .await?;
                    let n = body
                        .get("forgotten")
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len);
                    println!("Forgot {n} item(s).");
                }
                _ => return Err("Usage: /memory [list|search <q>|add <note>|forget <q>]".into()),
            }
        }
        "timers" => {
            let (sub, arg) = match rest.split_once(char::is_whitespace) {
                Some((s, a)) => (s, a.trim()),
                None => (rest, ""),
            };
            match sub {
                "" | "list" => {
                    let body = client.get_json("/api/timers").await?;
                    let timers = body
                        .get("timers")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    print!(
                        "{}",
                        crate::cmd::timers::format_timers_table(
                            &timers,
                            now_ms(),
                            tz_offset_secs()
                        )
                    );
                }
                "set" => {
                    let Some((when, label)) = arg.split_once(char::is_whitespace) else {
                        return Err("Usage: /timers set <10m|30s|14:30> <label>".into());
                    };
                    let when = when.trim();
                    let label = label.trim();
                    let payload = if when.contains(':') {
                        json!({ "kind": "reminder", "at": when, "label": label })
                    } else {
                        let (in_seconds, in_minutes) = crate::cmd::timers::parse_in_duration(when)?;
                        json!({
                            "kind": "timer",
                            "inSeconds": in_seconds,
                            "inMinutes": in_minutes,
                            "label": label,
                        })
                    };
                    let body = client.post_json("/api/timers", Some(&payload)).await?;
                    let fire_ms = body
                        .pointer("/timer/fireAtMs")
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                    let hhmm = mayphus_tools::timers::format_local_hhmm(fire_ms, tz_offset_secs());
                    println!("Set '{label}' for {hhmm}.");
                }
                "cancel" => {
                    let body = client
                        .post_json("/api/timers/cancel", Some(&json!({ "query": arg })))
                        .await?;
                    let n = body.get("count").and_then(Value::as_u64).unwrap_or(0);
                    println!("Cancelled {n} timer(s).");
                }
                _ => return Err("Usage: /timers [list|set <when> <label>|cancel <q>]".into()),
            }
        }
        "persona" => {
            let (sub, arg) = match rest.split_once(char::is_whitespace) {
                Some((s, a)) => (s, a.trim()),
                None => (rest, ""),
            };
            match sub {
                "" | "list" => {
                    let body = client.get_json("/api/persona").await?;
                    print!("{}", crate::cmd::persona::format_persona_list(&body));
                }
                "set" | "switch" => {
                    if arg.is_empty() {
                        return Err("Usage: /persona set <id>".into());
                    }
                    let body = client
                        .post_json("/api/persona", Some(&json!({ "role": arg })))
                        .await?;
                    print!("{}", crate::cmd::persona::format_persona_switch(&body));
                }
                "reset" => {
                    let _ = client
                        .post_json("/api/persona", Some(&json!({ "role": "default", "reset": true })))
                        .await?;
                    println!("Persona reset to default.");
                }
                role_id => {
                    let body = client
                        .post_json("/api/persona", Some(&json!({ "role": role_id })))
                        .await?;
                    print!("{}", crate::cmd::persona::format_persona_switch(&body));
                }
            }
        }
        "standby" => {
            let (sub, arg) = match rest.split_once(char::is_whitespace) {
                Some((s, a)) => (s.trim(), a.trim()),
                None => (rest.trim(), ""),
            };
            let body = match sub {
                "" | "status" | "get" => client.get_json("/api/standby").await?,
                "next" | "cycle" => {
                    client
                        .post_json("/api/standby", Some(&json!({ "action": "next" })))
                        .await?
                }
                mode => {
                    let mut payload = json!({ "action": "set", "mode": mode });
                    if !arg.is_empty() {
                        payload["query"] = json!(arg);
                    }
                    client.post_json("/api/standby", Some(&payload)).await?
                }
            };
            if body.get("ok").and_then(Value::as_bool) == Some(false) {
                let err = body
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("standby command failed");
                return Err(err.into());
            }
            let mode = body.get("mode").and_then(Value::as_str).unwrap_or("clock");
            let q = body
                .get("galleryQuery")
                .and_then(Value::as_str)
                .map(|s| format!(" (query={s})"))
                .unwrap_or_default();
            println!("Standby mode: {mode}{q}");
        }
        "sense" => match rest {
            "" | "status" => {
                let body = client.get_json("/api/triggers").await?;
                let ha = body
                    .get("haConnected")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let rules = body.get("rulesCount").and_then(Value::as_u64).unwrap_or(0);
                let att = body
                    .pointer("/attention/enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                println!("HA ws: {ha}  rules: {rules}  attention: {att}");
                if let Some(tl) = body.get("timeline").and_then(Value::as_array) {
                    if !tl.is_empty() {
                        println!("{}", style.dim("Timeline:"));
                        let start = tl.len().saturating_sub(5);
                        for ev in &tl[start..] {
                            let t = ev.get("localHhmmss").and_then(Value::as_str).unwrap_or("");
                            let e = ev.get("entity").and_then(Value::as_str).unwrap_or("");
                            let from = ev.get("from").and_then(Value::as_str).unwrap_or("*");
                            let to = ev.get("to").and_then(Value::as_str).unwrap_or("");
                            println!("  [{t}] {e}: {from} -> {to}");
                        }
                    }
                }
                if let Some(js) = body.get("recentJudgments").and_then(Value::as_array) {
                    if !js.is_empty() {
                        println!("{}", style.dim("Recent judgments:"));
                        let start = js.len().saturating_sub(3);
                        for j in &js[start..] {
                            let reason = j.get("reason").and_then(Value::as_str).unwrap_or("");
                            let out = j.get("outcome").and_then(Value::as_str).unwrap_or("");
                            let sum = j.get("summary").and_then(Value::as_str).unwrap_or("");
                            println!("  ({reason}) {out}: {sum}");
                        }
                    }
                }
            }
            "judge" => {
                let body = client.post_json("/api/triggers/judge", None).await?;
                println!("{}", serde_json::to_string_pretty(&body).unwrap_or_default());
            }
            "reload" => {
                let body = client.post_json("/api/triggers/reload", None).await?;
                let n = body.get("rulesCount").and_then(Value::as_u64).unwrap_or(0);
                println!("Reloaded {n} trigger rule(s).");
            }
            _ => return Err("Usage: /sense [judge|reload]".into()),
        },
        "call" => {
            let (node_id, tool, args) = parse_call_args(rest)?;
            let mut payload = json!({ "tool": tool, "args": args });
            if let Some(n) = node_id {
                payload["nodeId"] = json!(n);
            }
            let body = client.post_json("/api/tools/call", Some(&payload)).await?;
            println!("{}", serde_json::to_string_pretty(&body).unwrap_or_default());
        }
        "reset" => {
            let _ = client.post_json("/api/context/reset", None).await?;
            println!("Context reset.");
        }
        other => {
            return Err(format!("unknown command '/{other}' (type /help)"));
        }
    }
    Ok(())
}

pub async fn run_repl_cli(args: &[String]) -> Result<(), String> {
    let url_override = parse_repl_args(args)?;
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "warn".into()),
        )
        .try_init();

    let style = Style::detect();
    let (mut client, health, mut embedded) =
        connect_or_bootstrap(url_override.as_deref()).await?;

    println!("{}", style.bold(&format_header_line(&health, embedded.is_some())));
    println!(
        "{}",
        style.dim("Type a message, / + Tab for commands, Ctrl+D to quit.\n")
    );

    #[cfg(feature = "readline")]
    let history_path = default_data_dir().join("repl_history");
    #[cfg(feature = "readline")]
    let mut rl_editor = if io::stdin().is_terminal() {
        let rl_cfg = rustyline::Config::builder()
            .completion_type(rustyline::CompletionType::List)
            .max_history_size(500)
            .ok()
            .and_then(|b| b.history_ignore_dups(true).ok())
            .map(|b| b.build())
            .unwrap_or_default();
        rustyline::Editor::with_config(rl_cfg).ok().map(|mut ed| {
            ed.set_helper(Some(readline_support::ReplHelper::new(style.color)));
            let _ = ed.load_history(&history_path);
            ed
        })
    } else {
        None
    };

    loop {
        let prompt_str = style.prompt();
        #[cfg(feature = "readline")]
        let line: Option<String> = if let Some(mut ed) = rl_editor.take() {
            let p = prompt_str.to_string();
            let (ed_back, res) = tokio::task::spawn_blocking(move || {
                let r = ed.readline(&p);
                (ed, r)
            })
            .await
            .map_err(|e| format!("stdin task: {e}"))?;
            rl_editor = Some(ed_back);
            match res {
                Ok(s) => {
                    if !s.trim().is_empty() {
                        if let Some(ref mut ed) = rl_editor {
                            let _ = ed.add_history_entry(s.as_str());
                        }
                    }
                    Some(s)
                }
                Err(rustyline::error::ReadlineError::Interrupted) => continue,
                Err(rustyline::error::ReadlineError::Eof) => None,
                Err(e) => return Err(format!("read stdin: {e}")),
            }
        } else {
            print!("{prompt_str}");
            let _ = io::stdout().flush();
            tokio::task::spawn_blocking(|| {
                let mut buf = String::new();
                match io::stdin().read_line(&mut buf) {
                    Ok(0) => Ok(None),
                    Ok(_) => Ok(Some(buf)),
                    Err(e) => Err(format!("read stdin: {e}")),
                }
            })
            .await
            .map_err(|e| format!("stdin task: {e}"))??
        };

        #[cfg(not(feature = "readline"))]
        let line: Option<String> = {
            print!("{prompt_str}");
            let _ = io::stdout().flush();
            tokio::task::spawn_blocking(|| {
                let mut buf = String::new();
                match io::stdin().read_line(&mut buf) {
                    Ok(0) => Ok(None),
                    Ok(_) => Ok(Some(buf)),
                    Err(e) => Err(format!("read stdin: {e}")),
                }
            })
            .await
            .map_err(|e| format!("stdin task: {e}"))??
        };

        let Some(raw) = line else {
            println!();
            break;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((raw_cmd, rest)) = parse_slash_command(trimmed) {
            let cmd = match resolve_slash_command(raw_cmd) {
                Ok(c) => c,
                Err(err) => {
                    println!("{}", style.red(&format!("error: {err}")));
                    continue;
                }
            };
            match cmd {
                "exit" | "quit" => break,
                "setup" => {
                    if let Some(node) = embedded.take() {
                        node.shutdown().await;
                    }
                    match run_onboarding().await {
                        Ok((new_client, new_health, new_embedded)) => {
                            client = new_client;
                            embedded = new_embedded;
                            println!(
                                "{}",
                                style.bold(&format_header_line(&new_health, embedded.is_some()))
                            );
                        }
                        Err(err) => {
                            println!("{}", style.red(&format!("error: {err}")));
                        }
                    }
                }
                _ => {
                    if let Err(err) =
                        handle_slash(&client, embedded.is_some(), cmd, rest, &style).await
                    {
                        println!("{}", style.red(&format!("error: {err}")));
                    }
                }
            }
        } else {
            run_turn(&client, trimmed, &style).await;
        }
    }

    #[cfg(feature = "readline")]
    if let Some(ref mut ed) = rl_editor {
        if let Some(parent) = history_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = ed.save_history(&history_path);
    }

    if let Some(node) = embedded.take() {
        node.shutdown().await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| v.to_string()).collect()
    }

    #[test]
    fn parses_repl_and_slash_commands() {
        assert_eq!(parse_repl_args(&s(&[])).unwrap(), None);
        assert_eq!(
            parse_repl_args(&s(&["--url", "http://hub:9123"])).unwrap(),
            Some("http://hub:9123".into())
        );
        assert!(parse_repl_args(&s(&["extra"])).is_err());

        assert_eq!(parse_slash_command("/"), Some(("help", "")));
        assert_eq!(parse_slash_command("/status"), Some(("status", "")));
        assert_eq!(
            parse_slash_command("  /memory add   likes tea "),
            Some(("memory", "add   likes tea"))
        );
        assert_eq!(parse_slash_command("turn on the lamp"), None);

        // Unique prefix matching (gdb style)
        assert_eq!(resolve_slash_command("stat").unwrap(), "status");
        assert_eq!(resolve_slash_command("stan").unwrap(), "standby");
        assert_eq!(resolve_slash_command("p").unwrap(), "persona");
        assert_eq!(resolve_slash_command("m").unwrap(), "memory");
        assert_eq!(resolve_slash_command("?").unwrap(), "help");
        assert_eq!(resolve_slash_command("q").unwrap(), "quit");
        assert!(resolve_slash_command("st").unwrap_err().contains("ambiguous"));
        assert!(resolve_slash_command("nope").unwrap_err().contains("unknown"));

        // Slash Tab completion
        let (start, root_cands) = complete_slash_input("/").unwrap();
        assert_eq!(start, 0);
        assert!(root_cands.iter().any(|(d, _)| d == "/persona"));
        assert!(root_cands.iter().any(|(d, _)| d == "/standby"));

        let (start_p, p_cands) = complete_slash_input("/p").unwrap();
        assert_eq!(start_p, 0);
        assert_eq!(p_cands, vec![("/persona".into(), "/persona ".into())]);

        let (start_sh, sh_cands) = complete_slash_input("/persona sh").unwrap();
        assert_eq!(start_sh, 9);
        assert_eq!(sh_cands, vec![("shaniu".into(), "shaniu".into())]);

        let (start_set, set_cands) = complete_slash_input("/persona set ha").unwrap();
        assert_eq!(start_set, 13);
        assert_eq!(set_cands, vec![("hal9000".into(), "hal9000".into())]);

        let (start_sb, sb_cands) = complete_slash_input("/standby g").unwrap();
        assert_eq!(start_sb, 9);
        assert_eq!(sb_cands, vec![("gallery".into(), "gallery".into())]);
    }

    #[test]
    fn parses_call_args_and_formats_header_and_steps() {
        assert_eq!(
            parse_call_args("desk_phone_call").unwrap(),
            (None, "desk_phone_call".into(), json!({}))
        );
        assert_eq!(
            parse_call_args(r#"mi8:phone_call {"purpose":"check in"}"#).unwrap(),
            (
                Some("mi8".into()),
                "phone_call".into(),
                json!({ "purpose": "check in" })
            )
        );
        assert!(parse_call_args("").is_err());
        assert!(parse_call_args("foo [1,2]").is_err());

        assert_eq!(
            format_header_line(
                &json!({ "nodeId": "pb62", "peers": 5, "persona": "default", "memoriesCount": 1 }),
                false
            ),
            "mayphus · pb62 · 5 peers · default · 1 memory"
        );
        assert_eq!(
            format_header_line(
                &json!({ "nodeId": "mac", "peers": 0, "persona": "tars", "memoriesCount": 2 }),
                true
            ),
            "mayphus · local · tars · 2 memories"
        );

        assert_eq!(
            format_step_line(&json!({ "tool": "media_play", "ok": true })),
            Some("  ↳ media_play".into())
        );
        assert_eq!(
            format_step_line(&json!({ "tool": "media_control", "action": "pause", "ok": true })),
            Some("  ↳ media_control (pause)".into())
        );
        assert_eq!(
            format_step_line(&json!({ "tool": "lamp", "ok": false })),
            Some("  ↳ lamp [failed]".into())
        );
    }

    #[test]
    fn upserts_env_file_preserving_comments_and_other_keys() {
        let dir = std::env::temp_dir().join(format!("mayphus-repl-env-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("node.env");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&path, "# header\nMAYPHUS_NODE_ID=mac\nMAYPHUS_STATUS_URL=http://old\n").unwrap();

        upsert_env_file(
            &path,
            &[
                ("MAYPHUS_STATUS_URL", "http://new:9123"),
                ("MAYPHUS_ADMIN_TOKEN", "tok_123"),
            ],
        )
        .unwrap();
        let content = fs::read_to_string(&path).unwrap();
        assert!(content.contains("# header"));
        assert!(content.contains("MAYPHUS_NODE_ID=mac"));
        assert!(content.contains("MAYPHUS_STATUS_URL=http://new:9123"));
        assert!(content.contains("MAYPHUS_ADMIN_TOKEN=tok_123"));
        assert!(!content.contains("http://old"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_local_api_key_in_auth_json_and_file_env() {
        let dir = std::env::temp_dir().join(format!("mayphus-repl-key-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut env = HashMap::new();
        // Only assert positive cases so ambient shell env vars don't flake the test.
        env.insert("GEMINI_API_KEY".into(), "AIzaTest".into());
        assert!(has_local_api_key(&dir, &env));

        env.clear();
        fs::write(dir.join("auth.json"), r#"{"llm":{"key":"sk-test"}}"#).unwrap();
        assert!(has_local_api_key(&dir, &env));
        let _ = fs::remove_dir_all(&dir);
    }
}
