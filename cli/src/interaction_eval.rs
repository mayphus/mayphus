use mayphus_core::agent::run_agent_turn;
use mayphus_core::config::NodeConfig;
use mayphus_core::node::{AppState, DisplayHandle, NodeDiagnostics, ToolExecutor};
use mayphus_core::profile::AgentProfile;
use mayphus_core::store::NodeStore;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::RwLock;

#[derive(Debug, Clone)]
pub enum InteractionExpectation {
    WeatherCard,
    DynamicCard,
    TimerCard,
    ToolCalled {
        tool: &'static str,
        arg_int_eq: Option<(&'static str, i64)>,
    },
    QuietNoCard,
}

#[derive(Debug, Clone)]
pub struct InteractionEvalCase {
    pub id: &'static str,
    pub prompt: &'static str,
    pub initial_lamp_on: bool,
    pub expect: InteractionExpectation,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InteractionCaseResult {
    pub id: String,
    pub prompt: String,
    pub passed: bool,
    pub reason: String,
    pub tools_called: Vec<String>,
    pub card_kind: Option<String>,
    pub reply: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InteractionEvalReport {
    pub passed: usize,
    pub total: usize,
    pub cases: Vec<InteractionCaseResult>,
}

pub fn golden_interaction_cases() -> Vec<InteractionEvalCase> {
    vec![
        InteractionEvalCase {
            id: "wx_en",
            prompt: "What's the weather right now?",
            initial_lamp_on: true,
            expect: InteractionExpectation::WeatherCard,
        },
        InteractionEvalCase {
            id: "wx_zh",
            prompt: "今天天气怎么样，显示一下",
            initial_lamp_on: true,
            expect: InteractionExpectation::WeatherCard,
        },
        InteractionEvalCase {
            id: "ui_dashboard",
            prompt: "Show me a status dashboard card for Living Room: temp 23°C, humidity 55%, desk lamp On",
            initial_lamp_on: true,
            expect: InteractionExpectation::DynamicCard,
        },
        InteractionEvalCase {
            id: "lamp_on_en",
            prompt: "Turn on my desk lamp",
            initial_lamp_on: false,
            expect: InteractionExpectation::ToolCalled {
                tool: "mcp_homeassistant_intent__hassturnon",
                arg_int_eq: None,
            },
        },
        InteractionEvalCase {
            id: "lamp_off_en",
            prompt: "Turn off the desk lamp",
            initial_lamp_on: true,
            expect: InteractionExpectation::ToolCalled {
                tool: "mcp_homeassistant_intent__hassturnoff",
                arg_int_eq: None,
            },
        },
        InteractionEvalCase {
            id: "lamp_dim_40",
            prompt: "Set the desk lamp brightness to 40%",
            initial_lamp_on: true,
            expect: InteractionExpectation::ToolCalled {
                tool: "mcp_homeassistant_light__hasslightset",
                arg_int_eq: Some(("brightness", 40)),
            },
        },
        InteractionEvalCase {
            id: "lamp_off_zh",
            prompt: "把书桌台灯关了",
            initial_lamp_on: true,
            expect: InteractionExpectation::ToolCalled {
                tool: "mcp_homeassistant_intent__hassturnoff",
                arg_int_eq: None,
            },
        },
        InteractionEvalCase {
            id: "timer_tea",
            prompt: "Set a 5 minute tea timer",
            initial_lamp_on: true,
            expect: InteractionExpectation::TimerCard,
        },
        InteractionEvalCase {
            id: "quiet_math",
            prompt: "What is 12 times 8?",
            initial_lamp_on: true,
            expect: InteractionExpectation::QuietNoCard,
        },
    ]
}

fn stub_ha_tools() -> Vec<Value> {
    vec![
        json!({
            "name": "mcp_homeassistant_homeassistant__getlivecontext",
            "description": "Provides real-time state of Home Assistant devices. Use domain='light' to inspect lights.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "domain": { "type": "STRING", "description": "Entity domain filter (e.g. 'light')" },
                    "name": { "type": "STRING", "description": "Optional name filter" },
                    "area": { "type": "STRING", "description": "Optional area filter" }
                }
            }
        }),
        json!({
            "name": "mcp_homeassistant_intent__hassturnon",
            "description": "Turns on a smart-home device or light.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "name": { "type": "STRING" },
                    "domain": { "type": "ARRAY", "items": { "type": "STRING" } },
                    "area": { "type": "STRING" }
                }
            }
        }),
        json!({
            "name": "mcp_homeassistant_intent__hassturnoff",
            "description": "Turns off a smart-home device or light.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "name": { "type": "STRING" },
                    "domain": { "type": "ARRAY", "items": { "type": "STRING" } },
                    "area": { "type": "STRING" }
                }
            }
        }),
        json!({
            "name": "mcp_homeassistant_light__hasslightset",
            "description": "Sets the brightness percentage (0-100) or color of a light.",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "name": { "type": "STRING" },
                    "brightness": { "type": "INTEGER", "description": "Brightness 0..100" },
                    "color": { "type": "STRING" }
                }
            }
        }),
    ]
}

