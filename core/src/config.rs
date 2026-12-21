use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const DEFAULT_GEMINI_LIVE_MODEL: &str = "models/gemini-live-1";
pub const DEFAULT_GEMINI_TTS_MODEL: &str = "gemini-3.8-flash-tts";
pub const DEFAULT_GEMINI_MEMORY_MODEL: &str = "gemini-3.8-flash";
pub const DEFAULT_GEMINI_VOICE: &str = "Charon";
pub const DEFAULT_DEEPINFRA_BASE_URL: &str = "https://api.deepinfra.com/v1/openai";
pub const DEFAULT_DEEPINFRA_MODEL: &str = "deepseek-ai/DeepSeek-V4.1-Flash-1214";
pub const DEFAULT_PLAYBACK_SPEED: f32 = 0.80;
pub const DEFAULT_VOLUME: u8 = 70;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeConfig {
    pub node_id: String,
    pub listen_addr: String,
    pub data_dir: PathBuf,
    pub features: Vec<String>,
    pub peers: Vec<String>,
    pub gemini_api_key: String,
    pub gemini_live_model: String,
    pub gemini_tts_model: String,
    pub gemini_memory_model: String,
    pub deepinfra_api_key: String,
    pub deepinfra_base_url: String,
    pub deepinfra_model: String,
    pub voice: String,
    pub playback_speed: f32,
    pub volume: u8,
    pub ha_url: String,
    pub ha_token: String,
    pub tv_url: String,
    pub admin_token: String,
    pub allow_eval_shell: bool,
    pub self_evolve: bool,
}

impl NodeConfig {
    pub fn from_env() -> Self {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
        let default_dir = PathBuf::from(&home).join(".mayphus");
        let data_dir = std::env::var("MAYPHUS_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or(default_dir);

        let api_key = std::env::var("GEMINI_API_KEY")
            .or_else(|_| std::env::var("GOOGLE_API_KEY"))
            .or_else(|_| std::env::var("MAYPHUS_GEMINI_API_KEY"))
            .unwrap_or_else(|_| read_auth_json_key(&data_dir));

        let deepinfra_api_key = std::env::var("DEEPINFRA_API_KEY")
            .or_else(|_| std::env::var("MAYPHUS_DEEPINFRA_API_KEY"))
            .unwrap_or_else(|_| read_auth_json_deepinfra_key(&data_dir));

        let deepinfra_base_url = std::env::var("MAYPHUS_DEEPINFRA_BASE_URL")
            .unwrap_or_else(|_| DEFAULT_DEEPINFRA_BASE_URL.into())
            .trim()
            .trim_end_matches('/')
            .to_string();

        let deepinfra_model = std::env::var("MAYPHUS_DEEPINFRA_MODEL")
            .unwrap_or_else(|_| DEFAULT_DEEPINFRA_MODEL.into())
            .trim()
            .to_string();

        let node_id = std::env::var("MAYPHUS_NODE_ID")
            .unwrap_or_else(|_| default_hostname());

        let listen_addr = std::env::var("MAYPHUS_LISTEN")
            .unwrap_or_else(|_| "0.0.0.0:9123".into());

        let features = std::env::var("MAYPHUS_FEATURES")
            .unwrap_or_else(|_| "voice,rules,memory,mesh".into())
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        let peers = std::env::var("MAYPHUS_PEERS")
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        let playback_speed = std::env::var("MAYPHUS_VOICE_PLAYBACK_SPEED")
            .ok()
            .and_then(|v| v.parse::<f32>().ok())
            .map(|v| v.clamp(0.5, 2.0))
            .unwrap_or(DEFAULT_PLAYBACK_SPEED);

        let volume = std::env::var("MAYPHUS_VOICE_VOLUME")
            .ok()
            .and_then(|v| v.parse::<u8>().ok())
            .map(|v| v.min(100))
            .unwrap_or(DEFAULT_VOLUME);

        let ha_url = std::env::var("MAYPHUS_HA_URL")
            .or_else(|_| std::env::var("HA_URL"))
            .unwrap_or_default()
            .trim()
            .trim_end_matches('/')
            .to_string();

        let ha_token = std::env::var("MAYPHUS_HA_TOKEN")
            .or_else(|_| std::env::var("HA_TOKEN"))
            .unwrap_or_default()
            .trim()
            .to_string();

        let tv_url = std::env::var("MAYPHUS_TV_URL")
            .unwrap_or_default()
            .trim()
            .trim_end_matches('/')
            .to_string();

        let admin_token = std::env::var("MAYPHUS_ADMIN_TOKEN")
            .unwrap_or_default()
            .trim()
            .to_string();

        let allow_eval_shell = matches!(
            std::env::var("MAYPHUS_ALLOW_EVAL_SHELL")
                .unwrap_or_default()
                .trim()
                .to_lowercase()
                .as_str(),
            "1" | "true" | "yes"
        );

        let self_evolve = !matches!(
            std::env::var("MAYPHUS_SELF_EVOLVE")
                .unwrap_or_default()
                .trim()
                .to_lowercase()
                .as_str(),
            "0" | "false" | "no"
        );

        Self {
            node_id,
            listen_addr,
            data_dir,
            features,
            peers,
            gemini_api_key: api_key,
            gemini_live_model: std::env::var("MAYPHUS_GEMINI_LIVE_MODEL")
                .unwrap_or_else(|_| DEFAULT_GEMINI_LIVE_MODEL.into()),
            gemini_tts_model: std::env::var("MAYPHUS_GEMINI_TTS_MODEL")
                .unwrap_or_else(|_| DEFAULT_GEMINI_TTS_MODEL.into()),
            gemini_memory_model: std::env::var("MAYPHUS_GEMINI_MEMORY_MODEL")
                .unwrap_or_else(|_| DEFAULT_GEMINI_MEMORY_MODEL.into()),
            deepinfra_api_key,
            deepinfra_base_url,
            deepinfra_model,
            voice: std::env::var("MAYPHUS_GEMINI_LIVE_VOICE")
                .unwrap_or_else(|_| DEFAULT_GEMINI_VOICE.into()),
            playback_speed,
            volume,
            ha_url,
            ha_token,
            tv_url,
            admin_token,
            allow_eval_shell,
            self_evolve,
        }
    }
}

fn default_hostname() -> String {
    std::fs::read_to_string("/etc/hostname")
        .map(|s| s.trim().to_string())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "mayphus-node".into())
}

fn read_auth_json_key(data_dir: &std::path::Path) -> String {
    let Ok(raw) = std::fs::read_to_string(data_dir.join("auth.json")) else {
        return String::new();
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return String::new();
    };
    val.pointer("/google/key")
        .or_else(|| val.pointer("/gemini/key"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn read_auth_json_deepinfra_key(data_dir: &std::path::Path) -> String {
    let Ok(raw) = std::fs::read_to_string(data_dir.join("auth.json")) else {
        return String::new();
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return String::new();
    };
    val.pointer("/deepinfra/key")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}
