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

    let tmp_path = tmp.to_string_lossy().to_string();
    let audio_bin = std::env::var("MAYPHUS_AUDIO_BIN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let spawn_res = if let Some(bin) = audio_bin {
        tokio::process::Command::new(bin)
            .args(["wav", &tmp_path])
            .spawn()
    } else if cfg!(target_os = "macos") {
        tokio::process::Command::new("afplay").arg(&tmp_path).spawn()
    } else {
        tokio::process::Command::new("aplay")
            .args(["-q", &tmp_path])
            .spawn()
    };
    let mut child = match spawn_res {
        Ok(c) => c,
        Err(e) => {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(e.to_string());
        }
    };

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
