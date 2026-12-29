//! Pure-Rust, zero-Asterisk LAN SIP + RTP bridge connecting a desk phone (e.g. Yealink T19P E2)
//! directly to Mayphus's local `/voice/stream` endpoint.

mod codec;

use crate::codec::{
    build_rtp_packet, decode_g711, downsample_pcm16_le_to_8k, encode_g711, parse_rtp_payload,
    upsample_8k_to_16k_pcm16_le, G711Codec,
};
use futures_util::{SinkExt, StreamExt};
use mayphus::node::{AppState, ToolExecutor};
use mayphus::NodeRunOptions;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket as StdUdpSocket};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, oneshot, RwLock};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{
        client::IntoClientRequest,
        http::header::{HeaderValue, AUTHORIZATION},
        Message as TgMessage,
    },
};
use tracing::{info, warn};

const RTP_PACKET_SAMPLES: usize = 160; // 20 ms @ 8 kHz
const MAX_TX_SAMPLES_8K: usize = 8 * 8000; // ~8 seconds bounded buffer
const PREBUF_MAX_BYTES: usize = 64 * 1024;
const MAX_CALL_DURATION: Duration = Duration::from_secs(10 * 60);
const RING_TIMEOUT: Duration = Duration::from_secs(35);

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

pub(crate) fn is_allowed_sip_ip(ip: IpAddr, allow_non_lan: bool) -> bool {
    if allow_non_lan {
        return true;
    }
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback() || v4.is_private() || v4.is_link_local()
        }
        IpAddr::V6(v6) => v6.is_loopback(),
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

#[derive(Debug, Clone)]
pub(crate) struct SipMessage {
    pub(crate) method: Option<String>,
    pub(crate) request_uri: Option<String>,
    pub(crate) status_code: Option<u16>,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: String,
}

impl SipMessage {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let (head, body) = if let Some(idx) = raw.find("\r\n\r\n") {
            (&raw[..idx], &raw[idx + 4..])
        } else if let Some(idx) = raw.find("\n\n") {
            (&raw[..idx], &raw[idx + 2..])
        } else {
            (raw, "")
        };
        let mut lines = head.lines();
        let start_line = lines.next()?.trim_end_matches('\r').to_string();
        if start_line.is_empty() {
            return None;
        }
        let mut parts = start_line.split_whitespace();
        let first = parts.next()?;
        let (method, request_uri, status_code) = if first.starts_with("SIP/") {
            let code = parts.next()?.parse::<u16>().ok()?;
            (None, None, Some(code))
        } else {
            let uri = parts.next()?.to_string();
            (Some(first.to_ascii_uppercase()), Some(uri), None)
        };
        let mut headers = Vec::new();
        for line in lines {
            let line = line.trim_end_matches('\r');
            if let Some((k, v)) = line.split_once(':') {
                headers.push((k.trim().to_string(), v.trim().to_string()));
            }
        }
        Some(Self {
            method,
            request_uri,
            status_code,
            headers,
            body: body.to_string(),
        })
    }

    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        let short = match name.to_ascii_lowercase().as_str() {
            "via" => "v",
            "from" => "f",
            "to" => "t",
            "call-id" => "i",
            "contact" => "m",
            "content-type" => "c",
            "content-length" => "l",
            _ => "",
        };
        self.headers
            .iter()
            .find(|(k, _)| {
                k.eq_ignore_ascii_case(name)
                    || (!short.is_empty() && k.eq_ignore_ascii_case(short))
            })
            .map(|(_, v)| v.as_str())
    }

    pub(crate) fn headers_named(&self, name: &str) -> Vec<&str> {
        let short = if name.eq_ignore_ascii_case("via") {
            "v"
        } else {
            ""
        };
        self.headers
            .iter()
            .filter(|(k, _)| {
                k.eq_ignore_ascii_case(name)
                    || (!short.is_empty() && k.eq_ignore_ascii_case(short))
            })
            .map(|(_, v)| v.as_str())
            .collect()
    }

    fn cseq_num_and_method(&self) -> Option<(u32, String)> {
        let cseq = self.header("CSeq")?;
        let mut parts = cseq.split_whitespace();
        let num = parts.next()?.parse::<u32>().ok()?;
        let method = parts.next()?.to_ascii_uppercase();
        Some((num, method))
    }
}

fn extract_uri_angle_or_raw(value: &str) -> String {
    let trimmed = value.trim();
    if let (Some(s), Some(e)) = (trimmed.find('<'), trimmed.find('>')) {
        if e > s + 1 {
            return trimmed[s + 1..e].trim().to_string();
        }
    }
    trimmed
        .split(';')
        .next()
        .unwrap_or(trimmed)
        .trim()
        .to_string()
}

