use crate::cli::{
    extract_url_flags as extract_url_flags_with_usage, format_age, now_ms, split_json_and_terms,
    CliClient,
};
#[cfg(feature = "eval-memory")]
use crate::cli::{default_data_dir, env_or_fallback, load_node_env_fallbacks};
use mayphus::store::{
    filter_memories_by_query, score_and_sort_memories, scored_to_json, MemoryRecord,
};
use serde_json::{json, Value};
#[cfg(feature = "eval-memory")]
use std::time::Duration;

const MEMORY_USAGE: &str = "\
Usage:
  mayphus memory [list] [--all] [--json] [--url URL] [URL]
  mayphus memory search <query...> [--json] [--url URL]
  mayphus memory add [--tier preference|profile|working] <note...> [--json] [--url URL]
  mayphus memory forget <query...> [--json] [--url URL]
  mayphus memory consolidate [--apply] [--json] [--url URL]";

const ASK_USAGE: &str = "\
Usage:
  mayphus ask [--json] [--url URL] <task...>";

const TIMERS_USAGE: &str = "\
Usage:
  mayphus timers [list] [--all] [--json] [--url URL] [URL]
  mayphus timers set [--kind timer|alarm|reminder] [--in SEC|MINm] [--at HH:MM] [LABEL...] [--json] [--url URL]
  mayphus timers cancel [QUERY...] [--json] [--url URL]
  mayphus timers snooze [QUERY...] [--minutes N] [--json] [--url URL]";

#[derive(Debug, Clone, PartialEq, Eq)]
enum MemoryCmd {
    List {
        show_all: bool,
        url: Option<String>,
        json_mode: bool,
    },
    Search {
        query: String,
        url: Option<String>,
        json_mode: bool,
    },
    Add {
        note: String,
        tier: Option<String>,
        url: Option<String>,
        json_mode: bool,
    },
    Forget {
        query: String,
        url: Option<String>,
        json_mode: bool,
    },
    Consolidate {
        apply: bool,
        url: Option<String>,
        json_mode: bool,
    },
}

