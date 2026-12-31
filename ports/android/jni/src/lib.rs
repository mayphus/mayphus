#[cfg(feature = "vision")]
mod vision;

use jni::objects::{GlobalRef, JByteArray, JClass, JString, JValue};
use jni::sys::{jboolean, jint};
use jni::{JNIEnv, JavaVM};
use mayphus::node::ToolExecutor;
use mayphus::{config::NodeConfig, run_node_with_options, NodeRunOptions};
use serde_json::{json, Value};
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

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

fn build_java_tool_executor(jvm: Arc<JavaVM>, cls_ref: Arc<GlobalRef>) -> ToolExecutor {
    Arc::new(move |name: String, args: Value| {
        let jvm = jvm.clone();
        let cls_ref = cls_ref.clone();
        let args_json = args.to_string();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || -> Result<Value, String> {
                let mut env = jvm
                    .attach_current_thread()
                    .map_err(|e| format!("JNI attach failed: {e}"))?;
                let j_name = env
                    .new_string(&name)
                    .map_err(|e| format!("JNI new_string(name) failed: {e}"))?;
                let j_args = env
                    .new_string(&args_json)
                    .map_err(|e| format!("JNI new_string(args) failed: {e}"))?;
                let cls: &JClass = cls_ref.as_obj().into();
                let call = env.call_static_method(
                    cls,
                    "invokeJavaTool",
                    "(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
                    &[JValue::Object(&j_name), JValue::Object(&j_args)],
                );
                let raw_res = match call {
                    Ok(v) => v,
                    Err(err) => {
                        let _ = env.exception_clear();
                        return Err(format!("JNI invokeJavaTool failed: {err}"));
                    }
                };
                let j_obj = raw_res
                    .l()
                    .map_err(|e| format!("JNI return type error: {e}"))?;
                let raw_str: String = env
                    .get_string(&JString::from(j_obj))
                    .map(|s| s.into())
                    .map_err(|e| format!("JNI read return string failed: {e}"))?;
                let parsed: Value = serde_json::from_str(&raw_str)
                    .unwrap_or_else(|_| json!({ "ok": false, "error": raw_str }));
                if parsed.get("ok").and_then(Value::as_bool) == Some(true) {
                    Ok(parsed)
                } else {
                    Err(parsed
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("tool failed")
                        .to_string())
                }
            })
            .await
            .map_err(|e| format!("tool join error: {e}"))?
        })
    })
}

