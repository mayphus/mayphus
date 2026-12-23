use super::*;
use crate::mcp::normalize_tool_schema;
use crate::scm::save_mayphus_scm;

#[test]
fn builds_weather_card_from_wrapped_tool_result() {
    let wrapped = json!({
        "ok": true,
        "result": {
            "location": "Hangzhou, China",
            "condition": "Overcast",
            "temperature_c": 2.9,
            "feels_like_c": 1.0,
            "humidity_pct": 80.0,
            "wind_kmh": 9.0,
            "today": { "low_c": -6.0, "high_c": 4.8, "rain_prob_pct": 10.0 },
            "tomorrow": { "low_c": -3.0, "high_c": 7.0, "rain_prob_pct": 20.0 }
        }
    });
    let card = build_tool_card("weather", &wrapped).expect("weather card");
    assert_eq!(card["type"], "show_card");
    assert_eq!(card["kind"], "weather");
    assert_eq!(card["a2ui"]["version"], "0.8");
    assert!(card.get("title").is_none());
    let comps = card["a2ui"]["components"].as_array().unwrap();
    assert!(comps.iter().any(|c| c["id"] == "temp" && c["component"]["Text"]["text"] == "3°"));
    assert!(comps.iter().any(|c| c["id"] == "sub" && c["component"]["Text"]["text"].as_str().unwrap().contains("Hangzhou, China")));
    assert!(comps.iter().any(|c| c["component"]["Badge"]["text"] == "Rain 10%"));
    assert!(build_tool_card("memory_write", &wrapped).is_none());
}

#[test]
fn normalizes_both_flat_and_full_json_tool_schemas() {
    let flat = normalize_tool_schema(json!({
        "items": { "type": "array" },
        "title": { "type": "string" }
    }));
    assert_eq!(flat["type"], "OBJECT");
    assert_eq!(flat["properties"]["items"]["items"]["type"], "STRING");
    assert_eq!(flat["properties"]["title"]["type"], "STRING");

    let full = normalize_tool_schema(json!({
        "type": "object",
        "properties": {
            "state": { "type": "string" },
            "items": { "type": "array" }
        },
        "required": ["state"]
    }));
    assert_eq!(full["type"], "OBJECT");
    assert_eq!(full["required"], json!(["state"]));
    assert_eq!(full["properties"]["state"]["type"], "STRING");
    assert_eq!(full["properties"]["items"]["items"]["type"], "STRING");
    assert!(full["properties"].get("properties").is_none());
}

#[test]
fn bounded_pcm_buffer_drops_oldest_and_caps_size() {
    let mut buf = VecDeque::new();
    let mut total = 0usize;
    push_bounded_pcm(&mut buf, &mut total, vec![1; 4], 10);
    push_bounded_pcm(&mut buf, &mut total, vec![2; 4], 10);
    assert_eq!(total, 8);
    assert_eq!(buf.len(), 2);

    push_bounded_pcm(&mut buf, &mut total, vec![3; 4], 10);
    assert_eq!(total, 8);
    assert_eq!(buf[0], vec![2; 4]);
    assert_eq!(buf[1], vec![3; 4]);

    push_bounded_pcm(&mut buf, &mut total, (0u8..16).collect(), 10);
    assert_eq!(total, 10);
    assert_eq!(buf.len(), 1);
    assert_eq!(buf[0], (6u8..16).collect::<Vec<_>>());
}

