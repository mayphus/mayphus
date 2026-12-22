use crate::status::{
    default_data_dir, env_or_fallback, format_age, load_node_env_fallbacks, now_ms,
    resolve_status_url, short_rev,
};
use mayphus_core::store::{memory_recall_score_tiered, MemoryRecord, MEMORY_VOICE_MIN_SCORE};
use serde_json::{json, Value};
use std::time::Duration;

const MEMORY_USAGE: &str = "\
Usage:
  mayphus memory [list] [--all] [--json] [--url URL] [URL]
  mayphus memory search <query...> [--json] [--url URL]
  mayphus memory add [--tier preference|profile|working] <note...> [--json] [--url URL]
  mayphus memory forget <query...> [--json] [--url URL]
  mayphus memory consolidate [--apply] [--json] [--url URL]";

const RSI_USAGE: &str = "\
Usage:
  mayphus rsi [status] [--json] [--url URL] [URL]
  mayphus rsi reflect [--json] [--url URL] [URL]
  mayphus rsi rollback [--json] [--url URL] [URL]";

const TIMERS_USAGE: &str = "\
Usage:
  mayphus timers [list] [--all] [--json] [--url URL] [URL]
  mayphus timers set [--kind timer|alarm|reminder] [--in SEC|MINm] [--at HH:MM] [LABEL...] [--json] [--url URL]
  mayphus timers cancel [QUERY...] [--json] [--url URL]
  mayphus timers snooze [QUERY...] [--minutes N] [--json] [--url URL]";

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let clean = s.replace('\n', " ");
    let mut chars = clean.chars();
    let out: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{out}...")
    } else {
        out
    }
}

pub(crate) fn extract_url_flags_with_usage(
    args: &[String],
    usage: &str,
) -> Result<(Vec<String>, Option<String>), String> {
    let mut rest = Vec::new();
    let mut url: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--url" {
            let Some(next) = args.get(i + 1) else {
                return Err(format!("missing value for --url\n{usage}"));
            };
            if url.is_some() {
                return Err(format!("duplicate --url flag\n{usage}"));
            }
            url = Some(next.clone());
            i += 2;
        } else if let Some(val) = arg.strip_prefix("--url=") {
            if val.is_empty() {
                return Err(format!("empty value for --url\n{usage}"));
            }
            if url.is_some() {
                return Err(format!("duplicate --url flag\n{usage}"));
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

fn split_json_and_terms(
    args: &[String],
    usage: &str,
) -> Result<(Vec<String>, bool), String> {
    let mut json_mode = false;
    let mut terms = Vec::new();
    for arg in args {
        if arg == "--json" {
            json_mode = true;
        } else if arg.starts_with('-') {
            return Err(format!("unknown flag: {arg}\n{usage}"));
        } else {
            terms.push(arg.clone());
        }
    }
    Ok((terms, json_mode))
}

fn resolve_target_and_client(
    arg_url: Option<&str>,
    timeout_secs: u64,
) -> Result<(reqwest::Client, String, String), String> {
    let data_dir = default_data_dir();
    let file_env = load_node_env_fallbacks(&data_dir);
    let tok = env_or_fallback("MAYPHUS_ADMIN_TOKEN", &file_env).unwrap_or_default();
    let base = resolve_status_url(arg_url, &file_env);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    Ok((client, tok, base))
}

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
                        tier = Some(mayphus_core::store::normalize_memory_tier(t).to_string());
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
                        tier = Some(mayphus_core::store::normalize_memory_tier(t).to_string());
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

struct ScoredMemory<'a> {
    rec: &'a MemoryRecord,
    score: f64,
    seen_ms: i64,
    fading: bool,
}

fn score_and_sort_memories(records: &[MemoryRecord], now_ms: i64) -> Vec<ScoredMemory<'_>> {
    let mut scored: Vec<ScoredMemory<'_>> = records
        .iter()
        .map(|rec| {
            let seen_ms = if rec.last_seen_ms > 0 {
                rec.last_seen_ms
            } else {
                rec.created_at_ms
            };
            let score = memory_recall_score_tiered(
                &rec.tier,
                &rec.source,
                rec.hits,
                rec.strength,
                seen_ms,
                now_ms,
            );
            ScoredMemory {
                rec,
                score,
                seen_ms,
                fading: score < MEMORY_VOICE_MIN_SCORE,
            }
        })
        .collect();
    scored.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.seen_ms.cmp(&a.seen_ms))
    });
    scored
}

