use crate::{
    is_video_playing, play_media_url_full, snapshot_active_media_progress, stop_mpv_process_only,
    ACTIVE_MEDIA_COLLECTION, ACTIVE_MEDIA_PATH, ACTIVE_MEDIA_POS, ACTIVE_MEDIA_TITLE,
};
use serde_json::{json, Value};
use tokio::sync::Mutex;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct YieldedMedia {
    pub(crate) url: String,
    pub(crate) title: Option<String>,
    pub(crate) collection_key: Option<String>,
    pub(crate) start_sec: f64,
    pub(crate) card_generation: u64,
}

pub(crate) static YIELDED_MEDIA: Mutex<Option<YieldedMedia>> = Mutex::const_new(None);

pub async fn has_yielded_media() -> bool {
    YIELDED_MEDIA.lock().await.is_some()
}

pub async fn clear_yielded_media() {
    *YIELDED_MEDIA.lock().await = None;
}

pub async fn yield_media_for_card(card_generation: u64) -> bool {
    if is_video_playing().await {
        snapshot_active_media_progress(false).await;
        let url = ACTIVE_MEDIA_PATH.lock().await.clone();
        let title = ACTIVE_MEDIA_TITLE.lock().await.clone();
        let collection_key = ACTIVE_MEDIA_COLLECTION.lock().await.clone();
        let start_sec = ACTIVE_MEDIA_POS.lock().await.0;
        stop_mpv_process_only().await;
        if let Some(url) = url {
            *YIELDED_MEDIA.lock().await = Some(YieldedMedia {
                url,
                title,
                collection_key,
                start_sec,
                card_generation,
            });
            tracing::info!("stage: yielded video for card gen={card_generation} at {start_sec:.1}s");
            return true;
        }
        return false;
    }
    let mut yielded = YIELDED_MEDIA.lock().await;
    if let Some(ref mut y) = *yielded {
        y.card_generation = card_generation;
        return true;
    }
    false
}

pub async fn restore_yielded_media(expected_generation: Option<u64>) -> Result<Option<Value>, String> {
    let taken = {
        let mut yielded = YIELDED_MEDIA.lock().await;
        match yielded.as_ref() {
            Some(y) if expected_generation.is_none_or(|g| y.card_generation == g) => yielded.take(),
            _ => None,
        }
    };
    let Some(y) = taken else {
        return Ok(None);
    };
    play_media_url_full(&y.url, y.title.as_deref(), y.collection_key.clone(), y.start_sec).await?;
    let title = y.title.unwrap_or_else(|| y.url.clone());
    tracing::info!("stage: restored yielded video '{title}' at {:.1}s", y.start_sec);
    Ok(Some(json!({
        "ok": true,
        "resumed": true,
        "playing": y.url,
        "title": title,
        "resumedFromSec": y.start_sec,
    })))
}
