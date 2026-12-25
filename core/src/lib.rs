#[cfg(feature = "server")]
pub mod agent;
pub mod audio;
pub mod config;
#[cfg(feature = "server")]
pub mod http;
#[cfg(feature = "server")]
pub mod llm;
#[cfg(feature = "server")]
pub mod mesh;
#[cfg(feature = "server")]
pub mod node;
pub mod persona;
pub mod prompt;
#[cfg(feature = "server")]
pub mod store;
pub mod types;

#[cfg(feature = "server")]
pub use server_run::*;

#[cfg(feature = "server")]
mod server_run {
    use crate::config::NodeConfig;
    use crate::http::build_router_with_routes;
    use crate::node::{
        run_peer_connectors, AppState, DisplayHandle, NodeDiagnostics, NoopUiHooks, Skill,
        ToolExecutor, UiHooks,
    };
    use crate::store::NodeStore;
    use crate::agent;
    use axum::Router;
    use serde_json::Value;
    use std::{collections::HashMap, sync::Arc, time::Duration};
    use tokio::sync::RwLock;
    use tracing::info;

    pub type NodeStartHook = Box<dyn FnOnce(AppState) + Send>;

    pub fn build_http_client() -> reqwest::Client {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(8))
            .tcp_keepalive(Duration::from_secs(30))
            .tcp_nodelay(true)
            .pool_idle_timeout(Duration::from_secs(60))
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    }

    pub struct NodeRunOptions {
        pub config: NodeConfig,
        pub local_tools: Vec<Value>,
        pub tool_executor: Option<ToolExecutor>,
        pub display: Option<DisplayHandle>,
        pub ui: Option<Arc<dyn UiHooks>>,
        pub skills: Vec<Arc<dyn Skill>>,
        pub extra_public_routes: Vec<Router<AppState>>,
        pub extra_protected_routes: Vec<Router<AppState>>,
        pub on_start: Vec<NodeStartHook>,
    }

    impl NodeRunOptions {
        pub fn new(config: NodeConfig) -> Self {
            Self {
                config,
                local_tools: vec![],
                tool_executor: None,
                display: None,
                ui: None,
                skills: vec![],
                extra_public_routes: vec![],
                extra_protected_routes: vec![],
                on_start: vec![],
            }
        }
    }

    pub async fn run_node(config: NodeConfig) -> Result<(), String> {
        run_node_with_options(NodeRunOptions::new(config)).await
    }

    pub async fn run_node_with_tools(
        config: NodeConfig,
        local_tools: Vec<Value>,
        tool_executor: Option<ToolExecutor>,
    ) -> Result<(), String> {
        let mut opts = NodeRunOptions::new(config);
        opts.local_tools = local_tools;
        opts.tool_executor = tool_executor;
        run_node_with_options(opts).await
    }

    pub async fn run_node_with_display(
        config: NodeConfig,
        local_tools: Vec<Value>,
        tool_executor: Option<ToolExecutor>,
        display: Option<DisplayHandle>,
    ) -> Result<(), String> {
        let mut opts = NodeRunOptions::new(config);
        opts.local_tools = local_tools;
        opts.tool_executor = tool_executor;
        opts.display = display;
        run_node_with_options(opts).await
    }

    pub async fn run_node_with_options(opts: NodeRunOptions) -> Result<(), String> {
        let NodeRunOptions {
            config,
            local_tools,
            tool_executor,
            display,
            ui,
            skills,
            extra_public_routes,
            extra_protected_routes,
            on_start,
        } = opts;
        let store = Arc::new(NodeStore::open(&config.data_dir)?);
        let http = build_http_client();
        let display = display.unwrap_or_default();
        let ui = ui.unwrap_or_else(|| Arc::new(NoopUiHooks));
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let shutdown_store = store.clone();
        let state = AppState {
            config: config.clone(),
            store,
            http,
            peers: Arc::new(RwLock::new(HashMap::new())),
            peer_senders: Arc::new(RwLock::new(HashMap::new())),
            pending_calls: Arc::new(RwLock::new(HashMap::new())),
            diagnostics: Arc::new(RwLock::new(NodeDiagnostics::default())),
            local_tools: Arc::new(std::sync::RwLock::new(local_tools)),
            tool_executor,
            display,
            ui,
            skills,
            shutdown_rx,
        };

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
        agent::spawn_memory_maintenance_loop(state.clone());
        for skill in &state.skills {
            skill.on_start(state.clone());
        }
        for hook in on_start {
            hook(state.clone());
        }

        let app = build_router_with_routes(state, extra_public_routes, extra_protected_routes);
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
            Ok((log, ckpt)) => {
                info!("shutdown WAL checkpoint complete (log={log}, checkpointed={ckpt})")
            }
            Err(err) => tracing::warn!("shutdown WAL checkpoint failed: {err}"),
        }
        res
    }

    async fn shutdown_signal() {
        let ctrl_c = async {
            let _ = tokio::signal::ctrl_c().await;
        };
        #[cfg(unix)]
        let terminate = async {
            if let Ok(mut sig) =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            {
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