fn extract_sip_user(uri: &str) -> String {
    let no_scheme = uri
        .strip_prefix("sip:")
        .or_else(|| uri.strip_prefix("sips:"))
        .or_else(|| uri.strip_prefix("SIP:"))
        .unwrap_or(uri);
    if let Some((user, _)) = no_scheme.split_once('@') {
        user.trim().to_string()
    } else {
        String::new()
    }
}

fn extract_param<'a>(header_val: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!("{name}=");
    for part in header_val.split(';').skip(1) {
        let p = part.trim();
        if p.len() >= needle.len() && p[..needle.len()].eq_ignore_ascii_case(&needle) {
            return Some(p[needle.len()..].trim().trim_matches('"'));
        }
    }
    None
}

fn ensure_tag(header_val: &str, tag: &str) -> String {
    if extract_param(header_val, "tag").is_some() {
        header_val.to_string()
    } else {
        format!("{header_val};tag={tag}")
    }
}

fn parse_register_expires(msg: &SipMessage) -> u64 {
    if let Some(contact) = msg.header("Contact") {
        if let Some(exp) = extract_param(contact, "expires").and_then(|s| s.parse::<u64>().ok()) {
            return exp;
        }
    }
    msg.header("Expires")
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(3600)
}

pub(crate) fn parse_sdp_audio(sdp: &str) -> Option<(Ipv4Addr, u16, G711Codec)> {
    let mut ip: Option<Ipv4Addr> = None;
    let mut port: Option<u16> = None;
    let mut codec: Option<G711Codec> = None;
    for raw_line in sdp.lines() {
        let line = raw_line.trim();
        if let Some(rest) = line.strip_prefix("c=IN IP4 ") {
            if let Ok(parsed) = rest.trim().parse::<Ipv4Addr>() {
                ip = Some(parsed);
            }
        } else if let Some(rest) = line.strip_prefix("m=audio ") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if parts.len() >= 3 {
                port = parts[0].parse::<u16>().ok();
                for pt in &parts[2..] {
                    match *pt {
                        "0" => {
                            codec = Some(G711Codec::Pcmu);
                            break;
                        }
                        "8" if codec.is_none() => {
                            codec = Some(G711Codec::Pcma);
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    Some((ip?, port?, codec?))
}

pub(crate) fn build_sdp(adv_ip: &str, rtp_port: u16, codecs: &[G711Codec]) -> String {
    let pts: Vec<String> = codecs.iter().map(|c| c.payload_type().to_string()).collect();
    let mut out = format!(
        "v=0\r\n\
         o=mayphus 1 1 IN IP4 {adv_ip}\r\n\
         s=Mayphus\r\n\
         c=IN IP4 {adv_ip}\r\n\
         t=0 0\r\n\
         m=audio {rtp_port} RTP/AVP {}\r\n",
        pts.join(" ")
    );
    for c in codecs {
        out.push_str(&format!(
            "a=rtpmap:{} {}/8000\r\n",
            c.payload_type(),
            c.sdp_name()
        ));
    }
    out.push_str("a=ptime:20\r\na=sendrecv\r\n");
    out
}

fn build_response(
    req: &SipMessage,
    code: u16,
    reason: &str,
    to_tag: Option<&str>,
    contact: Option<&str>,
    sdp_body: Option<&str>,
) -> String {
    let mut out = format!("SIP/2.0 {code} {reason}\r\n");
    for via in req.headers_named("Via") {
        out.push_str(&format!("Via: {via}\r\n"));
    }
    if let Some(from) = req.header("From") {
        out.push_str(&format!("From: {from}\r\n"));
    }
    if let Some(to) = req.header("To") {
        let to_line = match to_tag {
            Some(tag) => ensure_tag(to, tag),
            None => to.to_string(),
        };
        out.push_str(&format!("To: {to_line}\r\n"));
    }
    if let Some(cid) = req.header("Call-ID") {
        out.push_str(&format!("Call-ID: {cid}\r\n"));
    }
    if let Some(cseq) = req.header("CSeq") {
        out.push_str(&format!("CSeq: {cseq}\r\n"));
    }
    if let Some(c) = contact {
        out.push_str(&format!("Contact: {c}\r\n"));
    }
    out.push_str("User-Agent: mayphus-sip/0.1\r\n");
    if let Some(body) = sdp_body {
        out.push_str("Content-Type: application/sdp\r\n");
        out.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
    } else {
        out.push_str("Content-Length: 0\r\n\r\n");
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn build_request(
    method: &str,
    request_uri: &str,
    via_branch: &str,
    adv_ip: &str,
    adv_port: u16,
    from_hdr: &str,
    to_hdr: &str,
    call_id: &str,
    cseq: u32,
    contact: Option<&str>,
    sdp_body: Option<&str>,
) -> String {
    let mut out = format!("{method} {request_uri} SIP/2.0\r\n");
    out.push_str(&format!("Via: SIP/2.0/UDP {adv_ip}:{adv_port};rport;branch={via_branch}\r\n"));
    out.push_str("Max-Forwards: 70\r\n");
    out.push_str(&format!("From: {from_hdr}\r\n"));
    out.push_str(&format!("To: {to_hdr}\r\n"));
    out.push_str(&format!("Call-ID: {call_id}\r\n"));
    out.push_str(&format!("CSeq: {cseq} {method}\r\n"));
    if let Some(c) = contact {
        out.push_str(&format!("Contact: {c}\r\n"));
    }
    out.push_str("User-Agent: mayphus-sip/0.1\r\n");
    if let Some(body) = sdp_body {
        out.push_str("Content-Type: application/sdp\r\n");
        out.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
    } else {
        out.push_str("Content-Length: 0\r\n\r\n");
    }
    out
}

fn local_voice_ws_url(state: &AppState) -> String {
    let port = state
        .config
        .listen_addr
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .unwrap_or(9123);
    format!("ws://127.0.0.1:{port}/voice/stream")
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

enum BridgeEvent {
    AiHungUp(String),
    RingTimeout(String),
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
    let mut buf = vec![0u8; 8192];
    let local_port = sock.local_addr().map(|a| a.port()).unwrap_or(ctrl.config.bind_addr.port());
    let local_contact = format!(
        "<sip:mayphus@{}:{local_port}>",
        ctrl.config.advertise_ip
    );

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
    let matches = active_call
        .as_ref()
        .is_some_and(|c| c.call_id == call_id && c.state == CallState::RingingOutbound);
    if !matches {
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

#[allow(clippy::too_many_arguments)]
async fn run_rtp_voice_bridge(
    state: AppState,
    rtp_sock: Arc<UdpSocket>,
    remote_rtp_addr: SocketAddr,
    codec: G711Codec,
    direction: String,
    purpose: String,
    mut cancel_rx: oneshot::Receiver<()>,
    call_id: String,
    ev_tx: mpsc::UnboundedSender<BridgeEvent>,
) {
    let ws_url = local_voice_ws_url(&state);
    let mut req = match ws_url.into_client_request() {
        Ok(r) => r,
        Err(err) => {
            warn!("SIP bridge invalid voice WS URL: {err}");
            let _ = ev_tx.send(BridgeEvent::AiHungUp(call_id));
            return;
        }
    };
    let token = state.config.admin_token.trim();
    if !token.is_empty() {
        if let Ok(val) = HeaderValue::from_str(&format!("Bearer {token}")) {
            req.headers_mut().insert(AUTHORIZATION, val);
        }
    }
    let ws_stream = match tokio::time::timeout(Duration::from_secs(10), connect_async(req)).await {
        Ok(Ok((ws, _))) => ws,
        Ok(Err(err)) => {
            warn!("SIP bridge failed connecting to /voice/stream: {err}");
            let _ = ev_tx.send(BridgeEvent::AiHungUp(call_id));
            return;
        }
        Err(_) => {
            warn!("SIP bridge timed out connecting to /voice/stream");
            let _ = ev_tx.send(BridgeEvent::AiHungUp(call_id));
            return;
        }
    };

    let (mut ws_tx, mut ws_rx) = ws_stream.split();
    let context_hint = format!(
        "You are currently on a live LAN SIP desk phone call (Yealink T19P E2, direction={direction}). \
         {}Speak concisely and naturally in Mandarin Chinese. You can use tools or delegate for smart home, \
         timers, memory, weather, or search. When the conversation is done or the user says goodbye, \
         call `end_session` to hang up.",
        if purpose.is_empty() {
            String::new()
        } else {
            format!("Outbound call purpose: {purpose}. ")
        }
    );
    let initial_prompt = match direction.as_str() {
        "outbound" if !purpose.is_empty() => {
            format!("System event: The user just picked up the desk phone you rang. State your purpose briefly and naturally in Chinese right now: {purpose}")
        }
        "inbound_reset" => {
            "System event: The user dialed *0 on the desk phone to start a fresh conversation. Confirm briefly in Chinese that context has been reset and ask how you can help.".to_string()
        }
        _ => {
            "System event: The user just picked up the desk phone handset to call you. Greet them briefly and naturally in Chinese (e.g. '喂，我在，有什么事？').".to_string()
        }
    };

    let start_frame = json!({
        "type": "start",
        "mode": "duplex",
        "threadId": "general",
        "sampleRate": 16000,
        "ttsSampleRate": 24000,
        "vad": true,
        "ambient": false,
        "suppressMediaDuck": true,
        "contextHint": context_hint,
        "initialPrompt": initial_prompt,
    });
    if ws_tx
        .send(TgMessage::Text(start_frame.to_string().into()))
        .await
        .is_err()
    {
        let _ = ev_tx.send(BridgeEvent::AiHungUp(call_id));
        return;
    }

    let mut rtp_buf = vec![0u8; 2048];
    let mut prev_rx_sample = 0i16;
    let mut voice_ready = false;
    let mut prebuf: VecDeque<Vec<u8>> = VecDeque::new();
    let mut prebuf_bytes = 0usize;
    let mut tx_queue: VecDeque<i16> = VecDeque::new();
    let mut tts_sample_rate = 24000u32;
    let mut end_session_pending = false;
    let mut ai_hung_up = false;

    let mut pacer = tokio::time::interval(Duration::from_millis(20));
    pacer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut rtp_seq = 1u16;
    let mut rtp_ts = 0u32;
    let rtp_ssrc = 0x4D50_4853u32; // "MPHS"
    let deadline = tokio::time::Instant::now() + MAX_CALL_DURATION;

    loop {
        tokio::select! {
            _ = &mut cancel_rx => {
                break;
            }
            _ = tokio::time::sleep_until(deadline) => {
                info!("SIP call {call_id} reached max duration; ending");
                ai_hung_up = true;
                break;
            }
            _ = pacer.tick() => {
                let mut payload = Vec::with_capacity(RTP_PACKET_SAMPLES);
                if tx_queue.is_empty() {
                    payload.resize(RTP_PACKET_SAMPLES, codec.silence_byte());
                } else {
                    let mut frame = [0i16; RTP_PACKET_SAMPLES];
                    for slot in &mut frame {
                        *slot = tx_queue.pop_front().unwrap_or(0);
                    }
                    payload.extend_from_slice(&encode_g711(codec, &frame));
                }
                let pkt = build_rtp_packet(codec.payload_type(), rtp_seq, rtp_ts, rtp_ssrc, &payload);
                rtp_seq = rtp_seq.wrapping_add(1);
                rtp_ts = rtp_ts.wrapping_add(RTP_PACKET_SAMPLES as u32);
                let _ = rtp_sock.send_to(&pkt, remote_rtp_addr).await;
            }
            udp = rtp_sock.recv_from(&mut rtp_buf) => {
                let Ok((n, _)) = udp else {
                    continue;
                };
                let Some((pt, payload)) = parse_rtp_payload(&rtp_buf[..n]) else {
                    continue;
                };
                if pt != codec.payload_type() || payload.is_empty() {
                    continue;
                }
                let s8 = decode_g711(codec, payload);
                let pcm16 = upsample_8k_to_16k_pcm16_le(&s8, &mut prev_rx_sample);
                if !voice_ready {
                    while prebuf_bytes + pcm16.len() > PREBUF_MAX_BYTES {
                        if let Some(old) = prebuf.pop_front() {
                            prebuf_bytes = prebuf_bytes.saturating_sub(old.len());
                        } else {
                            break;
                        }
                    }
                    prebuf_bytes += pcm16.len();
                    prebuf.push_back(pcm16);
                } else if ws_tx.send(TgMessage::Binary(pcm16.into())).await.is_err() {
                    ai_hung_up = true;
                    break;
                }
            }
            ws_msg = ws_rx.next() => {
                match ws_msg {
                    Some(Ok(TgMessage::Binary(pcm))) => {
                        let s8 = downsample_pcm16_le_to_8k(&pcm, tts_sample_rate);
                        let overflow = (tx_queue.len() + s8.len()).saturating_sub(MAX_TX_SAMPLES_8K);
                        if overflow > 0 {
                            let drop_n = overflow.min(tx_queue.len());
                            tx_queue.drain(..drop_n);
                        }
                        tx_queue.extend(s8);
                    }
                    Some(Ok(TgMessage::Text(txt))) => {
                        let Ok(frame) = serde_json::from_str::<Value>(&txt) else {
                            continue;
                        };
                        match frame.get("type").and_then(Value::as_str).unwrap_or("") {
                            "ready" => {
                                voice_ready = true;
                                while let Some(chunk) = prebuf.pop_front() {
                                    prebuf_bytes = prebuf_bytes.saturating_sub(chunk.len());
                                    if ws_tx.send(TgMessage::Binary(chunk.into())).await.is_err() {
                                        break;
                                    }
                                }
                            }
                            "tts_start" => {
                                tts_sample_rate = frame
                                    .get("sampleRate")
                                    .and_then(Value::as_u64)
                                    .map(|v| v as u32)
                                    .filter(|&sr| (8000..=48000).contains(&sr))
                                    .unwrap_or(24000);
                            }
                            "tts_end" => {
                                if frame.get("interrupted").and_then(Value::as_bool) == Some(true) {
                                    end_session_pending = false;
                                    tx_queue.clear();
                                }
                            }
                            "end_session" => {
                                end_session_pending = true;
                            }
                            "turn_done" => {
                                if end_session_pending {
                                    info!("SIP voice session closed by AI end_session");
                                    ai_hung_up = true;
                                    break;
                                }
                            }
                            "error" => {
                                warn!("SIP voice WS error frame: {frame}");
                                ai_hung_up = true;
                                break;
                            }
                            _ => {}
                        }
                    }
                    Some(Ok(TgMessage::Close(_))) | Some(Err(_)) | None => {
                        ai_hung_up = true;
                        break;
                    }
                    _ => {}
                }
            }
        }
    }

    let _ = ws_tx
        .send(TgMessage::Text(r#"{"type":"stop"}"#.into()))
        .await;
    let _ = ws_tx.close().await;
    if ai_hung_up {
        let _ = ev_tx.send(BridgeEvent::AiHungUp(call_id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lan_ip_filter_allows_private_and_blocks_public() {
        assert!(is_allowed_sip_ip("127.0.0.1".parse().unwrap(), false));
        assert!(is_allowed_sip_ip("192.168.66.104".parse().unwrap(), false));
        assert!(is_allowed_sip_ip("10.0.0.5".parse().unwrap(), false));
        assert!(is_allowed_sip_ip("172.16.0.9".parse().unwrap(), false));
        assert!(!is_allowed_sip_ip("8.8.8.8".parse().unwrap(), false));
        assert!(is_allowed_sip_ip("8.8.8.8".parse().unwrap(), true));
    }

    #[test]
    fn sdp_build_and_parse_roundtrip() {
        let sdp_u = build_sdp("192.168.66.170", 40000, &[G711Codec::Pcmu, G711Codec::Pcma]);
        assert_eq!(
            parse_sdp_audio(&sdp_u),
            Some((Ipv4Addr::new(192, 168, 66, 170), 40000, G711Codec::Pcmu))
        );

        let sdp_a = build_sdp("127.0.0.1", 50120, &[G711Codec::Pcma]);
        assert_eq!(
            parse_sdp_audio(&sdp_a),
            Some((Ipv4Addr::new(127, 0, 0, 1), 50120, G711Codec::Pcma))
        );

        assert_eq!(parse_sdp_audio("v=0\r\nc=IN IP4 1.2.3.4\r\nm=audio 9000 RTP/AVP 18\r\n"), None);
    }

    #[test]
    fn sip_header_and_contact_parsing() {
        let raw = "REGISTER sip:192.168.66.170 SIP/2.0\r\n\
                   Via: SIP/2.0/UDP 192.168.66.104:5060;branch=z9hG4bK123\r\n\
                   From: <sip:1001@192.168.66.170>;tag=abc\r\n\
                   To: <sip:1001@192.168.66.170>\r\n\
                   Call-ID: reg-1@phone\r\n\
                   CSeq: 1 REGISTER\r\n\
                   Contact: <sip:1001@192.168.66.104:5060>;expires=120\r\n\
                   Content-Length: 0\r\n\r\n";
        let msg = SipMessage::parse(raw).unwrap();
        assert_eq!(msg.method.as_deref(), Some("REGISTER"));
        assert_eq!(parse_register_expires(&msg), 120);
        let uri = extract_uri_angle_or_raw(msg.header("Contact").unwrap());
        assert_eq!(uri, "sip:1001@192.168.66.104:5060");
        assert_eq!(extract_sip_user(&uri), "1001");
    }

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

        srv_task.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
