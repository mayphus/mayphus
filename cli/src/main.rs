mod cli;
mod cmd;
mod init;
mod speaker;
mod tools;
#[cfg(feature = "eval-memory")]
mod memory_eval;

use mayphus::{
    config::NodeConfig,
    node::{DisplayHandle, ToolExecutor},
    run_node_with_options, NodeRunOptions,
};
use serde_json::Value;
use std::io::IsTerminal;
use tools::tools_for_features;

const USAGE: &str = "\
Usage: mayphus [COMMAND]

Commands:
  (none, TTY)                Interactive chat (connects to hub or starts locally)
  chat [--url URL]           Force interactive chat
  serve, run                 Start the Mayphus node daemon (default when non-TTY)
  init                       Interactive setup wizard for ~/.mayphus/
  ask [--json] [--url URL] <TASK...> Run a task or question through the personal agent
  status [--json] [URL]      Show live fleet status
  memory [list|search|add|forget]    Inspect, add, or forget synced living memories
  timers [list|set|cancel|snooze]    Manage synced timers, alarms, and reminders
  persona [list|set|tune|reset]      Switch or tune the shared fleet-wide AI persona
  nodes [--json] [URL]       List all nodes (self + connected peers)
  doctor [--e2e] [URL]       Check local config and daemon health (and live E2E)
  mcp [--url URL]            Run standard stdio MCP server for AI agents (Antigravity, CrewAI, etc.)
  eval-memory [--json]       Run 20-case golden memory synthesis eval against LLM
  help, -h, --help           Show this help message
  version, -V, --version     Show version
