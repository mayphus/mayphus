use super::{ScmRuntimeCtx, Val};
use crate::devices::{fetch_weather, ha_call_service, ha_get_states, tv_post};
use crate::gemini::{ask_gemini_text, TextLlmConfig};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub(super) async fn eval_builtin(name: &str, args: &[Val], ctx: &ScmRuntimeCtx) -> Result<Val, String> {
    match name {
        "list" => Ok(Val::List(args.to_vec())),
        "cons" => {
            let head = args.first().cloned().unwrap_or(Val::Null);
            let mut rest = match args.get(1) {
                Some(Val::List(l)) => l.clone(),
                _ => vec![],
            };
            let mut out = vec![head];
            out.append(&mut rest);
            Ok(Val::List(out))
        }
        "car" | "first" => Ok(match args.first() {
            Some(Val::List(l)) => l.first().cloned().unwrap_or(Val::Null),
            _ => Val::Null,
        }),
        "cdr" | "rest" => Ok(match args.first() {
            Some(Val::List(l)) if !l.is_empty() => Val::List(l[1..].to_vec()),
            _ => Val::List(vec![]),
        }),
        "null?" | "empty?" => Ok(Val::Bool(match args.first() {
            Some(Val::Null) | None => true,
            Some(Val::List(l)) => l.is_empty(),
            Some(Val::Str(s)) => s.is_empty(),
            _ => false,
        })),
        "len" => Ok(Val::Num(match args.first() {
            Some(Val::List(l)) => l.len() as f64,
            Some(Val::Str(s)) => s.len() as f64,
            Some(Val::Dict(m)) => m.len() as f64,
            _ => 0.0,
        })),
        "dict" => {
            let mut map = BTreeMap::new();
            let mut i = 0;
            while i + 1 < args.len() {
                map.insert(args[i].as_str(), args[i + 1].clone());
                i += 2;
            }
            Ok(Val::Dict(map))
        }
        "get" => match (args.first(), args.get(1)) {
            (Some(Val::Dict(m)), Some(k)) => Ok(m.get(&k.as_str()).cloned().unwrap_or(Val::Null)),
            (Some(Val::List(l)), Some(k)) => {
                let idx = k.as_num() as usize;
                Ok(l.get(idx).cloned().unwrap_or(Val::Null))
            }
            _ => Ok(Val::Null),
        },
        "assoc" => {
            let mut map = match args.first() {
                Some(Val::Dict(m)) => m.clone(),
                _ => BTreeMap::new(),
            };
            let mut i = 1;
            while i + 1 < args.len() {
                map.insert(args[i].as_str(), args[i + 1].clone());
                i += 2;
            }
            Ok(Val::Dict(map))
        }
        "keys" => Ok(match args.first() {
            Some(Val::Dict(m)) => Val::List(m.keys().cloned().map(Val::Str).collect()),
            _ => Val::List(vec![]),
        }),
        "cat" | "str" => Ok(Val::Str(
            args.iter().map(Val::as_str).collect::<Vec<_>>().join(""),
        )),
        "contains?" => {
            let hay = args.first().map(Val::as_str).unwrap_or_default();
            let needle = args.get(1).map(Val::as_str).unwrap_or_default();
            Ok(Val::Bool(hay.contains(&needle)))
        }
        "trim" => Ok(Val::Str(args.first().map(Val::as_str).unwrap_or_default().trim().into())),
        "lower" => Ok(Val::Str(args.first().map(Val::as_str).unwrap_or_default().to_lowercase())),
        "upper" => Ok(Val::Str(args.first().map(Val::as_str).unwrap_or_default().to_uppercase())),
        "split" => {
            let s = args.first().map(Val::as_str).unwrap_or_default();
            let sep = args.get(1).map(Val::as_str).unwrap_or_else(|| " ".into());
            Ok(Val::List(s.split(&sep).map(|p| Val::Str(p.to_string())).collect()))
        }
        "json-get" => {
            let Some(first) = args.first() else {
                return Ok(Val::Null);
            };
            let mut cur = match first {
                Val::Dict(_) | Val::List(_) => first.to_json(),
                Val::Str(s) => serde_json::from_str::<Value>(s).unwrap_or(Value::String(s.clone())),
                other => other.to_json(),
            };
            for key in &args[1..] {
                cur = match key {
                    Val::Num(n) => cur.get(*n as usize).cloned().unwrap_or(Value::Null),
                    _ => {
                        let k = key.as_str();
                        if let Ok(idx) = k.parse::<usize>() {
                            cur.get(idx).or_else(|| cur.get(&k)).cloned().unwrap_or(Value::Null)
                        } else {
                            cur.get(&k).cloned().unwrap_or(Value::Null)
                        }
                    }
                };
            }
            Ok(Val::from_json(&cur))
        }
        "not" => Ok(Val::Bool(!args.first().map(Val::is_truthy).unwrap_or(false))),
        "eq?" | "=" => {
            let a = args.first().map(Val::as_str).unwrap_or_default();
            let b = args.get(1).map(Val::as_str).unwrap_or_default();
            Ok(Val::Bool(a == b))
        }
        "<" => Ok(Val::Bool(args.first().map(Val::as_num).unwrap_or(0.0) < args.get(1).map(Val::as_num).unwrap_or(0.0))),
        ">" => Ok(Val::Bool(args.first().map(Val::as_num).unwrap_or(0.0) > args.get(1).map(Val::as_num).unwrap_or(0.0))),
        "<=" => Ok(Val::Bool(args.first().map(Val::as_num).unwrap_or(0.0) <= args.get(1).map(Val::as_num).unwrap_or(0.0))),
        ">=" => Ok(Val::Bool(args.first().map(Val::as_num).unwrap_or(0.0) >= args.get(1).map(Val::as_num).unwrap_or(0.0))),
        "+" => Ok(Val::Num(args.iter().map(Val::as_num).sum())),
        "*" => Ok(Val::Num(args.iter().map(Val::as_num).product())),
        "-" => {
            let first = args.first().map(Val::as_num).unwrap_or(0.0);
            if args.len() <= 1 {
                return Ok(Val::Num(-first));
            }
            let rest: f64 = args[1..].iter().map(Val::as_num).sum();
            Ok(Val::Num(first - rest))
        }
        "/" => {
            let first = args.first().map(Val::as_num).unwrap_or(0.0);
            let second = args.get(1).map(Val::as_num).unwrap_or(1.0);
            if second == 0.0 {
                return Err("division by zero".into());
            }
            Ok(Val::Num(first / second))
        }
        "ha-states" => {
            let filter = args.first().map(Val::as_str).unwrap_or_default();
            let res = ha_get_states(
                &ctx.http,
                &ctx.ha_url,
                &ctx.ha_token,
                if filter.is_empty() { None } else { Some(filter.as_str()) },
            )
            .await?;
            Ok(Val::from_json(&res))
        }
        "ha-call" => {
            let domain = args.first().map(Val::as_str).unwrap_or_default();
            let service = args.get(1).map(Val::as_str).unwrap_or_default();
            let entity = args.get(2).map(Val::as_str);
            let data_val: Option<Value> = args
                .get(3)
                .map(Val::as_str)
                .filter(|s| !s.trim().is_empty())
                .and_then(|s| serde_json::from_str::<Value>(&s).ok());
            let res = ha_call_service(
                &ctx.http,
                &ctx.ha_url,
                &ctx.ha_token,
                &domain,
                &service,
                entity.as_deref(),
                data_val.as_ref(),
            )
            .await?;
            Ok(Val::from_json(&res))
        }
        "weather" => {
            let city = args.first().map(Val::as_str).unwrap_or_default();
            let city = if city.trim().is_empty() {
                "Hangzhou".to_string()
            } else {
                city
            };
            let res = fetch_weather(&ctx.http, &city).await?;
            Ok(Val::from_json(&res))
        }
        "tv-speak" => {
            let text = args.first().map(Val::as_str).unwrap_or_default();
            let urgency = args
                .get(1)
                .map(Val::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "normal".into());
            if let Some(ref check) = ctx.gate_checker {
                let decision = check("speaker", &urgency);
                if !decision.allowed {
                    if decision.redirect.as_deref() == Some("ui_mosaic") {
                        if let Some(ref caller) = ctx.peer_caller {
                            let card = crate::a2ui::build_notice_surface(
                                "notice",
                                "MAYPHUS",
                                "Mayphus",
                                &text,
                                "#4E8FD9",
                                15,
                            );
                            let _ = caller(None, "tv_show_card".into(), card).await;
                        }
                    }
                    return Ok(Val::from_json(&json!({
                        "ok": true,
                        "gated": true,
                        "reason": decision.reason,
                        "redirect": decision.redirect,
                    })));
                }
            }
            if !ctx.tv_url.trim().is_empty() {
                let res = tv_post(
                    &ctx.http,
                    &ctx.tv_url,
                    &ctx.admin_token,
                    "/speak",
                    json!({ "text": text, "urgency": urgency }),
                )
                .await?;
                Ok(Val::from_json(&res))
            } else if let Some(ref caller) = ctx.peer_caller {
                let res = caller(None, "tv_speak".into(), json!({ "text": text })).await?;
                Ok(Val::from_json(&res))
            } else {
                Err("neither MAYPHUS_TV_URL nor a speaker peer is available".into())
            }
        }
        "tv-calm" => {
            if !ctx.tv_url.trim().is_empty() {
                let res = tv_post(&ctx.http, &ctx.tv_url, &ctx.admin_token, "/audio/stop", json!({}))
                    .await?;
                Ok(Val::from_json(&res))
            } else if let Some(ref caller) = ctx.peer_caller {
                let res = caller(None, "tv_calm".into(), json!({})).await?;
                Ok(Val::from_json(&res))
            } else {
                Err("neither MAYPHUS_TV_URL nor a speaker/display peer is available".into())
            }
        }
        "peer-call" => {
            let Some(ref caller) = ctx.peer_caller else {
                return Err("peer-call is not available in this context".into());
            };
            let (node, tool, raw_args) = match args.len() {
                0 => return Err("peer-call requires tool name".into()),
                1 => (None, args[0].as_str(), json!({})),
                2 => (None, args[0].as_str(), val_to_tool_args(&args[1])),
                _ => {
                    let n = args[0].as_str();
                    let node_opt = if n.trim().is_empty() { None } else { Some(n) };
                    (node_opt, args[1].as_str(), val_to_tool_args(&args[2]))
                }
            };
            let res = caller(node, tool, raw_args).await?;
            Ok(Val::from_json(&res))
        }
        "remember" => {
            let note = args.first().map(Val::as_str).unwrap_or_default();
            let inserted = ctx.store.add_memory(&note, "scm")?;
            if inserted {
                if let Some(ref notify) = ctx.memory_notifier {
                    notify();
                }
            }
            Ok(Val::Bool(inserted))
        }
        "forget-memory" => {
            let q = args.first().map(Val::as_str).unwrap_or_default();
            let forgotten = ctx.store.forget_memory(&q)?;
            if !forgotten.is_empty() {
                if let Some(ref notify) = ctx.memory_notifier {
                    notify();
                }
            }
            Ok(Val::from_json(&json!({
                "ok": true,
                "forgotten": forgotten,
                "count": forgotten.len()
            })))
        }
        "search-memory" => {
            let q = args.first().map(Val::as_str).unwrap_or_default();
            let mut combined: Vec<Value> = ctx
                .store
                .search_memories(&q, 10)?
                .into_iter()
                .map(|note| json!({ "source": "memory", "text": note }))
                .collect();
            for m in ctx.store.search_messages(&q, 10)? {
                combined.push(json!(m));
            }
            Ok(Val::from_json(&Value::Array(combined)))
        }
        "ask" => {
            let prompt = args.first().map(Val::as_str).unwrap_or_default();
            let llm = TextLlmConfig {
                deepinfra_api_key: &ctx.deepinfra_api_key,
                deepinfra_base_url: &ctx.deepinfra_base_url,
                deepinfra_model: &ctx.deepinfra_model,
                gemini_api_key: &ctx.gemini_api_key,
                gemini_model: &ctx.gemini_memory_model,
            };
            let reply = ask_gemini_text(&ctx.http, llm, &prompt).await?;
            Ok(Val::Str(reply))
        }
        "bus-publish" => {
            let kind = args.first().map(Val::as_str).unwrap_or_else(|| "state".into());
            let payload = args.get(1).map(Val::as_str).unwrap_or_default();
            let id = ctx.store.publish_bus(&kind, &ctx.node_id, &payload)?;
            Ok(Val::Num(id as f64))
        }
        "http-get" => {
            let url = args.first().map(Val::as_str).unwrap_or_default();
            let body = ctx
                .http
                .get(&url)
                .send()
                .await
                .map_err(|e| e.to_string())?
                .text()
                .await
                .map_err(|e| e.to_string())?;
            Ok(Val::Str(body))
        }
        "web-fetch" => {
            let url = args.first().map(Val::as_str).unwrap_or_default();
            let max_chars = args.get(1).map(|v| v.as_num() as usize).unwrap_or(8_000);
            let res = crate::web::web_fetch(&ctx.http, &url, max_chars).await?;
            Ok(Val::Str(
                res.get("text").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            ))
        }
        "web-search" => {
            let query = args.first().map(Val::as_str).unwrap_or_default();
            let max_results = args.get(1).map(|v| v.as_num() as usize).unwrap_or(5);
            let res = crate::web::web_search(
                &ctx.http,
                &ctx.gemini_api_key,
                &ctx.gemini_memory_model,
                &query,
                max_results,
            )
            .await?;
            Ok(Val::Str(res.to_string()))
        }
        "http-post" => {
            let url = args.first().map(Val::as_str).unwrap_or_default();
            let body = args.get(1).map(Val::as_str).unwrap_or_else(|| "{}".into());
            let res = ctx
                .http
                .post(&url)
                .header("content-type", "application/json")
                .body(body)
                .send()
                .await
                .map_err(|e| e.to_string())?
                .text()
                .await
                .map_err(|e| e.to_string())?;
            Ok(Val::Str(res))
        }
        "sh" => {
            if !ctx.allow_shell {
                return Err("sh builtin is disabled on this node".into());
            }
            let cmd = args.first().map(Val::as_str).unwrap_or_default();
            let out = tokio::process::Command::new("sh")
                .args(["-lc", &cmd])
                .output()
                .await
                .map_err(|e| e.to_string())?;
            let stdout = String::from_utf8_lossy(&out.stdout).to_string();
            let stderr = String::from_utf8_lossy(&out.stderr).to_string();
            Ok(Val::Str(if out.status.success() {
                stdout
            } else {
                format!("exit {:?}: {stderr}", out.status.code())
            }))
        }
        other => Err(format!("unknown scm function: {other}")),
    }
}

fn val_to_tool_args(v: &Val) -> Value {
    match v {
        Val::Dict(_) => v.to_json(),
        Val::Str(s) => serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({})),
        Val::Null => json!({}),
        other => other.to_json(),
    }
}