fn evaluate_interaction_case(
    case: &InteractionEvalCase,
    ok: bool,
    step_tools: &[String],
    recorded_calls: &[(String, Value)],
    card_kind: Option<&str>,
    error: Option<&str>,
) -> (bool, String) {
    if !ok {
        return (false, format!("agent error: {}", error.unwrap_or("unknown")));
    }
    match case.expect {
        InteractionExpectation::WeatherCard => {
            if !step_tools.iter().any(|t| t == "weather") {
                return (false, format!("expected tool 'weather', called {step_tools:?}"));
            }
            if let Some(kind) = card_kind {
                if kind == "weather" {
                    (true, "called weather and emitted weather card".into())
                } else {
                    (false, format!("expected card kind 'weather', got '{kind}'"))
                }
            } else {
                (false, "called weather but emitted no weather card".into())
            }
        }
        InteractionExpectation::DynamicCard => {
            if !step_tools.iter().any(|t| t == "ui_show") {
                return (false, format!("expected tool 'ui_show', called {step_tools:?}"));
            }
            if card_kind.is_some() {
                (true, format!("called ui_show and emitted card kind={}", card_kind.unwrap_or("?")))
            } else {
                (false, "called ui_show but no a2uiCard returned".into())
            }
        }
        InteractionExpectation::TimerCard => {
            if !step_tools.iter().any(|t| t == "timer") {
                return (false, format!("expected tool 'timer', called {step_tools:?}"));
            }
            if card_kind == Some("timer") {
                (true, "called timer and emitted timer card".into())
            } else {
                (false, format!("expected card kind 'timer', got {card_kind:?}"))
            }
        }
        InteractionExpectation::ToolCalled { tool, arg_int_eq } => {
            let matching: Vec<&(String, Value)> = recorded_calls
                .iter()
                .filter(|(n, _)| n == tool)
                .collect();
            if matching.is_empty() {
                return (false, format!("expected tool '{tool}', called {step_tools:?}"));
            }
            if let Some((key, expected)) = arg_int_eq {
                let matched_val = matching.iter().any(|(_, args)| {
                    args.get(key)
                        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
                        == Some(expected)
                });
                if !matched_val {
                    let got: Vec<&Value> = matching.iter().map(|(_, a)| a).collect();
                    return (false, format!("expected {tool}.{key}=={expected}, got {got:?}"));
                }
            }
            (true, format!("called {tool}"))
        }
        InteractionExpectation::QuietNoCard => {
            if step_tools.iter().any(|t| t == "ui_show") || card_kind.is_some() {
                (false, format!("expected quiet reply with no card, got tools={step_tools:?} card={card_kind:?}"))
            } else {
                (true, "quiet reply with no UI card".into())
            }
        }
    }
}

