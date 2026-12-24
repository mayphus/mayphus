mod cli;
#[cfg(feature = "edge")]
mod edge_audio;
#[cfg(feature = "echo-dsp")]
mod echo_dsp;
mod init;
mod inspect;
#[cfg(feature = "eval-memory")]
mod interaction_eval;
#[cfg(feature = "edge")]
mod led;
#[cfg(feature = "media")]
mod media;
#[cfg(feature = "eval-memory")]
mod memory_eval;
mod speaker;
mod status;
mod tools;

use mayphus_core::{
    config::NodeConfig,
    node::{DisplayHandle, ToolExecutor},
    run_node_with_display,
};
use serde_json::Value;
use tools::tools_for_features;

const USAGE: &str = "\
Usage: mayphus [COMMAND]

Commands:
  serve, run                 Start the Mayphus node daemon (default)
  init                       Interactive setup wizard for ~/.mayphus/
  ask [--json] [--url URL] <TASK...> Run a task or question through the personal agent
  status [--json] [URL]      Show live fleet status
  memory [list|search|add|forget]    Inspect, add, or forget synced living memories
  timers [list|set|cancel|snooze]    Manage synced timers, alarms, and reminders
  nodes [--json] [URL]       List all nodes (self + connected peers)
  doctor [--e2e] [URL]       Check local config, profile, daemon health (and live E2E)
  eval-memory [--json]       Run 20-case golden memory synthesis eval against LLM
  eval-interactions [--json] Run golden weather/UI/smart-home interaction eval against LLM
  help, -h, --help           Show this help message
  version, -V, --version     Show version
";

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("serve") | Some("run") => {}
        Some("init") => {
            if let Err(err) = init::run_init_wizard() {
                eprintln!("mayphus init error: {err}");
                std::process::exit(1);
            }
            return;
        }
        Some("ask") => {
            if let Err(err) = inspect::run_ask_cli(&args[1..]).await {
                eprintln!("mayphus ask error: {err}");
                std::process::exit(1);
            }
            return;
        }
        Some("status") => {
            if let Err(err) = status::run_status_cli(&args[1..]).await {
                eprintln!("mayphus status error: {err}");
                std::process::exit(1);
            }
            return;
        }
        Some("memory") => {
            if let Err(err) = inspect::run_memory_cli(&args[1..]).await {
                eprintln!("mayphus memory error: {err}");
                std::process::exit(1);
            }
            return;
        }
        Some("timers") => {
            if let Err(err) = inspect::run_timers_cli(&args[1..]).await {
                eprintln!("mayphus timers error: {err}");
                std::process::exit(1);
            }
            return;
        }
        Some("nodes") => {
            if let Err(err) = status::run_nodes_cli(&args[1..]).await {
                eprintln!("mayphus nodes error: {err}");
                std::process::exit(1);
            }
            return;
        }
        Some("doctor") => {
            if let Err(err) = status::run_doctor_cli(&args[1..]).await {
                eprintln!("mayphus doctor error: {err}");
                std::process::exit(1);
            }
            return;
        }
        #[cfg(feature = "eval-memory")]
        Some("eval-memory") => {
            if let Err(err) = inspect::run_eval_memory_cli(&args[1..]).await {
                eprintln!("mayphus eval-memory error: {err}");
                std::process::exit(1);
            }
            return;
        }
        #[cfg(feature = "eval-memory")]
        Some("eval-interactions") => {
            if let Err(err) = inspect::run_eval_interactions_cli(&args[1..]).await {
                eprintln!("mayphus eval-interactions error: {err}");
                std::process::exit(1);
            }
            return;
        }
        Some("help") | Some("-h") | Some("--help") => {
            print!("{USAGE}");
            return;
        }
        Some("version") | Some("-V") | Some("--version") => {
            let profile = mayphus_core::profile::BUILD_PROFILE;
            let profile_suffix = if profile != "default" && !profile.is_empty() {
                format!(" [profile: {profile}]")
            } else {
                String::new()
            };
            println!("mayphus {}{profile_suffix}", env!("CARGO_PKG_VERSION"));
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
                edge_audio::watch_edge_io(&local_addr).await;
            });
        }

        if has_nonempty_env("MAYPHUS_LED_RING_PATH")
            && !config.features.iter().any(|f| f == "led")
        {
            config.features.push("led".to_string());
        }
    }

    let display = DisplayHandle::new();
    let (tools, exec): (Vec<Value>, Option<ToolExecutor>) =
        tools_for_features(&config.features, config.clone(), display.clone());
    #[cfg(feature = "media")]
    let extra_routes = if config.features.iter().any(|f| f == "media") {
        Some(media::media_routes())
    } else {
        None
    };
    #[cfg(not(feature = "media"))]
    let extra_routes = None;

    if let Err(err) = run_node_with_display(config, tools, exec, extra_routes, Some(display)).await {
        eprintln!("mayphus fatal error: {err}");
        std::process::exit(1);
    }
}