fn filter_memories_by_query<'a>(
    scored: Vec<ScoredMemory<'a>>,
    query: &str,
) -> Vec<ScoredMemory<'a>> {
    let tokens: Vec<String> = query
        .to_lowercase()
        .split_whitespace()
        .map(str::to_string)
        .collect();
    if tokens.is_empty() {
        return scored;
    }
    scored
        .into_iter()
        .filter(|m| {
            let hay = format!("{} {}", m.rec.note, m.rec.source).to_lowercase();
            tokens.iter().all(|tok| hay.contains(tok))
        })
        .collect()
}

fn scored_to_json(items: &[ScoredMemory<'_>]) -> Vec<Value> {
    items
        .iter()
        .map(|m| {
            let mut val = serde_json::to_value(m.rec).unwrap_or_else(|_| json!({}));
            if let Some(obj) = val.as_object_mut() {
                obj.insert("score".into(), json!(m.score));
                obj.insert("fading".into(), json!(m.fading));
            }
            val
        })
        .collect()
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
            let (client, tok, base) = resolve_target_and_client(url.as_deref(), 5)?;
            let mut req = client.get(format!("{base}/api/memory"));
            if !tok.is_empty() {
                req = req.bearer_auth(&tok);
            }
            let res = req
                .send()
                .await
                .map_err(|e| format!("GET {base}/api/memory failed: {e}"))?;
            if !res.status().is_success() {
                return Err(format!("GET {base}/api/memory HTTP {}", res.status()));
            }
            let body: Value = res
                .json()
                .await
                .map_err(|e| format!("invalid /api/memory JSON: {e}"))?;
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
            let (client, tok, base) = resolve_target_and_client(url.as_deref(), 5)?;
            let mut req = client.get(format!("{base}/api/memory"));
            if !tok.is_empty() {
                req = req.bearer_auth(&tok);
            }
            let res = req
                .send()
                .await
                .map_err(|e| format!("GET {base}/api/memory failed: {e}"))?;
            if !res.status().is_success() {
                return Err(format!("GET {base}/api/memory HTTP {}", res.status()));
            }
            let body: Value = res
                .json()
                .await
                .map_err(|e| format!("invalid /api/memory JSON: {e}"))?;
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
            let (client, tok, base) = resolve_target_and_client(url.as_deref(), 5)?;
            let payload = match tier {
                Some(ref t) => json!({ "note": note, "tier": t }),
                None => json!({ "note": note }),
            };
            let mut req = client
                .post(format!("{base}/api/memory"))
                .json(&payload);
            if !tok.is_empty() {
                req = req.bearer_auth(&tok);
            }
            let res = req
                .send()
                .await
                .map_err(|e| format!("POST {base}/api/memory failed: {e}"))?;
            let status = res.status();
            let body: Value = res
                .json()
                .await
                .map_err(|e| format!("invalid /api/memory JSON: {e}"))?;
            if !status.is_success() || body.get("ok").and_then(|v| v.as_bool()) == Some(false) {
                let err = body
                    .get("error")
                    .and_then(|v| v.as_str())
                    .unwrap_or("request failed");
                return Err(format!("POST {base}/api/memory HTTP {status}: {err}"));
            }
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
            let (client, tok, base) = resolve_target_and_client(url.as_deref(), 35)?;
            let mut req = client
                .post(format!("{base}/api/memory/consolidate"))
                .json(&json!({ "apply": apply }));
            if !tok.is_empty() {
                req = req.bearer_auth(&tok);
            }
            let res = req
                .send()
                .await
                .map_err(|e| format!("POST {base}/api/memory/consolidate failed: {e}"))?;
            let status = res.status();
            let body: Value = res
                .json()
                .await
                .map_err(|e| format!("invalid /api/memory/consolidate JSON: {e}"))?;
            if !status.is_success() || body.get("ok").and_then(|v| v.as_bool()) == Some(false) {
                let err = body
                    .get("error")
                    .and_then(|v| v.as_str())
                    .unwrap_or("request failed");
                return Err(format!("POST {base}/api/memory/consolidate HTTP {status}: {err}"));
            }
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
            let (client, tok, base) = resolve_target_and_client(url.as_deref(), 5)?;
            let mut req = client
                .post(format!("{base}/api/memory/forget"))
                .json(&json!({ "query": query }));
            if !tok.is_empty() {
                req = req.bearer_auth(&tok);
            }
            let res = req
                .send()
                .await
                .map_err(|e| format!("POST {base}/api/memory/forget failed: {e}"))?;
            let status = res.status();
            let body: Value = res
                .json()
                .await
                .map_err(|e| format!("invalid /api/memory/forget JSON: {e}"))?;
            if !status.is_success() || body.get("ok").and_then(|v| v.as_bool()) == Some(false) {
                let err = body
                    .get("error")
                    .and_then(|v| v.as_str())
                    .unwrap_or("request failed");
                return Err(format!("POST {base}/api/memory/forget HTTP {status}: {err}"));
            }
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

#[derive(Debug, Clone, PartialEq, Eq)]
enum RsiCmd {
    Status {
        url: Option<String>,
        json_mode: bool,
    },
    Reflect {
        url: Option<String>,
        json_mode: bool,
    },
    Rollback {
        url: Option<String>,
        json_mode: bool,
    },
}

fn parse_rsi_args(args: &[String]) -> Result<RsiCmd, String> {
    let (rest, mut url) = extract_url_flags_with_usage(args, RSI_USAGE)?;
    let Some(first) = rest.first().map(String::as_str) else {
        return Ok(RsiCmd::Status {
            url,
            json_mode: false,
        });
    };

    let parse_tail = |slice: &[String], url: &mut Option<String>| -> Result<bool, String> {
        let mut json_mode = false;
        for arg in slice {
            if arg == "--json" {
                json_mode = true;
            } else if arg.starts_with('-') {
                return Err(format!("unknown flag: {arg}\n{RSI_USAGE}"));
            } else if url.is_none() {
                *url = Some(arg.clone());
            } else {
                return Err(format!("unexpected argument: {arg}\n{RSI_USAGE}"));
            }
        }
        Ok(json_mode)
    };

    match first {
        "status" => {
            let json_mode = parse_tail(&rest[1..], &mut url)?;
            Ok(RsiCmd::Status { url, json_mode })
        }
        "reflect" => {
            let json_mode = parse_tail(&rest[1..], &mut url)?;
            Ok(RsiCmd::Reflect { url, json_mode })
        }
        "rollback" => {
            let json_mode = parse_tail(&rest[1..], &mut url)?;
            Ok(RsiCmd::Rollback { url, json_mode })
        }
        _ => {
            let json_mode = parse_tail(&rest, &mut url)?;
            Ok(RsiCmd::Status { url, json_mode })
        }
    }
}

pub fn format_rsi_status(status: &Value, base_url: &str) -> String {
    let mut out = String::new();
    let rev = status
        .get("brainRev")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let self_evolve = status
        .get("selfEvolve")
        .and_then(|v| v.as_bool())
        .map(|b| if b { "on" } else { "off" })
        .unwrap_or("-");
    let eps_24h = status
        .get("episodes24h")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let fric_24h = status
        .get("avgFriction24h")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);

    out.push_str(&format!("Mayphus RSI ({base_url})\n"));
    out.push_str(&format!(
        "  brain: {}   self_evolve: {self_evolve}   episodes(24h): {eps_24h} (avg friction {fric_24h:.2})\n",
        if rev.is_empty() { "-" } else { short_rev(rev) }
    ));

    if let Some(rs) = status.get("revStats").filter(|v| v.is_object()) {
        let ep_n = rs.get("episodes").and_then(|v| v.as_u64()).unwrap_or(0);
        let avg_f = rs.get("avgFriction").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let err_r = rs.get("toolErrorRate").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let int_r = rs
            .get("interruptionRate")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        out.push_str(&format!(
            "  rev stats: episodes={ep_n}  avg_friction={avg_f:.2}  tool_err={:.0}%  interrupt={:.0}%\n",
            err_r * 100.0,
            int_r * 100.0
        ));
    }

    if let Some(p) = status.get("policy").filter(|v| v.is_object()) {
        let ws = p.get("windowStartHour").and_then(|v| v.as_u64()).unwrap_or(2);
        let we = p.get("windowEndHour").and_then(|v| v.as_u64()).unwrap_or(5);
        let min_ep = p.get("minEpisodes").and_then(|v| v.as_u64()).unwrap_or(5);
        let max_day = p
            .get("maxProposalsPerDay")
            .and_then(|v| v.as_u64())
            .unwrap_or(2);
        let rb = p
            .get("rollbackErrorDelta")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.15);
        out.push_str(&format!(
            "  policy: window={ws:02}:00-{we:02}:00  min_episodes={min_ep}  max_per_day={max_day}  rollback_delta={rb:.2}\n"
        ));
    }

    out.push_str("\nRecent Friction Episodes (48h):\n");
    let friction_eps = status
        .get("frictionEpisodes")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if friction_eps.is_empty() {
        out.push_str("  (none)\n");
    } else {
        for ep in &friction_eps {
            let fr = ep.get("frictionScore").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let nid = ep.get("nodeId").and_then(|v| v.as_str()).unwrap_or("?");
            let errs = ep.get("toolErrors").and_then(|v| v.as_u64()).unwrap_or(0);
            let intr = ep.get("interrupted").and_then(|v| v.as_bool()).unwrap_or(false);
            let lat = ep.get("latencyMs").and_then(|v| v.as_u64()).unwrap_or(0);
            let user_text = ep.get("userText").and_then(|v| v.as_str()).unwrap_or("");
            out.push_str(&format!(
                "  [friction={fr:.2}] node={nid} errs={errs} int={intr} {lat}ms | \"{}\"\n",
                truncate_chars(user_text, 64)
            ));
        }
    }

    out.push_str("\nEvolution Archive:\n");
    let evolutions = status
        .get("evolutions")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if evolutions.is_empty() {
        out.push_str("  (none)\n");
    } else {
        for evo in &evolutions {
            let id = evo.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
            let st = evo.get("status").and_then(|v| v.as_str()).unwrap_or("?");
            let layer = evo.get("layer").and_then(|v| v.as_str()).unwrap_or("?");
            let bf = evo
                .get("baselineFriction")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            let pf = evo
                .get("postFriction")
                .and_then(|v| v.as_f64())
                .map(|v| format!("{v:.2}"))
                .unwrap_or_else(|| "?".into());
            let first_line = evo
                .get("proposal")
                .and_then(|v| v.as_str())
                .and_then(|s| s.lines().find(|l| !l.trim().is_empty()))
                .unwrap_or("")
                .trim();
            out.push_str(&format!(
                "  #{id} [{st}] {layer} friction {bf:.2}->{pf} | {}\n",
                truncate_chars(first_line, 64)
            ));
        }
    }

    out
}

