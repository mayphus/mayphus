use mayphus::config::NodeConfig;
use mayphus_voice::tts::cached_tts_wav;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use tokio::sync::Mutex;

static ACTIVE_AUDIO_PID: Mutex<Option<u32>> = Mutex::const_new(None);
static TTS_SEQ: AtomicU64 = AtomicU64::new(1);

pub async fn play_tts_locally_with_client(
    client: &reqwest::Client,
    config: &NodeConfig,
    text: &str,
    voice: Option<&str>,
) -> Result<(), String> {
    stop_local_audio().await;
    let (wav, _cache_hit) = cached_tts_wav(client, config, text, voice).await?;

    let seq = TTS_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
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

    let child_id = child.id();
    *ACTIVE_AUDIO_PID.lock().await = child_id;
    let _ = child.wait().await;
    let mut guard = ACTIVE_AUDIO_PID.lock().await;
    if *guard == child_id {
        *guard = None;
    }
    drop(guard);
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
