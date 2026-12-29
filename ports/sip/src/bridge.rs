//! Full-duplex RTP <-> `/voice/stream` audio bridge for active SIP desk phone calls.

use crate::codec::{
    build_rtp_packet, decode_g711, downsample_pcm16_le_to_8k, encode_g711, parse_rtp_payload,
    upsample_8k_to_16k_pcm16_le, G711Codec,
};
use futures_util::{SinkExt, StreamExt};
use mayphus::node::AppState;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, oneshot};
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

pub(crate) enum BridgeEvent {
    AiHungUp(String),
    RingTimeout(String),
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

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_rtp_voice_bridge(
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