fn parse_memory_args(args: &[String]) -> Result<MemoryCmd, String> {
    let (rest, mut url) = extract_url_flags_with_usage(args, MEMORY_USAGE)?;
    let Some(first) = rest.first().map(String::as_str) else {
        return Ok(MemoryCmd::List {
            show_all: false,
            url,
            json_mode: false,
        });
    };

    match first {
        "list" => {
            let mut show_all = false;
            let mut json_mode = false;
            for arg in &rest[1..] {
                if arg == "--all" {
                    show_all = true;
                } else if arg == "--json" {
                    json_mode = true;
                } else if arg.starts_with('-') {
                    return Err(format!("unknown flag: {arg}\n{MEMORY_USAGE}"));
                } else if url.is_none() {
                    url = Some(arg.clone());
                } else {
                    return Err(format!("unexpected argument: {arg}\n{MEMORY_USAGE}"));
                }
            }
            Ok(MemoryCmd::List {
                show_all,
                url,
                json_mode,
            })
        }
        "search" => {
            let (terms, json_mode) = split_json_and_terms(&rest[1..], MEMORY_USAGE)?;
            let query = terms.join(" ").trim().to_string();
            if query.is_empty() {
                return Err(format!("search requires a query\n{MEMORY_USAGE}"));
            }
            Ok(MemoryCmd::Search {
                query,
                url,
                json_mode,
            })
        }
        "add" => {
            let mut tier: Option<String> = None;
            let mut json_mode = false;
            let mut terms = Vec::new();
            let mut i = 1;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--tier" => {
                        let t = rest
                            .get(i + 1)
                            .ok_or_else(|| format!("missing value for --tier\n{MEMORY_USAGE}"))?;
                        tier = Some(mayphus::store::normalize_memory_tier(t).to_string());
                        i += 2;
                    }
                    "--json" => {
                        json_mode = true;
                        i += 1;
                    }
                    other if other.starts_with("--tier=") => {
                        let t = &other[7..];
                        if t.is_empty() {
                            return Err(format!("empty value for --tier\n{MEMORY_USAGE}"));
                        }
                        tier = Some(mayphus::store::normalize_memory_tier(t).to_string());
                        i += 1;
                    }
                    other if other.starts_with('-') => {
                        return Err(format!("unknown flag: {other}\n{MEMORY_USAGE}"));
                    }
                    other => {
                        terms.push(other.to_string());
                        i += 1;
                    }
                }
            }
            let note = terms.join(" ").trim().to_string();
            if note.is_empty() {
                return Err(format!("add requires a note\n{MEMORY_USAGE}"));
            }
            Ok(MemoryCmd::Add {
                note,
                tier,
                url,
                json_mode,
            })
        }
        "consolidate" => {
            let mut apply = false;
            let mut json_mode = false;
            for arg in &rest[1..] {
                if arg == "--apply" {
                    apply = true;
                } else if arg == "--json" {
                    json_mode = true;
                } else if arg.starts_with('-') {
                    return Err(format!("unknown flag: {arg}\n{MEMORY_USAGE}"));
                } else if url.is_none() {
                    url = Some(arg.clone());
                } else {
                    return Err(format!("unexpected argument: {arg}\n{MEMORY_USAGE}"));
                }
            }
            Ok(MemoryCmd::Consolidate {
                apply,
                url,
                json_mode,
            })
        }
        "forget" => {
            let (terms, json_mode) = split_json_and_terms(&rest[1..], MEMORY_USAGE)?;
            let query = terms.join(" ").trim().to_string();
            if query.is_empty() {
                return Err(format!("forget requires a query\n{MEMORY_USAGE}"));
            }
            Ok(MemoryCmd::Forget {
                query,
                url,
                json_mode,
            })
        }
        _ => {
            let mut show_all = false;
            let mut json_mode = false;
            for arg in &rest {
                if arg == "--all" {
                    show_all = true;
                } else if arg == "--json" {
                    json_mode = true;
                } else if arg.starts_with('-') {
                    return Err(format!("unknown flag: {arg}\n{MEMORY_USAGE}"));
                } else if url.is_none() {
                    url = Some(arg.clone());
                } else {
                    return Err(format!("unexpected argument: {arg}\n{MEMORY_USAGE}"));
                }
            }
            Ok(MemoryCmd::List {
                show_all,
                url,
                json_mode,
            })
        }
    }
}

fn format_memory_table(
    records: &[MemoryRecord],
    show_all: bool,
    query: Option<&str>,
    now_ms: i64,
) -> String {
    let mut scored = score_and_sort_memories(records, now_ms);
    let mut hidden_fading = 0usize;
    if let Some(q) = query {
        scored = filter_memories_by_query(scored, q);
    } else if !show_all {
        let total = scored.len();
        scored.retain(|m| !m.fading);
        hidden_fading = total.saturating_sub(scored.len());
    }

    if scored.is_empty() {
        if let Some(q) = query {
            return format!("No memories matching '{q}'.\n");
        }
        if hidden_fading > 0 {
            return format!(
                "No active memories.\n... {hidden_fading} fading memories hidden; pass --all to show\n"
            );
        }
        return "No saved memories.\n".into();
    }

    let mut out = format!(
        "{:<6} {:<8} {:<5} {:<9} {:<10} {}\n",
        "SCORE", "TIER", "HITS", "SOURCE", "SEEN", "NOTE"
    );
    for m in &scored {
        let note = if m.fading {
            format!("[fading] {}", m.rec.note)
        } else {
            m.rec.note.clone()
        };
        let tier_label = match m.rec.tier.as_str() {
            "preference" => "pref",
            "profile" => "profile",
            _ => "working",
        };
        let seen = format_age(Some(m.seen_ms), now_ms);
        out.push_str(&format!(
            "{:<6.2} {:<8} {:<5} {:<9} {:<10} {}\n",
            m.score, tier_label, m.rec.hits, m.rec.source, seen, note
        ));
    }
    if hidden_fading > 0 {
        out.push_str(&format!(
            "... {hidden_fading} fading memories hidden; pass --all to show\n"
        ));
    }
    out
}

