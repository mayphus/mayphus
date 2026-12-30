//! General fleet-wide camera capability (`camera_look` tool + `/api/cameras` route).
//! Unifies on-demand visual inspection across any mesh node advertising `"camera"` +
//! `camera_capture` (e.g. Mi 8, future webcams/ESP32-CAM) and any optional HTTP/Frigate
//! snapshot sources configured in `{data_dir}/cameras.json`.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CameraSourceConfig {
    pub id: String,
    #[serde(default)]
    pub label: String,
    pub url: String,
    #[serde(default)]
    pub aliases: Vec<String>,
}

pub fn match_camera_source<'a>(
    sources: &'a [CameraSourceConfig],
    query: &str,
) -> Option<&'a CameraSourceConfig> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return None;
    }
    // Exact match on id / label / alias first.
    if let Some(found) = sources.iter().find(|s| {
        s.id.eq_ignore_ascii_case(&q)
            || s.label.eq_ignore_ascii_case(&q)
            || s.aliases.iter().any(|a| a.eq_ignore_ascii_case(&q))
    }) {
        return Some(found);
    }
    // Substring match fallback.
    sources.iter().find(|s| {
        let id = s.id.to_ascii_lowercase();
        let lbl = s.label.to_ascii_lowercase();
        q.contains(&id)
            || (!lbl.is_empty() && (q.contains(&lbl) || lbl.contains(&q)))
            || s.aliases.iter().any(|a| {
                let al = a.trim().to_ascii_lowercase();
                !al.is_empty() && (q.contains(&al) || al.contains(&q))
            })
    })
}

#[cfg(feature = "server")]
mod server_impl {
    use super::*;
    use axum::{extract::State, routing::get, Json, Router};
    use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
    use mayphus::mesh::{call_peer_tool_with_timeout, find_peers_with_feature, find_tool_owner, peer_has_tool};
    use mayphus::node::{AppState, Module, ToolExecutor};
    use mayphus::NodeRunOptions;
    use serde_json::{json, Value};
    use std::future::Future;
    use std::path::Path;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::time::Duration;
    use tracing::info;

    const MAX_SNAPSHOT_BYTES: usize = 4 * 1024 * 1024;

    pub struct CameraModule;

    impl Module for CameraModule {
        fn tool_decls(&self) -> Vec<Value> {
            vec![json!({
                "name": "camera_look",
                "description": "Capture a fresh photo from any camera in the Mayphus fleet (e.g. Mi 8 back/front camera, 3D printer, living room camera) and analyze what is visible. Use action='list' to inspect all available cameras. Never dumps raw image bytes into text history.",
                "voice": false,
                "parameters": {
                    "type": "object",
                    "properties": {
                        "action": {
                            "type": "string",
                            "description": "look (default), preview/open (open live viewfinder with on-device object detection), close (close live viewfinder), or list"
                        },
                        "question": {
                            "type": "string",
                            "description": "What to identify, read, or check in the photo (e.g. 'What animal is this? Explain simply for a toddler', 'Is the 3D print clean?')"
                        },
                        "camera": {
                            "type": "string",
                            "description": "Optional camera name, alias, or nodeId (e.g. 'mi8', 'a1mini', 'xiaomi', 'living room'). Defaults to the primary available camera."
                        },
                        "facing": {
                            "type": "string",
                            "description": "Optional lens for dual-camera devices: 'back' (default) or 'front'"
                        },
                        "zoom": {
                            "type": "number",
                            "description": "Optional digital zoom factor 1.0 to 4.0 for zoom-capable cameras"
                        },
                        "showOnScreen": {
                            "type": "boolean",
                            "description": "Preview the captured snapshot on the capturing device screen if supported (default true)"
                        },
                        "cropBox": {
                            "type": "array",
                            "items": { "type": "number" },
                            "description": "Optional normalized [x1,y1,x2,y2] bounding box for smart-cropped capture"
                        }
                    }
                }
            })]
        }

        fn handles(&self, tool_name: &str) -> bool {
            tool_name == "camera_look"
        }

        fn execute(
            &self,
            state: &AppState,
            _tool_name: &str,
            args: &Value,
        ) -> Pin<Box<dyn Future<Output = Value> + Send>> {
            let state = state.clone();
            let args = args.clone();
            Box::pin(async move { execute_camera_look(&state, &args).await })
        }

        fn routes(&self) -> Router<AppState> {
            Router::new().route("/api/cameras", get(handle_cameras_list))
        }
    }

