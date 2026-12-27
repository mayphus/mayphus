use std::collections::HashMap;
use std::path::Path;

pub const DEFAULT_ENV_FILE: &str = "/data/local/mayphus/node.env";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rotation {
    Deg0,
    Deg90,
    Deg180,
    Deg270,
}

impl Rotation {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "0" => Some(Self::Deg0),
            "90" => Some(Self::Deg90),
            "180" => Some(Self::Deg180),
            "270" => Some(Self::Deg270),
            _ => None,
        }
    }

    pub fn as_degrees(self) -> u16 {
        match self {
            Self::Deg0 => 0,
            Self::Deg90 => 90,
            Self::Deg180 => 180,
            Self::Deg270 => 270,
        }
    }

    pub fn is_landscape(self) -> bool {
        matches!(self, Self::Deg90 | Self::Deg270)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    Auto,
    Light,
    Dark,
}

impl ThemeMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub server_url: String,
    pub token: String,
    pub node_id: String,
    pub display_name: String,
    pub speaker_gain: u8,
    pub brightness: u8,
    pub standby_brightness: u8,
    pub bat_min: u8,
    pub bat_max: u8,
    pub tz_offset_secs: i64,
    pub rotation: Rotation,
    pub theme: ThemeMode,
}

fn parse_env_file(path: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(text) = std::fs::read_to_string(path) else {
        return map;
    };
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim().trim_matches('"').trim_matches('\'');
        if !key.is_empty() {
            map.insert(key.to_string(), val.to_string());
        }
    }
    map
}

fn get_setting(file_map: &HashMap<String, String>, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Ok(v) = std::env::var(k) {
            let t = v.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    for k in keys {
        if let Some(v) = file_map.get(*k) {
            let t = v.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    None
}

impl Config {
    pub fn load() -> Self {
        let env_path = std::env::var("MAYPHUS_ENV_FILE")
            .unwrap_or_else(|_| DEFAULT_ENV_FILE.to_string());
        Self::load_from_path(Path::new(&env_path))
    }

    pub fn load_from_path(path: &Path) -> Self {
        let fm = parse_env_file(path);
        let server_url = get_setting(&fm, &["SERVER_URL", "PEERS", "MAYPHUS_PEERS"])
            .map(|s| s.split(',').next().unwrap_or(&s).trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "http://127.0.0.1:9123".to_string());
        let token = get_setting(&fm, &["TOKEN", "MAYPHUS_TOKEN"]).unwrap_or_default();
        let node_id = get_setting(&fm, &["NODE_ID", "MAYPHUS_NODE_ID"])
            .unwrap_or_else(|| "nexus6p".to_string());
        let display_name =
            get_setting(&fm, &["DISPLAY_NAME"]).unwrap_or_else(|| "Nexus 6P".to_string());
        let speaker_gain = get_setting(&fm, &["SPEAKER_GAIN"])
            .and_then(|s| s.parse::<u8>().ok())
            .unwrap_or(12)
            .clamp(0, 20);
        let brightness = get_setting(&fm, &["BRIGHTNESS"])
            .and_then(|s| s.parse::<u8>().ok())
            .unwrap_or(180)
            .clamp(10, 255);
        let standby_brightness = get_setting(&fm, &["STANDBY_BRIGHTNESS"])
            .and_then(|s| s.parse::<u8>().ok())
            .unwrap_or(110)
            .clamp(10, 255);
        let bat_min = get_setting(&fm, &["BAT_MIN"])
            .and_then(|s| s.parse::<u8>().ok())
            .unwrap_or(45)
            .clamp(15, 80);
        let bat_max = get_setting(&fm, &["BAT_MAX"])
            .and_then(|s| s.parse::<u8>().ok())
            .unwrap_or(60)
            .clamp(bat_min.saturating_add(5), 95);
        let tz_offset_secs = get_setting(&fm, &["TZ_OFFSET_SECS"])
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(28_800);
        let rotation = get_setting(&fm, &["ROTATION"])
            .and_then(|s| Rotation::parse(&s))
            .unwrap_or(Rotation::Deg90);
        let theme = get_setting(&fm, &["THEME"])
            .and_then(|s| ThemeMode::parse(&s))
            .unwrap_or(ThemeMode::Auto);

        Self {
            server_url,
            token,
            node_id,
            display_name,
            speaker_gain,
            brightness,
            standby_brightness,
            bat_min,
            bat_max,
            tz_offset_secs,
            rotation,
            theme,
        }
    }
}

pub fn server_to_ws_url(server_url: &str, path: &str, token: &str) -> String {
    let base = server_url.trim().trim_end_matches('/');
    let ws_base = if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}")
    } else if base.starts_with("wss://") || base.starts_with("ws://") {
        base.to_string()
    } else {
        format!("ws://{base}")
    };
    let clean_path = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    let mut url = format!("{ws_base}{clean_path}");
    if !token.trim().is_empty() {
        let sep = if url.contains('?') { '&' } else { '?' };
        url.push(sep);
        url.push_str("token=");
        for b in token.trim().bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                url.push(b as char);
            } else {
                url.push_str(&format!("%{b:02X}"));
            }
        }
    }
    url
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_http_and_https_to_ws_urls() {
        assert_eq!(
            server_to_ws_url("http://127.0.0.1:9123/", "/mesh/ws", ""),
            "ws://127.0.0.1:9123/mesh/ws"
        );
        assert_eq!(
            server_to_ws_url("https://hub.example.com", "voice/stream", "abc+1/2"),
            "wss://hub.example.com/voice/stream?token=abc%2B1%2F2"
        );
        assert_eq!(
            server_to_ws_url("192.168.66.170:9123", "/mesh/ws", "tok"),
            "ws://192.168.66.170:9123/mesh/ws?token=tok"
        );
    }

    #[test]
    fn loads_defaults_from_missing_file() {
        let cfg = Config::load_from_path(Path::new("/nonexistent/mayphus-nexus6p.env"));
        assert_eq!(cfg.node_id, "nexus6p");
        assert_eq!(cfg.speaker_gain, 12);
        assert_eq!(cfg.brightness, 180);
        assert_eq!(cfg.standby_brightness, 110);
        assert_eq!(cfg.bat_min, 45);
        assert_eq!(cfg.bat_max, 60);
        assert_eq!(cfg.tz_offset_secs, 28_800);
        assert_eq!(cfg.rotation, Rotation::Deg90);
        assert_eq!(cfg.theme, ThemeMode::Auto);
    }

    #[test]
    fn parses_rotation_and_theme_modes() {
        assert_eq!(Rotation::parse("0"), Some(Rotation::Deg0));
        assert_eq!(Rotation::parse("90"), Some(Rotation::Deg90));
        assert_eq!(Rotation::parse("180"), Some(Rotation::Deg180));
        assert_eq!(Rotation::parse("270"), Some(Rotation::Deg270));
        assert_eq!(Rotation::parse("45"), None);
        assert!(Rotation::Deg90.is_landscape());
        assert!(Rotation::Deg270.is_landscape());
        assert!(!Rotation::Deg0.is_landscape());
        assert!(!Rotation::Deg180.is_landscape());

        assert_eq!(ThemeMode::parse("AUTO"), Some(ThemeMode::Auto));
        assert_eq!(ThemeMode::parse("light"), Some(ThemeMode::Light));
        assert_eq!(ThemeMode::parse("Dark"), Some(ThemeMode::Dark));
        assert_eq!(ThemeMode::parse("oled"), None);
    }
}
