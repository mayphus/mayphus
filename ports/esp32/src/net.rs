use anyhow::{anyhow, Result};
use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::modem::Modem;
use esp_idf_svc::http::client::{Configuration as HttpConfig, EspHttpConnection};
use esp_idf_svc::http::Method;
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_svc::sntp::EspSntp;
use esp_idf_svc::wifi::{AuthMethod, BlockingWifi, ClientConfiguration, Configuration, EspWifi};
use esp_idf_sys as sys;
use std::time::Duration;

pub struct WifiHandle {
    _wifi: BlockingWifi<EspWifi<'static>>,
    _sntp: EspSntp<'static>,
    pub ip: String,
}

pub fn connect_wifi(
    modem: Modem,
    sysloop: EspSystemEventLoop,
    nvs: EspDefaultNvsPartition,
    ssid: &str,
    pass: &str,
) -> Result<WifiHandle> {
    let mut esp_wifi = EspWifi::new(modem, sysloop.clone(), Some(nvs))?;
    let auth_method = if pass.is_empty() {
        AuthMethod::None
    } else {
        AuthMethod::WPA2Personal
    };
    let wifi_cfg = Configuration::Client(ClientConfiguration {
        ssid: ssid.try_into().map_err(|_| anyhow!("SSID too long"))?,
        password: pass.try_into().map_err(|_| anyhow!("password too long"))?,
        auth_method,
        ..Default::default()
    });
    esp_wifi.set_configuration(&wifi_cfg)?;

    let mut wifi = BlockingWifi::wrap(esp_wifi, sysloop)?;
    wifi.start()?;
    unsafe {
        let _ = sys::esp_wifi_set_ps(sys::wifi_ps_type_t_WIFI_PS_NONE);
    }
    log::info!("connecting to Wi-Fi SSID '{ssid}' (PS_NONE)...");
    wifi.connect()?;
    wifi.wait_netif_up()?;

    let ip = wifi.wifi().sta_netif().get_ip_info()?.ip.to_string();
    log::info!("Wi-Fi connected, IP={ip}");

    let sntp = EspSntp::new_default()?;
    Ok(WifiHandle {
        _wifi: wifi,
        _sntp: sntp,
        ip,
    })
}

pub fn server_to_ws_url(server_url: &str, path: &str) -> String {
    let base = server_url.trim().trim_end_matches('/');
    let ws_base = if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}")
    } else if base.starts_with("ws://") || base.starts_with("wss://") {
        base.to_string()
    } else {
        format!("ws://{base}")
    };
    format!("{ws_base}{path}")
}

/// Fetch raw bytes over HTTP/HTTPS (used for A2UI `Image` URLs), capped at `max_bytes`.
pub fn fetch_http_bytes(url: &str, max_bytes: usize) -> Result<Vec<u8>> {
    let trimmed = url.trim();
    if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
        return Err(anyhow!("unsupported image URL scheme"));
    }
    let cfg = HttpConfig {
        use_global_ca_store: true,
        crt_bundle_attach: Some(sys::esp_crt_bundle_attach),
        timeout: Some(Duration::from_secs(10)),
        buffer_size: Some(4096),
        buffer_size_tx: Some(2048),
        ..Default::default()
    };
    let mut conn = EspHttpConnection::new(&cfg)?;
    conn.initiate_request(Method::Get, trimmed, &[])?;
    conn.initiate_response()?;
    let status = conn.status();
    if !(200..300).contains(&status) {
        return Err(anyhow!("image HTTP {status}"));
    }

    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = conn.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if data.len() + n > max_bytes {
            return Err(anyhow!("image exceeded {max_bytes} byte limit"));
        }
        data.extend_from_slice(&buf[..n]);
    }
    Ok(data)
}
