//! Pure-Rust, zero-Asterisk LAN SIP + RTP bridge connecting a desk phone (e.g. Yealink T19P E2)
//! directly to Mayphus's local `/voice/stream` endpoint.

mod bridge;
mod codec;
mod proto;

use crate::bridge::{run_rtp_voice_bridge, BridgeEvent};
use crate::codec::G711Codec;
use crate::proto::{
    build_request, build_response, build_sdp, ensure_tag, extract_sip_user,
    extract_uri_angle_or_raw, is_allowed_sip_ip, parse_register_expires, parse_sdp_audio,
    SipMessage,
};
use mayphus::node::{AppState, ToolExecutor};
use mayphus::NodeRunOptions;
use serde_json::{json, Value};
use std::net::{IpAddr, SocketAddr, UdpSocket as StdUdpSocket};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, oneshot, RwLock};
use tracing::{info, warn};

const RING_TIMEOUT: Duration = Duration::from_secs(35);
const CANCEL_ACK_WINDOW: Duration = Duration::from_secs(32);

static ID_COUNTER: AtomicU64 = AtomicU64::new(1);

fn next_id(prefix: &str) -> String {
    let n = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("{prefix}-{ms}-{n}")
}

#[derive(Debug, Clone)]
pub struct SipConfig {
    pub bind_addr: SocketAddr,
    pub advertise_ip: String,
    pub ext: String,
    pub phone_addr_fallback: Option<SocketAddr>,
    pub allow_non_lan: bool,
}

impl SipConfig {
    pub fn from_env() -> Option<Self> {
        let bind_raw = std::env::var("MAYPHUS_SIP_BIND").ok()?;
        let bind_trim = bind_raw.trim();
        if bind_trim.is_empty() {
            return None;
        }
        let bind_addr: SocketAddr = match bind_trim.parse() {
            Ok(a) => a,
            Err(err) => {
                warn!("invalid MAYPHUS_SIP_BIND='{bind_trim}': {err}");
                return None;
            }
        };
        let advertise_ip = std::env::var("MAYPHUS_SIP_ADVERTISE_IP")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| match bind_addr.ip() {
                IpAddr::V4(v4) if !v4.is_unspecified() => v4.to_string(),
                _ => detect_local_ipv4().unwrap_or_else(|| "127.0.0.1".to_string()),
            });
        let ext = std::env::var("MAYPHUS_SIP_EXT")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "1001".to_string());
        let phone_addr_fallback = std::env::var("MAYPHUS_SIP_PHONE_ADDR")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .and_then(|s| s.parse::<SocketAddr>().ok());
        let allow_non_lan = matches!(
            std::env::var("MAYPHUS_SIP_ALLOW_NON_LAN")
                .ok()
                .as_deref()
                .map(str::trim),
            Some("1" | "true" | "TRUE" | "yes" | "YES")
        );
        Some(Self {
            bind_addr,
            advertise_ip,
            ext,
            phone_addr_fallback,
            allow_non_lan,
        })
    }
}

fn detect_local_ipv4() -> Option<String> {
    let sock = StdUdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("192.168.1.1:80").ok()?;
    match sock.local_addr().ok()?.ip() {
        IpAddr::V4(v4) if !v4.is_unspecified() => Some(v4.to_string()),
        _ => None,
    }
}

#[derive(Debug, Clone)]
struct RegisteredPhone {
    addr: SocketAddr,
    contact_uri: String,
    user: String,
    expires_at: Instant,
}

enum SipCommand {
    OutboundCall {
        purpose: String,
        reply_tx: oneshot::Sender<Result<Value, String>>,
    },
    Hangup {
        reply_tx: oneshot::Sender<Result<Value, String>>,
    },
}

struct SipController {
    config: SipConfig,
    registered: RwLock<Option<RegisteredPhone>>,
    cmd_tx: OnceLock<mpsc::UnboundedSender<SipCommand>>,
}

impl SipController {
    fn new(config: SipConfig) -> Self {
        Self {
            config,
            registered: RwLock::new(None),
            cmd_tx: OnceLock::new(),
        }
    }

    async fn outbound_call(&self, purpose: String) -> Result<Value, String> {
        let tx = self
            .cmd_tx
            .get()
            .ok_or_else(|| "SIP server is not running yet".to_string())?;
        let (reply_tx, reply_rx) = oneshot::channel();
        tx.send(SipCommand::OutboundCall { purpose, reply_tx })
            .map_err(|_| "SIP server stopped".to_string())?;
        reply_rx
            .await
            .map_err(|_| "SIP server dropped call request".to_string())?
    }

    async fn hangup(&self) -> Result<Value, String> {
        let tx = self
            .cmd_tx
            .get()
            .ok_or_else(|| "SIP server is not running yet".to_string())?;
        let (reply_tx, reply_rx) = oneshot::channel();
        tx.send(SipCommand::Hangup { reply_tx })
            .map_err(|_| "SIP server stopped".to_string())?;
        reply_rx
            .await
            .map_err(|_| "SIP server dropped hangup request".to_string())?
    }
}

