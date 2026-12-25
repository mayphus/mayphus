#[cfg(feature = "copilot")]
mod copilot;

#[cfg(not(feature = "copilot"))]
mod copilot {
    use mayphus::node::ToolExecutor;
    use serde_json::{json, Value};

    pub fn set_amap_key(_key: &str) {}
    pub fn set_origin_lonlat(_val: &str) {}
    pub fn has_active_trip() -> bool {
        false
    }
    pub fn check_active_trip_status(_origin: &str) -> Result<Value, String> {
        Err("copilot feature disabled".into())
    }
    pub fn build_nav_card(_status: &Value) -> Value {
        json!({})
    }
    pub fn copilot_tool_decls() -> Vec<Value> {
        vec![]
    }
    pub fn copilot_tool_executor() -> ToolExecutor {
        std::sync::Arc::new(|name, _| {
            Box::pin(async move { Err(format!("Unknown local tool: {name}")) })
        })
    }
}

use jni::objects::{JClass, JString};
use jni::sys::jboolean;
use jni::JNIEnv;
use mayphus::{config::NodeConfig, run_node_with_options, NodeRunOptions};
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

static STARTED: OnceLock<()> = OnceLock::new();
const MAX_LOG_BYTES: u64 = 512 * 1024;

fn init_android_logging(data_dir: &Path) {
    let _ = std::fs::create_dir_all(data_dir);
    let log_path = data_dir.join("core.log");
    if let Ok(meta) = std::fs::metadata(&log_path) {
        if meta.len() > MAX_LOG_BYTES {
            let _ = std::fs::write(&log_path, "");
        }
    }
    let Ok(file) = OpenOptions::new().create(true).append(true).open(&log_path) else {
        return;
    };
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(Mutex::new(file))
        .try_init();
}

fn is_self_loop_url(url: &str) -> bool {
    let u = url.trim().to_ascii_lowercase();
    u.contains("127.0.0.1:9123") || u.contains("localhost:9123")
}

#[no_mangle]
pub extern "system" fn Java_org_mayphus_node_NativeCore_start(
    mut env: JNIEnv,
    _class: JClass,
    data_dir: JString,
    api_key: JString,
    peer_url: JString,
    amap_key: JString,
    token: JString,
    node_id: JString,
) {
    if STARTED.set(()).is_err() {
        return;
    }

    let data_dir: String = env
        .get_string(&data_dir)
        .map(|s| s.into())
        .unwrap_or_else(|_| "/data/local/tmp/mayphus".into());
    init_android_logging(Path::new(&data_dir));
    tracing::info!("mayphus-android core starting (copilot={})", cfg!(feature = "copilot"));
    let api_key: String = env
        .get_string(&api_key)
        .map(|s| s.into())
        .unwrap_or_default();
    let peer_url: String = env
        .get_string(&peer_url)
        .map(|s| s.into())
        .unwrap_or_default();
    let amap_key: String = env
        .get_string(&amap_key)
        .map(|s| s.into())
        .unwrap_or_default();
    let token: String = env
        .get_string(&token)
        .map(|s| s.into())
        .unwrap_or_default();
    let node_id: String = env
        .get_string(&node_id)
        .map(|s| s.into())
        .unwrap_or_default();
    if !amap_key.trim().is_empty() {
        copilot::set_amap_key(amap_key.trim());
    }

    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        let mut cfg = NodeConfig::from_env();
        if !cfg.features.iter().any(|f| f == "display") {
            cfg.features.push("display".into());
        }
        let clean_node_id = node_id.trim();
        cfg.node_id = if clean_node_id.is_empty() {
            "android".into()
        } else {
            clean_node_id.into()
        };
        cfg.listen_addr = "127.0.0.1:9123".into();
        cfg.data_dir = PathBuf::from(data_dir);
        if !api_key.trim().is_empty() {
            cfg.gemini_api_key = api_key;
        }
        if !token.trim().is_empty() {
            cfg.admin_token = token.trim().into();
        }
        let clean_peer = peer_url.trim();
        if !clean_peer.is_empty() && !is_self_loop_url(clean_peer) {
            cfg.peers = vec![clean_peer.into()];
        } else {
            cfg.peers.clear();
        }

        rt.block_on(async move {
            let _ = run_node_with_options(NodeRunOptions {
                config: cfg,
                local_tools: copilot::copilot_tool_decls(),
                tool_executor: Some(copilot::copilot_tool_executor()),
                display: None,
                ui: Some(mayphus_ui::hooks()),
                skills: mayphus_skills::default_skills(),
                extra_public_routes: vec![],
                extra_protected_routes: vec![mayphus_voice::routes()],
                on_start: vec![],
            })
            .await;
        });
    });
}

#[no_mangle]
pub extern "system" fn Java_org_mayphus_node_NativeCore_setLocation<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    lon_lat: JString<'local>,
) -> jni::sys::jstring {
    let val: String = env
        .get_string(&lon_lat)
        .map(|s| s.into())
        .unwrap_or_default();
    let trimmed = val.trim();
    if !trimmed.is_empty() {
        copilot::set_origin_lonlat(trimmed);
        if copilot::has_active_trip() {
            if let Ok(status) = copilot::check_active_trip_status(trimmed) {
                let card = copilot::build_nav_card(&status);
                let cue = status.get("cue").cloned().unwrap_or(serde_json::Value::Null);
                let payload = serde_json::json!({ "card": card, "cue": cue }).to_string();
                if let Ok(jstr) = env.new_string(payload) {
                    return jstr.into_raw();
                }
            }
        }
    }
    env.new_string("")
        .map(|s| s.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

#[no_mangle]
pub extern "system" fn Java_org_mayphus_node_NativeCore_hasActiveTrip(
    _env: JNIEnv,
    _class: JClass,
) -> jboolean {
    if copilot::has_active_trip() {
        1
    } else {
        0
    }
}

#[no_mangle]
pub extern "system" fn Java_org_mayphus_node_NativeCore_isCopilotEnabled(
    _env: JNIEnv,
    _class: JClass,
) -> jboolean {
    if cfg!(feature = "copilot") {
        1
    } else {
        0
    }
}
