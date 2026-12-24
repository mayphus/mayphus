use anyhow::Result;
use esp_idf_svc::nvs::{EspDefaultNvsPartition, EspNvs, NvsDefault};
use mayphus_core::config::{
    DEFAULT_DASHSCOPE_BASE_URL, DEFAULT_PIPELINE_ASR_MODEL, DEFAULT_PIPELINE_LLM_MODEL,
    DEFAULT_PIPELINE_TTS_MODEL, DEFAULT_PIPELINE_VOICE,
};
use mayphus_core::pipeline::PipelineConfig;

#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    pub ssid: String,
    pub pass: String,
    pub api_key: String,
    pub base_url: String,
    pub asr_model: String,
    pub llm_model: String,
    pub tts_model: String,
    pub voice: String,
    pub city: String,
    pub peer_url: String,
    pub peer_token: String,
    pub enable_search: bool,
    pub memories: Vec<String>,
}

impl RuntimeConfig {
    pub fn pipeline_config(&self) -> PipelineConfig {
        PipelineConfig {
            base_url: self.base_url.clone(),
            api_key: self.api_key.clone(),
            asr_model: self.asr_model.clone(),
            llm_model: self.llm_model.clone(),
            tts_model: self.tts_model.clone(),
            voice: self.voice.clone(),
            peer_url: self.peer_url.clone(),
            peer_token: self.peer_token.clone(),
            enable_search: self.enable_search,
            max_history: 12,
        }
    }
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            ssid: String::new(),
            pass: String::new(),
            api_key: String::new(),
            base_url: DEFAULT_DASHSCOPE_BASE_URL.into(),
            asr_model: DEFAULT_PIPELINE_ASR_MODEL.into(),
            llm_model: DEFAULT_PIPELINE_LLM_MODEL.into(),
            tts_model: DEFAULT_PIPELINE_TTS_MODEL.into(),
            voice: DEFAULT_PIPELINE_VOICE.into(),
            city: String::new(),
            peer_url: String::new(),
            peer_token: String::new(),
            enable_search: false,
            memories: Vec::new(),
        }
    }
}

pub struct ConfigStore {
    nvs: EspNvs<NvsDefault>,
    fallback_cube: Option<EspNvs<NvsDefault>>,
}

impl ConfigStore {
    pub fn open(partition: EspDefaultNvsPartition) -> Result<Self> {
        let fallback_cube = EspNvs::new(partition.clone(), "cube", false).ok();
        let nvs = EspNvs::new(partition, "mayphus", true)?;
        Ok(Self { nvs, fallback_cube })
    }

    fn get_str_from(nvs: &EspNvs<NvsDefault>, key: &str, cap: usize) -> String {
        let mut buf = vec![0u8; cap];
        nvs.get_str(key, &mut buf)
            .ok()
            .flatten()
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    }

    pub fn load(&self, default_city: &str) -> RuntimeConfig {
        let mut cfg = RuntimeConfig::default();

        let ssid = Self::get_str_from(&self.nvs, "ssid", 128);
        let pass = Self::get_str_from(&self.nvs, "pass", 128);
        if !ssid.is_empty() {
            cfg.ssid = ssid;
            cfg.pass = pass;
        } else if let Some(cube) = &self.fallback_cube {
            cfg.ssid = Self::get_str_from(cube, "ssid", 128);
            cfg.pass = Self::get_str_from(cube, "pass", 128);
        }

        cfg.api_key = Self::get_str_from(&self.nvs, "api_key", 256);

        let base_url = Self::get_str_from(&self.nvs, "base_url", 192);
        if !base_url.is_empty() {
            cfg.base_url = base_url.trim_end_matches('/').to_string();
        }
        let asr = Self::get_str_from(&self.nvs, "asr_model", 96);
        if !asr.is_empty() {
            cfg.asr_model = asr;
        }
        let llm = Self::get_str_from(&self.nvs, "llm_model", 96);
        if !llm.is_empty() {
            cfg.llm_model = llm;
        }
        let tts = Self::get_str_from(&self.nvs, "tts_model", 96);
        if !tts.is_empty() {
            cfg.tts_model = tts;
        }
        let voice = Self::get_str_from(&self.nvs, "voice", 64);
        if !voice.is_empty() {
            cfg.voice = voice;
        }
        let city = Self::get_str_from(&self.nvs, "city", 64);
        cfg.city = if city.is_empty() {
            default_city.to_string()
        } else {
            city
        };
        let search_s = Self::get_str_from(&self.nvs, "search", 8);
        cfg.enable_search = matches!(search_s.to_ascii_lowercase().as_str(), "1" | "true" | "yes");
        cfg.peer_url = Self::get_str_from(&self.nvs, "peer_url", 192)
            .trim_end_matches('/')
            .to_string();
        cfg.peer_token = Self::get_str_from(&self.nvs, "peer_token", 256);

        let mem_raw = Self::get_str_from(&self.nvs, "memories_json", 2048);
        if !mem_raw.is_empty() {
            if let Ok(list) = serde_json::from_str::<Vec<String>>(&mem_raw) {
                cfg.memories = list;
            }
        }
        cfg
    }

    pub fn set_field(&mut self, cfg: &mut RuntimeConfig, key: &str, value: &str) -> Result<bool> {
        let v = value.trim();
        match key {
            "ssid" => {
                self.nvs.set_str("ssid", v)?;
                cfg.ssid = v.to_string();
            }
            "pass" => {
                self.nvs.set_str("pass", v)?;
                cfg.pass = v.to_string();
            }
            "api_key" => {
                self.nvs.set_str("api_key", v)?;
                cfg.api_key = v.to_string();
            }
            "base_url" => {
                let clean = v.trim_end_matches('/');
                self.nvs.set_str("base_url", clean)?;
                cfg.base_url = clean.to_string();
            }
            "asr_model" => {
                self.nvs.set_str("asr_model", v)?;
                cfg.asr_model = v.to_string();
            }
            "llm_model" => {
                self.nvs.set_str("llm_model", v)?;
                cfg.llm_model = v.to_string();
            }
            "tts_model" => {
                self.nvs.set_str("tts_model", v)?;
                cfg.tts_model = v.to_string();
            }
            "voice" => {
                self.nvs.set_str("voice", v)?;
                cfg.voice = v.to_string();
            }
            "city" => {
                self.nvs.set_str("city", v)?;
                cfg.city = v.to_string();
            }
            "search" => {
                let on = matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes");
                self.nvs.set_str("search", if on { "1" } else { "0" })?;
                cfg.enable_search = on;
            }
            "peer_url" => {
                let clean = v.trim_end_matches('/');
                self.nvs.set_str("peer_url", clean)?;
                cfg.peer_url = clean.to_string();
            }
            "peer_token" => {
                self.nvs.set_str("peer_token", v)?;
                cfg.peer_token = v.to_string();
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    pub fn save_memories(&mut self, memories: &[String]) -> Result<()> {
        // Keep the newest entries bounded so NVS stays well below 2 KB.
        let mut kept: Vec<String> = memories.iter().cloned().collect();
        while kept.len() > 20 {
            kept.remove(0);
        }
        let mut s = serde_json::to_string(&kept)?;
        while s.len() > 1900 && !kept.is_empty() {
            kept.remove(0);
            s = serde_json::to_string(&kept)?;
        }
        self.nvs.set_str("memories_json", &s)?;
        Ok(())
    }

    pub fn clear_memories(&mut self, cfg: &mut RuntimeConfig) -> Result<()> {
        cfg.memories.clear();
        self.nvs.set_str("memories_json", "[]")?;
        Ok(())
    }
}
