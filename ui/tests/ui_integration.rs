#![cfg(all(feature = "server", feature = "web"))]

use axum::{routing::post, Json, Router};
use mayphus::{
    agent::{execute_core_tool, run_agent_turn},
    config::NodeConfig,
    node::{AppState, DisplayHandle, NodeDiagnostics},
    store::NodeStore,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};
use tokio::sync::RwLock;

#[tokio::test]
async fn agent_turn_can_emit_dynamic_ui_card() {
    let round = Arc::new(AtomicUsize::new(0));
    let round_srv = round.clone();
    let app = Router::new().route(
        "/chat/completions",
        post(move |Json(_body): Json<Value>| {
            let round = round_srv.clone();
            async move {
                let r = round.fetch_add(1, Ordering::SeqCst);
                if r == 0 {
                    let ui_args = json!({
                        "kind": "home",
                        "title": "Living Room",
                        "metrics": [{ "value": "23°C", "label": "Temp" }],
                        "items": [{ "title": "Desk Lamp", "trailing": "On" }],
                        "actions": [
                            { "label": "Turn Off", "variant": "danger", "name": "agent", "context": { "task": "turn off desk lamp" } },
                            { "label": "Unsafe", "name": "shell_exec", "context": { "command": "id" } }
                        ]
                    });
                    Json(json!({
                        "choices": [{
                            "message": {
                                "role": "assistant",
                                "content": Value::Null,
                                "tool_calls": [{
                                    "id": "call-ui",
                                    "type": "function",
                                    "function": {
                                        "name": "ui_show",
                                        "arguments": ui_args.to_string()
                                    }
                                }]
                            }
                        }]
                    }))
                } else {
                    Json(json!({
                        "choices": [{
                            "message": {
                                "role": "assistant",
                                "content": "Living room is 23 degrees with the desk lamp on."
                            }
                        }]
                    }))
                }
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock llm");
    let addr = listener.local_addr().expect("mock addr");
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let dir = std::env::temp_dir().join(format!("mayphus-agent-ui-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Arc::new(NodeStore::open(&dir).expect("store"));
    let mut cfg = NodeConfig::from_env();
    cfg.data_dir = dir.clone();
    cfg.llm_base_url = format!("http://{addr}");
    cfg.llm_api_key = "mock-key".into();
    cfg.llm_model = "mock-model".into();
    cfg.gemini_api_key.clear();
    cfg.peers.clear();

    let state = AppState {
        config: cfg,
        store,
        http: reqwest::Client::new(),
        peers: Arc::new(RwLock::new(HashMap::new())),
        peer_senders: Arc::new(RwLock::new(HashMap::new())),
        pending_calls: Arc::new(RwLock::new(HashMap::new())),
        diagnostics: Arc::new(RwLock::new(NodeDiagnostics::default())),
        local_tools: Arc::new(std::sync::RwLock::new(vec![])),
        tool_executor: None,
        display: DisplayHandle::new(),
        ui: mayphus_ui::hooks(),
        skills: vec![],
        shutdown_rx: tokio::sync::watch::channel(false).1,
    };

    let res = run_agent_turn(&state, "Show living room status").await;
    srv.abort();
    let _ = std::fs::remove_dir_all(&dir);

    assert!(res.ok, "agent turn failed: {:?}", res.error);
    let card = res.a2ui_card.expect("expected dynamic a2ui card");
    assert_eq!(card["a2ui"]["version"], "1.0");
    let comps = card
        .pointer("/a2ui/createSurface/components")
        .and_then(Value::as_array)
        .unwrap();
    assert!(comps.iter().any(|c| c["component"] == "Metric"));
    assert!(comps.iter().any(|c| c["component"] == "ListItem"));
    assert!(comps
        .iter()
        .any(|c| c["component"] == "Button" && c["action"]["name"] == "agent"));
    assert!(!comps
        .iter()
        .any(|c| c["component"] == "Button" && c["action"]["name"] == "shell_exec"));
}

#[tokio::test]
async fn ui_show_image_only_uses_centered_picture_surface() {
    let dir = std::env::temp_dir().join(format!("mayphus-agent-pic-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Arc::new(NodeStore::open(&dir).expect("store"));
    let mut cfg = NodeConfig::from_env();
    cfg.data_dir = dir.clone();
    cfg.peers.clear();
    let state = AppState {
        config: cfg,
        store,
        http: reqwest::Client::new(),
        peers: Arc::new(RwLock::new(HashMap::new())),
        peer_senders: Arc::new(RwLock::new(HashMap::new())),
        pending_calls: Arc::new(RwLock::new(HashMap::new())),
        diagnostics: Arc::new(RwLock::new(NodeDiagnostics::default())),
        local_tools: Arc::new(std::sync::RwLock::new(vec![])),
        tool_executor: None,
        display: DisplayHandle::new(),
        ui: mayphus_ui::hooks(),
        skills: vec![],
        shutdown_rx: tokio::sync::watch::channel(false).1,
    };
    let res = execute_core_tool(
        &state,
        &HashMap::new(),
        "ui_show",
        &json!({
            "title": "Cat",
            "subtitle": "猫",
            "imageUrl": "data:image/jpeg;base64,AA=="
        }),
    )
    .await;
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(res["ok"], true);
    assert_eq!(res["a2uiCard"]["kind"], "picture");
    assert_eq!(
        res["a2uiCard"]["picture"]["imageSrc"],
        "data:image/jpeg;base64,AA=="
    );
}
