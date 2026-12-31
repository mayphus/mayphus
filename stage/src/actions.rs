use crate::a2ui::*;
use mayphus::config::tz_offset_secs;
use mayphus::node::{now_unix_ms, AppState};
use serde_json::{json, Value};

pub async fn execute_a2ui_action(state: &AppState, name: &str, context: &Value) -> Value {
    let action_name = name.trim();
    if !is_safe_ui_action(action_name) {
        return json!({ "ok": false, "error": "action not allowed from UI" });
    }
    match action_name {
        "dismiss" => json!({ "ok": true, "clearCard": true }),
        "agent" => {
            let task = context.get("task").and_then(Value::as_str).unwrap_or("").trim();
            if task.is_empty() {
                return json!({ "ok": false, "error": "task is required" });
            }
            let res = mayphus::agent::run_agent_turn(state, task).await;
            let mut out = json!({
                "ok": res.ok,
                "reply": res.reply,
            });
            if let Some(card) = res.a2ui_card {
                out["card"] = card;
            }
            if res.clear_card {
                out["clearCard"] = json!(true);
            }
            if let Some(err) = res.error {
                out["error"] = json!(err);
            }
            out
        }
        "timer" => {
            let op = context.get("action").and_then(|v| v.as_str()).unwrap_or("").trim();
            let query = context
                .get("query")
                .or_else(|| context.get("timerId"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            match op {
                "snooze" => {
                    let minutes = context
                        .get("minutes")
                        .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                        .unwrap_or(5);
                    match state.store.snooze_timer(query, minutes) {
                        Ok(Some(timer)) => {
                            let st_bg = state.clone();
                            tokio::spawn(async move {
                                mayphus::mesh::broadcast_and_sync(st_bg, mayphus::mesh::SyncKind::Timers).await;
                            });
                            let card =
                                build_timer_surface(&timer, now_unix_ms(), tz_offset_secs(), false);
                            json!({ "ok": true, "timer": timer, "card": card })
                        }
                        Ok(None) => json!({ "ok": false, "error": "no matching timer to snooze" }),
                        Err(e) => json!({ "ok": false, "error": e }),
                    }
                }
                "cancel" => match state.store.cancel_timers(query) {
                    Ok(cancelled) => {
                        if !cancelled.is_empty() {
                            let st_bg = state.clone();
                            tokio::spawn(async move {
                                mayphus::mesh::broadcast_and_sync(st_bg, mayphus::mesh::SyncKind::Timers).await;
                            });
                        }
                        json!({ "ok": true, "cancelled": cancelled, "count": cancelled.len(), "clearCard": true })
                    }
                    Err(e) => json!({ "ok": false, "error": e }),
                },
                other => json!({ "ok": false, "error": format!("unsupported timer action: {other}") }),
            }
        }
        other => {
            let mut res = if let Some(module) = state.modules.iter().find(|m| m.handles(other)) {
                module.execute(state, other, context).await
            } else {
                state.invoke_tool(None, other, context, None).await
            };
            if res.get("ok").and_then(|v| v.as_bool()) == Some(true)
                && res.get("clearCard").and_then(|v| v.as_bool()) != Some(true)
            {
                if let Some(card) = state.ui.build_tool_card(other, &res) {
                    if let Some(obj) = res.as_object_mut() {
                        obj.entry("card").or_insert(card);
                    }
                }
            }
            res
        }
    }
}