pub async fn run_memory_cli(args: &[String]) -> Result<(), String> {
    let cmd = parse_memory_args(args)?;
    match cmd {
        MemoryCmd::List {
            show_all,
            url,
            json_mode,
        } => {
            let cli = CliClient::resolve(url.as_deref(), 5)?;
            let body = cli.get_json("/api/memory").await?;
            let records: Vec<MemoryRecord> = body
                .get("records")
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            let now = now_ms();
            if json_mode {
                let mut scored = score_and_sort_memories(&records, now);
                if !show_all {
                    scored.retain(|m| !m.fading);
                }
                let payload = json!({ "ok": true, "records": scored_to_json(&scored) });
                println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
            } else {
                print!("{}", format_memory_table(&records, show_all, None, now));
            }
        }
        MemoryCmd::Search {
            query,
            url,
            json_mode,
        } => {
            let cli = CliClient::resolve(url.as_deref(), 5)?;
            let body = cli.get_json("/api/memory").await?;
            let records: Vec<MemoryRecord> = body
                .get("records")
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            let now = now_ms();
            if json_mode {
                let scored =
                    filter_memories_by_query(score_and_sort_memories(&records, now), &query);
                let payload = json!({
                    "ok": true,
                    "query": query,
                    "records": scored_to_json(&scored),
                });
                println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
            } else {
                print!("{}", format_memory_table(&records, true, Some(&query), now));
            }
        }
        MemoryCmd::Add {
            note,
            tier,
            url,
            json_mode,
        } => {
            let cli = CliClient::resolve(url.as_deref(), 5)?;
            let payload = match tier {
                Some(ref t) => json!({ "note": note, "tier": t }),
                None => json!({ "note": note }),
            };
            let body = cli.post_json("/api/memory", Some(&payload)).await?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&body).unwrap_or_default());
            } else if body.get("inserted").and_then(|v| v.as_bool()) == Some(true) {
                println!("Saved memory.");
            } else {
                println!("Memory already present (reinforced).");
            }
        }
        MemoryCmd::Consolidate {
            apply,
            url,
            json_mode,
        } => {
            let cli = CliClient::resolve(url.as_deref(), 35)?;
            let body = cli
                .post_json("/api/memory/consolidate", Some(&json!({ "apply": apply })))
                .await?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&body).unwrap_or_default());
            } else {
                let actions = body
                    .get("actions")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                if actions.is_empty() {
                    println!("Memory is clean — no consolidation actions proposed.");
                } else {
                    let mode_label = if apply { "Applied" } else { "Proposed (dry-run; pass --apply)" };
                    println!("{mode_label} {} consolidation action(s):", actions.len());
                    for a in &actions {
                        match a.get("action").and_then(|v| v.as_str()).unwrap_or("") {
                            "drop" => println!("  DROP:   {}", a.get("note").and_then(|v| v.as_str()).unwrap_or("")),
                            "merge" => {
                                let olds = a.get("olds").and_then(|v| v.as_array()).map(|arr| {
                                    arr.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(" | ")
                                }).unwrap_or_default();
                                let tier = a.get("tier").and_then(|v| v.as_str()).unwrap_or("working");
                                let new = a.get("new").and_then(|v| v.as_str()).unwrap_or("");
                                println!("  MERGE:  {olds} => [{tier}] {new}");
                            }
                            "retier" => {
                                let note = a.get("note").and_then(|v| v.as_str()).unwrap_or("");
                                let tier = a.get("tier").and_then(|v| v.as_str()).unwrap_or("working");
                                println!("  RETIER: {note} => [{tier}]");
                            }
                            _ => {}
                        }
                    }
                    if let Some(report) = body.get("report").filter(|v| v.is_object()) {
                        println!(
                            "Summary: dropped={} merged={} retiered={}",
                            report.get("dropped").and_then(|v| v.as_u64()).unwrap_or(0),
                            report.get("merged").and_then(|v| v.as_u64()).unwrap_or(0),
                            report.get("retiered").and_then(|v| v.as_u64()).unwrap_or(0),
                        );
                    }
                }
            }
        }
        MemoryCmd::Forget {
            query,
            url,
            json_mode,
        } => {
            let cli = CliClient::resolve(url.as_deref(), 5)?;
            let body = cli
                .post_json("/api/memory/forget", Some(&json!({ "query": query })))
                .await?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&body).unwrap_or_default());
            } else {
                let forgotten = body
                    .get("forgotten")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                if forgotten.is_empty() {
                    println!("No matching memories found.");
                } else {
                    println!("Forgot {} memory item(s):", forgotten.len());
                    for item in forgotten {
                        if let Some(s) = item.as_str() {
                            println!("  - {s}");
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn parse_ask_args(args: &[String]) -> Result<(String, Option<String>, bool), String> {
    let (rest, url) = extract_url_flags_with_usage(args, ASK_USAGE)?;
    let (terms, json_mode) = split_json_and_terms(&rest, ASK_USAGE)?;
    let task = terms.join(" ").trim().to_string();
    if task.is_empty() {
        return Err(format!("missing task\n{ASK_USAGE}"));
    }
    Ok((task, url, json_mode))
}

pub async fn run_ask_cli(args: &[String]) -> Result<(), String> {
    let (task, url, json_mode) = parse_ask_args(args)?;
    let cli = CliClient::resolve(url.as_deref(), 35)?;
    let payload = json!({ "task": task });
    let body = cli.post_json("/api/agent", Some(&payload)).await?;
    if json_mode {
        println!("{}", serde_json::to_string_pretty(&body).unwrap_or_default());
    } else if let Some(reply) = body.get("reply").and_then(Value::as_str) {
        println!("{reply}");
    } else if let Some(err) = body.get("error").and_then(Value::as_str) {
        return Err(err.to_string());
    } else {
        println!("{body}");
    }
    Ok(())
}

pub async fn run_timers_cli(args: &[String]) -> Result<(), String> {
    let (rest, mut url) = extract_url_flags_with_usage(args, TIMERS_USAGE)?;
    let first = rest.first().map(String::as_str).unwrap_or("list");
    match first {
        "list" | "--all" | "--json" => {
            let slice = if first == "list" { &rest[1..] } else { &rest[..] };
            let mut show_all = false;
            let mut json_mode = false;
            for arg in slice {
                if arg == "--all" {
                    show_all = true;
                } else if arg == "--json" {
                    json_mode = true;
                } else if arg.starts_with('-') {
                    return Err(format!("unknown flag: {arg}\n{TIMERS_USAGE}"));
                } else if url.is_none() {
                    url = Some(arg.clone());
                } else {
                    return Err(format!("unexpected argument: {arg}\n{TIMERS_USAGE}"));
                }
            }
            let cli = CliClient::resolve(url.as_deref(), 5)?;
            let path = if show_all { "/api/timers?all=1" } else { "/api/timers" };
            let body = cli.get_json(path).await?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&body).unwrap_or_default());
            } else {
                let timers = body.get("timers").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                if timers.is_empty() {
                    println!("No active timers.");
                } else {
                    let now = now_ms();
                    let tz = mayphus::config::tz_offset_secs();
                    println!("{:<9} {:<9} {:<8} {:<10} LABEL", "KIND", "STATUS", "AT", "LEFT");
                    for t in timers {
                        let kind = t.get("kind").and_then(|v| v.as_str()).unwrap_or("timer");
                        let status = t.get("status").and_then(|v| v.as_str()).unwrap_or("?");
                        let fire_ms = t.get("fireAtMs").and_then(|v| v.as_i64()).unwrap_or(0);
                        let label = t.get("label").and_then(|v| v.as_str()).unwrap_or("");
                        let at = mayphus_skills::timers::format_local_hhmm(fire_ms, tz);
                        let left = if status == "active" {
                            mayphus_skills::timers::format_remaining(fire_ms - now)
                        } else {
                            "-".into()
                        };
                        println!("{kind:<9} {status:<9} {at:<8} {left:<10} {label}");
                    }
                }
            }
        }
        "set" => {
            let mut kind = "timer".to_string();
            let mut in_seconds: Option<u64> = None;
            let mut in_minutes: Option<f64> = None;
            let mut at: Option<String> = None;
            let mut json_mode = false;
            let mut label_parts = Vec::new();
            let mut i = 1;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--kind" => {
                        kind = rest.get(i + 1).cloned().ok_or_else(|| format!("missing --kind\n{TIMERS_USAGE}"))?;
                        i += 2;
                    }
                    "--in" => {
                        let v = rest.get(i + 1).ok_or_else(|| format!("missing --in\n{TIMERS_USAGE}"))?;
                        if let Some(m) = v.strip_suffix('m').or_else(|| v.strip_suffix('M')) {
                            in_minutes = Some(m.parse::<f64>().map_err(|_| format!("invalid --in '{v}'"))?);
                        } else if let Some(h) = v.strip_suffix('h').or_else(|| v.strip_suffix('H')) {
                            in_minutes = Some(h.parse::<f64>().map_err(|_| format!("invalid --in '{v}'"))? * 60.0);
                        } else {
                            let s = v.trim_end_matches(['s', 'S']);
                            in_seconds = Some(s.parse::<u64>().map_err(|_| format!("invalid --in '{v}'"))?);
                        }
                        i += 2;
                    }
                    "--at" => {
                        at = Some(rest.get(i + 1).cloned().ok_or_else(|| format!("missing --at\n{TIMERS_USAGE}"))?);
                        i += 2;
                    }
                    "--json" => {
                        json_mode = true;
                        i += 1;
                    }
                    other if other.starts_with('-') => {
                        return Err(format!("unknown flag: {other}\n{TIMERS_USAGE}"));
                    }
                    other => {
                        label_parts.push(other.to_string());
                        i += 1;
                    }
                }
            }
            let cli = CliClient::resolve(url.as_deref(), 5)?;
            let payload = json!({
                "kind": kind,
                "label": label_parts.join(" "),
                "inSeconds": in_seconds,
                "inMinutes": in_minutes,
                "at": at,
            });
            let body = cli.post_json("/api/timers", Some(&payload)).await?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&body).unwrap_or_default());
            } else if let Some(t) = body.get("timer") {
                let k = t.get("kind").and_then(|v| v.as_str()).unwrap_or("timer");
                let lbl = t.get("label").and_then(|v| v.as_str()).unwrap_or("");
                let fire_ms = t.get("fireAtMs").and_then(|v| v.as_i64()).unwrap_or(0);
                let hhmm = mayphus_skills::timers::format_local_hhmm(fire_ms, mayphus::config::tz_offset_secs());
                println!("Set {k}: '{lbl}' for {hhmm}");
            }
        }
        "cancel" => {
            let (terms, json_mode) = split_json_and_terms(&rest[1..], TIMERS_USAGE)?;
            let query = terms.join(" ");
            let cli = CliClient::resolve(url.as_deref(), 5)?;
            let body = cli
                .post_json("/api/timers/cancel", Some(&json!({ "query": query })))
                .await?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&body).unwrap_or_default());
            } else {
                let count = body.get("count").and_then(|v| v.as_u64()).unwrap_or(0);
                println!("Cancelled {count} timer(s).");
            }
        }
        "snooze" => {
            let mut minutes = 5u64;
            let mut json_mode = false;
            let mut terms = Vec::new();
            let mut i = 1;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--minutes" => {
                        let v = rest.get(i + 1).ok_or_else(|| format!("missing --minutes\n{TIMERS_USAGE}"))?;
                        minutes = v.parse::<u64>().map_err(|_| format!("invalid --minutes '{v}'"))?;
                        i += 2;
                    }
                    "--json" => {
                        json_mode = true;
                        i += 1;
                    }
                    other if other.starts_with('-') => {
                        return Err(format!("unknown flag: {other}\n{TIMERS_USAGE}"));
                    }
                    other => {
                        terms.push(other.to_string());
                        i += 1;
                    }
                }
            }
            let cli = CliClient::resolve(url.as_deref(), 5)?;
            let body = cli
                .post_json(
                    "/api/timers/snooze",
                    Some(&json!({ "query": terms.join(" "), "minutes": minutes })),
                )
                .await?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&body).unwrap_or_default());
            } else {
                println!("Snoozed timer by {minutes} minute(s).");
            }
        }
        other => return Err(format!("unknown timers subcommand '{other}'\n{TIMERS_USAGE}")),
    }
    Ok(())
}

