use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const DEFAULT_GEMINI_LIVE_MODEL: &str = "models/gemini-live-1";
pub const DEFAULT_GEMINI_TTS_MODEL: &str = "gemini-3.8-flash-tts";
pub const DEFAULT_GEMINI_MEMORY_MODEL: &str = "gemini-3.8-flash";
pub const DEFAULT_GEMINI_VOICE: &str = "Charon";
pub const DEFAULT_DEEPINFRA_BASE_URL: &str = "https://api.deepinfra.com/v1/openai";
pub const DEFAULT_DEEPINFRA_MODEL: &str = "deepseek-ai/DeepSeek-V4.1-Flash-1214";
pub const DEFAULT_DASHSCOPE_BASE_URL: &str = "https://dashscope.aliyuncs.com";
pub const DEFAULT_PIPELINE_ASR_MODEL: &str = "qwen3-asr-flash";
pub const DEFAULT_PIPELINE_LLM_MODEL: &str = "qwen-flash";
pub const DEFAULT_PIPELINE_TTS_MODEL: &str = "qwen3-tts-flash";
pub const DEFAULT_PIPELINE_VOICE: &str = "Cherry";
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
    pub dashscope_api_key: String,
    pub dashscope_base_url: String,
    pub voice_provider: String,
    pub pipeline_asr_model: String,
    pub pipeline_llm_model: String,
    pub pipeline_tts_model: String,
    pub pipeline_voice: String,
    pub voice: String,
    pub playback_speed: f32,
    pub volume: u8,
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

        let auth_json = read_auth_json(&data_dir);

        let api_key = std::env::var("GEMINI_API_KEY")
            .or_else(|_| std::env::var("GOOGLE_API_KEY"))
            .or_else(|_| std::env::var("MAYPHUS_GEMINI_API_KEY"))
            .unwrap_or_else(|_| extract_auth_key(auth_json.as_ref(), &["/google/key", "/gemini/key"]));

        let deepinfra_api_key = std::env::var("DEEPINFRA_API_KEY")
            .or_else(|_| std::env::var("MAYPHUS_DEEPINFRA_API_KEY"))
            .unwrap_or_else(|_| extract_auth_key(auth_json.as_ref(), &["/deepinfra/key"]));

        let deepinfra_base_url = std::env::var("MAYPHUS_DEEPINFRA_BASE_URL")
            .unwrap_or_else(|_| DEFAULT_DEEPINFRA_BASE_URL.into())
            .trim()
            .trim_end_matches('/')
            .to_string();

        let deepinfra_model = std::env::var("MAYPHUS_DEEPINFRA_MODEL")
            .unwrap_or_else(|_| DEFAULT_DEEPINFRA_MODEL.into())
            .trim()
            .to_string();

        let dashscope_api_key = std::env::var("DASHSCOPE_API_KEY")
            .or_else(|_| std::env::var("MAYPHUS_DASHSCOPE_API_KEY"))
            .unwrap_or_else(|_| extract_auth_key(auth_json.as_ref(), &["/dashscope/key"]));

        let dashscope_base_url = std::env::var("MAYPHUS_DASHSCOPE_BASE_URL")
            .unwrap_or_else(|_| DEFAULT_DASHSCOPE_BASE_URL.into())
            .trim()
            .trim_end_matches('/')
            .to_string();

        let voice_provider = std::env::var("MAYPHUS_VOICE_PROVIDER")
            .unwrap_or_else(|_| "gemini".into())
            .trim()
            .to_ascii_lowercase();

        let pipeline_asr_model = std::env::var("MAYPHUS_PIPELINE_ASR_MODEL")
            .unwrap_or_else(|_| DEFAULT_PIPELINE_ASR_MODEL.into())
            .trim()
            .to_string();

        let pipeline_llm_model = std::env::var("MAYPHUS_PIPELINE_LLM_MODEL")
            .unwrap_or_else(|_| DEFAULT_PIPELINE_LLM_MODEL.into())
            .trim()
            .to_string();

        let pipeline_tts_model = std::env::var("MAYPHUS_PIPELINE_TTS_MODEL")
            .unwrap_or_else(|_| DEFAULT_PIPELINE_TTS_MODEL.into())
            .trim()
            .to_string();

        let pipeline_voice = std::env::var("MAYPHUS_PIPELINE_VOICE")
            .unwrap_or_else(|_| DEFAULT_PIPELINE_VOICE.into())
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

        let admin_token = std::env::var("MAYPHUS_ADMIN_TOKEN")
            .unwrap_or_default()
            .trim()
            .to_string();

        let voice = std::env::var("MAYPHUS_GEMINI_LIVE_VOICE")
            .or_else(|_| std::env::var("MAYPHUS_VOICE"))
            .unwrap_or_else(|_| DEFAULT_GEMINI_VOICE.into());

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
            dashscope_api_key,
            dashscope_base_url,
            voice_provider,
            pipeline_asr_model,
            pipeline_llm_model,
            pipeline_tts_model,
            pipeline_voice,
            voice,
            playback_speed,
            volume,
            admin_token,
            allow_eval_shell,
            self_evolve,
        }
    }

    pub fn use_pipeline_voice(&self) -> bool {
        if self.voice_provider == "pipeline" || self.voice_provider == "dashscope" {
            return true;
        }
        self.gemini_api_key.trim().is_empty() && !self.dashscope_api_key.trim().is_empty()
    }

    #[cfg(feature = "server")]
    pub fn text_llm_config(&self) -> crate::gemini::TextLlmConfig<'_> {
        crate::gemini::TextLlmConfig {
            deepinfra_api_key: &self.deepinfra_api_key,
            deepinfra_base_url: &self.deepinfra_base_url,
            deepinfra_model: &self.deepinfra_model,
            gemini_api_key: &self.gemini_api_key,
            gemini_model: &self.gemini_memory_model,
        }
    }
}

