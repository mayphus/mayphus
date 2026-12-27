use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const DEFAULT_VOICE_PROVIDER: &str = "gemini";
pub const DEFAULT_GEMINI_LIVE_MODEL: &str = "models/gemini-live-1";
pub const DEFAULT_GEMINI_TTS_MODEL: &str = "gemini-3.8-flash-tts";
pub const DEFAULT_GEMINI_MEMORY_MODEL: &str = "gemini-3.6-flash";
pub const DEFAULT_GEMINI_HARD_MODEL: &str = "gemini-4-helium";
pub const DEFAULT_GEMINI_VOICE: &str = "Charon";
pub const DEFAULT_QWEN_REALTIME_MODEL: &str = "qwen3.8-omni-flash-realtime";
pub const DEFAULT_QWEN_REALTIME_URL: &str = "wss://dashscope.aliyuncs.com/api-ws/v1/realtime";
pub const DEFAULT_QWEN_VOICE: &str = "Tina";
pub const DEFAULT_DASHSCOPE_LLM_BASE_URL: &str = "https://dashscope.aliyuncs.com/compatible-mode/v1";
pub const DEFAULT_DASHSCOPE_LLM_MODEL: &str = "qwen-flash";
pub const DEFAULT_LLM_BASE_URL: &str = "https://api.deepinfra.com/v1/openai";
pub const DEFAULT_LLM_MODEL: &str = "deepseek-ai/DeepSeek-V4.1-Flash-1214";
pub const DEFAULT_DISPLAY_MODE: &str = "smart";
pub const DEFAULT_VOLUME: u8 = 70;

pub fn env_opt(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn parse_env_bool(raw: &str, default: bool) -> bool {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        _ => default,
    }
}

pub fn env_bool(key: &str, default: bool) -> bool {
    match std::env::var(key) {
        Ok(raw) => parse_env_bool(&raw, default),
        Err(_) => default,
    }
}

fn default_true() -> bool {
    true
}

fn default_display_mode() -> String {
    DEFAULT_DISPLAY_MODE.to_string()
}