#[cfg(feature = "eval-memory")]
pub async fn run_eval_memory_cli(args: &[String]) -> Result<(), String> {
    let mut json_mode = false;
    for arg in args {
        if arg == "--json" {
            json_mode = true;
        } else {
            return Err(format!("unknown flag: {arg} (usage: mayphus eval-memory [--json])"));
        }
    }
    let data_dir = default_data_dir();
    let file_env = load_node_env_fallbacks(&data_dir);
    let mut cfg = mayphus::config::NodeConfig::from_env();
    if cfg.llm_api_key.trim().is_empty() {
        if let Some(k) = env_or_fallback("MAYPHUS_LLM_API_KEY", &file_env) {
            cfg.llm_api_key = k;
        }
    }
    if cfg.gemini_api_key.trim().is_empty() {
        if let Some(k) = env_or_fallback("GEMINI_API_KEY", &file_env) {
            cfg.gemini_api_key = k;
        }
    }
    if let Some(u) = env_or_fallback("MAYPHUS_LLM_BASE_URL", &file_env) {
        cfg.llm_base_url = u;
    }
    if let Some(m) = env_or_fallback("MAYPHUS_LLM_MODEL", &file_env) {
        cfg.llm_model = m;
    }
    if let Some(m) = env_or_fallback("MAYPHUS_GEMINI_MEMORY_MODEL", &file_env) {
        cfg.gemini_memory_model = m;
    }
    let llm = mayphus::llm::TextLlmConfig {
        llm_api_key: &cfg.llm_api_key,
        llm_base_url: &cfg.llm_base_url,
        llm_model: &cfg.llm_model,
        gemini_api_key: &cfg.gemini_api_key,
        gemini_model: &cfg.gemini_memory_model,
    };
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let report = crate::memory_eval::run_memory_eval(&client, llm).await?;
    if json_mode {
        println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
    } else {
        println!(
            "Memory Eval: {}/{} passed   precision={:.0}%   recall={:.0}%   f1={:.0}%",
            report.passed,
            report.total,
            report.precision * 100.0,
            report.recall * 100.0,
            report.f1 * 100.0
        );
        for c in &report.cases {
            if !c.passed {
                println!(
                    "  [FAIL] {} ({}): {} | got={:?}",
                    c.id, c.category, c.reason, c.raw_updates
                );
            }
        }
    }
    Ok(())
}

