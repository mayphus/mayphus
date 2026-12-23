use crate::config::NodeConfig;
use crate::gemini::synthesize_gemini_tts_wav;
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::time::Duration;
use tokio::sync::Mutex;

static ACTIVE_AUDIO_PID: Mutex<Option<u32>> = Mutex::const_new(None);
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

const TTS_CACHE_MAX_TEXT_LEN: usize = 200;
const TTS_CACHE_MAX_FILES: usize = 64;

fn tts_cache_dir(data_dir: &std::path::Path) -> PathBuf {
    data_dir.join("tts-cache")
}

fn tts_cache_key(model: &str, voice: &str, text: &str) -> String {
    crate::profile::fnv1a_hex(&format!("{}:{}:{}", model.trim(), voice.trim(), text.trim()))
}

async fn write_tts_cache_entry(dir: &std::path::Path, key: &str, wav: &[u8]) {
    if wav.len() <= 44 {
        return;
    }
    if tokio::fs::create_dir_all(dir).await.is_err() {
        return;
    }
    let tmp = dir.join(format!("{key}.tmp"));
    let dst = dir.join(format!("{key}.wav"));
    if tokio::fs::write(&tmp, wav).await.is_ok() {
        let _ = tokio::fs::rename(&tmp, &dst).await;
    }
    prune_tts_cache(dir, TTS_CACHE_MAX_FILES).await;
}

async fn prune_tts_cache(dir: &std::path::Path, max_files: usize) {
    let Ok(mut rd) = tokio::fs::read_dir(dir).await else {
        return;
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    while let Ok(Some(entry)) = rd.next_entry().await {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("wav") {
            continue;
        }
        let mtime = entry
            .metadata()
            .await
            .and_then(|m| m.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        files.push((mtime, path));
    }
    if files.len() <= max_files {
        return;
    }
    files.sort_by_key(|(t, _)| *t);
    let drop_n = files.len() - max_files;
    for (_, path) in files.into_iter().take(drop_n) {
        let _ = tokio::fs::remove_file(path).await;
    }
}

pub async fn cached_tts_wav(
    client: &reqwest::Client,
    config: &NodeConfig,
    text: &str,
    voice: Option<&str>,
) -> Result<(Vec<u8>, bool), String> {
    let trimmed = text.trim();
    let eff_voice = voice.unwrap_or(&config.voice);
    let cacheable = !trimmed.is_empty() && trimmed.len() <= TTS_CACHE_MAX_TEXT_LEN;
    let dir = tts_cache_dir(&config.data_dir);
    let key = tts_cache_key(&config.gemini_tts_model, eff_voice, trimmed);

    if cacheable {
        let path = dir.join(format!("{key}.wav"));
        if let Ok(bytes) = tokio::fs::read(&path).await {
            if bytes.len() > 44 {
                return Ok((bytes, true));
            }
        }
    }

    let wav = if !config.gemini_api_key.trim().is_empty() {
        synthesize_gemini_tts_wav(
            client,
            &config.gemini_api_key,
            &config.gemini_tts_model,
            eff_voice,
            text,
        )
        .await?
    } else if let Some(peer) = config.peers.first() {
        let base = peer.trim().trim_end_matches('/');
        let mut req = client
            .post(format!("{base}/api/voice/tts"))
            .json(&json!({ "text": text, "voice": eff_voice }));
        let tok = config.admin_token.trim();
        if !tok.is_empty() {
            req = req.bearer_auth(tok);
        }
        let res = req.send().await.map_err(|e| e.to_string())?;
        if !res.status().is_success() {
            return Err(format!("peer TTS HTTP {}", res.status()));
        }
        res.bytes().await.map_err(|e| e.to_string())?.to_vec()
    } else {
        return Err("no GEMINI_API_KEY or peer TTS available".into());
    };

    if cacheable {
        write_tts_cache_entry(&dir, &key, &wav).await;
    }
    Ok((wav, false))
}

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


#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn tts_cache_key_hit_and_prune() {
        let k1 = tts_cache_key("gemini-3.8-flash-tts", "Charon", "Hello");
        let k2 = tts_cache_key("gemini-3.8-flash-tts", "Charon", "  Hello  ");
        let k3 = tts_cache_key("gemini-3.8-flash-tts", "Puck", "Hello");
        assert_eq!(k1, k2);
        assert_ne!(k1, k3);

        let dir = std::env::temp_dir().join(format!("mayphus-tts-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cache_dir = tts_cache_dir(&dir);
        let fake_wav = vec![0u8; 64];
        write_tts_cache_entry(&cache_dir, &k1, &fake_wav).await;

        let mut cfg = NodeConfig::from_env();
        cfg.data_dir = dir.clone();
        cfg.gemini_tts_model = "gemini-3.8-flash-tts".into();
        cfg.voice = "Charon".into();
        cfg.gemini_api_key.clear();
        cfg.peers.clear();

        let (bytes, hit) = cached_tts_wav(&reqwest::Client::new(), &cfg, "Hello", None)
            .await
            .expect("disk cache hit without api key");
        assert!(hit);
        assert_eq!(bytes.len(), 64);

        for i in 0..70u32 {
            let p = cache_dir.join(format!("item-{i:03}.wav"));
            let _ = tokio::fs::write(&p, &fake_wav).await;
        }
        prune_tts_cache(&cache_dir, TTS_CACHE_MAX_FILES).await;
        let remaining = std::fs::read_dir(&cache_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("wav"))
            .count();
        assert_eq!(remaining, TTS_CACHE_MAX_FILES);

        let _ = std::fs::remove_dir_all(&dir);
    }

}