pub async fn run_rsi_cli(args: &[String]) -> Result<(), String> {
    let cmd = parse_rsi_args(args)?;
    match cmd {
        RsiCmd::Status { url, json_mode } => {
            let (client, tok, base) = resolve_target_and_client(url.as_deref(), 5)?;
            let mut req = client.get(format!("{base}/api/rsi/status"));
            if !tok.is_empty() {
                req = req.bearer_auth(&tok);
            }
            let res = req
                .send()
                .await
                .map_err(|e| format!("GET {base}/api/rsi/status failed: {e}"))?;
            if !res.status().is_success() {
                return Err(format!("GET {base}/api/rsi/status HTTP {}", res.status()));
            }
            let body: Value = res
                .json()
                .await
                .map_err(|e| format!("invalid /api/rsi/status JSON: {e}"))?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&body).unwrap_or_default());
            } else {
                print!("{}", format_rsi_status(&body, &base));
            }
        }
        RsiCmd::Reflect { url, json_mode } => {
            let (client, tok, base) = resolve_target_and_client(url.as_deref(), 35)?;
            let mut req = client.post(format!("{base}/api/rsi/reflect"));
            if !tok.is_empty() {
                req = req.bearer_auth(&tok);
            }
            let res = req
                .send()
                .await
                .map_err(|e| format!("POST {base}/api/rsi/reflect failed: {e}"))?;
            let status = res.status();
            let body: Value = res
                .json()
                .await
                .map_err(|e| format!("invalid /api/rsi/reflect JSON: {e}"))?;
            if !status.is_success() {
                let err = body
                    .get("error")
                    .and_then(|v| v.as_str())
                    .unwrap_or("request failed");
                return Err(format!("POST {base}/api/rsi/reflect HTTP {status}: {err}"));
            }
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&body).unwrap_or_default());
            } else {
                let st = body.get("status").and_then(|v| v.as_str()).unwrap_or("ok");
                let mut line = format!("RSI reflect: {st}");
                if let Some(id) = body.get("evolutionId").and_then(|v| v.as_i64()) {
                    line.push_str(&format!(" (evolution #{id})"));
                }
                if let Some(rev) = body.get("rev").and_then(|v| v.as_str()) {
                    line.push_str(&format!(" rev={}", short_rev(rev)));
                }
                println!("{line}");
                if let Some(fails) = body.pointer("/eval/failures").and_then(|v| v.as_array()) {
                    for f in fails {
                        if let Some(msg) = f.as_str() {
                            println!("  - {msg}");
                        }
                    }
                }
            }
        }
        RsiCmd::Rollback { url, json_mode } => {
            let (client, tok, base) = resolve_target_and_client(url.as_deref(), 10)?;
            let mut req = client.post(format!("{base}/api/rsi/rollback"));
            if !tok.is_empty() {
                req = req.bearer_auth(&tok);
            }
            let res = req
                .send()
                .await
                .map_err(|e| format!("POST {base}/api/rsi/rollback failed: {e}"))?;
            let status = res.status();
            let body: Value = res
                .json()
                .await
                .map_err(|e| format!("invalid /api/rsi/rollback JSON: {e}"))?;
            if !status.is_success() || body.get("ok").and_then(|v| v.as_bool()) == Some(false) {
                let err = body
                    .get("error")
                    .and_then(|v| v.as_str())
                    .unwrap_or("rollback failed");
                return Err(format!("POST {base}/api/rsi/rollback: {err}"));
            }
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&body).unwrap_or_default());
            } else {
                let id = body.get("evolutionId").and_then(|v| v.as_i64()).unwrap_or(0);
                let restored = body
                    .get("restoredRev")
                    .and_then(|v| v.as_str())
                    .map(short_rev)
                    .unwrap_or("-");
                println!("Rolled back evolution #{id} -> restored rev {restored}");
            }
        }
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
            let (client, tok, base) = resolve_target_and_client(url.as_deref(), 5)?;
            let endpoint = if show_all {
                format!("{base}/api/timers?all=1")
            } else {
                format!("{base}/api/timers")
            };
            let mut req = client.get(&endpoint);
            if !tok.is_empty() {
                req = req.bearer_auth(&tok);
            }
            let res = req.send().await.map_err(|e| format!("GET {endpoint} failed: {e}"))?;
            if !res.status().is_success() {
                return Err(format!("GET {endpoint} HTTP {}", res.status()));
            }
            let body: Value = res.json().await.map_err(|e| format!("invalid JSON: {e}"))?;
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&body).unwrap_or_default());
            } else {
                let timers = body.get("timers").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                if timers.is_empty() {
                    println!("No active timers.");
                } else {
                    let now = now_ms();
                    let tz = mayphus_core::config::tz_offset_secs();
                    println!("{:<9} {:<9} {:<8} {:<10} {}", "KIND", "STATUS", "AT", "LEFT", "LABEL");
                    for t in timers {
                        let kind = t.get("kind").and_then(|v| v.as_str()).unwrap_or("timer");
                        let status = t.get("status").and_then(|v| v.as_str()).unwrap_or("?");
                        let fire_ms = t.get("fireAtMs").and_then(|v| v.as_i64()).unwrap_or(0);
                        let label = t.get("label").and_then(|v| v.as_str()).unwrap_or("");
                        let at = mayphus_core::timers::format_local_hhmm(fire_ms, tz);
                        let left = if status == "active" {
                            mayphus_core::timers::format_remaining(fire_ms - now)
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
            let (client, tok, base) = resolve_target_and_client(url.as_deref(), 5)?;
            let payload = json!({
                "kind": kind,
                "label": label_parts.join(" "),
                "inSeconds": in_seconds,
                "inMinutes": in_minutes,
                "at": at,
            });
            let mut req = client.post(format!("{base}/api/timers")).json(&payload);
            if !tok.is_empty() {
                req = req.bearer_auth(&tok);
            }
            let res = req.send().await.map_err(|e| format!("POST /api/timers failed: {e}"))?;
            let status = res.status();
            let body: Value = res.json().await.map_err(|e| format!("invalid JSON: {e}"))?;
            if !status.is_success() || body.get("ok").and_then(|v| v.as_bool()) == Some(false) {
                let err = body.get("error").and_then(|v| v.as_str()).unwrap_or("request failed");
                return Err(format!("POST /api/timers HTTP {status}: {err}"));
            }
            if json_mode {
                println!("{}", serde_json::to_string_pretty(&body).unwrap_or_default());
            } else if let Some(t) = body.get("timer") {
                let k = t.get("kind").and_then(|v| v.as_str()).unwrap_or("timer");
                let lbl = t.get("label").and_then(|v| v.as_str()).unwrap_or("");
                let fire_ms = t.get("fireAtMs").and_then(|v| v.as_i64()).unwrap_or(0);
                let hhmm = mayphus_core::timers::format_local_hhmm(fire_ms, mayphus_core::config::tz_offset_secs());
                println!("Set {k}: '{lbl}' for {hhmm}");
            }
        }
        "cancel" => {
            let (terms, json_mode) = split_json_and_terms(&rest[1..], TIMERS_USAGE)?;
            let query = terms.join(" ");
            let (client, tok, base) = resolve_target_and_client(url.as_deref(), 5)?;
            let mut req = client.post(format!("{base}/api/timers/cancel")).json(&json!({ "query": query }));
            if !tok.is_empty() {
                req = req.bearer_auth(&tok);
            }
            let res = req.send().await.map_err(|e| format!("POST /api/timers/cancel failed: {e}"))?;
            let status = res.status();
            let body: Value = res.json().await.map_err(|e| format!("invalid JSON: {e}"))?;
            if !status.is_success() || body.get("ok").and_then(|v| v.as_bool()) == Some(false) {
                let err = body.get("error").and_then(|v| v.as_str()).unwrap_or("request failed");
                return Err(format!("POST /api/timers/cancel HTTP {status}: {err}"));
            }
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
            let (client, tok, base) = resolve_target_and_client(url.as_deref(), 5)?;
            let mut req = client
                .post(format!("{base}/api/timers/snooze"))
                .json(&json!({ "query": terms.join(" "), "minutes": minutes }));
            if !tok.is_empty() {
                req = req.bearer_auth(&tok);
            }
            let res = req.send().await.map_err(|e| format!("POST /api/timers/snooze failed: {e}"))?;
            let status = res.status();
            let body: Value = res.json().await.map_err(|e| format!("invalid JSON: {e}"))?;
            if !status.is_success() || body.get("ok").and_then(|v| v.as_bool()) == Some(false) {
                let err = body.get("error").and_then(|v| v.as_str()).unwrap_or("request failed");
                return Err(format!("POST /api/timers/snooze HTTP {status}: {err}"));
            }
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
    let mut cfg = mayphus_core::config::NodeConfig::from_env();
    if cfg.deepinfra_api_key.trim().is_empty() {
        if let Some(k) = env_or_fallback("DEEPINFRA_API_KEY", &file_env) {
            cfg.deepinfra_api_key = k;
        }
    }
    if cfg.gemini_api_key.trim().is_empty() {
        if let Some(k) = env_or_fallback("GEMINI_API_KEY", &file_env)
            .or_else(|| env_or_fallback("GOOGLE_API_KEY", &file_env))
        {
            cfg.gemini_api_key = k;
        }
    }
    if let Some(u) = env_or_fallback("MAYPHUS_DEEPINFRA_BASE_URL", &file_env) {
        cfg.deepinfra_base_url = u;
    }
    if let Some(m) = env_or_fallback("MAYPHUS_DEEPINFRA_MODEL", &file_env) {
        cfg.deepinfra_model = m;
    }
    if let Some(m) = env_or_fallback("MAYPHUS_GEMINI_MEMORY_MODEL", &file_env) {
        cfg.gemini_memory_model = m;
    }
    let llm = mayphus_core::gemini::TextLlmConfig {
        deepinfra_api_key: &cfg.deepinfra_api_key,
        deepinfra_base_url: &cfg.deepinfra_base_url,
        deepinfra_model: &cfg.deepinfra_model,
        gemini_api_key: &cfg.gemini_api_key,
        gemini_model: &cfg.gemini_memory_model,
    };
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let report = mayphus_core::memory_eval::run_memory_eval(&client, llm).await?;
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
    fn parses_rsi_cli_args() {
        assert_eq!(
            parse_rsi_args(&s(&[])).unwrap(),
            RsiCmd::Status {
                url: None,
                json_mode: false,
            }
        );
        assert_eq!(
            parse_rsi_args(&s(&["status", "--json", "http://pb62:9123"])).unwrap(),
            RsiCmd::Status {
                url: Some("http://pb62:9123".into()),
                json_mode: true,
            }
        );
        assert_eq!(
            parse_rsi_args(&s(&["reflect", "--url=http://pb62:9123", "--json"])).unwrap(),
            RsiCmd::Reflect {
                url: Some("http://pb62:9123".into()),
                json_mode: true,
            }
        );
        assert_eq!(
            parse_rsi_args(&s(&["rollback", "--url", "http://pb62:9123"])).unwrap(),
            RsiCmd::Rollback {
                url: Some("http://pb62:9123".into()),
                json_mode: false,
            }
        );
        assert!(parse_rsi_args(&s(&["--bogus"])).is_err());
        assert!(parse_rsi_args(&s(&["reflect", "a", "b"])).is_err());
    }

    #[test]
    fn formats_rsi_status_with_friction_and_evolutions() {
        let status = json!({
            "brainRev": "abcdef1234567890",
            "selfEvolve": true,
            "episodes24h": 12,
            "avgFriction24h": 0.25,
            "revStats": {
                "brainRev": "abcdef1234567890",
                "episodes": 8,
                "avgFriction": 0.22,
                "toolErrorRate": 0.125,
                "interruptionRate": 0.25
            },
            "policy": {
                "windowStartHour": 2,
                "windowEndHour": 5,
                "minEpisodes": 5,
                "maxProposalsPerDay": 2,
                "rollbackErrorDelta": 0.15
            },
            "frictionEpisodes": [
                {
                    "frictionScore": 0.65,
                    "nodeId": "echo-dot",
                    "toolErrors": 1,
                    "interrupted": true,
                    "latencyMs": 3200,
                    "userText": "把客厅灯调暗一点"
                }
            ],
            "evolutions": [
                {
                    "id": 4,
                    "status": "applied",
                    "layer": "auto_apply",
                    "baselineFriction": 0.30,
                    "postFriction": 0.18,
                    "proposal": "(prompt voice \"Reply in one concise sentence.\")\n(fact x 1)"
                }
            ]
        });

        let rendered = format_rsi_status(&status, "http://pb62:9123");
        assert!(rendered.contains("Mayphus RSI (http://pb62:9123)"));
        assert!(rendered.contains("brain: abcdef12   self_evolve: on   episodes(24h): 12 (avg friction 0.25)"));
        assert!(rendered.contains("rev stats: episodes=8  avg_friction=0.22  tool_err=12%  interrupt=25%")
            || rendered.contains("rev stats: episodes=8  avg_friction=0.22  tool_err=13%  interrupt=25%"));
        assert!(rendered.contains("policy: window=02:00-05:00  min_episodes=5  max_per_day=2  rollback_delta=0.15"));
        assert!(rendered.contains("[friction=0.65] node=echo-dot errs=1 int=true 3200ms | \"把客厅灯调暗一点\""));
        assert!(rendered.contains("#4 [applied] auto_apply friction 0.30->0.18 | (prompt voice \"Reply in one concise sentence.\")"));
    }
}