#[cfg(feature = "jobs")]
#[test]
fn appends_pending_decisions_context_safely() {
    let mut base = "Base instructions".to_string();
    append_pending_decisions_context(&mut base, &[]);
    assert_eq!(base, "Base instructions");

    let long_cn = "拟议规则：".to_string() + &"夜".repeat(200);
    let decisions = vec![
        crate::jobs::DecisionRecord {
            id: 7,
            job_id: 42,
            question: format!("\n  {long_cn}\n(rule test (at sunrise))"),
            status: "pending".into(),
            answer: None,
            created_at_ms: 0,
            resolved_at_ms: None,
        },
        crate::jobs::DecisionRecord {
            id: 8,
            job_id: 43,
            question: "Approve new reflex?".into(),
            status: "pending".into(),
            answer: None,
            created_at_ms: 0,
            resolved_at_ms: None,
        },
    ];
    append_pending_decisions_context(&mut base, &decisions);
    assert!(base.contains("## Pending Human Decisions (2)"));
    assert!(base.contains("- Decision #7 (job #42): 拟议规则："));
    assert!(base.contains("..."));
    assert!(base.contains("- Decision #8 (job #43): Approve new reflex?"));
    assert!(base.contains("mayphus decisions"));
    assert!(base.contains("decision_resolve"));
}

#[test]
fn suppresses_media_duck_restore_on_user_playback_actions() {
    assert!(should_suppress_tv_duck_restore_tool("tv_play", &json!({})));
    assert!(should_suppress_tv_duck_restore_tool("tv_calm", &json!({})));
    for act in ["stop", "pause", "play_pause", "next", "resume"] {
        assert!(
            should_suppress_tv_duck_restore_tool("tv_control", &json!({ "action": act })),
            "expected tv_control {act} to suppress TV duck restore"
        );
    }
    assert!(!should_suppress_tv_duck_restore_tool("tv_control", &json!({ "action": "status" })));
    assert!(!should_suppress_tv_duck_restore_tool("tv_control", &json!({ "action": "volume_up" })));
    assert!(!should_suppress_tv_duck_restore_tool("weather", &json!({})));

    for rid in ["tv-stop", "tv-pause", "tv-resume", "tv-play-pause", "tv-next"] {
        assert!(should_suppress_tv_duck_restore_reflex(rid), "rid={rid}");
    }
    assert!(!should_suppress_tv_duck_restore_reflex("tv-volume-up"));
    assert!(!should_suppress_tv_duck_restore_reflex("tv-mute"));

    assert!(should_suppress_tv_duck_restore_delegate_result(&json!({
        "steps": [{ "tool": "tv_control", "ok": true }]
    })));
    assert!(should_suppress_tv_duck_restore_delegate_result(&json!({
        "steps": [{ "tool": "mcp_homeassistant_media_player_turn_off", "ok": true }]
    })));
    assert!(!should_suppress_tv_duck_restore_delegate_result(&json!({
        "steps": [{ "tool": "mcp_homeassistant_intent__hassturnon", "ok": true }]
    })));

    assert!(should_restore_ducked_tv_from_status(&json!({
        "output": { "active": true, "playing": false }
    })));
    assert!(!should_restore_ducked_tv_from_status(&json!({
        "output": { "active": true, "playing": true }
    })));
    assert!(!should_restore_ducked_tv_from_status(&json!({
        "output": { "active": false }
    })));
    assert!(!should_restore_ducked_tv_from_status(&json!({
        "result": { "active": false, "playing": false }
    })));
}

