use crate::config::NodeConfig;
use crate::gemini::synthesize_gemini_tts_wav;
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::Mutex;

static ACTIVE_AUDIO_PID: Mutex<Option<u32>> = Mutex::const_new(None);
static ACTIVE_MEDIA_PID: Mutex<Option<u32>> = Mutex::const_new(None);
static TTS_SEQ: AtomicU64 = AtomicU64::new(1);

pub async fn play_tts_locally(
    config: &NodeConfig,
    text: &str,
    voice: Option<&str>,
) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;
    play_tts_locally_with_client(&client, config, text, voice).await
}

pub async fn play_tts_locally_with_client(
    client: &reqwest::Client,
    config: &NodeConfig,
    text: &str,
    voice: Option<&str>,
) -> Result<(), String> {
    let wav = if !config.gemini_api_key.trim().is_empty() {
        let v = voice.unwrap_or(&config.voice);
        synthesize_gemini_tts_wav(
            client,
            &config.gemini_api_key,
            &config.gemini_tts_model,
            v,
            text,
        )
        .await?
    } else if let Some(peer) = config.peers.first() {
        let base = peer.trim().trim_end_matches('/');
        let res = client
            .post(format!("{base}/api/voice/tts"))
            .json(&json!({ "text": text }))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !res.status().is_success() {
            return Err(format!("peer TTS HTTP {}", res.status()));
        }
        res.bytes().await.map_err(|e| e.to_string())?.to_vec()
    } else {
        return Err("no GEMINI_API_KEY or peer TTS available".into());
    };

    let seq = TTS_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = std::env::temp_dir().join(format!("mayphus-tts-{}-{seq}.wav", std::process::id()));
    tokio::fs::write(&tmp, &wav)
        .await
        .map_err(|e| e.to_string())?;

    let mut child = if cfg!(target_os = "macos") {
        tokio::process::Command::new("afplay").arg(&tmp).spawn()
    } else {
        tokio::process::Command::new("aplay")
            .args(["-q", &tmp.to_string_lossy()])
            .spawn()
    }
    .map_err(|e| e.to_string())?;

    *ACTIVE_AUDIO_PID.lock().await = child.id();
    let _ = child.wait().await;
    *ACTIVE_AUDIO_PID.lock().await = None;
    let _ = tokio::fs::remove_file(&tmp).await;
    Ok(())
}

pub async fn stop_local_audio() {
    if let Some(pid) = ACTIVE_AUDIO_PID.lock().await.take() {
        let _ = tokio::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status()
            .await;
    }
}

pub async fn play_media_url(url: &str) -> Result<(), String> {
    stop_local_media().await;
    let child = tokio::process::Command::new("mpv")
        .args(["--fs", "--no-terminal", url])
        .spawn()
        .map_err(|e| e.to_string())?;
    *ACTIVE_MEDIA_PID.lock().await = child.id();
    Ok(())
}

pub async fn stop_local_media() {
    if let Some(pid) = ACTIVE_MEDIA_PID.lock().await.take() {
        let _ = tokio::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status()
            .await;
    }
}
