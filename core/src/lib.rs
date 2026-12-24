pub mod a2ui;
#[cfg(feature = "server")]
pub mod agent;
#[cfg(feature = "server")]
pub mod audio;
pub mod config;
#[cfg(feature = "server")]
pub mod display_director;
#[cfg(feature = "server")]
pub mod llm;
#[cfg(feature = "server")]
pub mod http;
#[cfg(feature = "server")]
pub mod mcp;
#[cfg(feature = "server")]
pub mod mesh;
#[cfg(feature = "server")]
pub mod node;
pub mod pipeline;
pub mod profile;
#[cfg(feature = "server")]
pub mod store;
pub mod timers;
pub mod types;
#[cfg(feature = "server")]
pub mod voice;
#[cfg(feature = "server")]
pub mod visuals;
pub mod weather;
#[cfg(feature = "server")]
pub mod web_ui;

#[cfg(feature = "server")]
pub use server_run::*;

#[cfg(feature = "server")]
mod server_run {
use crate::config::NodeConfig;
use crate::node::{build_router, run_peer_connectors, AppState, NodeDiagnostics, ToolExecutor};
use crate::profile::load_profile;
use crate::store::NodeStore;
use crate::{agent, timers};
use serde_json::Value;
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::sync::RwLock;
use tracing::info;

pub async fn run_node(config: NodeConfig) -> Result<(), String> {
    run_node_with_tools(config, vec![], None).await
}

pub async fn run_node_with_tools(
    config: NodeConfig,
    local_tools: Vec<Value>,
    tool_executor: Option<ToolExecutor>,
) -> Result<(), String> {
    run_node_with_routes(config, local_tools, tool_executor, None).await
}

pub async fn run_node_with_routes(
    config: NodeConfig,
    local_tools: Vec<Value>,
    tool_executor: Option<ToolExecutor>,
    extra_routes: Option<axum::Router<AppState>>,
) -> Result<(), String> {
    run_node_with_display(config, local_tools, tool_executor, extra_routes, None).await
}

pub async fn run_node_with_display(
    config: NodeConfig,
    mut local_tools: Vec<Value>,
    tool_executor: Option<ToolExecutor>,
    extra_routes: Option<axum::Router<AppState>>,
    display: Option<crate::node::DisplayHandle>,
) -> Result<(), String> {
    let store = Arc::new(NodeStore::open(&config.data_dir)?);
    let profile = Arc::new(RwLock::new(load_profile(&config.data_dir)));
    let mcp = crate::mcp::McpManager::load_from_dir(&config.data_dir).await;
    let has_pending_mcp = mcp.has_pending().await;
    let tool_executor = if !mcp.is_empty() || has_pending_mcp {
        let existing: std::collections::HashSet<String> = local_tools
            .iter()
            .filter_map(|t| t.get("name").and_then(|v| v.as_str()).map(String::from))
            .collect();
        let mut added = 0usize;
        for decl in mcp.tool_decls() {
            if let Some(name) = decl.get("name").and_then(|v| v.as_str()) {
                if !existing.contains(name) {
                    local_tools.push(decl.clone());
                    added += 1;
                }
            }
        }
        if added > 0 {
            info!(
                "loaded {added} MCP tools from {} servers",
                mcp.server_count()
            );
        }
        let base_exec = tool_executor;
        let mcp_exec = mcp.clone();
        let wrapped: ToolExecutor = Arc::new(move |name: String, args: Value| {
            let mcp_bg = mcp_exec.clone();
            let base = base_exec.clone();
            Box::pin(async move {
                if mcp_bg.has_tool(&name) {
                    return mcp_bg.call_tool(&name, &args).await;
                }
                if let Some(exec) = base {
                    return exec(name, args).await;
                }
                Err(format!("Unknown local tool: {name}"))
            })
        });
        Some(wrapped)
    } else {
        tool_executor
    };
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_nodelay(true)
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let display = display.unwrap_or_default();
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let shutdown_store = state_store_handle(&store);
    let state = AppState {
        config: config.clone(),
        store,
        profile,
        http,
        peers: Arc::new(RwLock::new(HashMap::new())),
        peer_senders: Arc::new(RwLock::new(HashMap::new())),
        pending_calls: Arc::new(RwLock::new(HashMap::new())),
        diagnostics: Arc::new(RwLock::new(NodeDiagnostics::default())),
        local_tools: Arc::new(std::sync::RwLock::new(local_tools)),
        tool_executor,
        display,
        shutdown_rx,
    };

    if has_pending_mcp {
        let mcp_retry = mcp.clone();
        let state_retry = state.clone();
        tokio::spawn(async move {
            let delays = [5u64, 10, 20, 30, 60, 120, 300];
            let mut attempt = 0usize;
            loop {
                let secs = delays[attempt.min(delays.len() - 1)];
                attempt = attempt.saturating_add(1);
                tokio::time::sleep(Duration::from_secs(secs)).await;
                let added = mcp_retry.retry_pending().await;
                if !added.is_empty() {
                    let count = state_retry.add_local_tools(added);
                    info!("background MCP retry registered {count} new tools");
                    crate::mesh::broadcast_peers_snapshot(&state_retry).await;
                    crate::mesh::refresh_outbound_registrations(&state_retry).await;
                }
                if !mcp_retry.has_pending().await {
                    break;
                }
            }
        });
    }

    let keep_msgs = 1000usize;
    if let Err(err) = state.store.maintenance(keep_msgs) {
        tracing::warn!("initial sqlite maintenance failed: {err}");
    }
    let maint_store = state.store.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(3600)).await;
            match maint_store.maintenance(keep_msgs) {
                Ok(pm) if pm > 0 => {
                    info!("sqlite maintenance pruned msgs={pm} and truncated WAL");
                }
                Ok(_) => {}
                Err(err) => tracing::warn!("sqlite maintenance failed: {err}"),
            }
        }
    });

    run_peer_connectors(state.clone()).await;
    timers::spawn_timer_scheduler(state.clone());
    agent::spawn_memory_maintenance_loop(state.clone());

    let app = if let Some(extra) = extra_routes {
        build_router(state.clone()).merge(extra.with_state(state))
    } else {
        build_router(state)
    };
    let listener = tokio::net::TcpListener::bind(&config.listen_addr)
        .await
        .map_err(|e| format!("bind {}: {e}", config.listen_addr))?;

    info!(
        "mayphus node '{}' listening on {} (features: {:?})",
        config.node_id, config.listen_addr, config.features
    );

    let res = axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            let _ = shutdown_tx.send(true);
        })
        .await
        .map_err(|e| format!("server error: {e}"));
    match shutdown_store.checkpoint_wal() {
        Ok((log, ckpt)) => info!("shutdown WAL checkpoint complete (log={log}, checkpointed={ckpt})"),
        Err(err) => tracing::warn!("shutdown WAL checkpoint failed: {err}"),
    }
    res
}

fn state_store_handle(store: &Arc<NodeStore>) -> Arc<NodeStore> {
    store.clone()
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => info!("received SIGINT; shutting down gracefully"),
        _ = terminate => info!("received SIGTERM; shutting down gracefully"),
    }
}
}
