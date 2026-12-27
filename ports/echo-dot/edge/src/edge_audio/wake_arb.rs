use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::Notify;
use tokio::time::Instant;
use tracing::{info, warn};

const DEFAULT_PORT: u16 = 9124;
const DEFAULT_WINDOW_MS: u64 = 150;
const DEFAULT_MCAST: Ipv4Addr = Ipv4Addr::new(239, 255, 91, 23);
const CLAIM_TTL: Duration = Duration::from_millis(500);
const PRE_WAKE_LOOKBACK: Duration = Duration::from_millis(350);
const BURST_OFFSETS_MS: [u64; 3] = [0, 35, 70];
const MCAST_RETRY_INTERVAL: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum WakeDecision {
    Won,
    Lost { winner: String, winner_rms: u32 },
}

#[derive(Debug, Clone)]
pub(super) struct PeerClaim {
    pub(super) node_id: String,
    pub(super) rms: u32,
    pub(super) seq: u64,
    pub(super) seen_at: Instant,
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

pub(super) fn parse_claim(msg: &str) -> Option<(String, u32, u64)> {
    let mut parts = msg.split_ascii_whitespace();
    if parts.next()? != "MAYPHUS_WAKE" {
        return None;
    }
    let mut ver_ok = false;
    let mut node_id: Option<&str> = None;
    let mut rms: Option<u32> = None;
    let mut seq: Option<u64> = None;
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
        }
    }
    if !ver_ok {
        return None;
    }
    Some((node_id?.to_string(), rms?, seq?))
}