fn default_gemini_hard_model() -> String {
    DEFAULT_GEMINI_HARD_MODEL.to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeConfig {
    pub node_id: String,
    pub listen_addr: String,
    pub data_dir: PathBuf,
    pub features: Vec<String>,
    pub peers: Vec<String>,
    pub voice_provider: String,
    pub gemini_api_key: String,
    pub gemini_live_model: String,
    pub gemini_tts_model: String,
    pub gemini_memory_model: String,
    #[serde(default = "default_gemini_hard_model")]
    pub gemini_hard_model: String,
    pub dashscope_api_key: String,
    pub qwen_realtime_model: String,
    pub qwen_realtime_url: String,
    pub llm_api_key: String,
    pub llm_base_url: String,
    pub llm_model: String,
    pub voice: String,
    pub volume: u8,
    pub admin_token: String,
    #[serde(default)]
    pub display_peer: Option<String>,
    #[serde(default)]
    pub automation_leader: bool,
    #[serde(default = "default_true")]
    pub standby_display: bool,
    #[serde(default)]
    pub weather_city: Option<String>,
    #[serde(default = "default_display_mode")]
    pub display_mode: String,
    #[serde(default)]
    pub voice_dev_tools: bool,
    #[serde(default = "default_true")]
    pub duck_media: bool,
}

impl NodeConfig {
    pub fn uses_qwen_voice(&self) -> bool {
        matches!(
            self.voice_provider.trim().to_ascii_lowercase().as_str(),
            "qwen" | "dashscope"
        )
    }

    pub fn from_env() -> Self {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
        let default_dir = PathBuf::from(&home).join(".mayphus");
        let data_dir = std::env::var("MAYPHUS_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or(default_dir);

        let auth_json = read_auth_json(&data_dir);

        let voice_provider = std::env::var("MAYPHUS_VOICE_PROVIDER")
            .unwrap_or_else(|_| DEFAULT_VOICE_PROVIDER.into())
            .trim()
            .to_ascii_lowercase();
        let is_qwen = matches!(voice_provider.as_str(), "qwen" | "dashscope");

        let api_key = std::env::var("GEMINI_API_KEY")
            .unwrap_or_else(|_| extract_auth_key(auth_json.as_ref(), &["/google/key", "/gemini/key"]));

        let dashscope_api_key = std::env::var("DASHSCOPE_API_KEY")
            .unwrap_or_else(|_| extract_auth_key(auth_json.as_ref(), &["/dashscope/key", "/qwen/key"]));

        let qwen_realtime_model = std::env::var("MAYPHUS_QWEN_REALTIME_MODEL")
            .unwrap_or_else(|_| DEFAULT_QWEN_REALTIME_MODEL.into())
            .trim()
            .to_string();

        let qwen_realtime_url = std::env::var("MAYPHUS_QWEN_REALTIME_URL")
            .unwrap_or_else(|_| DEFAULT_QWEN_REALTIME_URL.into())
            .trim()
            .to_string();

        let mut llm_api_key = std::env::var("MAYPHUS_LLM_API_KEY")
            .unwrap_or_else(|_| extract_auth_key(auth_json.as_ref(), &["/llm/key", "/deepinfra/key"]));

        let env_llm_base = std::env::var("MAYPHUS_LLM_BASE_URL")
            .ok()
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty());

        let env_llm_model = std::env::var("MAYPHUS_LLM_MODEL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let mut llm_base_url = env_llm_base
            .clone()
            .unwrap_or_else(|| DEFAULT_LLM_BASE_URL.into());

        let mut llm_model = env_llm_model
            .clone()
            .unwrap_or_else(|| DEFAULT_LLM_MODEL.into());

        if is_qwen && llm_api_key.trim().is_empty() && !dashscope_api_key.trim().is_empty() {
            let allow_dashscope_llm = env_llm_base.is_none() || llm_base_url.contains("dashscope");
            if allow_dashscope_llm {
                llm_api_key = dashscope_api_key.clone();
                if env_llm_base.is_none() {
                    llm_base_url = DEFAULT_DASHSCOPE_LLM_BASE_URL.into();
                }
                if env_llm_model.is_none() {
                    llm_model = DEFAULT_DASHSCOPE_LLM_MODEL.into();
                }
            }
        }

        let node_id = std::env::var("MAYPHUS_NODE_ID")
            .unwrap_or_else(|_| default_hostname());

        let listen_addr = std::env::var("MAYPHUS_LISTEN")
            .unwrap_or_else(|_| "0.0.0.0:9123".into());

        let features = std::env::var("MAYPHUS_FEATURES")
            .unwrap_or_else(|_| "voice,memory,mesh".into())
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

        let volume = std::env::var("MAYPHUS_VOICE_VOLUME")
            .ok()
            .and_then(|v| v.parse::<u8>().ok())
            .map(|v| v.min(100))
            .unwrap_or(DEFAULT_VOLUME);

        let admin_token = std::env::var("MAYPHUS_ADMIN_TOKEN")
            .unwrap_or_default()
            .trim()
            .to_string();

        let voice = if is_qwen {
            std::env::var("MAYPHUS_QWEN_VOICE")
                .or_else(|_| std::env::var("MAYPHUS_VOICE"))
                .unwrap_or_else(|_| DEFAULT_QWEN_VOICE.into())
        } else {
            std::env::var("MAYPHUS_GEMINI_LIVE_VOICE")
                .or_else(|_| std::env::var("MAYPHUS_VOICE"))
                .unwrap_or_else(|_| DEFAULT_GEMINI_VOICE.into())
        };

        Self {
            node_id,
            listen_addr,
            data_dir,
            features,
            peers,
            voice_provider,
            gemini_api_key: api_key,
            gemini_live_model: std::env::var("MAYPHUS_GEMINI_LIVE_MODEL")
                .unwrap_or_else(|_| DEFAULT_GEMINI_LIVE_MODEL.into()),
            gemini_tts_model: std::env::var("MAYPHUS_GEMINI_TTS_MODEL")
                .unwrap_or_else(|_| DEFAULT_GEMINI_TTS_MODEL.into()),
            gemini_memory_model: std::env::var("MAYPHUS_GEMINI_MEMORY_MODEL")
                .unwrap_or_else(|_| DEFAULT_GEMINI_MEMORY_MODEL.into()),
            gemini_hard_model: std::env::var("MAYPHUS_GEMINI_HARD_MODEL")
                .unwrap_or_else(|_| DEFAULT_GEMINI_HARD_MODEL.into()),
            dashscope_api_key,
            qwen_realtime_model,
            qwen_realtime_url,
            llm_api_key,
            llm_base_url,
            llm_model,
            voice,
            volume,
            admin_token,
            display_peer: env_opt("MAYPHUS_DISPLAY_PEER"),
            automation_leader: env_bool("MAYPHUS_AUTOMATION_LEADER", false),
            standby_display: env_bool("MAYPHUS_STANDBY_DISPLAY", true),
            weather_city: env_opt("MAYPHUS_WEATHER_CITY"),
            display_mode: env_opt("MAYPHUS_DISPLAY_MODE")
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_else(default_display_mode),
            voice_dev_tools: env_bool("MAYPHUS_VOICE_DEV_TOOLS", false),
            duck_media: env_bool("MAYPHUS_DUCK_MEDIA", true),
        }
    }

    #[cfg(feature = "server")]
    pub fn text_llm_config(&self) -> crate::llm::TextLlmConfig<'_> {
        crate::llm::TextLlmConfig {
            llm_api_key: &self.llm_api_key,
            llm_base_url: &self.llm_base_url,
            llm_model: &self.llm_model,
            gemini_api_key: &self.gemini_api_key,
            gemini_model: &self.gemini_memory_model,
            gemini_hard_model: &self.gemini_hard_model,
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
