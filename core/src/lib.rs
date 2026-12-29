#[cfg(feature = "server")]
pub mod agent;
pub mod audio;
#[cfg(feature = "server")]
pub mod client;
pub mod config;
#[cfg(feature = "server")]
pub mod display;
#[cfg(feature = "server")]
pub mod http;
#[cfg(feature = "server")]
pub mod llm;
pub mod memory;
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
        run_peer_connectors, AppState, DisplayHandle, Module, NoopUiHooks, ToolExecutor, UiHooks,
    };
    use crate::store::NodeStore;
    use crate::agent;
    use axum::Router;
    use serde_json::Value;
    use std::{sync::Arc, time::Duration};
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
        pub modules: Vec<Arc<dyn Module>>,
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
                modules: vec![],
                extra_public_routes: vec![],
                extra_protected_routes: vec![],
                on_start: vec![],
            }
        }
    }

    pub async fn run_node(config: NodeConfig) -> Result<(), String> {
        run_node_with_options(NodeRunOptions::new(config)).await
    }

    pub struct EmbeddedNode {
        pub addr: std::net::SocketAddr,
        shutdown_tx: tokio::sync::watch::Sender<bool>,
        handle: tokio::task::JoinHandle<()>,
    }

    impl EmbeddedNode {
        pub async fn shutdown(self) {
            let _ = self.shutdown_tx.send(true);
            let _ = tokio::time::timeout(Duration::from_secs(2), self.handle).await;
        }
    }

    async fn boot_node(
        opts: NodeRunOptions,
        listen_override: Option<&str>,
    ) -> Result<
        (
            std::net::SocketAddr,
            tokio::net::TcpListener,
            Router,
            tokio::sync::watch::Sender<bool>,
            tokio::sync::watch::Receiver<bool>,
            Arc<NodeStore>,
            NodeConfig,
        ),
        String,
    > {
        let NodeRunOptions {
            config,
            local_tools,
            tool_executor,
            display,
            ui,
            modules,
            extra_public_routes,
            extra_protected_routes,
            on_start,
        } = opts;
        let bind_addr = listen_override.unwrap_or(&config.listen_addr);
        let store = Arc::new(NodeStore::open(&config.data_dir)?);
        let display = display.unwrap_or_default();
        let ui = ui.unwrap_or_else(|| Arc::new(NoopUiHooks));
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let shutdown_store = store.clone();
        let mut state = AppState::new(config.clone(), store);
        state.local_tools = Arc::new(std::sync::RwLock::new(local_tools));
        state.tool_executor = tool_executor;
        state.display = display;
        state.ui = ui;
        state.modules = modules;
        state.shutdown_rx = shutdown_rx.clone();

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
        for module in &state.modules {
            module.on_start(state.clone());
        }
        for hook in on_start {
            hook(state.clone());
        }

        let app = build_router_with_routes(state, extra_public_routes, extra_protected_routes);
        let listener = tokio::net::TcpListener::bind(bind_addr)
            .await
            .map_err(|e| format!("bind {bind_addr}: {e}"))?;
        let local_addr = listener
            .local_addr()
            .map_err(|e| format!("local_addr {bind_addr}: {e}"))?;

        Ok((
            local_addr,
            listener,
            app,
            shutdown_tx,
            shutdown_rx,
            shutdown_store,
            config,
        ))
    }

    pub async fn start_embedded_node(opts: NodeRunOptions) -> Result<EmbeddedNode, String> {
        let (addr, listener, app, shutdown_tx, mut shutdown_rx, shutdown_store, config) =
            boot_node(opts, Some("127.0.0.1:0")).await?;
        info!(
            "mayphus embedded node '{}' listening on {addr} (features: {:?})",
            config.node_id, config.features
        );
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    while !*shutdown_rx.borrow() {
                        if shutdown_rx.changed().await.is_err() {
                            break;
                        }
                    }
                })
                .await;
            let _ = shutdown_store.checkpoint_wal();
        });
        Ok(EmbeddedNode {
            addr,
            shutdown_tx,
            handle,
        })
    }

    pub async fn run_node_with_options(opts: NodeRunOptions) -> Result<(), String> {
        let (_, listener, app, shutdown_tx, _shutdown_rx, shutdown_store, config) =
            boot_node(opts, None).await?;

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
