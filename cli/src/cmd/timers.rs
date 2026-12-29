use crate::cli::{extract_url_flags, now_ms, split_json_and_terms, CliClient};
use serde_json::{json, Value};

const TIMERS_USAGE: &str = "\
Usage:
  mayphus timers [list] [--all] [--json] [--url URL] [URL]
  mayphus timers set [--kind timer|alarm|reminder] [--in SEC|MINm] [--at HH:MM] [LABEL...] [--json] [--url URL]
  mayphus timers cancel [QUERY...] [--json] [--url URL]
  mayphus timers snooze [QUERY...] [--minutes N] [--json] [--url URL]";

pub(crate) fn format_timers_table(timers: &[Value], now: i64, tz: i64) -> String {
    if timers.is_empty() {
        return "No active timers.\n".to_string();
    }
    let mut out = format!("{:<9} {:<9} {:<8} {:<10} LABEL\n", "KIND", "STATUS", "AT", "LEFT");
    for t in timers {
        let kind = t.get("kind").and_then(Value::as_str).unwrap_or("timer");
        let status = t.get("status").and_then(Value::as_str).unwrap_or("?");
        let fire_ms = t.get("fireAtMs").and_then(Value::as_i64).unwrap_or(0);
        let label = t.get("label").and_then(Value::as_str).unwrap_or("");
        let at = mayphus_tools::timers::format_local_hhmm(fire_ms, tz);
        let left = if status == "active" {
            mayphus_tools::timers::format_remaining(fire_ms - now)
        } else {
            "-".into()
        };
        out.push_str(&format!("{kind:<9} {status:<9} {at:<8} {left:<10} {label}\n"));
    }
    out
}

pub(crate) fn parse_in_duration(raw: &str) -> Result<(Option<u64>, Option<f64>), String> {
    let v = raw.trim();
    if let Some(m) = v.strip_suffix('m').or_else(|| v.strip_suffix('M')) {
        let mins = m
            .parse::<f64>()
            .map_err(|_| format!("invalid duration '{v}'"))?;
        Ok((None, Some(mins)))
    } else if let Some(h) = v.strip_suffix('h').or_else(|| v.strip_suffix('H')) {
        let hrs = h
            .parse::<f64>()
            .map_err(|_| format!("invalid duration '{v}'"))?;
        Ok((None, Some(hrs * 60.0)))
    } else {
        let s = v.trim_end_matches(['s', 'S']);
        let secs = s
            .parse::<u64>()
            .map_err(|_| format!("invalid duration '{v}'"))?;
        Ok((Some(secs), None))
    }
}

pub async fn run_timers_cli(args: &[String]) -> Result<(), String> {
    let (rest, mut url) = extract_url_flags(args, TIMERS_USAGE)?;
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
                let timers = body
                    .get("timers")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                print!(
                    "{}",
                    format_timers_table(&timers, now_ms(), mayphus::config::tz_offset_secs())
                );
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
                        kind = rest
                            .get(i + 1)
                            .cloned()
                            .ok_or_else(|| format!("missing --kind\n{TIMERS_USAGE}"))?;
                        i += 2;
                    }
                    "--in" => {
                        let v = rest
                            .get(i + 1)
                            .ok_or_else(|| format!("missing --in\n{TIMERS_USAGE}"))?;
                        let (s, m) = parse_in_duration(v)?;
                        in_seconds = s;
                        in_minutes = m;
                        i += 2;
                    }
                    "--at" => {
                        at = Some(
                            rest.get(i + 1)
                                .cloned()
                                .ok_or_else(|| format!("missing --at\n{TIMERS_USAGE}"))?,
                        );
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
                let hhmm = mayphus_tools::timers::format_local_hhmm(
                    fire_ms,
                    mayphus::config::tz_offset_secs(),
                );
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
                        let v = rest
                            .get(i + 1)
                            .ok_or_else(|| format!("missing --minutes\n{TIMERS_USAGE}"))?;
                        minutes = v
                            .parse::<u64>()
                            .map_err(|_| format!("invalid --minutes '{v}'"))?;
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