pub async fn run_interaction_eval(mut cfg: NodeConfig) -> Result<InteractionEvalReport, String> {
    if !cfg.text_llm_config().is_configured() {
        return Err("no text LLM configured (set MAYPHUS_LLM_API_KEY/GEMINI_API_KEY)".into());
    }
    let cases = golden_interaction_cases();
    let mut results = Vec::with_capacity(cases.len());
    let mut passed_count = 0usize;

    for (idx, case) in cases.iter().enumerate() {
        let dir = std::env::temp_dir().join(format!(
            "mayphus-interaction-eval-{}-{idx}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Arc::new(NodeStore::open(&dir)?);
        cfg.data_dir = dir.clone();
        cfg.node_id = "eval-node".into();
        cfg.peers.clear();

        let recorded: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let init_brightness = if case.initial_lamp_on { 80 } else { 0 };
        let lamp_state: Arc<Mutex<(bool, i64)>> =
            Arc::new(Mutex::new((case.initial_lamp_on, init_brightness)));
        let rec_exec = recorded.clone();
        let lamp_exec = lamp_state.clone();
        let exec: ToolExecutor = Arc::new(move |name, args| {
            let rec_exec = rec_exec.clone();
            let lamp_exec = lamp_exec.clone();
            Box::pin(async move {
                rec_exec.lock().unwrap().push((name.clone(), args.clone()));
                match name.as_str() {
                    "mcp_homeassistant_homeassistant__getlivecontext" => {
                        let (on, brightness) = *lamp_exec.lock().unwrap();
                        let state_str = if on { "on" } else { "off" };
                        Ok(json!({
                            "ok": true,
                            "text": format!(
                                "Live context:\n- Desk lamp Light / 书桌台灯 [domain: light, area: Second Bedroom, state: '{state_str}', brightness: {brightness}%]\n- 客厅灯 [domain: light, state: 'off']"
                            )
                        }))
                    }
                    "mcp_homeassistant_intent__hassturnon" => {
                        let mut st = lamp_exec.lock().unwrap();
                        st.0 = true;
                        if st.1 == 0 {
                            st.1 = 80;
                        }
                        Ok(json!({
                            "ok": true,
                            "text": format!("Done: Desk lamp Light is now on (brightness {}%)", st.1)
                        }))
                    }
                    "mcp_homeassistant_intent__hassturnoff" => {
                        let mut st = lamp_exec.lock().unwrap();
                        st.0 = false;
                        Ok(json!({
                            "ok": true,
                            "text": "Done: Desk lamp Light is now off"
                        }))
                    }
                    "mcp_homeassistant_light__hasslightset" => {
                        let mut st = lamp_exec.lock().unwrap();
                        if let Some(b) = args
                            .get("brightness")
                            .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
                        {
                            let clamped = b.clamp(0, 100);
                            st.1 = clamped;
                            st.0 = clamped > 0;
                        }
                        let state_str = if st.0 { "on" } else { "off" };
                        Ok(json!({
                            "ok": true,
                            "text": format!("Done: Desk lamp Light is now {state_str} (brightness {}%)", st.1)
                        }))
                    }
                    other => Err(format!("unknown stub tool: {other}")),
                }
            })
        });

        let state = AppState {
            config: cfg.clone(),
            store,
            profile: Arc::new(RwLock::new(AgentProfile::default())),
            http: reqwest::Client::new(),
            peers: Arc::new(RwLock::new(HashMap::new())),
            peer_senders: Arc::new(RwLock::new(HashMap::new())),
            pending_calls: Arc::new(RwLock::new(HashMap::new())),
            diagnostics: Arc::new(RwLock::new(NodeDiagnostics::default())),
            local_tools: Arc::new(std::sync::RwLock::new(stub_ha_tools())),
            tool_executor: Some(exec),
            display: DisplayHandle::new(),
            shutdown_rx: tokio::sync::watch::channel(false).1,
        };

        let res = run_agent_turn(&state, case.prompt).await;
        let _ = std::fs::remove_dir_all(&dir);

        let step_tools: Vec<String> = res
            .steps
            .iter()
            .filter_map(|s| s.get("tool").and_then(Value::as_str).map(String::from))
            .collect();
        let card_kind = res
            .a2ui_card
            .as_ref()
            .and_then(|c| c.get("kind"))
            .and_then(Value::as_str)
            .map(String::from);
        let calls_snapshot = recorded.lock().unwrap().clone();
        let (passed, reason) = evaluate_interaction_case(
            case,
            res.ok,
            &step_tools,
            &calls_snapshot,
            card_kind.as_deref(),
            res.error.as_deref(),
        );
        if passed {
            passed_count += 1;
        }
        results.push(InteractionCaseResult {
            id: case.id.to_string(),
            prompt: case.prompt.to_string(),
            passed,
            reason,
            tools_called: step_tools,
            card_kind,
            reply: res.reply,
        });
    }

    Ok(InteractionEvalReport {
        passed: passed_count,
        total: results.len(),
        cases: results,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn golden_cases_cover_weather_ui_lamp_timer_and_quiet() {
        let cases = golden_interaction_cases();
        assert!(cases.len() >= 9);
        assert!(cases.iter().any(|c| c.id == "wx_en"));
        assert!(cases.iter().any(|c| c.id == "ui_dashboard"));
        assert!(cases.iter().any(|c| c.id == "lamp_off_en"));
        assert!(cases.iter().any(|c| c.id == "lamp_dim_40"));
        assert!(cases.iter().any(|c| c.id == "quiet_math"));
    }

    #[test]
    fn evaluates_interaction_expectations() {
        let wx = InteractionEvalCase {
            id: "wx",
            prompt: "weather?",
            initial_lamp_on: true,
            expect: InteractionExpectation::WeatherCard,
        };
        assert!(evaluate_interaction_case(&wx, true, &["weather".into()], &[], Some("weather"), None).0);
        assert!(!evaluate_interaction_case(&wx, true, &[], &[], None, None).0);

        let dim = InteractionEvalCase {
            id: "dim",
            prompt: "dim to 40",
            initial_lamp_on: true,
            expect: InteractionExpectation::ToolCalled {
                tool: "mcp_homeassistant_light__hasslightset",
                arg_int_eq: Some(("brightness", 40)),
            },
        };
        let ok_call = vec![(
            "mcp_homeassistant_light__hasslightset".into(),
            json!({ "name": "书桌台灯", "brightness": 40 }),
        )];
        let bad_call = vec![(
            "mcp_homeassistant_light__hasslightset".into(),
            json!({ "name": "书桌台灯", "brightness": 80 }),
        )];
        assert!(evaluate_interaction_case(&dim, true, &["mcp_homeassistant_light__hasslightset".into()], &ok_call, None, None).0);
        assert!(!evaluate_interaction_case(&dim, true, &["mcp_homeassistant_light__hasslightset".into()], &bad_call, None, None).0);

        let quiet = InteractionEvalCase {
            id: "quiet",
            prompt: "12 * 8",
            initial_lamp_on: true,
            expect: InteractionExpectation::QuietNoCard,
        };
        assert!(evaluate_interaction_case(&quiet, true, &[], &[], None, None).0);
        assert!(!evaluate_interaction_case(&quiet, true, &["ui_show".into()], &[], Some("info"), None).0);
    }
}
