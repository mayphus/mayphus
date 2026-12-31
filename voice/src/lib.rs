mod duck;
mod events;
pub mod gemini_live;
pub mod qwen_realtime;
mod session;
#[cfg(feature = "sip")]
pub mod sip;
mod stream;
mod tools;
pub mod tts;
mod turn;

pub use duck::{
    should_suppress_media_duck_restore_delegate_result, should_suppress_media_duck_restore_tool,
};
pub use gemini_live::{
    build_gemini_live_setup, normalize_gemini_model, synthesize_gemini_tts_wav,
    DEFAULT_GEMINI_LIVE_WS,
};
pub use qwen_realtime::{
    build_qwen_realtime_url, build_qwen_session_update, encode_qwen_audio_commit_frame,
    encode_qwen_image_frame, encode_qwen_pcm_frame, encode_qwen_tool_output_frames,
};
pub use stream::{encode_realtime_image_frame, handle_voice_ws};
pub use tools::voice_mode_directive;

pub(crate) use stream::{GeminiWs, PendingCameraMap, SessionLoopExit};

use mayphus::node::AppState;

pub fn routes() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/voice/stream", axum::routing::get(handle_voice_ws))
        .route("/api/voice/tts", axum::routing::post(tts::handle_tts))
}

#[cfg(test)]
use duck::should_restore_ducked_media_from_status;
#[cfg(test)]
use session::{is_control_only_turn, is_noise_turn};
#[cfg(test)]
use serde_json::{json, Value};
#[cfg(test)]
use std::collections::VecDeque;
#[cfg(test)]
use std::sync::Arc;
#[cfg(test)]
use stream::{
    encode_audio_end_for_provider, encode_image_for_provider, encode_pcm_for_provider,
    encode_realtime_audio_end_frame, push_bounded_pcm, VoiceProvider,
};
#[cfg(test)]
use tools::build_live_tools;

#[cfg(test)]
mod tests;