fn sip_tool_decls() -> Vec<Value> {
    vec![
        json!({
            "name": "desk_phone_call",
            "description": "Ring the LAN SIP desk phone (Yealink) via INVITE and start a live AI voice call when picked up.",
            "voice": false,
            "parameters": {
                "type": "object",
                "properties": {
                    "purpose": {
                        "type": "string",
                        "description": "Brief reason or message to speak immediately when the desk phone is answered."
                    }
                }
            }
        }),
        json!({
            "name": "desk_phone_hangup",
            "description": "Hang up any active or ringing LAN SIP desk phone call (sends SIP BYE/CANCEL).",
            "voice": false,
            "parameters": {
                "type": "object",
                "properties": {}
            }
        }),
    ]
}

/// Attach the optional LAN SIP+RTP desk phone bridge if `MAYPHUS_SIP_BIND` is set.
pub fn attach(opts: &mut NodeRunOptions) {
    let Some(config) = SipConfig::from_env() else {
        return;
    };
    let ctrl = Arc::new(SipController::new(config.clone()));
    info!(
        "SIP desk phone bridge enabled (bind={}, advertise={}, ext={})",
        config.bind_addr, config.advertise_ip, config.ext
    );

    let existing: std::collections::HashSet<String> = opts
        .local_tools
        .iter()
        .filter_map(|t| t.get("name").and_then(Value::as_str).map(String::from))
        .collect();
    for decl in sip_tool_decls() {
        if let Some(name) = decl.get("name").and_then(Value::as_str) {
            if !existing.contains(name) {
                opts.local_tools.push(decl);
            }
        }
    }

    let base_exec = opts.tool_executor.take();
    let ctrl_exec = ctrl.clone();
    let wrapped: ToolExecutor = Arc::new(move |name: String, args: Value| {
        let ctrl_bg = ctrl_exec.clone();
        let base = base_exec.clone();
        Box::pin(async move {
            match name.as_str() {
                "desk_phone_call" => {
                    let purpose = args
                        .get("purpose")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    ctrl_bg.outbound_call(purpose).await
                }
                "desk_phone_hangup" => ctrl_bg.hangup().await,
                _ => {
                    if let Some(exec) = base {
                        exec(name, args).await
                    } else {
                        Err(format!("Unknown local tool: {name}"))
                    }
                }
            }
        })
    });
    opts.tool_executor = Some(wrapped);

    let ctrl_start = ctrl;
    opts.on_start.push(Box::new(move |state: AppState| {
        let c = ctrl_start.clone();
        tokio::spawn(async move {
            let sock = match UdpSocket::bind(c.config.bind_addr).await {
                Ok(s) => Arc::new(s),
                Err(err) => {
                    warn!("failed to bind SIP UDP socket {}: {err}", c.config.bind_addr);
                    return;
                }
            };
            run_sip_server(c, sock, state).await;
        });
    }));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CallState {
    RingingOutbound,
    Active,
}

struct ActiveCall {
    call_id: String,
    remote_sip_addr: SocketAddr,
    remote_contact: String,
    from_hdr: String, // our From when sending BYE/CANCEL/ACK
    to_hdr: String,   // remote To when sending BYE/CANCEL/ACK
    invite_branch: String,
    invite_cseq: u32,
    cseq_out: u32,
    purpose: String,
    rtp_sock: Option<Arc<UdpSocket>>,
    cancel_tx: Option<oneshot::Sender<()>>,
    state: CallState,
}

struct PendingCancel {
    call_id: String,
    remote_contact: String,
    from_hdr: String,
    to_hdr: String,
    invite_branch: String,
    invite_cseq: u32,
    expires_at: Instant,
    logged_final: bool,
}

impl PendingCancel {
    fn from_call(call: &ActiveCall) -> Self {
        Self {
            call_id: call.call_id.clone(),
            remote_contact: call.remote_contact.clone(),
            from_hdr: call.from_hdr.clone(),
            to_hdr: call.to_hdr.clone(),
            invite_branch: call.invite_branch.clone(),
            invite_cseq: call.invite_cseq,
            expires_at: Instant::now() + CANCEL_ACK_WINDOW,
            logged_final: false,
        }
    }
}

async fn send_sip_text(sock: &UdpSocket, addr: SocketAddr, msg: &str) {
    if let Err(err) = sock.send_to(msg.as_bytes(), addr).await {
        warn!("SIP UDP send to {addr} failed: {err}");
    }
}

async fn run_sip_server(ctrl: Arc<SipController>, sock: Arc<UdpSocket>, state: AppState) {
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<SipCommand>();
    let _ = ctrl.cmd_tx.set(cmd_tx);
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<BridgeEvent>();
    let mut active_call: Option<ActiveCall> = None;
    let mut pending_cancel: Option<PendingCancel> = None;
    let mut buf = vec![0u8; 8192];
    let local_port = sock
        .local_addr()
        .map(|a| a.port())
        .unwrap_or(ctrl.config.bind_addr.port());
    let local_contact = format!("<sip:mayphus@{}:{local_port}>", ctrl.config.advertise_ip);

    info!("SIP desk phone server listening on {}", ctrl.config.bind_addr);

    loop {
        tokio::select! {
            recv = sock.recv_from(&mut buf) => {
                let (n, src) = match recv {
                    Ok(v) => v,
                    Err(err) => {
                        warn!("SIP recv_from error: {err}");
                        continue;
                    }
                };
                if !is_allowed_sip_ip(src.ip(), ctrl.config.allow_non_lan) {
                    warn!("ignoring non-LAN SIP packet from {src}");
                    continue;
                }
                let Ok(raw) = std::str::from_utf8(&buf[..n]) else {
                    continue;
                };
                let Some(msg) = SipMessage::parse(raw) else {
                    continue;
                };

                if let Some(method) = msg.method.as_deref() {
                    handle_sip_request(
                        &ctrl,
                        &sock,
                        &state,
                        &ev_tx,
                        &mut active_call,
                        &local_contact,
                        src,
                        method,
                        &msg,
                    )
                    .await;
                } else if let Some(status) = msg.status_code {
                    handle_sip_response(
                        &ctrl,
                        &sock,
                        &state,
                        &ev_tx,
                        &mut active_call,
                        &mut pending_cancel,
                        local_port,
                        &local_contact,
                        src,
                        status,
                        &msg,
                    )
                    .await;
                }
            }
            Some(cmd) = cmd_rx.recv() => {
                match cmd {
                    SipCommand::OutboundCall { purpose, reply_tx } => {
                        if active_call.is_some() {
                            let _ = reply_tx.send(Err("Desk phone call already active".into()));
                            continue;
                        }
                        let target = {
                            let reg = ctrl.registered.read().await;
                            if let Some(ref r) = *reg {
                                if r.expires_at > Instant::now() {
                                    Some((r.addr, r.contact_uri.clone(), r.user.clone()))
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        }
                        .or_else(|| {
                            ctrl.config.phone_addr_fallback.map(|addr| {
                                let uri = format!("sip:{}@{addr}", ctrl.config.ext);
                                (addr, uri, ctrl.config.ext.clone())
                            })
                        });
                        let Some((target_addr, target_uri, _target_user)) = target else {
                            let _ = reply_tx.send(Err(
                                "Desk phone is not registered on SIP yet".into(),
                            ));
                            continue;
                        };
                        let rtp_sock = match UdpSocket::bind("0.0.0.0:0").await {
                            Ok(s) => Arc::new(s),
                            Err(err) => {
                                let _ = reply_tx.send(Err(format!("Failed to bind RTP socket: {err}")));
                                continue;
                            }
                        };
                        let rtp_port = match rtp_sock.local_addr() {
                            Ok(a) => a.port(),
                            Err(err) => {
                                let _ = reply_tx.send(Err(format!("Failed to read RTP port: {err}")));
                                continue;
                            }
                        };
                        let call_id = next_id("out");
                        let from_tag = next_id("ft");
                        let branch = format!("z9hG4bK{}", next_id("b"));
                        let from_hdr = format!(
                            "\"Mayphus\" <sip:mayphus@{}:{local_port}>;tag={from_tag}",
                            ctrl.config.advertise_ip
                        );
                        let to_hdr = format!("<{target_uri}>");
                        let sdp = build_sdp(
                            &ctrl.config.advertise_ip,
                            rtp_port,
                            &[G711Codec::Pcmu, G711Codec::Pcma],
                        );
                        let invite = build_request(
                            "INVITE",
                            &target_uri,
                            &branch,
                            &ctrl.config.advertise_ip,
                            local_port,
                            &from_hdr,
                            &to_hdr,
                            &call_id,
                            1,
                            Some(&local_contact),
                            Some(&sdp),
                        );
                        send_sip_text(&sock, target_addr, &invite).await;
                        info!("SIP outbound INVITE sent to {target_uri} ({target_addr})");
                        active_call = Some(ActiveCall {
                            call_id: call_id.clone(),
                            remote_sip_addr: target_addr,
                            remote_contact: target_uri.clone(),
                            from_hdr,
                            to_hdr,
                            invite_branch: branch,
                            invite_cseq: 1,
                            cseq_out: 2,
                            purpose,
                            rtp_sock: Some(rtp_sock),
                            cancel_tx: None,
                            state: CallState::RingingOutbound,
                        });
                        let ev_tx_rt = ev_tx.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(RING_TIMEOUT).await;
                            let _ = ev_tx_rt.send(BridgeEvent::RingTimeout(call_id));
                        });
                        let _ = reply_tx.send(Ok(json!({ "calling": target_uri })));
                    }
                    SipCommand::Hangup { reply_tx } => {
                        let Some(mut call) = active_call.take() else {
                            let _ = reply_tx.send(Err("No active desk phone call".into()));
                            continue;
                        };
                        if call.state == CallState::RingingOutbound {
                            pending_cancel = Some(PendingCancel::from_call(&call));
                        }
                        terminate_call(&ctrl, &sock, local_port, &mut call).await;
                        let _ = reply_tx.send(Ok(json!({ "hungUp": true, "callId": call.call_id })));
                    }
                }
            }
            Some(ev) = ev_rx.recv() => {
                match ev {
                    BridgeEvent::AiHungUp(cid) => {
                        if active_call.as_ref().is_some_and(|c| c.call_id == cid) {
                            if let Some(mut call) = active_call.take() {
                                info!("SIP call {cid} ended by AI; sending BYE");
                                terminate_call(&ctrl, &sock, local_port, &mut call).await;
                            }
                        }
                    }
                    BridgeEvent::RingTimeout(cid) => {
                        if active_call
                            .as_ref()
                            .is_some_and(|c| c.call_id == cid && c.state == CallState::RingingOutbound)
                        {
                            if let Some(mut call) = active_call.take() {
                                info!("SIP outbound call {cid} timed out ringing; sending CANCEL");
                                pending_cancel = Some(PendingCancel::from_call(&call));
                                terminate_call(&ctrl, &sock, local_port, &mut call).await;
                            }
                        }
                    }
                }
            }
        }
    }
}

async fn terminate_call(
    ctrl: &SipController,
    sock: &UdpSocket,
    local_port: u16,
    call: &mut ActiveCall,
) {
    if let Some(tx) = call.cancel_tx.take() {
        let _ = tx.send(());
    }
    match call.state {
        CallState::Active => {
            let branch = format!("z9hG4bK{}", next_id("bye"));
            let cseq = call.cseq_out;
            call.cseq_out = call.cseq_out.saturating_add(1);
            let bye = build_request(
                "BYE",
                &call.remote_contact,
                &branch,
                &ctrl.config.advertise_ip,
                local_port,
                &call.from_hdr,
                &call.to_hdr,
                &call.call_id,
                cseq,
                None,
                None,
            );
            send_sip_text(sock, call.remote_sip_addr, &bye).await;
        }
        CallState::RingingOutbound => {
            let cancel = build_request(
                "CANCEL",
                &call.remote_contact,
                &call.invite_branch,
                &ctrl.config.advertise_ip,
                local_port,
                &call.from_hdr,
                &call.to_hdr,
                &call.call_id,
                call.invite_cseq,
                None,
                None,
            );
            send_sip_text(sock, call.remote_sip_addr, &cancel).await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_sip_request(
    ctrl: &Arc<SipController>,
    sock: &Arc<UdpSocket>,
    state: &AppState,
    ev_tx: &mpsc::UnboundedSender<BridgeEvent>,
    active_call: &mut Option<ActiveCall>,
    local_contact: &str,
    src: SocketAddr,
    method: &str,
    msg: &SipMessage,
) {
    match method {
        "REGISTER" => {
            let expires = parse_register_expires(msg);
            let contact_hdr = msg.header("Contact").unwrap_or("");
            if expires == 0 {
                *ctrl.registered.write().await = None;
                info!("SIP unregistered from {src}");
            } else {
                let contact_uri = if contact_hdr.is_empty() || contact_hdr.trim() == "*" {
                    format!("sip:{}@{src}", ctrl.config.ext)
                } else {
                    extract_uri_angle_or_raw(contact_hdr)
                };
                let user = {
                    let u = extract_sip_user(&contact_uri);
                    if u.is_empty() {
                        ctrl.config.ext.clone()
                    } else {
                        u
                    }
                };
                *ctrl.registered.write().await = Some(RegisteredPhone {
                    addr: src,
                    contact_uri: contact_uri.clone(),
                    user: user.clone(),
                    expires_at: Instant::now() + Duration::from_secs(expires.min(86400)),
                });
                info!("SIP registered ext={user} contact={contact_uri} addr={src} expires={expires}s");
            }
            let tag = next_id("rt");
            let mut resp = build_response(
                msg,
                200,
                "OK",
                Some(&tag),
                if contact_hdr.is_empty() {
                    None
                } else {
                    Some(contact_hdr)
                },
                None,
            );
            if let Some(idx) = resp.find("Content-Length:") {
                resp.insert_str(idx, &format!("Expires: {expires}\r\n"));
            }
            send_sip_text(sock, src, &resp).await;
        }
        "OPTIONS" => {
            let tag = next_id("ot");
            let resp = build_response(msg, 200, "OK", Some(&tag), None, None);
            send_sip_text(sock, src, &resp).await;
        }
        "INVITE" => {
            let call_id = msg.header("Call-ID").unwrap_or("").to_string();
            // Handle INVITE retransmission for the active call cleanly.
            if let Some(ref cur) = active_call {
                if cur.call_id == call_id {
                    return;
                }
                let tag = next_id("bt");
                let resp = build_response(msg, 486, "Busy Here", Some(&tag), None, None);
                send_sip_text(sock, src, &resp).await;
                return;
            }
            let Some((remote_rtp_ip, remote_rtp_port, codec)) = parse_sdp_audio(&msg.body) else {
                let tag = next_id("nt");
                let resp = build_response(msg, 488, "Not Acceptable Here", Some(&tag), None, None);
                send_sip_text(sock, src, &resp).await;
                return;
            };
            let trying = build_response(msg, 100, "Trying", None, None, None);
            send_sip_text(sock, src, &trying).await;

            let rtp_sock = match UdpSocket::bind("0.0.0.0:0").await {
                Ok(s) => Arc::new(s),
                Err(err) => {
                    warn!("failed to bind RTP socket for inbound call: {err}");
                    let tag = next_id("et");
                    let resp =
                        build_response(msg, 500, "Server Internal Error", Some(&tag), None, None);
                    send_sip_text(sock, src, &resp).await;
                    return;
                }
            };
            let rtp_port = rtp_sock.local_addr().map(|a| a.port()).unwrap_or(0);
            let to_tag = next_id("tt");
            let sdp_ans = build_sdp(&ctrl.config.advertise_ip, rtp_port, &[codec]);
            let ok = build_response(
                msg,
                200,
                "OK",
                Some(&to_tag),
                Some(local_contact),
                Some(&sdp_ans),
            );
            send_sip_text(sock, src, &ok).await;

            let dialed_user = msg
                .request_uri
                .as_deref()
                .map(extract_sip_user)
                .unwrap_or_default();
            let reset_context = dialed_user == "*0";
            if reset_context {
                let _ = state.store.reset_conversation_context();
                info!("SIP *0 inbound call reset conversation context");
            }
            let remote_contact = msg
                .header("Contact")
                .map(extract_uri_angle_or_raw)
                .unwrap_or_else(|| format!("sip:{}@{src}", ctrl.config.ext));
            let remote_from = msg.header("From").unwrap_or("").to_string();
            let local_to = ensure_tag(msg.header("To").unwrap_or(""), &to_tag);
            let (cancel_tx, cancel_rx) = oneshot::channel();
            let remote_rtp_addr = SocketAddr::new(IpAddr::V4(remote_rtp_ip), remote_rtp_port);
            info!(
                "SIP inbound call answered call_id={call_id} dialed='{dialed_user}' rtp={remote_rtp_addr} codec={}",
                codec.sdp_name()
            );

            *active_call = Some(ActiveCall {
                call_id: call_id.clone(),
                remote_sip_addr: src,
                remote_contact,
                from_hdr: local_to, // reversed for subsequent outbound BYE
                to_hdr: remote_from,
                invite_branch: String::new(),
                invite_cseq: 0,
                cseq_out: 1,
                purpose: String::new(),
                rtp_sock: None,
                cancel_tx: Some(cancel_tx),
                state: CallState::Active,
            });

            let st = state.clone();
            let ev_tx_bg = ev_tx.clone();
            let direction = if reset_context {
                "inbound_reset"
            } else {
                "inbound"
            };
            tokio::spawn(async move {
                run_rtp_voice_bridge(
                    st,
                    rtp_sock,
                    remote_rtp_addr,
                    codec,
                    direction.to_string(),
                    String::new(),
                    cancel_rx,
                    call_id,
                    ev_tx_bg,
                )
                .await;
            });
        }
        "ACK" => {
            // 200 OK acknowledged; RTP bridge is already active.
        }
        "CANCEL" => {
            let tag = next_id("ct");
            let ok = build_response(msg, 200, "OK", Some(&tag), None, None);
            send_sip_text(sock, src, &ok).await;
            let call_id = msg.header("Call-ID").unwrap_or("");
            if active_call.as_ref().is_some_and(|c| c.call_id == call_id) {
                if let Some(mut call) = active_call.take() {
                    if let Some(tx) = call.cancel_tx.take() {
                        let _ = tx.send(());
                    }
                }
            }
        }
        "BYE" => {
            let ok = build_response(msg, 200, "OK", None, None, None);
            send_sip_text(sock, src, &ok).await;
            let call_id = msg.header("Call-ID").unwrap_or("");
            if active_call.as_ref().is_some_and(|c| c.call_id == call_id) {
                if let Some(mut call) = active_call.take() {
                    info!("SIP call {call_id} ended by remote BYE");
                    if let Some(tx) = call.cancel_tx.take() {
                        let _ = tx.send(());
                    }
                }
            }
        }
        _ => {
            let tag = next_id("ut");
            let resp = build_response(msg, 405, "Method Not Allowed", Some(&tag), None, None);
            send_sip_text(sock, src, &resp).await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_sip_response(
    ctrl: &Arc<SipController>,
    sock: &Arc<UdpSocket>,
    state: &AppState,
    ev_tx: &mpsc::UnboundedSender<BridgeEvent>,
    active_call: &mut Option<ActiveCall>,
    pending_cancel: &mut Option<PendingCancel>,
    local_port: u16,
    local_contact: &str,
    src: SocketAddr,
    status: u16,
    msg: &SipMessage,
) {
    let call_id = msg.header("Call-ID").unwrap_or("");
    let Some((_, cseq_method)) = msg.cseq_num_and_method() else {
        return;
    };
    if cseq_method != "INVITE" {
        return;
    }
    if pending_cancel
        .as_ref()
        .is_some_and(|pc| pc.expires_at <= Instant::now())
    {
        *pending_cancel = None;
    }
    let matches = active_call
        .as_ref()
        .is_some_and(|c| c.call_id == call_id && c.state == CallState::RingingOutbound);
    if !matches {
        // RFC 3261 §17.1.1.3: ACK 3xx–6xx (especially 487 Request Cancelled) for recently
        // cancelled/rejected outbound INVITEs so the phone stops retransmitting, and
        // ACK+BYE if a 200 OK raced with our CANCEL.
        if let Some(pc) = pending_cancel.as_mut().filter(|pc| pc.call_id == call_id) {
            if status >= 300 {
                let to_hdr = msg.header("To").unwrap_or(&pc.to_hdr);
                let ack = build_request(
                    "ACK",
                    &pc.remote_contact,
                    &pc.invite_branch,
                    &ctrl.config.advertise_ip,
                    local_port,
                    &pc.from_hdr,
                    to_hdr,
                    &pc.call_id,
                    pc.invite_cseq,
                    None,
                    None,
                );
                send_sip_text(sock, src, &ack).await;
                if !pc.logged_final {
                    pc.logged_final = true;
                    info!(
                        "SIP outbound call {} terminated (status={status}); sent ACK",
                        pc.call_id
                    );
                }
            } else if (200..300).contains(&status) {
                let pc = pending_cancel.take().unwrap();
                let to_hdr = msg.header("To").unwrap_or(&pc.to_hdr);
                let contact = msg
                    .header("Contact")
                    .map(extract_uri_angle_or_raw)
                    .unwrap_or_else(|| pc.remote_contact.clone());
                let ack_branch = format!("z9hG4bK{}", next_id("ack"));
                let ack = build_request(
                    "ACK",
                    &contact,
                    &ack_branch,
                    &ctrl.config.advertise_ip,
                    local_port,
                    &pc.from_hdr,
                    to_hdr,
                    &pc.call_id,
                    pc.invite_cseq,
                    Some(local_contact),
                    None,
                );
                send_sip_text(sock, src, &ack).await;
                let bye_branch = format!("z9hG4bK{}", next_id("bye"));
                let bye = build_request(
                    "BYE",
                    &contact,
                    &bye_branch,
                    &ctrl.config.advertise_ip,
                    local_port,
                    &pc.from_hdr,
                    to_hdr,
                    &pc.call_id,
                    pc.invite_cseq.saturating_add(1),
                    None,
                    None,
                );
                send_sip_text(sock, src, &bye).await;
                info!(
                    "SIP outbound call {} answered during CANCEL race; sent ACK+BYE",
                    pc.call_id
                );
            }
        }
        return;
    }

    if (100..200).contains(&status) {
        info!("SIP outbound call {call_id} ringing (status={status})");
        return;
    }

    if (200..300).contains(&status) {
        let Some((remote_rtp_ip, remote_rtp_port, codec)) = parse_sdp_audio(&msg.body) else {
            warn!("SIP outbound 200 OK missing usable SDP; hanging up");
            if let Some(mut call) = active_call.take() {
                call.state = CallState::Active;
                terminate_call(ctrl, sock, local_port, &mut call).await;
            }
            return;
        };
        let Some(call) = active_call.as_mut() else {
            return;
        };
        if let Some(to) = msg.header("To") {
            call.to_hdr = to.to_string();
        }
        if let Some(c) = msg.header("Contact") {
            call.remote_contact = extract_uri_angle_or_raw(c);
        }
        let ack_branch = format!("z9hG4bK{}", next_id("ack"));
        let ack = build_request(
            "ACK",
            &call.remote_contact,
            &ack_branch,
            &ctrl.config.advertise_ip,
            local_port,
            &call.from_hdr,
            &call.to_hdr,
            &call.call_id,
            call.invite_cseq,
            Some(local_contact),
            None,
        );
        send_sip_text(sock, src, &ack).await;
        call.state = CallState::Active;
        let Some(rtp_sock) = call.rtp_sock.take() else {
            return;
        };
        let (cancel_tx, cancel_rx) = oneshot::channel();
        call.cancel_tx = Some(cancel_tx);
        let purpose = call.purpose.clone();
        let cid = call.call_id.clone();
        let remote_rtp_addr = SocketAddr::new(IpAddr::V4(remote_rtp_ip), remote_rtp_port);
        info!(
            "SIP outbound call answered call_id={cid} rtp={remote_rtp_addr} codec={}",
            codec.sdp_name()
        );
        let st = state.clone();
        let ev_tx_bg = ev_tx.clone();
        tokio::spawn(async move {
            run_rtp_voice_bridge(
                st,
                rtp_sock,
                remote_rtp_addr,
                codec,
                "outbound".to_string(),
                purpose,
                cancel_rx,
                cid,
                ev_tx_bg,
            )
            .await;
        });
        return;
    }

    // 3xx/4xx/5xx/6xx final failure response: send RFC 3261 ACK with original INVITE branch & clear call.
    if let Some(call) = active_call.take() {
        let mut pc = PendingCancel::from_call(&call);
        pc.logged_final = true;
        *pending_cancel = Some(pc);
        let to_hdr = msg.header("To").unwrap_or(&call.to_hdr);
        let ack = build_request(
            "ACK",
            &call.remote_contact,
            &call.invite_branch,
            &ctrl.config.advertise_ip,
            local_port,
            &call.from_hdr,
            to_hdr,
            &call.call_id,
            call.invite_cseq,
            None,
            None,
        );
        send_sip_text(sock, src, &ack).await;
        info!("SIP outbound call {} rejected/ended (status={status})", call.call_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn loopback_sip_register_options_inbound_and_outbound_call() {
        let server_sock = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let server_addr = server_sock.local_addr().unwrap();
        let phone_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let phone_addr = phone_sock.local_addr().unwrap();

        let dir = std::env::temp_dir().join(format!("mayphus-sip-test-{}", next_id("d")));
        let _ = std::fs::create_dir_all(&dir);
        let mut cfg = mayphus::config::NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        cfg.listen_addr = "127.0.0.1:19999".to_string();
        let store = Arc::new(mayphus::store::NodeStore::open(&dir).unwrap());
        let state = AppState::new(cfg, store);

        let ctrl = Arc::new(SipController::new(SipConfig {
            bind_addr: server_addr,
            advertise_ip: "127.0.0.1".to_string(),
            ext: "1001".to_string(),
            phone_addr_fallback: None,
            allow_non_lan: false,
        }));
        let srv_task = tokio::spawn(run_sip_server(ctrl.clone(), server_sock, state));
        tokio::time::sleep(Duration::from_millis(25)).await;

        let mut buf = vec![0u8; 4096];

        // 1. REGISTER
        let reg = format!(
            "REGISTER sip:{server_addr} SIP/2.0\r\n\
             Via: SIP/2.0/UDP {phone_addr};branch=z9hG4bKreg1\r\n\
             From: <sip:1001@{server_addr}>;tag=p1\r\n\
             To: <sip:1001@{server_addr}>\r\n\
             Call-ID: reg-loop-1\r\n\
             CSeq: 1 REGISTER\r\n\
             Contact: <sip:1001@{phone_addr}>\r\n\
             Expires: 3600\r\n\
             Content-Length: 0\r\n\r\n"
        );
        phone_sock.send_to(reg.as_bytes(), server_addr).await.unwrap();
        let (n, _) = tokio::time::timeout(Duration::from_secs(2), phone_sock.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        let reg_resp = SipMessage::parse(std::str::from_utf8(&buf[..n]).unwrap()).unwrap();
        assert_eq!(reg_resp.status_code, Some(200));

        // 2. OPTIONS
        let opt = format!(
            "OPTIONS sip:{server_addr} SIP/2.0\r\n\
             Via: SIP/2.0/UDP {phone_addr};branch=z9hG4bKopt1\r\n\
             From: <sip:1001@{server_addr}>;tag=p2\r\n\
             To: <sip:1001@{server_addr}>\r\n\
             Call-ID: opt-loop-1\r\n\
             CSeq: 1 OPTIONS\r\n\
             Content-Length: 0\r\n\r\n"
        );
        phone_sock.send_to(opt.as_bytes(), server_addr).await.unwrap();
        let (n, _) = tokio::time::timeout(Duration::from_secs(2), phone_sock.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        let opt_resp = SipMessage::parse(std::str::from_utf8(&buf[..n]).unwrap()).unwrap();
        assert_eq!(opt_resp.status_code, Some(200));

        // 3. Inbound INVITE -> 100 Trying + 200 OK -> BYE -> 200 OK
        let sdp_offer = build_sdp("127.0.0.1", 45678, &[G711Codec::Pcmu]);
        let inv = format!(
            "INVITE sip:0@{server_addr} SIP/2.0\r\n\
             Via: SIP/2.0/UDP {phone_addr};branch=z9hG4bKinv1\r\n\
             From: <sip:1001@{server_addr}>;tag=p3\r\n\
             To: <sip:0@{server_addr}>\r\n\
             Call-ID: inv-loop-1\r\n\
             CSeq: 1 INVITE\r\n\
             Contact: <sip:1001@{phone_addr}>\r\n\
             Content-Type: application/sdp\r\n\
             Content-Length: {}\r\n\r\n{sdp_offer}",
            sdp_offer.len()
        );
        phone_sock.send_to(inv.as_bytes(), server_addr).await.unwrap();
        let (n1, _) = tokio::time::timeout(Duration::from_secs(2), phone_sock.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        let r1 = SipMessage::parse(std::str::from_utf8(&buf[..n1]).unwrap()).unwrap();
        assert_eq!(r1.status_code, Some(100));
        let (n2, _) = tokio::time::timeout(Duration::from_secs(2), phone_sock.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        let r2 = SipMessage::parse(std::str::from_utf8(&buf[..n2]).unwrap()).unwrap();
        assert_eq!(r2.status_code, Some(200));
        assert!(parse_sdp_audio(&r2.body).is_some());

        let bye = format!(
            "BYE sip:mayphus@{server_addr} SIP/2.0\r\n\
             Via: SIP/2.0/UDP {phone_addr};branch=z9hG4bKbye1\r\n\
             From: <sip:1001@{server_addr}>;tag=p3\r\n\
             To: {}\r\n\
             Call-ID: inv-loop-1\r\n\
             CSeq: 2 BYE\r\n\
             Content-Length: 0\r\n\r\n",
            r2.header("To").unwrap()
        );
        phone_sock.send_to(bye.as_bytes(), server_addr).await.unwrap();
        // Because the test runs without a live /voice/stream server, the bridge may send an
        // interleaved server-initiated BYE before our BYE's 200 OK arrives; drain it cleanly.
        loop {
            let (nb, _) =
                tokio::time::timeout(Duration::from_secs(2), phone_sock.recv_from(&mut buf))
                    .await
                    .unwrap()
                    .unwrap();
            let rb = SipMessage::parse(std::str::from_utf8(&buf[..nb]).unwrap()).unwrap();
            if rb.status_code == Some(200) && rb.header("CSeq") == Some("2 BYE") {
                break;
            }
            assert_eq!(rb.method.as_deref(), Some("BYE"));
        }

        // 4. Outbound desk_phone_call -> mock phone receives INVITE -> replies 200 OK -> gets ACK -> hangup -> gets BYE
        let call_res = ctrl.outbound_call("test reminder".into()).await.unwrap();
        assert!(call_res.get("calling").is_some());
        let (no, _) = tokio::time::timeout(Duration::from_secs(2), phone_sock.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        let out_inv = SipMessage::parse(std::str::from_utf8(&buf[..no]).unwrap()).unwrap();
        assert_eq!(out_inv.method.as_deref(), Some("INVITE"));
        assert!(parse_sdp_audio(&out_inv.body).is_some());

        let phone_contact = format!("<sip:1001@{phone_addr}>");
        let ok_200 = build_response(
            &out_inv,
            200,
            "OK",
            Some("phone-tag"),
            Some(&phone_contact),
            Some(&sdp_offer),
        );
        phone_sock.send_to(ok_200.as_bytes(), server_addr).await.unwrap();
        let (na, _) = tokio::time::timeout(Duration::from_secs(2), phone_sock.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        let ack = SipMessage::parse(std::str::from_utf8(&buf[..na]).unwrap()).unwrap();
        assert_eq!(ack.method.as_deref(), Some("ACK"));

        // Either our explicit hangup or the bridge failing to reach /voice/stream triggers BYE.
        let _ = ctrl.hangup().await;
        let (nbye, _) = tokio::time::timeout(Duration::from_secs(2), phone_sock.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        let out_bye = SipMessage::parse(std::str::from_utf8(&buf[..nbye]).unwrap()).unwrap();
        assert_eq!(out_bye.method.as_deref(), Some("BYE"));

        // 5. Outbound CANCEL -> phone sends 200 OK (CANCEL) + 487 Request Cancelled -> server ACKs 487
        let call_res2 = ctrl.outbound_call("cancel test".into()).await.unwrap();
        assert!(call_res2.get("calling").is_some());
        let (nc, _) = tokio::time::timeout(Duration::from_secs(2), phone_sock.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        let inv2 = SipMessage::parse(std::str::from_utf8(&buf[..nc]).unwrap()).unwrap();
        assert_eq!(inv2.method.as_deref(), Some("INVITE"));

        let ringing = build_response(&inv2, 180, "Ringing", Some("ring-tag"), None, None);
        phone_sock.send_to(ringing.as_bytes(), server_addr).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;

        let hang_res = ctrl.hangup().await.unwrap();
        assert_eq!(hang_res.get("hungUp").and_then(Value::as_bool), Some(true));
        let (ncan, _) = tokio::time::timeout(Duration::from_secs(2), phone_sock.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        let cancel_req = SipMessage::parse(std::str::from_utf8(&buf[..ncan]).unwrap()).unwrap();
        assert_eq!(cancel_req.method.as_deref(), Some("CANCEL"));

        let cancel_ok = build_response(&cancel_req, 200, "OK", Some("ring-tag"), None, None);
        phone_sock.send_to(cancel_ok.as_bytes(), server_addr).await.unwrap();
        let resp_487 = build_response(&inv2, 487, "Request Cancelled", Some("ring-tag"), None, None);
        phone_sock.send_to(resp_487.as_bytes(), server_addr).await.unwrap();

        let (nack487, _) =
            tokio::time::timeout(Duration::from_secs(2), phone_sock.recv_from(&mut buf))
                .await
                .unwrap()
                .unwrap();
        let ack487 = SipMessage::parse(std::str::from_utf8(&buf[..nack487]).unwrap()).unwrap();
        assert_eq!(ack487.method.as_deref(), Some("ACK"));
        assert_eq!(ack487.header("Call-ID"), inv2.header("Call-ID"));
        assert_eq!(ack487.header("Via"), inv2.header("Via"));
        assert!(ack487
            .header("To")
            .is_some_and(|t| t.contains("tag=ring-tag")));
        assert_eq!(ack487.header("CSeq"), Some("1 ACK"));

        srv_task.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
