use axum::{routing::post, Json, Router};
use mayphus_core::a2ui::build_weather_surface;
use mayphus_core::config::NodeConfig;
use mayphus_core::mcp::McpManager;
use mayphus_core::node::{build_router, run_peer_connectors, AppState, DisplayHandle, NodeDiagnostics, ToolExecutor};
use mayphus_core::profile::AgentProfile;
use mayphus_core::store::NodeStore;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{watch, RwLock};
use tokio::task::JoinHandle;

static TMP_SEQ: AtomicUsize = AtomicUsize::new(0);

fn temp_dir(label: &str) -> PathBuf {
    let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("mayphus-e2e-{label}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

struct TestNode {
    addr: SocketAddr,
    dir: PathBuf,
    state: AppState,
    srv: JoinHandle<()>,
    shutdown_tx: watch::Sender<bool>,
}

impl TestNode {
    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

impl Drop for TestNode {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        self.srv.abort();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn spawn_node(
    node_id: &str,
    features: &[&str],
    peers: Vec<String>,
    llm_base_url: Option<String>,
    local_tools: Vec<Value>,
    tool_executor: Option<ToolExecutor>,
    display: DisplayHandle,
) -> TestNode {
    let dir = temp_dir(node_id);
    let store = Arc::new(NodeStore::open(&dir).expect("open store"));
    let mut cfg = NodeConfig::from_env();
    cfg.node_id = node_id.to_string();
    cfg.data_dir = dir.clone();
    cfg.features = features.iter().map(|s| s.to_string()).collect();
    cfg.peers = peers;
    cfg.admin_token.clear();
    cfg.gemini_api_key.clear();
    if let Some(url) = llm_base_url {
        cfg.llm_base_url = url;
        cfg.llm_api_key = "mock-key".into();
        cfg.llm_model = "mock-model".into();
    } else {
        cfg.llm_api_key.clear();
    }

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let state = AppState {
        config: cfg,
        store,
        profile: Arc::new(RwLock::new(AgentProfile::default())),
        http: reqwest::Client::new(),
        peers: Arc::new(RwLock::new(HashMap::new())),
        peer_senders: Arc::new(RwLock::new(HashMap::new())),
        pending_calls: Arc::new(RwLock::new(HashMap::new())),
        diagnostics: Arc::new(RwLock::new(NodeDiagnostics::default())),
        local_tools: Arc::new(std::sync::RwLock::new(local_tools)),
        tool_executor,
        display,
        shutdown_rx,
    };

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test node");
    let addr = listener.local_addr().expect("local addr");
    let app = build_router(state.clone());
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    run_peer_connectors(state.clone()).await;

    TestNode {
        addr,
        dir,
        state,
        srv,
        shutdown_tx,
    }
}

fn display_tools_and_exec(display: DisplayHandle) -> (Vec<Value>, ToolExecutor) {
    let tools = vec![
        json!({
            "name": "display_show_card",
            "description": "Display an A2UI surface",
            "voice": false,
            "parameters": {
                "a2ui": { "type": "object" },
                "kind": { "type": "string" },
                "sticky": { "type": "boolean" },
                "ttlSecs": { "type": "integer" }
            }
        }),
        json!({
            "name": "display_clear_card",
            "description": "Clear display",
            "voice": false,
            "parameters": {}
        }),
    ];
    let exec: ToolExecutor = Arc::new(move |name, args| {
        let disp = display.clone();
        Box::pin(async move {
            match name.as_str() {
                "display_show_card" => {
                    disp.show_card(args);
                    Ok(json!({ "shown": true }))
                }
                "display_clear_card" => {
                    disp.clear_card();
                    Ok(json!({ "cleared": true }))
                }
                other => Err(format!("unexpected display tool: {other}")),
            }
        })
    });
    (tools, exec)
}

async fn read_sse_event_containing(resp: &mut reqwest::Response, needle: &str) -> String {
    let mut buf = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!rem.is_zero(), "timed out waiting for SSE event containing '{needle}'; got:\n{buf}");
        let chunk = tokio::time::timeout(rem, resp.chunk())
            .await
            .expect("SSE read timeout")
            .expect("SSE read error")
            .expect("SSE stream ended early");
        buf.push_str(&String::from_utf8_lossy(&chunk));
        if buf.contains(needle) {
            return buf;
        }
    }
}

async fn wait_for_peer_tool(client: &reqwest::Client, base_url: &str, peer_id: &str, tool_name: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    loop {
        if let Ok(resp) = client.get(format!("{base_url}/api/nodes")).send().await {
            if let Ok(body) = resp.json::<Value>().await {
                let found = body["peers"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|p| p["nodeId"] == peer_id)
                    .and_then(|p| p["tools"].as_array())
                    .is_some_and(|tools| tools.iter().any(|t| t["name"] == tool_name));
                if found {
                    return;
                }
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for peer '{peer_id}' with tool '{tool_name}' on {base_url}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn wait_for_peer_registered(client: &reqwest::Client, base_url: &str, peer_id: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    loop {
        if let Ok(resp) = client.get(format!("{base_url}/api/nodes")).send().await {
            if let Ok(body) = resp.json::<Value>().await {
                let found = body["peers"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|p| p["nodeId"] == peer_id);
                if found {
                    return;
                }
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for peer '{peer_id}' on {base_url}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn spawn_mock_llm_ui_show() -> (SocketAddr, JoinHandle<()>) {
    let round = Arc::new(AtomicUsize::new(0));
    let app = Router::new().route(
        "/chat/completions",
        post(move |Json(body): Json<Value>| {
            let round = round.clone();
            async move {
                let is_action = body.to_string().contains("turn off desk lamp");
                let r = round.fetch_add(1, Ordering::SeqCst);
                if is_action {
                    return Json(json!({
                        "choices": [{
                            "message": {
                                "role": "assistant",
                                "content": "Desk lamp toggled via action."
                            }
                        }]
                    }));
                }
                if r == 0 {
                    let ui_args = json!({
                        "kind": "home",
                        "title": "Living Room",
                        "metrics": [{ "value": "23°C", "label": "Temp" }],
                        "items": [{ "title": "Desk Lamp", "trailing": "On" }],
                        "actions": [
                            { "label": "Off", "variant": "danger", "name": "agent", "context": { "task": "turn off desk lamp" } }
                        ]
                    });
                    Json(json!({
                        "choices": [{
                            "message": {
                                "role": "assistant",
                                "content": Value::Null,
                                "tool_calls": [{
                                    "id": "call-ui-1",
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
                                "content": "Living room is 23 degrees with desk lamp on."
                            }
                        }]
                    }))
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, srv)
}

#[tokio::test]
async fn e2e_display_card_flows_over_mesh_to_pi4_sse_and_replays_on_reconnect() {
    let (llm_addr, llm_srv) = spawn_mock_llm_ui_show().await;
    let hub = spawn_node(
        "pb62",
        &["voice", "memory", "mesh"],
        vec![],
        Some(format!("http://{llm_addr}")),
        vec![],
        None,
        DisplayHandle::new(),
    )
    .await;

    let pi4_display = DisplayHandle::new();
    let (pi4_tools, pi4_exec) = display_tools_and_exec(pi4_display.clone());
    let pi4 = spawn_node(
        "pi4",
        &["display", "media", "speaker"],
        vec![hub.base_url()],
        None,
        pi4_tools,
        Some(pi4_exec),
        pi4_display,
    )
    .await;

    let _echo = spawn_node(
        "echo-dot",
        &["voice", "speaker", "led"],
        vec![hub.base_url()],
        None,
        vec![json!({
            "name": "speaker_speak",
            "description": "Speak",
            "voice": false,
            "parameters": { "text": { "type": "string" } }
        })],
        None,
        DisplayHandle::new(),
    )
    .await;

    let client = reqwest::Client::new();
    wait_for_peer_tool(&client, &hub.base_url(), "pi4", "display_show_card").await;
    wait_for_peer_registered(&client, &hub.base_url(), "echo-dot").await;

    // 1. Live SSE subscriber on pi4 receives dynamic ui_show card emitted via hub POST /api/agent.
    let mut sse_live = client
        .get(format!("{}/api/display/events", pi4.base_url()))
        .send()
        .await
        .expect("connect pi4 sse");
    assert_eq!(sse_live.status(), reqwest::StatusCode::OK);

    let agent_resp: Value = client
        .post(format!("{}/api/agent", hub.base_url()))
        .json(&json!({ "task": "Show living room status" }))
        .send()
        .await
        .expect("POST /api/agent")
        .json()
        .await
        .expect("agent json");
    assert_eq!(agent_resp["ok"], true, "agent failed: {agent_resp}");
    assert_eq!(agent_resp["a2uiCard"]["kind"], "home");

    let ev_ui = read_sse_event_containing(&mut sse_live, "Living Room").await;
    assert!(ev_ui.contains("\"version\":\"0.8\""), "expected A2UI v0.8: {ev_ui}");
    assert!(ev_ui.contains("Metric"), "expected Metric primitive: {ev_ui}");

    // 2. Weather card pushed via hub POST /api/display/card arrives live on pi4 SSE
    //    AND replays immediately to a late-joining SSE client.
    let weather_card = build_weather_surface(&json!({
        "ok": true,
        "result": {
            "location": "Hangzhou",
            "condition": "Clear",
            "temperature_c": 22.0,
            "humidity_pct": 55.0,
            "wind_kmh": 9.0,
            "today": { "low_c": 16.0, "high_c": 25.0, "rain_prob_pct": 10.0 }
        }
    }))
    .expect("weather surface");
    let push_resp = client
        .post(format!("{}/api/display/card", hub.base_url()))
        .json(&weather_card)
        .send()
        .await
        .expect("POST /api/display/card");
    assert_eq!(push_resp.status(), reqwest::StatusCode::OK);

    let ev_wx = read_sse_event_containing(&mut sse_live, "Hangzhou").await;
    assert!(ev_wx.contains("22°"), "expected weather temp: {ev_wx}");

    let mut sse_late = client
        .get(format!("{}/api/display/events", pi4.base_url()))
        .send()
        .await
        .expect("connect late pi4 sse");
    let ev_replay = read_sse_event_containing(&mut sse_late, "Hangzhou").await;
    assert!(ev_replay.contains("show_card"), "expected replayed show_card: {ev_replay}");
    assert!(ev_replay.contains("22°"), "expected replayed weather temp: {ev_replay}");

    // 3. Clicking an A2UI action runs follow-up agent task.
    let act_resp: Value = client
        .post(format!("{}/api/a2ui/action", hub.base_url()))
        .json(&json!({ "name": "agent", "context": { "task": "turn off desk lamp" } }))
        .send()
        .await
        .expect("POST /api/a2ui/action")
        .json()
        .await
        .expect("action json");
    assert_eq!(act_resp["ok"], true, "a2ui action failed: {act_resp}");
    assert!(act_resp["reply"].as_str().unwrap_or("").contains("Desk lamp"));

    // 4. Clear propagates over mesh and removes active card from replay.
    let clr_resp = client
        .post(format!("{}/api/display/clear", hub.base_url()))
        .send()
        .await
        .expect("POST /api/display/clear");
    assert_eq!(clr_resp.status(), reqwest::StatusCode::OK);
    let ev_clr = read_sse_event_containing(&mut sse_live, "clear_card").await;
    assert!(ev_clr.contains("clear_card"));

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while pi4.state.display.active_card().is_some() {
        assert!(tokio::time::Instant::now() < deadline, "active card not cleared on pi4");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    llm_srv.abort();
}

#[tokio::test]
async fn e2e_tool_call_delegate_forwards_card_to_display() {
    let (llm_addr, llm_srv) = spawn_mock_llm_ui_show().await;
    let hub = spawn_node(
        "pb62",
        &["voice", "memory", "mesh"],
        vec![],
        Some(format!("http://{llm_addr}")),
        vec![],
        None,
        DisplayHandle::new(),
    )
    .await;

    let pi4_display = DisplayHandle::new();
    let (pi4_tools, pi4_exec) = display_tools_and_exec(pi4_display.clone());
    let pi4 = spawn_node(
        "pi4",
        &["display", "media"],
        vec![hub.base_url()],
        None,
        pi4_tools,
        Some(pi4_exec),
        pi4_display,
    )
    .await;

    let client = reqwest::Client::new();
    wait_for_peer_tool(&client, &hub.base_url(), "pi4", "display_show_card").await;

    let mut sse = client
        .get(format!("{}/api/display/events", pi4.base_url()))
        .send()
        .await
        .expect("connect pi4 sse");

    let resp: Value = client
        .post(format!("{}/api/tools/call", hub.base_url()))
        .json(&json!({ "tool": "delegate", "args": { "task": "Show living room status" } }))
        .send()
        .await
        .expect("POST /api/tools/call delegate")
        .json()
        .await
        .expect("delegate json");
    assert_eq!(resp["ok"], true, "delegate failed: {resp}");
    assert_eq!(resp["a2uiCard"]["kind"], "home");

    let ev = read_sse_event_containing(&mut sse, "Living Room").await;
    assert!(ev.contains("show_card"), "expected forwarded show_card: {ev}");

    llm_srv.abort();
}

#[tokio::test]
async fn e2e_desk_lamp_mcp_anyof_schema_and_mesh_routing() {
    let calls_log: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_srv = calls_log.clone();
    let mcp_app = Router::new().route(
        "/api/mcp",
        post(move |Json(req): Json<Value>| {
            let calls_srv = calls_srv.clone();
            async move {
                let id = req.get("id").cloned().unwrap_or(Value::Null);
                match req.get("method").and_then(Value::as_str).unwrap_or("") {
                    "initialize" => Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "protocolVersion": "2024-11-05",
                            "capabilities": { "tools": {} },
                            "serverInfo": { "name": "mock-ha", "version": "1.0" }
                        }
                    })),
                    "notifications/initialized" => Json(json!({})),
                    "tools/list" => Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "tools": [
                                {
                                    "name": "homeassistant__GetLiveContext",
                                    "description": "Get live Home Assistant device context",
                                    "inputSchema": {
                                        "type": "object",
                                        "properties": {
                                            "domain": {
                                                "description": "Filter by domain",
                                                "anyOf": [
                                                    { "type": "string" },
                                                    { "type": "array", "items": { "type": "string" } },
                                                    { "type": "null" }
                                                ]
                                            },
                                            "name": { "anyOf": [{ "type": "string" }, { "type": "null" }] }
                                        }
                                    }
                                },
                                {
                                    "name": "intent__HassTurnOff",
                                    "description": "Turn off a device",
                                    "inputSchema": {
                                        "type": "object",
                                        "properties": {
                                            "name": { "type": "string" },
                                            "domain": {
                                                "anyOf": [
                                                    { "type": "string" },
                                                    { "type": "array", "items": { "type": "string" } }
                                                ]
                                            }
                                        }
                                    }
                                },
                                {
                                    "name": "fan__HassFanSetSpeed",
                                    "description": "Set fan speed",
                                    "inputSchema": {
                                        "type": "object",
                                        "properties": {
                                            "percentage": {
                                                "description": "Fan percentage",
                                                "anyOf": [
                                                    { "type": "integer" },
                                                    { "type": "number" },
                                                    { "type": "null" }
                                                ]
                                            }
                                        },
                                        "required": ["percentage"]
                                    }
                                }
                            ]
                        }
                    })),
                    "tools/call" => {
                        let tname = req["params"]["name"].as_str().unwrap_or("").to_string();
                        let targs = req["params"]["arguments"].clone();
                        calls_srv.lock().unwrap().push((tname.clone(), targs.clone()));
                        let text = if tname == "homeassistant__GetLiveContext" {
                            "light.desk_lamp: name='书桌台灯', state='on'".to_string()
                        } else if tname == "intent__HassTurnOff" && targs["name"] == "书桌台灯" {
                            "Turned off 书桌台灯".to_string()
                        } else {
                            format!("unexpected call {tname} args={targs}")
                        };
                        Json(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "content": [{ "type": "text", "text": text }],
                                "isError": false
                            }
                        }))
                    }
                    _ => Json(json!({ "jsonrpc": "2.0", "id": id, "result": {} })),
                }
            }
        }),
    );
    let mcp_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mcp_addr = mcp_listener.local_addr().unwrap();
    let mcp_srv = tokio::spawn(async move {
        let _ = axum::serve(mcp_listener, mcp_app).await;
    });

    // Load mock HA MCP server into pb62 via real mcp.json loader.
    let mcp_dir = temp_dir("mcp-cfg");
    std::fs::write(
        mcp_dir.join("mcp.json"),
        json!({
            "mcpServers": {
                "homeassistant": {
                    "url": format!("http://{mcp_addr}/api/mcp")
                }
            }
        })
        .to_string(),
    )
    .expect("write mcp.json");
    let mcp = McpManager::load_from_dir(&mcp_dir).await;
    let _ = std::fs::remove_dir_all(&mcp_dir);
    let mcp_decls = mcp.tool_decls();
    assert_eq!(mcp_decls.len(), 3, "expected 3 HA MCP tools: {mcp_decls:?}");

    let get_ctx = mcp_decls
        .iter()
        .find(|t| t["name"] == "mcp_homeassistant_homeassistant__getlivecontext")
        .expect("getlivecontext decl");
    assert_eq!(get_ctx["parameters"]["properties"]["domain"]["type"], "STRING");
    assert_eq!(get_ctx["parameters"]["properties"]["name"]["type"], "STRING");

    let fan_set = mcp_decls
        .iter()
        .find(|t| t["name"] == "mcp_homeassistant_fan__hassfansetspeed")
        .expect("fan set decl");
    assert_eq!(fan_set["parameters"]["properties"]["percentage"]["type"], "INTEGER");

    let mcp_exec: ToolExecutor = Arc::new(move |name, args| {
        let m = mcp.clone();
        Box::pin(async move { m.call_tool(&name, &args).await })
    });

    // Mock LLM on macbook: step 0 calls getlivecontext(domain="light"), step 1 calls hassturnoff(name="书桌台灯").
    let round = Arc::new(AtomicUsize::new(0));
    let llm_app = Router::new().route(
        "/chat/completions",
        post(move |Json(_body): Json<Value>| {
            let round = round.clone();
            async move {
                match round.fetch_add(1, Ordering::SeqCst) {
                    0 => Json(json!({
                        "choices": [{
                            "message": {
                                "role": "assistant",
                                "content": Value::Null,
                                "tool_calls": [{
                                    "id": "call-ctx",
                                    "type": "function",
                                    "function": {
                                        "name": "mcp_homeassistant_homeassistant__getlivecontext",
                                        "arguments": "{\"domain\":\"light\"}"
                                    }
                                }]
                            }
                        }]
                    })),
                    1 => Json(json!({
                        "choices": [{
                            "message": {
                                "role": "assistant",
                                "content": Value::Null,
                                "tool_calls": [{
                                    "id": "call-off",
                                    "type": "function",
                                    "function": {
                                        "name": "mcp_homeassistant_intent__hassturnoff",
                                        "arguments": "{\"name\":\"书桌台灯\"}"
                                    }
                                }]
                            }
                        }]
                    })),
                    _ => Json(json!({
                        "choices": [{
                            "message": {
                                "role": "assistant",
                                "content": "Turned off your desk lamp."
                            }
                        }]
                    })),
                }
            }
        }),
    );
    let llm_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let llm_addr = llm_listener.local_addr().unwrap();
    let llm_srv = tokio::spawn(async move {
        let _ = axum::serve(llm_listener, llm_app).await;
    });

    let pb62 = spawn_node(
        "pb62",
        &["voice", "memory", "mesh"],
        vec![],
        None,
        mcp_decls,
        Some(mcp_exec),
        DisplayHandle::new(),
    )
    .await;
    let echo = spawn_node(
        "echo-dot",
        &["voice", "speaker", "led"],
        vec![pb62.base_url()],
        None,
        vec![json!({
            "name": "speaker_speak",
            "description": "Speak",
            "voice": false,
            "parameters": { "text": { "type": "string" } }
        })],
        None,
        DisplayHandle::new(),
    )
    .await;
    let macbook = spawn_node(
        "macbook",
        &["shell", "voice", "mesh"],
        vec![pb62.base_url(), echo.base_url()],
        Some(format!("http://{llm_addr}")),
        vec![],
        None,
        DisplayHandle::new(),
    )
    .await;

    let client = reqwest::Client::new();
    wait_for_peer_tool(
        &client,
        &macbook.base_url(),
        "pb62",
        "mcp_homeassistant_intent__hassturnoff",
    )
    .await;
    wait_for_peer_registered(&client, &macbook.base_url(), "echo-dot").await;

    // Verify echo-dot never re-advertises pb62's mcp_* tools.
    let nodes: Value = client
        .get(format!("{}/api/nodes", macbook.base_url()))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let echo_tools = nodes["peers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["nodeId"] == "echo-dot")
        .and_then(|p| p["tools"].as_array())
        .unwrap();
    assert!(
        !echo_tools
            .iter()
            .any(|t| t["name"].as_str().unwrap_or("").starts_with("mcp_")),
        "echo-dot must not re-advertise mcp_* tools: {echo_tools:?}"
    );

    // Run agent turn on macbook -> must route both MCP calls over mesh to pb62 -> mock HA MCP.
    let resp: Value = client
        .post(format!("{}/api/agent", macbook.base_url()))
        .json(&json!({ "task": "Turn off my desk lamp" }))
        .send()
        .await
        .expect("POST /api/agent on macbook")
        .json()
        .await
        .expect("agent json");
    assert_eq!(resp["ok"], true, "agent failed: {resp}");
    assert_eq!(resp["reply"], "Turned off your desk lamp.");

    let calls = calls_log.lock().unwrap().clone();
    assert_eq!(calls.len(), 2, "expected 2 HA MCP calls, got {calls:?}");
    assert_eq!(calls[0].0, "homeassistant__GetLiveContext");
    assert_eq!(calls[0].1["domain"], "light");
    assert_eq!(calls[1].0, "intent__HassTurnOff");
    assert_eq!(calls[1].1["name"], "书桌台灯");

    llm_srv.abort();
    mcp_srv.abort();
}