";

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None => {
            if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
                if let Err(err) = cmd::repl::run_repl_cli(&[]).await {
                    eprintln!("mayphus error: {err}");
                    std::process::exit(1);
                }
                return;
            }
        }
        Some("chat") => {
            if let Err(err) = cmd::repl::run_repl_cli(&args[1..]).await {
                eprintln!("mayphus error: {err}");
                std::process::exit(1);
            }
            return;
        }
        Some(a) if a == "--url" || a.starts_with("--url=") => {
            if let Err(err) = cmd::repl::run_repl_cli(&args).await {
                eprintln!("mayphus error: {err}");
                std::process::exit(1);
            }
            return;
        }
        Some("serve") | Some("run") => {}
        Some("init") => {
            if let Err(err) = init::run_init_wizard() {
                eprintln!("mayphus init error: {err}");
                std::process::exit(1);
            }
            return;
        }
        Some("ask") => {
            if let Err(err) = cmd::ask::run_ask_cli(&args[1..]).await {
                eprintln!("mayphus ask error: {err}");
                std::process::exit(1);
            }
            return;
        }
        Some("status") => {
            if let Err(err) = cmd::status::run_status_cli(&args[1..]).await {
                eprintln!("mayphus status error: {err}");
                std::process::exit(1);
            }
            return;
        }
        Some("memory") => {
            if let Err(err) = cmd::memory::run_memory_cli(&args[1..]).await {
                eprintln!("mayphus memory error: {err}");
                std::process::exit(1);
            }
            return;
        }
        Some("timers") => {
            if let Err(err) = cmd::timers::run_timers_cli(&args[1..]).await {
                eprintln!("mayphus timers error: {err}");
                std::process::exit(1);
            }
            return;
        }
        Some("persona") => {
            if let Err(err) = cmd::persona::run_persona_cli(&args[1..]).await {
                eprintln!("mayphus persona error: {err}");
                std::process::exit(1);
            }
            return;
        }
        Some("nodes") => {
            if let Err(err) = cmd::status::run_nodes_cli(&args[1..]).await {
                eprintln!("mayphus nodes error: {err}");
                std::process::exit(1);
            }
            return;
        }
        Some("doctor") => {
            if let Err(err) = cmd::status::run_doctor_cli(&args[1..]).await {
                eprintln!("mayphus doctor error: {err}");
                std::process::exit(1);
            }
            return;
        }
        #[cfg(feature = "mcp")]
        Some("mcp") => {
            let mcp_usage = "Usage:\n  mayphus mcp [--url URL]";
            let (rest, url) = match cli::extract_url_flags(&args[1..], mcp_usage) {
                Ok(v) => v,
                Err(err) => {
                    eprintln!("mayphus mcp error: {err}");
                    std::process::exit(1);
                }
            };
            if let Some(arg) = rest.first() {
                match arg.as_str() {
                    "--help" | "-h" => {
                        println!("{mcp_usage}");
                        return;
                    }
                    other if other.starts_with('-') => {
                        eprintln!("mayphus mcp error: unknown flag: {other}\n{mcp_usage}");
                        std::process::exit(1);
                    }
                    other => {
                        eprintln!("mayphus mcp error: unexpected argument: {other}\n{mcp_usage}");
                        std::process::exit(1);
                    }
                }
            }
            let res = async {
                let client = cli::CliClient::resolve(url.as_deref(), 90)?;
                mayphus_mcp::server::run_stdio_server(&client).await
            }
            .await;
            if let Err(err) = res {
                eprintln!("mayphus mcp error: {err}");
                std::process::exit(1);
            }
            return;
        }
        #[cfg(feature = "eval-memory")]
        Some("eval-memory") => {
            if let Err(err) = cmd::memory::run_eval_memory_cli(&args[1..]).await {
                eprintln!("mayphus eval-memory error: {err}");
                std::process::exit(1);
            }
            return;
        }
        Some("help") | Some("-h") | Some("--help") => {
            print!("{USAGE}");
            return;
        }
        Some("version") | Some("-V") | Some("--version") => {
            println!("mayphus {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        Some(other) => {
            eprintln!("mayphus: unknown command '{other}'\n\n{USAGE}");
            std::process::exit(2);
        }
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    #[cfg_attr(not(feature = "edge"), allow(unused_mut))]
    let mut config = NodeConfig::from_env();
    #[cfg(feature = "edge")]
    {
        let has_nonempty_env = |key: &str| {
            std::env::var(key)
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false)
        };
        let edge_io = std::env::var("MAYPHUS_EDGE_AUDIO").as_deref() == Ok("1")
            || has_nonempty_env("MAYPHUS_EVDEV_PATH")
            || has_nonempty_env("MAYPHUS_WAKE_CMD")
            || has_nonempty_env("MAYPHUS_LED_RING_PATH");

        if edge_io {
            let local_addr = config.listen_addr.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(400)).await;
                mayphus_edge::edge_audio::watch_edge_io(&local_addr).await;
            });
        }

        if has_nonempty_env("MAYPHUS_LED_RING_PATH")
            && !config.features.iter().any(|f| f == "led")
        {
            config.features.push("led".to_string());
        }
    }

    let opts = build_node_options(config).await;

    if let Err(err) = run_node_with_options(opts).await {
        eprintln!("mayphus fatal error: {err}");
        std::process::exit(1);
    }
    // Exit immediately after graceful WAL checkpoint so blocking evdev threads cannot hang shutdown.
    std::process::exit(0);
}

pub(crate) async fn build_node_options(config: NodeConfig) -> NodeRunOptions {
    let display = DisplayHandle::new();
    let (tools, exec): (Vec<Value>, Option<ToolExecutor>) =
        tools_for_features(&config.features, config.clone(), display.clone());

    let mut modules = mayphus_tools::default_modules();
    modules.push(std::sync::Arc::new(mayphus_stage::AtmosphereModule));
    modules.push(std::sync::Arc::new(mayphus_stage::StandbyModule));
    #[cfg_attr(not(any(feature = "mcp", feature = "sip", feature = "sense")), allow(unused_mut))]
    let mut opts = NodeRunOptions {
        config,
        local_tools: tools,
        tool_executor: exec,
        display: Some(display),
        ui: Some(mayphus_stage::hooks()),
        modules,
        extra_public_routes: vec![],
        extra_protected_routes: vec![mayphus_voice::routes()],
        on_start: vec![mayphus_stage::standby_hook()],
    };
    mayphus_tools::camera::attach(&mut opts);
    mayphus_stage::photos::attach(&mut opts);
    #[cfg(feature = "sense")]
    mayphus_sense::attach(&mut opts);
    #[cfg(feature = "mcp")]
    mayphus_mcp::attach(&mut opts).await;
    #[cfg(feature = "sip")]
    mayphus_voice::sip::attach(&mut opts);
    opts
}