    pub fn load_camera_sources(data_dir: &Path) -> Vec<CameraSourceConfig> {
        let path = data_dir.join("cameras.json");
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return Vec::new();
        };
        serde_json::from_str::<Vec<CameraSourceConfig>>(&raw).unwrap_or_default()
    }

    /// If `{data_dir}/cameras.json` defines HTTP/Frigate snapshot sources, advertise `"camera"`
    /// and register a local `camera_capture` executor so any mesh peer (e.g. Mi 8 on a call)
    /// can capture frames from these fixed cameras on demand.
    pub fn attach(opts: &mut NodeRunOptions) {
        let sources = load_camera_sources(&opts.config.data_dir);
        if sources.is_empty() {
            return;
        }
        if !opts.config.features.iter().any(|f| f == "camera") {
            opts.config.features.push("camera".to_string());
        }
        let names: Vec<String> = sources.iter().map(|s| s.id.clone()).collect();
        let has_cap = opts
            .local_tools
            .iter()
            .any(|t| t.get("name").and_then(Value::as_str) == Some("camera_capture"));
        if !has_cap {
            opts.local_tools.push(json!({
                "name": "camera_capture",
                "description": format!(
                    "Low-level on-demand single-frame capture from configured cameras ({}). Consumed by general camera_look.",
                    names.join(", ")
                ),
                "voice": false,
                "parameters": {
                    "type": "object",
                    "properties": {
                        "camera": { "type": "string", "description": "Camera id or alias" }
                    }
                }
            }));
        }
        let base_exec = opts.tool_executor.take();
        let data_dir = opts.config.data_dir.clone();
        let http = mayphus::build_http_client();
        let wrapped: ToolExecutor = Arc::new(move |name: String, args: Value| {
            let base = base_exec.clone();
            let dir = data_dir.clone();
            let client = http.clone();
            Box::pin(async move {
                if name == "camera_capture" {
                    let cur_sources = load_camera_sources(&dir);
                    if cur_sources.is_empty() {
                        return Err("no configured cameras in cameras.json".into());
                    }
                    let q = args
                        .get("camera")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    let src = if q.is_empty() {
                        cur_sources.first()
                    } else {
                        match_camera_source(&cur_sources, q)
                    };
                    let Some(src) = src else {
                        return Err(format!("no configured camera matching '{q}'"));
                    };
                    let frame = fetch_http_snapshot_with_client(&client, src).await?;
                    return Ok(json!({
                        "ok": true,
                        "captured": true,
                        "camera": frame.camera_label,
                        "mimeType": frame.mime_type,
                        "data": frame.data_b64,
                        "elapsedMs": frame.elapsed_ms,
                    }));
                }
                if let Some(exec) = base {
                    exec(name, args).await
                } else {
                    Err(format!("Unknown local tool: {name}"))
                }
            })
        });
        opts.tool_executor = Some(wrapped);
        info!(
            "camera_capture attached for {} configured source(s): {}",
            sources.len(),
            names.join(", ")
        );
    }

    async fn list_all_cameras(state: &AppState) -> Vec<Value> {
        let mut out = Vec::new();
        if state.has_local_tool("camera_capture") {
            out.push(json!({
                "id": state.config.node_id,
                "kind": "local_node",
                "label": format!("{} camera", state.config.node_id),
            }));
        }
        let peer_ids = {
            let peers = state.peers.read().await;
            let mut ids = find_peers_with_feature(&peers, "camera");
            for (id, meta) in peers.iter() {
                if peer_has_tool(meta, "camera_capture") && !ids.contains(id) {
                    ids.push(id.clone());
                }
            }
            ids.sort();
            ids
        };
        for id in peer_ids {
            out.push(json!({
                "id": id,
                "kind": "mesh_node",
                "label": format!("{id} camera"),
            }));
        }
        for src in load_camera_sources(&state.config.data_dir) {
            out.push(json!({
                "id": src.id,
                "kind": "http_snapshot",
                "label": if src.label.is_empty() { src.id.clone() } else { src.label },
                "aliases": src.aliases,
            }));
        }
        out
    }

    async fn handle_cameras_list(State(state): State<AppState>) -> Json<Value> {
        let cameras = list_all_cameras(&state).await;
        Json(json!({ "ok": true, "cameras": cameras }))
    }

    pub(super) struct CapturedFrame {
        pub(super) camera_label: String,
        pub(super) mime_type: String,
        pub(super) data_b64: String,
        pub(super) width: Option<u64>,
        pub(super) height: Option<u64>,
        pub(super) zoom: Option<f64>,
        pub(super) elapsed_ms: Option<u64>,
        pub(super) detections: Vec<Value>,
    }

    pub(super) fn parse_capture_tool_output(
        res: &Value,
        fallback_label: &str,
    ) -> Result<CapturedFrame, String> {
        let inner = res.get("output").unwrap_or(res);
        // Handle Android's `{ ok: true, output: "<json-string>" }` both locally (where `inner`
        // IS the JSON string) and over mesh RPC (where `inner` is `{ ok: true, output: "<json-string>" }`).
        let parsed_owned: Option<Value> = inner
            .as_str()
            .or_else(|| inner.get("output").and_then(Value::as_str))
            .and_then(|s| serde_json::from_str::<Value>(s).ok());
        let obj = parsed_owned.as_ref().unwrap_or(inner);

        if res.get("ok").and_then(Value::as_bool) == Some(false)
            || inner.get("ok").and_then(Value::as_bool) == Some(false)
        {
            let err = inner
                .get("error")
                .or_else(|| res.get("error"))
                .and_then(Value::as_str)
                .unwrap_or("camera_capture failed");
            return Err(err.to_string());
        }
        let data_b64 = obj
            .get("data")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "camera_capture returned no image data".to_string())?
            .to_string();
        let mime_type = obj
            .get("mimeType")
            .and_then(Value::as_str)
            .unwrap_or("image/jpeg")
            .trim()
            .to_string();
        let label = obj
            .get("camera")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback_label);
        let detections = obj
            .get("detections")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(CapturedFrame {
            camera_label: label.to_string(),
            mime_type,
            data_b64,
            width: obj.get("width").and_then(Value::as_u64),
            height: obj.get("height").and_then(Value::as_u64),
            zoom: obj.get("zoom").and_then(Value::as_f64),
            elapsed_ms: obj.get("elapsedMs").and_then(Value::as_u64),
            detections,
        })
    }

    async fn fetch_http_snapshot_with_client(
        http: &reqwest::Client,
        src: &CameraSourceConfig,
    ) -> Result<CapturedFrame, String> {
        let t0 = std::time::Instant::now();
        let resp = http
            .get(&src.url)
            .timeout(Duration::from_secs(6))
            .send()
            .await
            .map_err(|e| format!("camera '{}' fetch failed: {e}", src.id))?;
        if !resp.status().is_success() {
            return Err(format!("camera '{}' HTTP {}", src.id, resp.status()));
        }
        let mime_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(';').next())
            .map(str::trim)
            .filter(|m| matches!(*m, "image/jpeg" | "image/png" | "image/webp"))
            .unwrap_or("image/jpeg")
            .to_string();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| format!("camera '{}' body read failed: {e}", src.id))?;
        if bytes.is_empty() || bytes.len() > MAX_SNAPSHOT_BYTES {
            return Err(format!(
                "camera '{}' snapshot size out of range ({} bytes)",
                src.id,
                bytes.len()
            ));
        }
        let label = if src.label.is_empty() {
            src.id.clone()
        } else {
            src.label.clone()
        };
        Ok(CapturedFrame {
            camera_label: label,
            mime_type,
            data_b64: B64.encode(&bytes),
            width: None,
            height: None,
            zoom: None,
            elapsed_ms: Some(t0.elapsed().as_millis() as u64),
            detections: Vec::new(),
        })
    }

    async fn fetch_http_snapshot(
        state: &AppState,
        src: &CameraSourceConfig,
    ) -> Result<CapturedFrame, String> {
        fetch_http_snapshot_with_client(&state.http, src).await
    }

    async fn capture_from_fleet(state: &AppState, args: &Value) -> Result<CapturedFrame, String> {
        let query = args
            .get("camera")
            .or_else(|| args.get("targetNode"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let facing = args
            .get("facing")
            .and_then(Value::as_str)
            .unwrap_or("back")
            .trim();
        let zoom = args
            .get("zoom")
            .and_then(Value::as_f64)
            .unwrap_or(1.0)
            .clamp(1.0, 4.0);
        let show_on_screen = args
            .get("showOnScreen")
            .and_then(Value::as_bool)
            .unwrap_or(true);

        let sources = load_camera_sources(&state.config.data_dir);
        if !query.is_empty() {
            if let Some(src) = match_camera_source(&sources, query) {
                return fetch_http_snapshot(state, src).await;
            }
        }

        let mut cap_args = json!({
            "facing": facing,
            "zoom": zoom,
            "showOnScreen": show_on_screen,
        });
        if !query.is_empty() {
            cap_args["camera"] = json!(query);
        }
        if let Some(crop) = args.get("cropBox").filter(|v| v.is_array()) {
            cap_args["cropBox"] = crop.clone();
        }

        // Target a specific mesh node or local node if requested.
        if !query.is_empty() {
            let q_low = query.to_ascii_lowercase();
            if state.has_local_tool("camera_capture")
                && state.config.node_id.to_ascii_lowercase() == q_low
            {
                let res = state
                    .invoke_tool(None, "camera_capture", &cap_args, Some(Duration::from_secs(12)))
                    .await;
                return parse_capture_tool_output(&res, &state.config.node_id);
            }
            let (matched_peer, all_cam_peers) = {
                let peers = state.peers.read().await;
                let exact = peers
                    .iter()
                    .find(|(id, meta)| {
                        peer_has_tool(meta, "camera_capture")
                            && (id.eq_ignore_ascii_case(&q_low) || q_low.contains(&id.to_ascii_lowercase()))
                    })
                    .map(|(id, _)| id.clone());
                let mut all: Vec<String> = peers
                    .iter()
                    .filter(|(_, meta)| peer_has_tool(meta, "camera_capture"))
                    .map(|(id, _)| id.clone())
                    .collect();
                all.sort();
                (exact, all)
            };
            if let Some(peer_id) = matched_peer {
                let res = call_peer_tool_with_timeout(
                    state,
                    &peer_id,
                    "camera_capture",
                    &cap_args,
                    Duration::from_secs(12),
                )
                .await;
                return parse_capture_tool_output(&res, &peer_id);
            }
            // Forward named remote camera queries (e.g. 'a1mini', '客厅') to mesh peers hosting
            // configured cameras (such as pb62).
            for peer_id in all_cam_peers {
                let res = call_peer_tool_with_timeout(
                    state,
                    &peer_id,
                    "camera_capture",
                    &cap_args,
                    Duration::from_secs(12),
                )
                .await;
                if let Ok(frame) = parse_capture_tool_output(&res, &peer_id) {
                    return Ok(frame);
                }
            }
            return Err(format!(
                "No camera matching '{query}'. Call camera_look(action=\"list\") to see available cameras."
            ));
        }

        // Default priority: local node camera (non-HTTP-only) -> mesh peer -> local HTTP source.
        if !sources.is_empty() {
            if let Some(owner) = find_tool_owner(state, "camera_capture").await {
                let res = call_peer_tool_with_timeout(
                    state,
                    &owner,
                    "camera_capture",
                    &cap_args,
                    Duration::from_secs(12),
                )
                .await;
                if let Ok(frame) = parse_capture_tool_output(&res, &owner) {
                    return Ok(frame);
                }
            }
            if let Some(first) = sources.first() {
                return fetch_http_snapshot(state, first).await;
            }
        }
        if state.has_local_tool("camera_capture") {
            let res = state
                .invoke_tool(None, "camera_capture", &cap_args, Some(Duration::from_secs(12)))
                .await;
            return parse_capture_tool_output(&res, &state.config.node_id);
        }
        if let Some(owner) = find_tool_owner(state, "camera_capture").await {
            let res = call_peer_tool_with_timeout(
                state,
                &owner,
                "camera_capture",
                &cap_args,
                Duration::from_secs(12),
            )
            .await;
            return parse_capture_tool_output(&res, &owner);
        }
        Err("No camera available on this node or connected mesh peers".into())
    }

    async fn execute_camera_look(state: &AppState, args: &Value) -> Value {
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("look")
            .trim()
            .to_ascii_lowercase();
        if action == "list" {
            let cameras = list_all_cameras(state).await;
            return json!({
                "ok": true,
                "cameras": cameras,
                "count": cameras.len(),
            });
        }
        if matches!(action.as_str(), "preview" | "open" | "close" | "viewfinder") {
            let vf_action = if action == "close" { "close" } else { "open" };
            let vf_args = json!({
                "action": vf_action,
                "facing": args.get("facing").and_then(Value::as_str).unwrap_or("back"),
                "zoom": args.get("zoom").and_then(Value::as_f64).unwrap_or(1.0),
            });
            if state.has_local_tool("camera_viewfinder") {
                return state
                    .invoke_tool(None, "camera_viewfinder", &vf_args, Some(Duration::from_secs(6)))
                    .await;
            }
            if let Some(owner) = find_tool_owner(state, "camera_viewfinder").await {
                return call_peer_tool_with_timeout(
                    state,
                    &owner,
                    "camera_viewfinder",
                    &vf_args,
                    Duration::from_secs(6),
                )
                .await;
            }
            return json!({ "ok": false, "error": "No live viewfinder available on this node or peers" });
        }

        let frame = match capture_from_fleet(state, args).await {
            Ok(f) => f,
            Err(err) => return json!({ "ok": false, "error": err }),
        };

        let question = args
            .get("question")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Identify and concisely describe what you see in this photo.");
        let det_hint = if frame.detections.is_empty() {
            String::new()
        } else {
            let labels: Vec<String> = frame
                .detections
                .iter()
                .take(4)
                .filter_map(|d| {
                    let zh = d.get("labelZh").and_then(Value::as_str)?;
                    let en = d.get("label").and_then(Value::as_str).unwrap_or("");
                    let sc = d.get("score").and_then(Value::as_f64).unwrap_or(0.0);
                    Some(format!("{zh}({en} {}%)", (sc * 100.0).round() as i64))
                })
                .collect();
            if labels.is_empty() {
                String::new()
            } else {
                format!(" On-device detector hint: {}.", labels.join(", "))
            }
        };
        let prompt = format!(
            "You are inspecting a live camera snapshot from '{}'.{} Answer concisely, accurately, and naturally (matching the user's language if specified): {question}",
            frame.camera_label, det_hint
        );

        let desc = match mayphus::llm::call_vision_llm(
            &state.http,
            state.config.text_llm_config(),
            &frame.mime_type,
            &frame.data_b64,
            &prompt,
            20,
        )
        .await
        {
            Ok(text) => text,
            Err(err) => {
                return json!({
                    "ok": false,
                    "camera": frame.camera_label,
                    "error": err,
                });
            }
        };

        info!(
            "camera_look: camera='{}' size={:?}x{:?} desc_chars={}",
            frame.camera_label,
            frame.width,
            frame.height,
            desc.chars().count()
        );

        let mut out = json!({
            "ok": true,
            "camera": frame.camera_label,
            "description": desc,
            "width": frame.width,
            "height": frame.height,
            "zoom": frame.zoom,
            "elapsedMs": frame.elapsed_ms,
        });
        if !frame.detections.is_empty() {
            out["detections"] = Value::Array(frame.detections);
        }
        out
    }
}

#[cfg(feature = "server")]
pub use server_impl::{attach, load_camera_sources, CameraModule};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_camera_sources_by_id_label_or_alias() {
        let sources = vec![
            CameraSourceConfig {
                id: "a1mini".into(),
                label: "3D Printer".into(),
                url: "http://127.0.0.1:5000/api/a1mini/latest.jpg".into(),
                aliases: vec!["printer".into(), "打印机".into()],
            },
            CameraSourceConfig {
                id: "xiaomi".into(),
                label: "Living Room".into(),
                url: "http://127.0.0.1:5000/api/xiaomi/latest.jpg".into(),
                aliases: vec!["客厅".into()],
            },
        ];
        assert_eq!(match_camera_source(&sources, "a1mini").map(|s| s.id.as_str()), Some("a1mini"));
        assert_eq!(match_camera_source(&sources, "帮我看下打印机").map(|s| s.id.as_str()), Some("a1mini"));
        assert_eq!(match_camera_source(&sources, "客厅").map(|s| s.id.as_str()), Some("xiaomi"));
        assert!(match_camera_source(&sources, "bedroom").is_none());
    }

    #[cfg(feature = "server")]
    #[test]
    fn parses_local_and_mesh_wrapped_android_camera_capture_outputs() {
        let payload = r#"{"captured":true,"mimeType":"image/jpeg","data":"YWJj","width":960,"height":1280}"#;
        let local = serde_json::json!({ "ok": true, "output": payload });
        let f1 = server_impl::parse_capture_tool_output(&local, "mi8").expect("local android shape");
        assert_eq!(f1.data_b64, "YWJj");
        assert_eq!(f1.width, Some(960));
        assert_eq!(f1.height, Some(1280));

        let mesh = serde_json::json!({ "ok": true, "output": { "ok": true, "output": payload } });
        let f2 = server_impl::parse_capture_tool_output(&mesh, "mi8").expect("mesh android shape");
        assert_eq!(f2.data_b64, "YWJj");

        let direct = serde_json::json!({ "ok": true, "mimeType": "image/jpeg", "data": "eHl6" });
        let f3 = server_impl::parse_capture_tool_output(&direct, "pb62").expect("direct shape");
        assert_eq!(f3.data_b64, "eHl6");
    }
}