pub fn set_mode_600(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    let _ = path;
}

pub fn merge_env_lines(existing: &str, updates: &[(&str, String)]) -> String {
    let mut lines: Vec<String> = existing.lines().map(String::from).collect();
    for (key, val) in updates {
        let prefix = format!("{key}=");
        let new_line = format!("{key}={val}");
        if let Some(pos) = lines.iter().position(|l| l.starts_with(&prefix)) {
            lines[pos] = new_line;
        } else {
            lines.push(new_line);
        }
    }
    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

fn default_hostname() -> String {
    std::fs::read_to_string("/etc/hostname")
        .map(|s| s.trim().to_string())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "mayphus-node".into())
}

pub fn tz_offset_secs() -> i64 {
    std::env::var("MAYPHUS_TZ_OFFSET_SECS")
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(28_800)
}

/// Returns `(year, month, day, hour, minute, dow_sun0)` for `unix_secs + tz_offset_secs`
/// using Howard Hinnant's civil-from-days algorithm.
pub fn civil_date_time(unix_secs: i64, tz_offset_secs: i64) -> (i64, u64, u64, i64, i64, usize) {
    let local = unix_secs + tz_offset_secs;
    let days = local.div_euclid(86_400);
    let secs_of_day = local.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    // 1970-01-01 was Thursday (index 4 with Sun=0)
    let dow_sun0 = (days + 4).rem_euclid(7) as usize;

    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if month <= 2 { 1 } else { 0 };
    (year, month, day, hour, minute, dow_sun0)
}

fn read_auth_json(data_dir: &std::path::Path) -> Option<serde_json::Value> {
    let raw = std::fs::read_to_string(data_dir.join("auth.json")).ok()?;
    serde_json::from_str::<serde_json::Value>(&raw).ok()
}

fn extract_auth_key(val: Option<&serde_json::Value>, pointers: &[&str]) -> String {
    let Some(val) = val else {
        return String::new();
    };
    for ptr in pointers {
        if let Some(s) = val.pointer(ptr).and_then(|v| v.as_str()) {
            return s.trim().to_string();
        }
    }
    String::new()
}