pub(super) fn is_stronger_claim(other_rms: u32, other_node: &str, my_rms: u32, my_node: &str) -> bool {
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

pub(super) struct WakeArbiter {
    socket: Option<Arc<UdpSocket>>,
    node_id: String,
    port: u16,
    mcast: Ipv4Addr,
    window: Duration,
    mcast_joined: Arc<AtomicBool>,
    seq: AtomicU64,
    claims: Arc<Mutex<Vec<PeerClaim>>>,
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
        let mcast = std::env::var("MAYPHUS_WAKE_ARB_MCAST")
            .ok()
            .and_then(|s| s.trim().parse::<Ipv4Addr>().ok())
            .unwrap_or(DEFAULT_MCAST);
        let node_id = std::env::var("MAYPHUS_NODE_ID")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && !s.chars().any(|c| c.is_ascii_whitespace()))
            .unwrap_or_else(|| format!("echo-dot-{}", std::process::id()));

        let claims = Arc::new(Mutex::new(Vec::new()));
        let notify = Arc::new(Notify::new());
        let mcast_joined = Arc::new(AtomicBool::new(false));

        if port == 0 || window_ms == 0 {
            info!("wake arbitration disabled (port={port}, window_ms={window_ms})");
            return Self {
                socket: None,
                node_id,
                port,
                mcast,
                window: Duration::from_millis(window_ms),
                mcast_joined,
                seq: AtomicU64::new(0),
                claims,
                notify,
            };
        }

        let socket = match UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port)).await {
            Ok(s) => s,
            Err(err) => {
                warn!("wake arbitration disabled: failed to bind UDP 0.0.0.0:{port}: {err}");
                return Self {
                    socket: None,
                    node_id,
                    port,
                    mcast,
                    window: Duration::from_millis(window_ms),
                    mcast_joined,
                    seq: AtomicU64::new(0),
                    claims,
                    notify,
                };
            }
        };

        if let Err(err) = socket.set_broadcast(true) {
            warn!("wake arbitration set_broadcast failed: {err}");
        }
        if let Err(err) = socket.set_multicast_loop_v4(false) {
            warn!("wake arbitration set_multicast_loop_v4 failed: {err}");
        }
        if socket.join_multicast_v4(mcast, Ipv4Addr::UNSPECIFIED).is_ok() {
            mcast_joined.store(true, Ordering::Relaxed);
        }

        let socket = Arc::new(socket);
        let rx_sock = socket.clone();
        let rx_claims = claims.clone();
        let rx_notify = notify.clone();
        let rx_node = node_id.clone();
        let rx_joined = mcast_joined.clone();

        tokio::spawn(async move {
            let mut buf = [0u8; 256];
            let mut retry_tick = tokio::time::interval(MCAST_RETRY_INTERVAL);
            retry_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    res = rx_sock.recv_from(&mut buf) => {
                        let Ok((n, _peer)) = res else {
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            continue;
                        };
                        let Ok(text) = std::str::from_utf8(&buf[..n]) else {
                            continue;
                        };
                        let Some((node, rms, seq)) = parse_claim(text) else {
                            continue;
                        };
                        if node == rx_node {
                            continue;
                        }
                        let now = Instant::now();
                        let is_new = {
                            let Ok(mut guard) = rx_claims.lock() else {
                                continue;
                            };
                            guard.retain(|c| now.saturating_duration_since(c.seen_at) <= CLAIM_TTL);
                            if let Some(existing) =
                                guard.iter_mut().find(|c| c.node_id == node && c.seq == seq)
                            {
                                existing.rms = existing.rms.max(rms);
                                existing.seen_at = now;
                                false
                            } else {
                                guard.push(PeerClaim {
                                    node_id: node.clone(),
                                    rms,
                                    seq,
                                    seen_at: now,
                                });
                                true
                            }
                        };
                        if is_new {
                            info!("wake arbitration peer claim: node={node} rms={rms} seq={seq}");
                        }
                        rx_notify.notify_waiters();
                    }
                    _ = retry_tick.tick() => {
                        if !rx_joined.load(Ordering::Relaxed)
                            && rx_sock.join_multicast_v4(mcast, Ipv4Addr::UNSPECIFIED).is_ok()
                        {
                            rx_joined.store(true, Ordering::Relaxed);
                            info!("wake arbitration joined multicast {mcast}:{port}");
                        }
                    }
                }
            }
        });

        info!(
            "wake arbitration active (node={node_id}, mcast={mcast}:{port}, window_ms={window_ms}, mcast_joined={})",
            mcast_joined.load(Ordering::Relaxed)
        );

        Self {
            socket: Some(socket),
            node_id,
            port,
            mcast,
            window: Duration::from_millis(window_ms),
            mcast_joined,
            seq: AtomicU64::new(0),
            claims,
            notify,
        }
    }

    pub(super) async fn arbitrate(&self, rms: u32) -> WakeDecision {
        let Some(ref socket) = self.socket else {
            return WakeDecision::Won;
        };

        if !self.mcast_joined.load(Ordering::Relaxed)
            && socket
                .join_multicast_v4(self.mcast, Ipv4Addr::UNSPECIFIED)
                .is_ok()
        {
            self.mcast_joined.store(true, Ordering::Relaxed);
            info!("wake arbitration joined multicast {}:{}", self.mcast, self.port);
        }

        let seq = self.seq.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        let payload = format_claim(&self.node_id, rms, seq);
        let mcast_addr = SocketAddrV4::new(self.mcast, self.port);
        let bcast_addr = SocketAddrV4::new(Ipv4Addr::BROADCAST, self.port);

        let t_wake = Instant::now();
        let earliest = t_wake.checked_sub(PRE_WAKE_LOOKBACK).unwrap_or(t_wake);
        let deadline = t_wake + self.window;

        let check_loss = || {
            let guard = self.claims.lock().ok()?;
            let (winner, winner_rms) = find_stronger_peer(&guard, &self.node_id, rms, earliest)?;
            Some(WakeDecision::Lost { winner, winner_rms })
        };

        // Send initial burst immediately and schedule follow-up bursts on the same window.
        let _ = socket.send_to(payload.as_bytes(), mcast_addr).await;
        let _ = socket.send_to(payload.as_bytes(), bcast_addr).await;

        let tx_sock = socket.clone();
        let tx_payload = payload.into_bytes();
        let burst_task = tokio::spawn(async move {
            for offset_ms in &BURST_OFFSETS_MS[1..] {
                tokio::time::sleep_until(t_wake + Duration::from_millis(*offset_ms)).await;
                let _ = tx_sock.send_to(&tx_payload, mcast_addr).await;
                let _ = tx_sock.send_to(&tx_payload, bcast_addr).await;
            }
        });

        let decision = loop {
            if let Some(loss) = check_loss() {
                break loss;
            }
            let now = Instant::now();
            if now >= deadline {
                break WakeDecision::Won;
            }
            let notified = self.notify.notified();
            let _ = tokio::time::timeout_at(deadline, notified).await;
        };

        if matches!(decision, WakeDecision::Won) {
            burst_task.abort();
        }
        decision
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
    fn claim_roundtrip_and_malformed_rejection() {
        let msg = format_claim("echo-dot-2", 12345, 7);
        assert_eq!(msg, "MAYPHUS_WAKE v=1 node=echo-dot-2 rms=12345 seq=7");
        assert_eq!(parse_claim(&msg), Some(("echo-dot-2".into(), 12345, 7)));
        assert_eq!(parse_claim("MAYPHUS_WAKE v=2 node=a rms=1 seq=1"), None);
        assert_eq!(parse_claim("MAYPHUS_WAKE v=1 node= rms=1 seq=1"), None);
        assert_eq!(parse_claim("MAYPHUS_WAKE v=1 node=a rms=abc seq=1"), None);
        assert_eq!(parse_claim("OTHER v=1 node=a rms=1 seq=1"), None);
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
            // Stale claim before earliest lookback
            PeerClaim {
                node_id: "echo-dot-9".into(),
                rms: 99999,
                seq: 1,
                seen_at: base + Duration::from_millis(50),
            },
            // Self claim (ignored)
            PeerClaim {
                node_id: "echo-dot-2".into(),
                rms: 99999,
                seq: 1,
                seen_at: earliest,
            },
            // Pre-wake weaker peer
            PeerClaim {
                node_id: "echo-dot-3".into(),
                rms: 100,
                seq: 1,
                seen_at: earliest + Duration::from_millis(10),
            },
            // Stronger peer
            PeerClaim {
                node_id: "echo-dot".into(),
                rms: 500,
                seq: 2,
                seen_at: earliest + Duration::from_millis(20),
            },
            // Even stronger peer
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
}
