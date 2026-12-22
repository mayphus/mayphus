pub mod audio;
pub mod automation;
#[cfg(feature = "browser")]
pub mod browser;
pub mod config;
#[cfg(feature = "copilot")]
pub mod copilot;
pub mod devices;
pub mod gemini;
pub mod http;
#[cfg(feature = "jobs")]
pub mod jobs;
pub mod memory_eval;
pub mod mesh;
pub mod node;
pub mod rsi;
pub mod scm;
pub mod store;
pub mod timers;
pub mod voice;
pub mod web;

use config::NodeConfig;
use node::{build_router, run_peer_connectors, spawn_scm_scheduler, AppState, NodeDiagnostics, ToolExecutor};
use scm::CompiledBrain;
use serde_json::Value;
use std::{collections::HashMap, sync::Arc, time::Duration};
use store::NodeStore;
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
    let store = Arc::new(NodeStore::open(&config.data_dir)?);
    let brain = Arc::new(RwLock::new(CompiledBrain::load(&config.data_dir)));
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    #[cfg(feature = "jobs")]
    let jobs = {
        let js = Arc::new(jobs::JobStore::open(&config.data_dir)?);
        let _ = js.recover_interrupted();
        js
    };
    let state = AppState {
        config: config.clone(),
        store,
        #[cfg(feature = "jobs")]
        jobs,
        brain,
        http,
        peers: Arc::new(RwLock::new(HashMap::new())),
        peer_senders: Arc::new(RwLock::new(HashMap::new())),
        pending_calls: Arc::new(RwLock::new(HashMap::new())),
        diagnostics: Arc::new(RwLock::new(NodeDiagnostics::default())),
        local_tools: Arc::new(local_tools),
        tool_executor,
    };

    let (keep_msgs, keep_eps, keep_bus) = if config.self_evolve {
        (2000, 2000, 1000)
    } else {
        (500, 500, 300)
    };
    if let Err(err) = state.store.maintenance(keep_msgs, keep_eps, keep_bus) {
        tracing::warn!("initial sqlite maintenance failed: {err}");
    }
    let maint_store = state.store.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(3600)).await;
            match maint_store.maintenance(keep_msgs, keep_eps, keep_bus) {
                Ok((pm, pe, pb)) if pm > 0 || pe > 0 || pb > 0 => {
                    info!("sqlite maintenance pruned msgs={pm} eps={pe} bus={pb} and truncated WAL");
                }
                Ok(_) => {}
                Err(err) => tracing::warn!("sqlite maintenance failed: {err}"),
            }
        }
    });

    run_peer_connectors(state.clone()).await;
    spawn_scm_scheduler(state.clone());
    automation::spawn_automation_engine(state.clone());
    timers::spawn_timer_scheduler(state.clone());
    rsi::spawn_rsi_scheduler(state.clone());
    #[cfg(feature = "jobs")]
    jobs::spawn_job_worker(state.clone());

    let app = build_router(state);
    let listener = tokio::net::TcpListener::bind(&config.listen_addr)
        .await
        .map_err(|e| format!("bind {}: {e}", config.listen_addr))?;

    info!(
        "mayphus node '{}' listening on {} (features: {:?})",
        config.node_id, config.listen_addr, config.features
    );

    axum::serve(listener, app)
        .await
        .map_err(|e| format!("server error: {e}"))
}
