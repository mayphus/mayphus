use anyhow::Result;
use esp_idf_svc::nvs::{EspDefaultNvsPartition, EspNvs, NvsDefault};

pub const DEFAULT_NODE_ID: &str = "esp32-cube";

#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    pub ssid: String,
    pub pass: String,
    /// Any Mayphus server base URL (http:// or https://), e.g. http://192.168.1.10:9123
    pub server_url: String,
    pub token: String,
    pub node_id: String,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            ssid: String::new(),
            pass: String::new(),
            server_url: String::new(),
            token: String::new(),
            node_id: DEFAULT_NODE_ID.into(),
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

    pub fn load(&self) -> RuntimeConfig {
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

        let mut server = Self::get_str_from(&self.nvs, "server_url", 192);
        if server.is_empty() {
            server = Self::get_str_from(&self.nvs, "peer_url", 192);
        }
        cfg.server_url = server.trim_end_matches('/').to_string();

        let mut token = Self::get_str_from(&self.nvs, "token", 256);
        if token.is_empty() {
            token = Self::get_str_from(&self.nvs, "peer_token", 256);
        }
        cfg.token = token;

        let node_id = Self::get_str_from(&self.nvs, "node_id", 64);
        if !node_id.is_empty() {
            cfg.node_id = node_id;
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
            "server_url" | "peer_url" => {
                let clean = v.trim_end_matches('/');
                self.nvs.set_str("server_url", clean)?;
                cfg.server_url = clean.to_string();
            }
            "token" | "peer_token" => {
                self.nvs.set_str("token", v)?;
                cfg.token = v.to_string();
            }
            "node_id" => {
                let clean = if v.is_empty() { DEFAULT_NODE_ID } else { v };
                self.nvs.set_str("node_id", clean)?;
                cfg.node_id = clean.to_string();
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    pub fn clear_server_config(&mut self, cfg: &mut RuntimeConfig) -> Result<()> {
        self.nvs.set_str("server_url", "")?;
        self.nvs.set_str("token", "")?;
        cfg.server_url.clear();
        cfg.token.clear();
        Ok(())
    }
}