#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_org_mayphus_node_NativeCore_start(
    mut env: JNIEnv,
    class: JClass,
    data_dir: JString,
    api_key: JString,
    llm_api_key: JString,
    peer_url: JString,
    amap_key: JString,
    token: JString,
    node_id: JString,
    features_json: JString,
    tools_json: JString,
) {
    if STARTED.set(()).is_err() {
        return;
    }

    let data_dir: String = env
        .get_string(&data_dir)
        .map(|s| s.into())
        .unwrap_or_else(|_| "/data/local/tmp/mayphus".into());
    init_android_logging(Path::new(&data_dir));
    let api_key: String = env
        .get_string(&api_key)
        .map(|s| s.into())
        .unwrap_or_default();
    let llm_api_key: String = env
        .get_string(&llm_api_key)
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
    let features_raw: String = env
        .get_string(&features_json)
        .map(|s| s.into())
        .unwrap_or_default();
    let tools_raw: String = env
        .get_string(&tools_json)
        .map(|s| s.into())
        .unwrap_or_default();

    let extra_features: Vec<String> = serde_json::from_str(&features_raw).unwrap_or_default();
    let local_tools: Vec<Value> = serde_json::from_str(&tools_raw).unwrap_or_default();
    let tool_executor = match (env.get_java_vm(), env.new_global_ref(&class)) {
        (Ok(jvm), Ok(cls_ref)) => Some(build_java_tool_executor(Arc::new(jvm), Arc::new(cls_ref))),
        _ => {
            tracing::warn!("failed to capture JavaVM / NativeCore class ref for JNI tool bridge");
            None
        }
    };

    if !amap_key.trim().is_empty() {
        mayphus_tools::navigation::set_amap_key(amap_key.trim());
    }
    tracing::info!(
        "mayphus-android core starting (tools={}, features={}, navigation_configured={})",
        local_tools.len(),
        extra_features.len(),
        mayphus_tools::navigation::is_configured()
    );

    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        let mut cfg = NodeConfig::from_env();
        if !cfg.features.iter().any(|f| f == "display") {
            cfg.features.push("display".into());
        }
        for feat in extra_features {
            let trimmed = feat.trim();
            if !trimmed.is_empty() && !cfg.features.iter().any(|f| f == trimmed) {
                cfg.features.push(trimmed.to_string());
            }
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
            cfg.gemini_api_key = api_key.trim().into();
        }
        if !llm_api_key.trim().is_empty() {
            cfg.llm_api_key = llm_api_key.trim().into();
        }
        if !token.trim().is_empty() {
            cfg.admin_token = token.trim().into();
        }
        let filtered_candidates: Vec<String> = mayphus::mesh::parse_peer_candidates(&peer_url)
            .into_iter()
            .filter(|u| !is_self_loop_url(u))
            .collect();
        if !filtered_candidates.is_empty() {
            cfg.peers = vec![filtered_candidates.join("|")];
        } else {
            cfg.peers.clear();
        }

        rt.block_on(async move {
            let mut modules = mayphus_tools::default_modules();
            modules.push(Arc::new(mayphus_stage::AtmosphereModule));
            modules.push(Arc::new(mayphus_stage::StandbyModule));
            let _ = run_node_with_options(NodeRunOptions {
                config: cfg,
                local_tools,
                tool_executor,
                display: None,
                ui: Some(mayphus_stage::hooks()),
                modules,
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
    if let Some(status) = mayphus_tools::navigation::record_location_fix(&val) {
        let card = mayphus_stage::a2ui::build_nav_surface(&status).unwrap_or(serde_json::Value::Null);
        let cue = status.get("cue").cloned().unwrap_or(serde_json::Value::Null);
        let payload = serde_json::json!({ "card": card, "cue": cue }).to_string();
        if let Ok(jstr) = env.new_string(payload) {
            return jstr.into_raw();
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
    if mayphus_tools::navigation::has_active_trip() {
        1
    } else {
        0
    }
}

#[no_mangle]
pub extern "system" fn Java_org_mayphus_node_NativeCore_isNavigationConfigured(
    _env: JNIEnv,
    _class: JClass,
) -> jboolean {
    if mayphus_tools::navigation::is_configured() {
        1
    } else {
        0
    }
}

#[no_mangle]
pub extern "system" fn Java_org_mayphus_node_NativeCore_visionInit<'local>(
    #[cfg_attr(not(feature = "vision"), allow(unused_mut, unused_variables))] mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    #[cfg_attr(not(feature = "vision"), allow(unused_variables))] model_path: JString<'local>,
) -> jboolean {
    #[cfg(feature = "vision")]
    {
        let path: String = env
            .get_string(&model_path)
            .map(|s| s.into())
            .unwrap_or_default();
        if path.trim().is_empty() {
            return 0;
        }
        match vision::init_model(path.trim()) {
            Ok(()) => 1,
            Err(err) => {
                tracing::warn!("visionInit failed ({path}): {err}");
                0
            }
        }
    }
    #[cfg(not(feature = "vision"))]
    {
        0
    }
}

#[no_mangle]
pub extern "system" fn Java_org_mayphus_node_NativeCore_visionDetect<'local>(
    env: JNIEnv<'local>,
    _class: JClass<'local>,
    #[cfg_attr(not(feature = "vision"), allow(unused_variables))] rgb_bytes: JByteArray<'local>,
    #[cfg_attr(not(feature = "vision"), allow(unused_variables))] width: jint,
    #[cfg_attr(not(feature = "vision"), allow(unused_variables))] height: jint,
) -> jni::sys::jstring {
    #[cfg(feature = "vision")]
    let result = if width > 0 && height > 0 {
        match env.convert_byte_array(rgb_bytes) {
            Ok(buf) => match vision::detect_rgb(&buf, width as usize, height as usize) {
                Ok(tracks) => serde_json::to_string(&tracks).unwrap_or_else(|_| "[]".into()),
                Err(err) => {
                    tracing::debug!("visionDetect error: {err}");
                    "[]".into()
                }
            },
            Err(_) => "[]".into(),
        }
    } else {
        "[]".into()
    };
    #[cfg(not(feature = "vision"))]
    let result = "[]".to_string();
    env.new_string(result)
        .map(|s| s.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

#[no_mangle]
pub extern "system" fn Java_org_mayphus_node_NativeCore_visionResetTracker(
    _env: JNIEnv,
    _class: JClass,
) {
    #[cfg(feature = "vision")]
    vision::reset_tracker();
}