#[tokio::test]
async fn execute_live_tool_rejects_disallowed_policy_tools() {
    let dir = std::env::temp_dir().join(format!("mayphus-voice-policy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Arc::new(crate::store::NodeStore::open(&dir).expect("store"));
    save_mayphus_scm(&dir, "(tools-deny scm_read)").expect("save scm");
    let mut cfg = crate::config::NodeConfig::from_env();
    cfg.data_dir = dir.clone();
    let state = AppState {
        config: cfg,
        store,
        #[cfg(feature = "jobs")]
        jobs: Arc::new(crate::jobs::JobStore::open(&dir).expect("jobs")),
        brain: Arc::new(tokio::sync::RwLock::new(
            crate::scm::CompiledBrain::load(&dir),
        )),
        http: reqwest::Client::new(),
        peers: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
        peer_senders: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
        pending_calls: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
        diagnostics: Arc::new(tokio::sync::RwLock::new(
            crate::node::NodeDiagnostics::default(),
        )),
        local_tools: Arc::new(vec![]),
        tool_executor: None,
        display_tx: tokio::sync::broadcast::channel(16).0,
    };
    let res = execute_live_tool(&state, &[], &HashMap::new(), "scm_read", &json!({})).await;
    assert_eq!(res.get("ok").and_then(|v| v.as_bool()), Some(false));
    assert!(res
        .get("error")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .contains("disabled by active policy"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn default_voice_toolset_stays_lean() {
    let dir = std::env::temp_dir().join(format!("mayphus-voice-lean-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Arc::new(crate::store::NodeStore::open(&dir).expect("store"));
    let mut cfg = crate::config::NodeConfig::from_env();
    cfg.data_dir = dir.clone();
    cfg.deepinfra_api_key = "test-deepinfra-key".into();
    let local_mcp: Vec<Value> = (0..10)
        .map(|i| {
            json!({
                "name": format!("mcp_homeassistant_local_{i}"),
                "description": "Local HA tool",
                "parameters": {}
            })
        })
        .collect();
    let state = AppState {
        config: cfg,
        store,
        #[cfg(feature = "jobs")]
        jobs: Arc::new(crate::jobs::JobStore::open(&dir).expect("jobs")),
        brain: Arc::new(tokio::sync::RwLock::new(
            crate::scm::CompiledBrain::load(&dir),
        )),
        http: reqwest::Client::new(),
        peers: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
        peer_senders: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
        pending_calls: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
        diagnostics: Arc::new(tokio::sync::RwLock::new(
            crate::node::NodeDiagnostics::default(),
        )),
        local_tools: Arc::new(local_mcp),
        tool_executor: None,
        display_tx: tokio::sync::broadcast::channel(16).0,
    };
    let mut pi_tools = vec![
        json!({ "name": "tv_play", "description": "Play", "parameters": {} }),
        json!({ "name": "tv_control", "description": "Control", "parameters": {} }),
        json!({ "name": "tv_show_card", "description": "Card", "voice": false, "parameters": {} }),
        json!({ "name": "tv_speak", "description": "Speak", "voice": false, "parameters": {} }),
    ];
    for i in 0..10 {
        pi_tools.push(json!({
            "name": format!("mcp_homeassistant_peer_{i}"),
            "description": "Peer HA tool",
            "parameters": {}
        }));
    }
    state.peers.write().await.insert(
        "pi-tv".into(),
        json!({ "tools": pi_tools }),
    );
    state.peers.write().await.insert(
        "macbook".into(),
        json!({
            "tools": [
                { "name": "shell_exec", "description": "Shell", "voice": false, "dev": true, "parameters": {} }
            ]
        }),
    );
    let scm_tools = state.brain.read().await.program.tools.clone();
    let (decls, tool_owners) = build_live_tools(&state, &scm_tools, false).await;
    let names: Vec<&str> = decls
        .iter()
        .filter_map(|d| d.get("name").and_then(|v| v.as_str()))
        .collect();
    #[cfg_attr(not(feature = "jobs"), allow(unused_mut))]
    let mut max_tools = 10usize;
    #[cfg(feature = "jobs")]
    {
        max_tools += 3;
    }
    assert!(
        names.len() <= max_tools,
        "default voice toolset bloated ({} > {max_tools} tools): {names:?}",
        names.len()
    );
    assert!(names.contains(&"timer"));
    assert!(names.contains(&"tv_play"));
    assert!(names.contains(&"tv_control"));
    assert!(names.contains(&"delegate"));
    assert!(
        !names.iter().any(|n| n.starts_with("mcp_")),
        "mcp_* tools must stay hidden behind delegate: {names:?}"
    );
    assert_eq!(
        tool_owners.get("mcp_homeassistant_peer_0").map(String::as_str),
        Some("pi-tv")
    );
    for hidden in ["web_search", "scm_read", "scm_save", "scm_eval", "peer_list", "web_fetch", "rule", "tv_show_card", "tv_speak", "shell_exec"] {
        assert!(
            !names.contains(&hidden),
            "hidden/dev tool '{hidden}' should not be in default voice toolset: {names:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn direct_voice_mcp_tools_bypass_delegate_with_cap_of_3() {
    let dir = std::env::temp_dir().join(format!("mayphus-voice-direct-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Arc::new(crate::store::NodeStore::open(&dir).expect("store"));
    let mut cfg = crate::config::NodeConfig::from_env();
    cfg.data_dir = dir.clone();
    cfg.deepinfra_api_key = "test-deepinfra-key".into();
    let local_mcp: Vec<Value> = (0..5)
        .map(|i| {
            json!({
                "name": format!("mcp_ha_direct_{i}"),
                "description": "Direct HA tool",
                "directVoice": true,
                "parameters": {}
            })
        })
        .chain(std::iter::once(json!({
            "name": "mcp_ha_rare",
            "description": "Rare HA tool",
            "parameters": {}
        })))
        .collect();
    let state = AppState {
        config: cfg,
        store,
        #[cfg(feature = "jobs")]
        jobs: Arc::new(crate::jobs::JobStore::open(&dir).expect("jobs")),
        brain: Arc::new(tokio::sync::RwLock::new(
            crate::scm::CompiledBrain::load(&dir),
        )),
        http: reqwest::Client::new(),
        peers: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
        peer_senders: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
        pending_calls: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
        diagnostics: Arc::new(tokio::sync::RwLock::new(
            crate::node::NodeDiagnostics::default(),
        )),
        local_tools: Arc::new(local_mcp),
        tool_executor: None,
        display_tx: tokio::sync::broadcast::channel(16).0,
    };
    let scm_tools = state.brain.read().await.program.tools.clone();
    let (decls, _) = build_live_tools(&state, &scm_tools, false).await;
    let mcp_names: Vec<&str> = decls
        .iter()
        .filter_map(|d| d.get("name").and_then(|v| v.as_str()))
        .filter(|n| n.starts_with("mcp_"))
        .collect();
    assert_eq!(mcp_names.len(), 3, "expected cap of 3 direct MCP tools: {mcp_names:?}");
    assert!(!mcp_names.contains(&"mcp_ha_rare"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn voice_helpers_dedup_reflex_filter_noise_and_gate_synthesis() {
    assert!(should_dedup_reflex_tool(Some("tv-pause"), "tv_control", &json!({ "action": "pause" })));
    assert!(!should_dedup_reflex_tool(Some("tv-pause"), "tv_control", &json!({ "action": "resume" })));
    assert!(!should_dedup_reflex_tool(None, "tv_control", &json!({ "action": "pause" })));

    assert!(is_noise_turn("da", "", false, false));
    assert!(is_noise_turn("之", "Sorry?", false, false));
    assert!(!is_noise_turn("hi", "Yes?", true, false));
    assert!(!is_noise_turn("Pause the TV", "Paused.", false, true));

    assert!(!session::should_synthesize_session_memory("User: hi\nMayphus: Hello."));
    assert!(!session::should_synthesize_session_memory("User: pause\nMayphus: Paused."));
    assert!(session::should_synthesize_session_memory("User: remember tea\nMayphus: Noted."));
    assert!(session::should_synthesize_session_memory("User: I switched from black coffee to oolong tea.\nMayphus: Got it."));

    // Control-only smart-home turns must skip synthesis unless containing explicit memory cues.
    assert!(!session::should_synthesize_session_memory_turns(&[session::SessionTurn {
        user: "Turn on my desk lamp please".into(),
        assistant: "Desk lamp is on.".into(),
        control_only: is_control_only_turn(&[json!({ "name": "mcp_ha_intent__hassturnon", "ok": true })], false),
    }]));
    assert!(session::should_synthesize_session_memory_turns(&[session::SessionTurn {
        user: "Remember I prefer dim warm lights".into(),
        assistant: "Noted.".into(),
        control_only: is_control_only_turn(&[json!({ "name": "delegate", "ok": true })], false),
    }]));
}
