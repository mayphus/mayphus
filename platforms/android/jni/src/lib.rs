use jni::objects::{JClass, JString};
use jni::JNIEnv;
use mayphus_core::{config::NodeConfig, run_node};
use std::path::PathBuf;
use std::sync::OnceLock;

static STARTED: OnceLock<()> = OnceLock::new();

#[no_mangle]
pub extern "system" fn Java_org_mayphus_node_NativeCore_start(
    mut env: JNIEnv,
    _class: JClass,
    data_dir: JString,
    api_key: JString,
    peer_url: JString,
    amap_key: JString,
) {
    if STARTED.set(()).is_err() {
        return;
    }

    let data_dir: String = env
        .get_string(&data_dir)
        .map(|s| s.into())
        .unwrap_or_else(|_| "/data/local/tmp/mayphus".into());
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
    if !amap_key.trim().is_empty() {
        std::env::set_var("MAYPHUS_AMAP_KEY", amap_key.trim());
    }

    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        let mut cfg = NodeConfig::from_env();
        cfg.node_id = "android".into();
        cfg.listen_addr = "127.0.0.1:9123".into();
        cfg.data_dir = PathBuf::from(data_dir);
        if !api_key.trim().is_empty() {
            cfg.gemini_api_key = api_key;
        }
        if !peer_url.trim().is_empty() {
            cfg.peers = vec![peer_url];
        }

        rt.block_on(async move {
            let _ = run_node(cfg).await;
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
        std::env::set_var("MAYPHUS_ORIGIN_LONLAT", trimmed);
        if mayphus_core::copilot::has_active_trip() {
            if let Ok(status) = mayphus_core::copilot::check_active_trip_status(trimmed) {
                let card = mayphus_core::copilot::build_nav_card(&status);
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