const PERSONA_USAGE: &str = "\
Usage:
  mayphus persona [list] [--json] [--url URL] [URL]
  mayphus persona set <ROLE> [--param key=val]... [--json] [--url URL]
  mayphus persona tune --param key=val... [--json] [--url URL]
  mayphus persona reset [--json] [--url URL]";

pub async fn run_persona_cli(args: &[String]) -> Result<(), String> {
    let (rest, mut url) = extract_url_flags_with_usage(args, PERSONA_USAGE)?;
    let first = rest.first().map(String::as_str).unwrap_or("list");
    if matches!(first, "--help" | "-h") {
        println!("{PERSONA_USAGE}");
        return Ok(());
    }

    let mut json_mode = false;
    let mut params = serde_json::Map::new();
    let mut role: Option<String> = None;
    let mut reset = false;
    let is_get = matches!(first, "list" | "get" | "status") || first.starts_with('-') || first.starts_with("http");

    if is_get {
        let start = if matches!(first, "list" | "get" | "status") { 1 } else { 0 };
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
        let active_id = body.pointer("/active/id").and_then(Value::as_str).unwrap_or("default");
        let active_name = body.pointer("/active/name").and_then(Value::as_str).unwrap_or("Mayphus");
        let active_voice = body.pointer("/active/voice").and_then(Value::as_str).unwrap_or("");
        println!("Active: {active_id} ({active_name}, voice={active_voice})");
        if let Some(pobj) = body.pointer("/active/params").and_then(Value::as_object) {
            if !pobj.is_empty() {
                let pairs: Vec<String> = pobj
                    .iter()
                    .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or("")))
                    .collect();
                println!("Params: {}", pairs.join(", "));
            }
        }
        if let Some(list) = body.get("personas").and_then(Value::as_array) {
            println!();
            for p in list {
                let id = p.get("id").and_then(Value::as_str).unwrap_or("");
                let name = p.get("name").and_then(Value::as_str).unwrap_or("");
                let voice = p.get("voice").and_then(Value::as_str).unwrap_or("");
                let accent = p.get("accent").and_then(Value::as_str).unwrap_or("");
                let mark = if id == active_id { "*" } else { " " };
                println!("{mark} {id:<10} {name:<14} voice={voice:<8} accent={accent}");
            }
        }
        return Ok(());
    }

    let mut i = 1;
    match first {
        "set" | "switch" => {}
        "tune" => {}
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
        return Err(format!("tune requires at least one --param key=val\n{PERSONA_USAGE}"));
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
    let body = client.post_json("/api/persona", Some(&Value::Object(payload))).await?;
    if json_mode {
        println!("{}", serde_json::to_string_pretty(&body).unwrap_or_default());
        return Ok(());
    }
    let id = body.pointer("/active/id").and_then(Value::as_str).unwrap_or("default");
    let name = body.pointer("/active/name").and_then(Value::as_str).unwrap_or("");
    let voice = body.pointer("/active/voice").and_then(Value::as_str).unwrap_or("");
    let changed = body.get("changed").and_then(Value::as_bool).unwrap_or(false);
    println!(
        "{}: {id} ({name}, voice={voice})",
        if changed { "Switched persona" } else { "Persona unchanged" }
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| v.to_string()).collect()
    }

    #[test]
    fn parses_memory_cli_args() {
        assert_eq!(
            parse_memory_args(&s(&[])).unwrap(),
            MemoryCmd::List {
                show_all: false,
                url: None,
                json_mode: false,
            }
        );
        assert_eq!(
            parse_memory_args(&s(&["--all", "--json", "http://pb62:9123"])).unwrap(),
            MemoryCmd::List {
                show_all: true,
                url: Some("http://pb62:9123".into()),
                json_mode: true,
            }
        );
        assert_eq!(
            parse_memory_args(&s(&["list", "--all", "--url=http://pb62:9123"])).unwrap(),
            MemoryCmd::List {
                show_all: true,
                url: Some("http://pb62:9123".into()),
                json_mode: false,
            }
        );
        assert_eq!(
            parse_memory_args(&s(&["search", "--json", "coffee", "morning", "--url", "http://pb62:9123"])).unwrap(),
            MemoryCmd::Search {
                query: "coffee morning".into(),
                url: Some("http://pb62:9123".into()),
                json_mode: true,
            }
        );
        assert_eq!(
            parse_memory_args(&s(&["add", "Likes", "oolong", "tea"])).unwrap(),
            MemoryCmd::Add {
                note: "Likes oolong tea".into(),
                tier: None,
                url: None,
                json_mode: false,
            }
        );
        assert_eq!(
            parse_memory_args(&s(&["add", "--tier", "preference", "Never", "apologize"])).unwrap(),
            MemoryCmd::Add {
                note: "Never apologize".into(),
                tier: Some("preference".into()),
                url: None,
                json_mode: false,
            }
        );
        assert_eq!(
            parse_memory_args(&s(&["consolidate", "--apply", "--json"])).unwrap(),
            MemoryCmd::Consolidate {
                apply: true,
                url: None,
                json_mode: true,
            }
        );
        assert_eq!(
            parse_memory_args(&s(&["forget", "coffee", "--json"])).unwrap(),
            MemoryCmd::Forget {
                query: "coffee".into(),
                url: None,
                json_mode: true,
            }
        );
        assert!(parse_memory_args(&s(&["search"])).is_err());
        assert!(parse_memory_args(&s(&["add", "--json"])).is_err());
        assert!(parse_memory_args(&s(&["forget"])).is_err());
        assert!(parse_memory_args(&s(&["--bogus"])).is_err());
    }

    #[test]
    fn formats_memory_list_with_ebbinghaus_decay_and_search() {
        let now = 1_700_000_000_000i64;
        let records = vec![
            MemoryRecord {
                note: "Prefers black coffee".into(),
                norm_key: "prefers black coffee".into(),
                source: "runtime".into(),
                created_at_ms: now - 30 * 86_400_000,
                deleted_at_ms: None,
                last_seen_ms: now - 30 * 86_400_000,
                hits: 1,
                strength: 1.0,
                tier: "working".into(),
            },
            MemoryRecord {
                note: "Lives in Hangzhou".into(),
                norm_key: "lives in hangzhou".into(),
                source: "scm".into(),
                created_at_ms: now - 3_600_000,
                deleted_at_ms: None,
                last_seen_ms: now - 3_600_000,
                hits: 3,
                strength: 3.0,
                tier: "profile".into(),
            },
        ];

        let active = format_memory_table(&records, false, None, now);
        assert!(active.contains("SCORE"));
        assert!(active.contains("Lives in Hangzhou"));
        assert!(!active.contains("Prefers black coffee"));
        assert!(active.contains("1 fading memories hidden; pass --all to show"));

        let all = format_memory_table(&records, true, None, now);
        assert!(all.contains("Lives in Hangzhou"));
        assert!(all.contains("[fading] Prefers black coffee"));
        assert!(!all.contains("hidden;"));
        assert!(all.find("Lives in Hangzhou").unwrap() < all.find("Prefers black coffee").unwrap());

        let found = format_memory_table(&records, true, Some("coffee"), now);
        assert!(found.contains("[fading] Prefers black coffee"));
        assert!(!found.contains("Lives in Hangzhou"));
    }

    #[test]
    fn parses_ask_cli_args() {
        assert_eq!(
            parse_ask_args(&s(&["what", "is", "the", "weather"])).unwrap(),
            ("what is the weather".into(), None, false)
        );
        assert_eq!(
            parse_ask_args(&s(&["--json", "--url", "http://pb62:9123", "list", "memories"])).unwrap(),
            ("list memories".into(), Some("http://pb62:9123".into()), true)
        );
        assert!(parse_ask_args(&s(&[])).is_err());
    }
}
