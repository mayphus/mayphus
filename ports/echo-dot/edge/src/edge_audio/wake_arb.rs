use super::SessionCmd;
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, Notify};
use tokio::time::Instant;
use tracing::{info, warn};

const DEFAULT_PORT: u16 = 9124;
const DEFAULT_WINDOW_MS: u64 = 220;
const DEFAULT_PREEMPT_MS: u64 = 1500;
const DEFAULT_MCAST: Ipv4Addr = Ipv4Addr::new(239, 255, 91, 23);
const CLAIM_TTL: Duration = Duration::from_millis(2000);
const PRE_WAKE_LOOKBACK: Duration = Duration::from_millis(1200);
const ACTIVE_PEER_TTL: Duration = Duration::from_millis(4500);
const ACTIVE_HEARTBEAT_INTERVAL: Duration = Duration::from_millis(1500);
const HELLO_INTERVAL: Duration = Duration::from_secs(30);
const PEER_ADDR_TTL: Duration = Duration::from_secs(300);
const BURST_OFFSETS_MS: [u64; 4] = [0, 40, 90, 160];
const MCAST_RETRY_INTERVAL: Duration = Duration::from_secs(10);
const STATE_TICK_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum WakeDecision {
    Won { seq: u64, woke_at: Instant },
    Lost { winner: String, winner_rms: u32 },
    LostActive { owner: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum WireMsg {
    Claim { node_id: String, rms: u32, seq: u64 },
    Active { node_id: String, seq: u64 },
    Idle { node_id: String, seq: u64 },
    Hello { node_id: String, seq: u64 },
}

#[derive(Debug, Clone)]
pub(super) struct PeerClaim {
    pub(super) node_id: String,
    pub(super) rms: u32,
    pub(super) seq: u64,
    pub(super) seen_at: Instant,
}

#[derive(Debug, Clone)]
struct PeerSession {
    active: bool,
    seq: u64,
    seen_at: Instant,
}

const STATE_REORDER_GUARD: Duration = Duration::from_secs(2);

#[derive(Debug)]
enum LocalState {
    Idle,
    Arbitrating {
        rms: u32,
        seq: u64,
    },
    Contestable {
        rms: u32,
        seq: u64,
        grace_until: Instant,
        preempt_tx: mpsc::UnboundedSender<SessionCmd>,
    },
    Established {
        seq: u64,
        last_heartbeat: Instant,
    },
}

struct ArbState {
    local: LocalState,
    claims: Vec<PeerClaim>,
    peer_sessions: HashMap<String, PeerSession>,
    peer_addrs: HashMap<String, (SocketAddr, Instant)>,
}

impl ArbState {
    fn new() -> Self {
        Self {
            local: LocalState::Idle,
            claims: Vec::new(),
            peer_sessions: HashMap::new(),
            peer_addrs: HashMap::new(),
        }
    }

    fn prune(&mut self, now: Instant) {
        self.claims
            .retain(|c| now.saturating_duration_since(c.seen_at) <= CLAIM_TTL);
        self.peer_sessions.retain(|_, s| {
            let ttl = if s.active {
                ACTIVE_PEER_TTL
            } else {
                STATE_REORDER_GUARD
            };
            now.saturating_duration_since(s.seen_at) <= ttl
        });
        self.peer_addrs
            .retain(|_, (_, seen)| now.saturating_duration_since(*seen) <= PEER_ADDR_TTL);
    }

    /// Applies an incoming `Active` or `Idle` transition, ignoring stale
    /// out-of-order packets (e.g. a delayed multicast `Active` arriving after
    /// a faster unicast `Idle`). Returns `(accepted, changed)`.
    fn apply_peer_session(&mut self, peer_id: &str, active: bool, seq: u64, now: Instant) -> (bool, bool) {
        if let Some(prev) = self.peer_sessions.get(peer_id) {
            if seq < prev.seq && now.saturating_duration_since(prev.seen_at) <= STATE_REORDER_GUARD {
                return (false, false);
            }
            if seq == prev.seq && active != prev.active && !prev.active {
                return (false, false);
            }
        }
        let prev_active = self.peer_sessions.get(peer_id).map(|s| s.active).unwrap_or(false);
        self.peer_sessions.insert(
            peer_id.to_string(),
            PeerSession {
                active,
                seq,
                seen_at: now,
            },
        );
        (true, prev_active != active)
    }

    fn unicast_targets(&self, now: Instant) -> Vec<SocketAddr> {
        self.peer_addrs
            .values()
            .filter(|(_, seen)| now.saturating_duration_since(*seen) <= PEER_ADDR_TTL)
            .map(|(addr, _)| *addr)
            .collect()
    }
}

pub(super) fn parse_wake_rms(line: &str) -> u32 {
    for tok in line.split_ascii_whitespace() {
        if let Some(val) = tok.strip_prefix("rms=") {
            if let Ok(rms) = val.parse::<u32>() {
                return rms;
            }
        }
    }
    0
}

pub(super) fn format_claim(node_id: &str, rms: u32, seq: u64) -> String {
    format!("MAYPHUS_WAKE v=1 node={node_id} rms={rms} seq={seq}")
}

pub(super) fn format_state(node_id: &str, state: &str, seq: u64) -> String {
    format!("MAYPHUS_WAKE v=1 node={node_id} state={state} seq={seq}")
}

pub(super) fn parse_wire_msg(msg: &str) -> Option<WireMsg> {
    let mut parts = msg.split_ascii_whitespace();
    if parts.next()? != "MAYPHUS_WAKE" {
        return None;
    }
    let mut ver_ok = false;
    let mut node_id: Option<&str> = None;
    let mut rms: Option<u32> = None;
    let mut seq: Option<u64> = None;
    let mut state: Option<&str> = None;
    for tok in parts {
        if let Some(v) = tok.strip_prefix("v=") {
            ver_ok = v == "1";
        } else if let Some(n) = tok.strip_prefix("node=") {
            if !n.is_empty() {
                node_id = Some(n);
            }
        } else if let Some(r) = tok.strip_prefix("rms=") {
            rms = r.parse::<u32>().ok();
        } else if let Some(s) = tok.strip_prefix("seq=") {
            seq = s.parse::<u64>().ok();
        } else if let Some(st) = tok.strip_prefix("state=") {
            state = Some(st);
        }
    }
    if !ver_ok {
        return None;
    }
    let node_id = node_id?.to_string();
    let seq = seq?;
    match state {
        None => Some(WireMsg::Claim {
            node_id,
            rms: rms?,
            seq,
        }),
        Some("active") => Some(WireMsg::Active { node_id, seq }),
        Some("idle") => Some(WireMsg::Idle { node_id, seq }),
        Some("hello") => Some(WireMsg::Hello { node_id, seq }),
        Some(_) => None,
    }
}

pub(super) fn is_stronger_claim(
    other_rms: u32,
    other_node: &str,
    my_rms: u32,
    my_node: &str,
) -> bool {
    other_rms > my_rms || (other_rms == my_rms && other_node < my_node)
}

pub(super) fn find_stronger_peer(
    claims: &[PeerClaim],
    my_node: &str,
    my_rms: u32,
    earliest: Instant,
) -> Option<(String, u32)> {
    let mut best: Option<(&str, u32)> = None;
    for c in claims {
        if c.seen_at < earliest || c.node_id == my_node {
            continue;
        }
        if !is_stronger_claim(c.rms, &c.node_id, my_rms, my_node) {
            continue;
        }
        match best {
            None => best = Some((&c.node_id, c.rms)),
            Some((bn, br)) if is_stronger_claim(c.rms, &c.node_id, br, bn) => {
                best = Some((&c.node_id, c.rms));
            }
            _ => {}
        }
    }
    best.map(|(n, r)| (n.to_string(), r))
}

fn find_active_peer(
    peer_sessions: &HashMap<String, PeerSession>,
    my_node: &str,
    now: Instant,
) -> Option<String> {
    peer_sessions
        .iter()
        .filter(|(id, s)| {
            s.active
                && id.as_str() != my_node
                && now.saturating_duration_since(s.seen_at) <= ACTIVE_PEER_TTL
        })
        .min_by(|(a, _), (b, _)| a.cmp(b))
        .map(|(id, _)| id.clone())
}

async fn send_to_targets(
    socket: &UdpSocket,
    payload: &[u8],
    unicast: &[SocketAddr],
    group_addrs: &[SocketAddr],
) {
    for addr in unicast {
        let _ = socket.send_to(payload, addr).await;
    }
    for addr in group_addrs {
        let _ = socket.send_to(payload, addr).await;
    }
}

pub(super) struct WakeArbiter {
    socket: Option<Arc<UdpSocket>>,
    node_id: String,
    port: u16,
    mcast: Ipv4Addr,
    group_addrs: Vec<SocketAddr>,
    window: Duration,
    preempt_window: Duration,
    mcast_joined: Arc<AtomicBool>,
    seq: Arc<AtomicU64>,
    state: Arc<Mutex<ArbState>>,
    notify: Arc<Notify>,
}

impl WakeArbiter {
    pub(super) async fn start() -> Self {
        let port = std::env::var("MAYPHUS_WAKE_ARB_PORT")
            .ok()
            .and_then(|s| s.trim().parse::<u16>().ok())
            .unwrap_or(DEFAULT_PORT);
        let window_ms = std::env::var("MAYPHUS_WAKE_ARB_MS")
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_WINDOW_MS);
        let preempt_ms = std::env::var("MAYPHUS_WAKE_PREEMPT_MS")
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_PREEMPT_MS);
        let mcast = std::env::var("MAYPHUS_WAKE_ARB_MCAST")
            .ok()
            .and_then(|s| s.trim().parse::<Ipv4Addr>().ok())
            .unwrap_or(DEFAULT_MCAST);
        let node_id = std::env::var("MAYPHUS_NODE_ID")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && !s.chars().any(|c| c.is_ascii_whitespace()))
            .unwrap_or_else(|| format!("echo-dot-{}", std::process::id()));

        if port == 0 || window_ms == 0 {
            info!("wake arbitration disabled (port={port}, window_ms={window_ms})");
            return Self::disabled(node_id, port, mcast, window_ms, preempt_ms);
        }

        let bind_addr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port));
        let group_addrs = vec![
            SocketAddr::V4(SocketAddrV4::new(mcast, port)),
            SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::BROADCAST, port)),
        ];

        Self::start_with_addrs(
            node_id,
            bind_addr,
            port,
            Some(mcast),
            group_addrs,
            Duration::from_millis(window_ms),
            Duration::from_millis(preempt_ms),
        )
        .await
    }

    fn disabled(
        node_id: String,
        port: u16,
        mcast: Ipv4Addr,
        window_ms: u64,
        preempt_ms: u64,
    ) -> Self {
        Self {
            socket: None,
            node_id,
            port,
            mcast,
            group_addrs: Vec::new(),
            window: Duration::from_millis(window_ms),
            preempt_window: Duration::from_millis(preempt_ms),
            mcast_joined: Arc::new(AtomicBool::new(false)),
            seq: Arc::new(AtomicU64::new(0)),
            state: Arc::new(Mutex::new(ArbState::new())),
            notify: Arc::new(Notify::new()),
        }
    }

    async fn start_with_addrs(
        node_id: String,
        bind_addr: SocketAddr,
        port: u16,
        mcast_opt: Option<Ipv4Addr>,
        group_addrs: Vec<SocketAddr>,
        window: Duration,
        preempt_window: Duration,
    ) -> Self {
        let mcast = mcast_opt.unwrap_or(DEFAULT_MCAST);
        let state = Arc::new(Mutex::new(ArbState::new()));
        let notify = Arc::new(Notify::new());
        let mcast_joined = Arc::new(AtomicBool::new(false));
        let seq = Arc::new(AtomicU64::new(0));

        let socket = match UdpSocket::bind(bind_addr).await {
            Ok(s) => s,
            Err(err) => {
                warn!("wake arbitration disabled: failed to bind UDP {bind_addr}: {err}");
                return Self {
                    socket: None,
                    node_id,
                    port,
                    mcast,
                    group_addrs: Vec::new(),
                    window,
                    preempt_window,
                    mcast_joined,
                    seq,
                    state,
                    notify,
                };
            }
        };

        if mcast_opt.is_some() {
            if let Err(err) = socket.set_broadcast(true) {
                warn!("wake arbitration set_broadcast failed: {err}");
            }
            if let Err(err) = socket.set_multicast_loop_v4(false) {
                warn!("wake arbitration set_multicast_loop_v4 failed: {err}");
            }
            if socket.join_multicast_v4(mcast, Ipv4Addr::UNSPECIFIED).is_ok() {
                mcast_joined.store(true, Ordering::Relaxed);
            }
        }

        let socket = Arc::new(socket);

        // Send an initial hello so LAN peers immediately cache our unicast address.
        let hello_seq = seq.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        let hello = format_state(&node_id, "hello", hello_seq);
        send_to_targets(&socket, hello.as_bytes(), &[], &group_addrs).await;

        let rx_sock = socket.clone();
        let rx_state = state.clone();
        let rx_notify = notify.clone();
        let rx_node = node_id.clone();
        let rx_joined = mcast_joined.clone();
        let rx_seq = seq.clone();
        let rx_groups = group_addrs.clone();

        tokio::spawn(async move {
            let mut buf = [0u8; 256];
            let mut mcast_tick = tokio::time::interval(MCAST_RETRY_INTERVAL);
            mcast_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut state_tick = tokio::time::interval(STATE_TICK_INTERVAL);
            state_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut hello_tick = tokio::time::interval(HELLO_INTERVAL);
            hello_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            hello_tick.tick().await; // skip immediate tick (we already sent startup hello)

            loop {
                tokio::select! {
                    res = rx_sock.recv_from(&mut buf) => {
                        let Ok((n, peer_addr)) = res else {
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            continue;
                        };
                        let Ok(text) = std::str::from_utf8(&buf[..n]) else {
                            continue;
                        };
                        let Some(msg) = parse_wire_msg(text) else {
                            continue;
                        };
                        let now = Instant::now();
                        let mut unicast_reply: Option<(SocketAddr, String)> = None;
                        let mut broadcast_reply: Option<(Vec<SocketAddr>, String)> = None;
                        let mut should_notify = false;

                        match msg {
                            WireMsg::Claim { node_id: peer_id, rms, seq: peer_seq } => {
                                if peer_id == rx_node {
                                    continue;
                                }
                                let is_new = {
                                    let Ok(mut g) = rx_state.lock() else {
                                        continue;
                                    };
                                    g.prune(now);
                                    g.peer_addrs.insert(peer_id.clone(), (peer_addr, now));
                                    let is_new = if let Some(existing) = g
                                        .claims
                                        .iter_mut()
                                        .find(|c| c.node_id == peer_id && c.seq == peer_seq)
                                    {
                                        existing.rms = existing.rms.max(rms);
                                        existing.seen_at = now;
                                        false
                                    } else {
                                        g.claims.push(PeerClaim {
                                            node_id: peer_id.clone(),
                                            rms,
                                            seq: peer_seq,
                                            seen_at: now,
                                        });
                                        true
                                    };

                                    // Promote Contestable -> Established lazily if grace already elapsed.
                                    let expired_contestable = matches!(
                                        g.local,
                                        LocalState::Contestable { grace_until, .. } if now >= grace_until
                                    );
                                    if expired_contestable {
                                        let active_seq = rx_seq.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
                                        g.local = LocalState::Established {
                                            seq: active_seq,
                                            last_heartbeat: now,
                                        };
                                        info!("wake session promoted to established (node={rx_node})");
                                    }

                                    match &g.local {
                                        LocalState::Idle => {}
                                        LocalState::Arbitrating { rms: my_rms, seq: my_seq } => {
                                            if is_stronger_claim(*my_rms, &rx_node, rms, &peer_id) {
                                                unicast_reply = Some((
                                                    peer_addr,
                                                    format_claim(&rx_node, *my_rms, *my_seq),
                                                ));
                                            }
                                        }
                                        LocalState::Contestable {
                                            rms: my_rms,
                                            seq: my_seq,
                                            preempt_tx,
                                            ..
                                        } => {
                                            if is_stronger_claim(rms, &peer_id, *my_rms, &rx_node) {
                                                let my_rms_val = *my_rms;
                                                let tx = preempt_tx.clone();
                                                g.local = LocalState::Idle;
                                                info!(
                                                    "wake arbitration preempted by stronger peer {peer_id} (their_rms={rms} vs my_rms={my_rms_val}); yielding silently"
                                                );
                                                let _ = tx.send(SessionCmd::Yield);
                                            } else {
                                                unicast_reply = Some((
                                                    peer_addr,
                                                    format_claim(&rx_node, *my_rms, *my_seq),
                                                ));
                                            }
                                        }
                                        LocalState::Established { seq: active_seq, .. } => {
                                            let payload = format_state(&rx_node, "active", *active_seq);
                                            let targets = g.unicast_targets(now);
                                            unicast_reply = Some((peer_addr, payload.clone()));
                                            broadcast_reply = Some((targets, payload));
                                        }
                                    }
                                    is_new
                                };
                                if is_new {
                                    info!(
                                        "wake arbitration peer claim: node={peer_id} rms={rms} seq={peer_seq} from={peer_addr}"
                                    );
                                }
                                should_notify = true;
                            }
                            WireMsg::Active { node_id: peer_id, seq: peer_seq } => {
                                if peer_id == rx_node {
                                    continue;
                                }
                                let (accepted, newly_active) = {
                                    let Ok(mut g) = rx_state.lock() else {
                                        continue;
                                    };
                                    g.prune(now);
                                    g.peer_addrs.insert(peer_id.clone(), (peer_addr, now));
                                    let (accepted, changed) =
                                        g.apply_peer_session(&peer_id, true, peer_seq, now);
                                    if accepted {
                                        if let LocalState::Contestable { preempt_tx, .. } = &g.local {
                                            let tx = preempt_tx.clone();
                                            g.local = LocalState::Idle;
                                            info!(
                                                "wake arbitration preempted by active peer {peer_id}; yielding silently"
                                            );
                                            let _ = tx.send(SessionCmd::Yield);
                                        }
                                    }
                                    (accepted, accepted && changed)
                                };
                                if newly_active {
                                    info!("wake arbitration peer active: node={peer_id} seq={peer_seq} from={peer_addr}");
                                }
                                if accepted {
                                    should_notify = true;
                                }
                            }
                            WireMsg::Idle { node_id: peer_id, seq: peer_seq } => {
                                if peer_id == rx_node {
                                    continue;
                                }
                                let (accepted, was_active) = {
                                    let Ok(mut g) = rx_state.lock() else {
                                        continue;
                                    };
                                    g.prune(now);
                                    g.peer_addrs.insert(peer_id.clone(), (peer_addr, now));
                                    let (accepted, changed) =
                                        g.apply_peer_session(&peer_id, false, peer_seq, now);
                                    if accepted {
                                        g.claims.retain(|c| c.node_id != peer_id);
                                    }
                                    (accepted, accepted && changed)
                                };
                                if was_active {
                                    info!("wake arbitration peer idle: node={peer_id} seq={peer_seq}");
                                }
                                if accepted {
                                    should_notify = true;
                                }
                            }
                            WireMsg::Hello { node_id: peer_id, .. } => {
                                if peer_id == rx_node {
                                    continue;
                                }
                                let Ok(mut g) = rx_state.lock() else {
                                    continue;
                                };
                                g.prune(now);
                                let newly_seen = !g.peer_addrs.contains_key(&peer_id);
                                g.peer_addrs.insert(peer_id.clone(), (peer_addr, now));
                                match &g.local {
                                    LocalState::Established { seq: active_seq, .. } => {
                                        unicast_reply = Some((
                                            peer_addr,
                                            format_state(&rx_node, "active", *active_seq),
                                        ));
                                    }
                                    _ if newly_seen => {
                                        let s = rx_seq.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
                                        unicast_reply = Some((
                                            peer_addr,
                                            format_state(&rx_node, "hello", s),
                                        ));
                                    }
                                    _ => {}
                                }
                                if newly_seen {
                                    info!("wake arbitration discovered peer {peer_id} at {peer_addr}");
                                }
                            }
                        }

                        if let Some((addr, payload)) = unicast_reply {
                            let _ = rx_sock.send_to(payload.as_bytes(), addr).await;
                        }
                        if let Some((targets, payload)) = broadcast_reply {
                            send_to_targets(&rx_sock, payload.as_bytes(), &targets, &rx_groups).await;
                        }
                        if should_notify {
                            rx_notify.notify_waiters();
                        }
                    }
                    _ = state_tick.tick() => {
                        let now = Instant::now();
                        let outbound = {
                            let Ok(mut g) = rx_state.lock() else {
                                continue;
                            };
                            g.prune(now);
                            match &mut g.local {
                                LocalState::Contestable { grace_until, .. } if now >= *grace_until => {
                                    let active_seq = rx_seq.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
                                    g.local = LocalState::Established {
                                        seq: active_seq,
                                        last_heartbeat: now,
                                    };
                                    info!("wake session established; defending against peer wakes");
                                    Some((g.unicast_targets(now), format_state(&rx_node, "active", active_seq)))
                                }
                                LocalState::Established { seq: active_seq, last_heartbeat }
                                    if now.saturating_duration_since(*last_heartbeat) >= ACTIVE_HEARTBEAT_INTERVAL =>
                                {
                                    *last_heartbeat = now;
                                    let active_seq_val = *active_seq;
                                    Some((g.unicast_targets(now), format_state(&rx_node, "active", active_seq_val)))
                                }
                                _ => None,
                            }
                        };
                        if let Some((targets, payload)) = outbound {
                            send_to_targets(&rx_sock, payload.as_bytes(), &targets, &rx_groups).await;
                        }
                    }
                    _ = hello_tick.tick() => {
                        let now = Instant::now();
                        let payload_and_targets = {
                            let Ok(mut g) = rx_state.lock() else {
                                continue;
                            };
                            g.prune(now);
                            match &g.local {
                                LocalState::Established { .. } => None,
                                _ => {
                                    let s = rx_seq.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
                                    Some((g.unicast_targets(now), format_state(&rx_node, "hello", s)))
                                }
                            }
                        };
                        if let Some((targets, payload)) = payload_and_targets {
                            send_to_targets(&rx_sock, payload.as_bytes(), &targets, &rx_groups).await;
                        }
                    }
                    _ = mcast_tick.tick() => {
                        if let Some(mcast_ip) = mcast_opt {
                            if !rx_joined.load(Ordering::Relaxed)
                                && rx_sock.join_multicast_v4(mcast_ip, Ipv4Addr::UNSPECIFIED).is_ok()
                            {
                                rx_joined.store(true, Ordering::Relaxed);
                                info!("wake arbitration joined multicast {mcast_ip}:{port}");
                                let s = rx_seq.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
                                let payload = format_state(&rx_node, "hello", s);
                                send_to_targets(&rx_sock, payload.as_bytes(), &[], &rx_groups).await;
                            }
                        }
                    }
                }
            }
        });

        info!(
            "wake arbitration active (node={node_id}, bind={bind_addr}, mcast={mcast}:{port}, window_ms={}, preempt_ms={}, mcast_joined={})",
            window.as_millis(),
            preempt_window.as_millis(),
            mcast_joined.load(Ordering::Relaxed)
        );

        Self {
            socket: Some(socket),
            node_id,
            port,
            mcast,
            group_addrs,
            window,
            preempt_window,
            mcast_joined,
            seq,
            state,
            notify,
        }
    }

    pub(super) async fn arbitrate(&self, rms: u32) -> WakeDecision {
        let t_wake = Instant::now();
        let Some(ref socket) = self.socket else {
            return WakeDecision::Won {
                seq: 0,
                woke_at: t_wake,
            };
        };

        if !self.mcast_joined.load(Ordering::Relaxed)
            && !self.group_addrs.is_empty()
            && self.mcast.is_multicast()
            && socket
                .join_multicast_v4(self.mcast, Ipv4Addr::UNSPECIFIED)
                .is_ok()
        {
            self.mcast_joined.store(true, Ordering::Relaxed);
            info!(
                "wake arbitration joined multicast {}:{}",
                self.mcast, self.port
            );
        }

        let seq = self.seq.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        let earliest = t_wake.checked_sub(PRE_WAKE_LOOKBACK).unwrap_or(t_wake);
        let deadline = t_wake + self.window;

        // Fast check before even sending a claim: if another peer already owns an
        // established voice session, yield immediately without disturbing it.
        let initial_targets = {
            let Ok(mut g) = self.state.lock() else {
                return WakeDecision::Won {
                    seq,
                    woke_at: t_wake,
                };
            };
            g.prune(t_wake);
            if let Some(owner) = find_active_peer(&g.peer_sessions, &self.node_id, t_wake) {
                g.local = LocalState::Idle;
                return WakeDecision::LostActive { owner };
            }
            if let Some((winner, winner_rms)) =
                find_stronger_peer(&g.claims, &self.node_id, rms, earliest)
            {
                g.local = LocalState::Idle;
                return WakeDecision::Lost { winner, winner_rms };
            }
            g.local = LocalState::Arbitrating { rms, seq };
            g.unicast_targets(t_wake)
        };

        let payload = format_claim(&self.node_id, rms, seq);
        send_to_targets(socket, payload.as_bytes(), &initial_targets, &self.group_addrs).await;

        let tx_sock = socket.clone();
        let tx_payload = payload.into_bytes();
        let tx_state = self.state.clone();
        let tx_groups = self.group_addrs.clone();
        let burst_task = tokio::spawn(async move {
            for offset_ms in &BURST_OFFSETS_MS[1..] {
                tokio::time::sleep_until(t_wake + Duration::from_millis(*offset_ms)).await;
                let targets = {
                    let Ok(g) = tx_state.lock() else { break };
                    match g.local {
                        LocalState::Arbitrating { seq: cur, .. } if cur == seq => {
                            g.unicast_targets(Instant::now())
                        }
                        _ => break,
                    }
                };
                send_to_targets(&tx_sock, &tx_payload, &targets, &tx_groups).await;
            }
        });

        let check_loss = || -> Option<WakeDecision> {
            let now = Instant::now();
            let g = self.state.lock().ok()?;
            if let Some(owner) = find_active_peer(&g.peer_sessions, &self.node_id, now) {
                return Some(WakeDecision::LostActive { owner });
            }
            let (winner, winner_rms) =
                find_stronger_peer(&g.claims, &self.node_id, rms, earliest)?;
            Some(WakeDecision::Lost { winner, winner_rms })
        };

        let decision = loop {
            if let Some(loss) = check_loss() {
                break loss;
            }
            let now = Instant::now();
            if now >= deadline {
                break WakeDecision::Won {
                    seq,
                    woke_at: t_wake,
                };
            }
            let notified = self.notify.notified();
            let _ = tokio::time::timeout_at(deadline, notified).await;
        };

        burst_task.abort();

        if !matches!(decision, WakeDecision::Won { .. }) {
            if let Ok(mut g) = self.state.lock() {
                if matches!(g.local, LocalState::Arbitrating { seq: cur, .. } if cur == seq) {
                    g.local = LocalState::Idle;
                }
            }
        }
        decision
    }

    /// Transitions a won wake arbitration into the post-win `Contestable` grace window.
    /// Re-checks under lock so a peer claim or active announcement arriving between
    /// `arbitrate()` and spawning the session can never slip through.
    pub(super) fn enter_contestable(
        &self,
        rms: u32,
        seq: u64,
        woke_at: Instant,
        preempt_tx: mpsc::UnboundedSender<SessionCmd>,
    ) -> Result<(), WakeDecision> {
        if self.socket.is_none() {
            return Ok(());
        }
        let now = Instant::now();
        let earliest = woke_at.checked_sub(PRE_WAKE_LOOKBACK).unwrap_or(woke_at);
        let Ok(mut g) = self.state.lock() else {
            return Ok(());
        };
        g.prune(now);
        if let Some(owner) = find_active_peer(&g.peer_sessions, &self.node_id, now) {
            g.local = LocalState::Idle;
            return Err(WakeDecision::LostActive { owner });
        }
        if let Some((winner, winner_rms)) =
            find_stronger_peer(&g.claims, &self.node_id, rms, earliest)
        {
            g.local = LocalState::Idle;
            return Err(WakeDecision::Lost { winner, winner_rms });
        }
        if self.preempt_window.is_zero() {
            let active_seq = self.seq.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
            g.local = LocalState::Established {
                seq: active_seq,
                last_heartbeat: now,
            };
        } else {
            g.local = LocalState::Contestable {
                rms,
                seq,
                grace_until: woke_at + self.preempt_window,
                preempt_tx,
            };
        }
        Ok(())
    }

    /// Marks the local node as an immediately established active voice session
    /// (e.g., started by physical action button) and notifies peers.
    pub(super) async fn enter_established(&self) {
        let Some(ref socket) = self.socket else {
            return;
        };
        let now = Instant::now();
        let active_seq = self.seq.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        let targets = {
            let Ok(mut g) = self.state.lock() else {
                return;
            };
            g.prune(now);
            g.local = LocalState::Established {
                seq: active_seq,
                last_heartbeat: now,
            };
            g.unicast_targets(now)
        };
        let payload = format_state(&self.node_id, "active", active_seq);
        send_to_targets(socket, payload.as_bytes(), &targets, &self.group_addrs).await;
    }

    /// Clears active/contestable ownership when a voice session finishes and
    /// broadcasts `state=idle` so peers can immediately wake on the next utterance.
    pub(super) async fn leave_session(&self) {
        let Some(ref socket) = self.socket else {
            return;
        };
        let now = Instant::now();
        let notify_peers = {
            let Ok(mut g) = self.state.lock() else {
                return;
            };
            match g.local {
                LocalState::Established { .. } | LocalState::Contestable { .. } => {
                    g.local = LocalState::Idle;
                    let idle_seq = self.seq.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
                    Some((idle_seq, g.unicast_targets(now)))
                }
                LocalState::Idle | LocalState::Arbitrating { .. } => None,
            }
        };
        let Some((idle_seq, targets)) = notify_peers else {
            return;
        };
        let payload = format_state(&self.node_id, "idle", idle_seq);
        send_to_targets(socket, payload.as_bytes(), &targets, &self.group_addrs).await;

        let tx_sock = socket.clone();
        let tx_payload = payload.into_bytes();
        let tx_state = self.state.clone();
        let tx_groups = self.group_addrs.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let targets = {
                let Ok(g) = tx_state.lock() else { return };
                if !matches!(g.local, LocalState::Idle) {
                    return;
                }
                g.unicast_targets(Instant::now())
            };
            send_to_targets(&tx_sock, &tx_payload, &targets, &tx_groups).await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_wake_rms_from_stderr_line() {
        assert_eq!(parse_wake_rms("WAKE 250 beam=2 deg=90 kw=ALEXA rms=48210"), 48210);
        assert_eq!(parse_wake_rms("WAKE 250 beam=2 deg=90 kw=ALEXA rms=0"), 0);
        assert_eq!(parse_wake_rms("WAKE 250 beam=2 deg=90 kw=ALEXA"), 0);
        assert_eq!(parse_wake_rms("WAKE 250 rms=bad"), 0);
    }

    #[test]
    fn wire_msg_roundtrip_and_malformed_rejection() {
        let claim = format_claim("echo-dot-2", 12345, 7);
        assert_eq!(claim, "MAYPHUS_WAKE v=1 node=echo-dot-2 rms=12345 seq=7");
        assert_eq!(
            parse_wire_msg(&claim),
            Some(WireMsg::Claim {
                node_id: "echo-dot-2".into(),
                rms: 12345,
                seq: 7,
            })
        );

        let active = format_state("echo-dot", "active", 9);
        assert_eq!(
            parse_wire_msg(&active),
            Some(WireMsg::Active {
                node_id: "echo-dot".into(),
                seq: 9,
            })
        );
        let idle = format_state("echo-dot", "idle", 10);
        assert_eq!(
            parse_wire_msg(&idle),
            Some(WireMsg::Idle {
                node_id: "echo-dot".into(),
                seq: 10,
            })
        );
        let hello = format_state("echo-dot", "hello", 1);
        assert_eq!(
            parse_wire_msg(&hello),
            Some(WireMsg::Hello {
                node_id: "echo-dot".into(),
                seq: 1,
            })
        );

        assert_eq!(parse_wire_msg("MAYPHUS_WAKE v=2 node=a rms=1 seq=1"), None);
        assert_eq!(parse_wire_msg("MAYPHUS_WAKE v=1 node= rms=1 seq=1"), None);
        assert_eq!(parse_wire_msg("MAYPHUS_WAKE v=1 node=a rms=abc seq=1"), None);
        assert_eq!(parse_wire_msg("MAYPHUS_WAKE v=1 node=a state=bogus seq=1"), None);
        assert_eq!(parse_wire_msg("OTHER v=1 node=a rms=1 seq=1"), None);
    }

    #[test]
    fn stronger_claim_prefers_higher_rms_then_lex_node_id() {
        assert!(is_stronger_claim(500, "echo-dot-2", 400, "echo-dot"));
        assert!(!is_stronger_claim(300, "echo-dot", 400, "echo-dot-2"));
        assert!(is_stronger_claim(400, "echo-dot", 400, "echo-dot-2"));
        assert!(!is_stronger_claim(400, "echo-dot-2", 400, "echo-dot"));
    }

    #[test]
    fn find_stronger_peer_handles_pre_wake_stale_self_and_multiple_peers() {
        let base = Instant::now();
        let earliest = base + Duration::from_millis(100);
        let claims = vec![
            PeerClaim {
                node_id: "echo-dot-9".into(),
                rms: 99999,
                seq: 1,
                seen_at: base + Duration::from_millis(50),
            },
            PeerClaim {
                node_id: "echo-dot-2".into(),
                rms: 99999,
                seq: 1,
                seen_at: earliest,
            },
            PeerClaim {
                node_id: "echo-dot-3".into(),
                rms: 100,
                seq: 1,
                seen_at: earliest + Duration::from_millis(10),
            },
            PeerClaim {
                node_id: "echo-dot".into(),
                rms: 500,
                seq: 2,
                seen_at: earliest + Duration::from_millis(20),
            },
            PeerClaim {
                node_id: "echo-dot-4".into(),
                rms: 800,
                seq: 3,
                seen_at: earliest + Duration::from_millis(30),
            },
        ];

        assert_eq!(
            find_stronger_peer(&claims, "echo-dot-2", 400, earliest),
            Some(("echo-dot-4".into(), 800))
        );
        assert_eq!(
            find_stronger_peer(&claims, "echo-dot-2", 900, earliest),
            None
        );
    }

    async fn make_pair(window_ms: u64, preempt_ms: u64) -> (WakeArbiter, WakeArbiter) {
        // Reserve two ephemeral loopback ports.
        let s1 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let s2 = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let a1 = s1.local_addr().unwrap();
        let a2 = s2.local_addr().unwrap();
        drop(s1);
        drop(s2);

        let d1 = WakeArbiter::start_with_addrs(
            "echo-dot".into(),
            a1,
            a1.port(),
            None,
            vec![a2],
            Duration::from_millis(window_ms),
            Duration::from_millis(preempt_ms),
        )
        .await;
        let d2 = WakeArbiter::start_with_addrs(
            "echo-dot-2".into(),
            a2,
            a2.port(),
            None,
            vec![a1],
            Duration::from_millis(window_ms),
            Duration::from_millis(preempt_ms),
        )
        .await;
        // Let startup hello settle.
        tokio::time::sleep(Duration::from_millis(25)).await;
        (d1, d2)
    }

    #[tokio::test]
    async fn late_stronger_peer_preempts_weaker_winner_during_grace_window() {
        let (dot1, dot2) = make_pair(80, 600).await;

        // Dot 1 wakes first with weaker RMS and wins its initial 80 ms window.
        let d1 = dot1.arbitrate(1267).await;
        let WakeDecision::Won { seq, woke_at } = d1 else {
            panic!("expected dot1 initial win, got {d1:?}");
        };
        let (tx1, mut rx1) = mpsc::unbounded_channel();
        assert!(dot1.enter_contestable(1267, seq, woke_at, tx1).is_ok());

        // 50 ms after dot1 won (inside dot1's 600 ms grace window), dot2 wakes with stronger RMS.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let d2 = dot2.arbitrate(2609).await;
        assert!(
            matches!(d2, WakeDecision::Won { .. }),
            "expected stronger dot2 to win, got {d2:?}"
        );

        // Dot 1 must have been silently preempted with SessionCmd::Yield.
        let cmd = tokio::time::timeout(Duration::from_millis(200), rx1.recv())
            .await
            .expect("dot1 should receive Yield");
        assert!(matches!(cmd, Some(SessionCmd::Yield)));
    }

    #[tokio::test]
    async fn late_weaker_peer_loses_to_stronger_contestable_peer() {
        let (dot1, dot2) = make_pair(80, 600).await;

        // Dot 2 wakes first with stronger RMS and wins initial window.
        let d2 = dot2.arbitrate(6648).await;
        let WakeDecision::Won { seq, woke_at } = d2 else {
            panic!("expected dot2 win, got {d2:?}");
        };
        let (tx2, mut rx2) = mpsc::unbounded_channel();
        assert!(dot2.enter_contestable(6648, seq, woke_at, tx2).is_ok());

        // Dot 1 wakes 50 ms later with weaker RMS -> must lose immediately, dot2 must NOT yield.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let d1 = dot1.arbitrate(2850).await;
        assert_eq!(
            d1,
            WakeDecision::Lost {
                winner: "echo-dot-2".into(),
                winner_rms: 6648,
            }
        );
        assert!(rx2.try_recv().is_err(), "stronger dot2 must stay active");
    }

    #[tokio::test]
    async fn established_active_session_suppresses_peer_wakes_until_idle() {
        let (dot1, dot2) = make_pair(80, 200).await;

        // Dot 2 starts an established voice session.
        dot2.enter_established().await;
        tokio::time::sleep(Duration::from_millis(25)).await;

        // Even with a much higher RMS, dot1 must yield while dot2 is actively conversing.
        let d1 = dot1.arbitrate(9500).await;
        assert_eq!(
            d1,
            WakeDecision::LostActive {
                owner: "echo-dot-2".into(),
            }
        );

        // Once dot2 ends its session, dot1 can immediately wake and win.
        dot2.leave_session().await;
        tokio::time::sleep(Duration::from_millis(30)).await;

        let d1_after = dot1.arbitrate(4200).await;
        assert!(
            matches!(d1_after, WakeDecision::Won { .. }),
            "expected dot1 to win after dot2 went idle, got {d1_after:?}"
        );
    }

    #[test]
    fn stale_active_packet_after_newer_idle_is_ignored() {
        let mut st = ArbState::new();
        let t0 = Instant::now();
        assert_eq!(st.apply_peer_session("echo-dot-2", true, 10, t0), (true, true));
        assert_eq!(
            find_active_peer(&st.peer_sessions, "echo-dot", t0),
            Some("echo-dot-2".into())
        );

        let t1 = t0 + Duration::from_millis(50);
        assert_eq!(st.apply_peer_session("echo-dot-2", false, 11, t1), (true, true));
        assert_eq!(find_active_peer(&st.peer_sessions, "echo-dot", t1), None);

        // Delayed multicast Active(seq=10) arriving 40ms after unicast Idle(seq=11) must be dropped.
        let t2 = t1 + Duration::from_millis(40);
        assert_eq!(st.apply_peer_session("echo-dot-2", true, 10, t2), (false, false));
        assert_eq!(find_active_peer(&st.peer_sessions, "echo-dot", t2), None);
    }

    #[tokio::test]
    async fn simultaneous_wake_picks_exactly_one_winner() {
        let (dot1, dot2) = make_pair(80, 400).await;
        let (d1, d2) = tokio::join!(dot1.arbitrate(3200), dot2.arbitrate(7800));
        assert_eq!(
            d1,
            WakeDecision::Lost {
                winner: "echo-dot-2".into(),
                winner_rms: 7800,
            }
        );
        assert!(matches!(d2, WakeDecision::Won { .. }));
    }

    #[tokio::test]
    async fn contestable_promotes_to_established_and_blocks_subsequent_peer_wake() {
        let (dot1, dot2) = make_pair(60, 180).await;

        let d2 = dot2.arbitrate(3000).await;
        let WakeDecision::Won { seq, woke_at } = d2 else {
            panic!("expected dot2 win, got {d2:?}");
        };
        let (tx2, mut rx2) = mpsc::unbounded_channel();
        assert!(dot2.enter_contestable(3000, seq, woke_at, tx2).is_ok());

        // Wait past grace_until (180ms + state tick) so dot2 promotes to Established.
        tokio::time::sleep(Duration::from_millis(300)).await;

        // Now user says "Alexa pause" near dot1 (higher RMS 5210) while dot2 is active.
        let d1 = dot1.arbitrate(5210).await;
        assert_eq!(
            d1,
            WakeDecision::LostActive {
                owner: "echo-dot-2".into(),
            }
        );
        assert!(rx2.try_recv().is_err(), "established dot2 must not yield");
    }
}
