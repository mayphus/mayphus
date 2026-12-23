use anyhow::{anyhow, Result};
use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::http::client::{Configuration as HttpConfig, EspHttpConnection};
use esp_idf_svc::http::Method;
use esp_idf_svc::hal::modem::Modem;
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_svc::sntp::EspSntp;
use esp_idf_svc::wifi::{AuthMethod, BlockingWifi, ClientConfiguration, Configuration, EspWifi};
use esp_idf_sys as sys;
use mayphus_core::pipeline::{HttpTransport, SseLineDecoder};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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
    log::info!("connecting to Wi-Fi SSID '{ssid}'...");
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

pub struct EspHttpTransport;

impl EspHttpTransport {
    fn open() -> Result<EspHttpConnection, String> {
        let cfg = HttpConfig {
            use_global_ca_store: true,
            crt_bundle_attach: Some(sys::esp_crt_bundle_attach),
            timeout: Some(Duration::from_secs(30)),
            buffer_size: Some(4096),
            buffer_size_tx: Some(4096),
            ..Default::default()
        };
        EspHttpConnection::new(&cfg).map_err(|e| format!("http init: {e}"))
    }
}

impl HttpTransport for EspHttpTransport {
    fn get_text(&mut self, url: &str) -> Result<String, String> {
        let mut conn = Self::open()?;
        conn.initiate_request(Method::Get, url, &[])
            .map_err(|e| format!("GET init: {e}"))?;
        conn.initiate_response()
            .map_err(|e| format!("GET resp: {e}"))?;
        let status = conn.status();
        let mut out = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            let n = conn.read(&mut buf).map_err(|e| format!("GET read: {e}"))?;
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
            if out.len() > 32 * 1024 {
                break;
            }
        }
        let text = String::from_utf8_lossy(&out).to_string();
        if !(200..300).contains(&status) {
            return Err(format!("GET HTTP {status}: {text}"));
        }
        Ok(text)
    }

    fn post_json(
        &mut self,
        url: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> Result<(u16, String), String> {
        let mut conn = Self::open()?;
        let len_s = body.len().to_string();
        let mut all_hdrs = Vec::with_capacity(headers.len() + 1);
        all_hdrs.extend_from_slice(headers);
        all_hdrs.push(("Content-Length", len_s.as_str()));
        conn.initiate_request(Method::Post, url, &all_hdrs)
            .map_err(|e| format!("POST init: {e}"))?;
        conn.write_all(body.as_bytes())
            .map_err(|e| format!("POST write: {e}"))?;
        conn.initiate_response()
            .map_err(|e| format!("POST resp: {e}"))?;
        let status = conn.status();
        let mut out = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            let n = conn.read(&mut buf).map_err(|e| format!("POST read: {e}"))?;
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
            if out.len() > 64 * 1024 {
                break;
            }
        }
        Ok((status, String::from_utf8_lossy(&out).to_string()))
    }

    fn post_sse(
        &mut self,
        url: &str,
        headers: &[(&str, &str)],
        body: &str,
        on_data: &mut dyn FnMut(&str) -> Result<bool, String>,
    ) -> Result<u16, String> {
        let mut conn = Self::open()?;
        let len_s = body.len().to_string();
        let mut all_hdrs = Vec::with_capacity(headers.len() + 1);
        all_hdrs.extend_from_slice(headers);
        all_hdrs.push(("Content-Length", len_s.as_str()));
        conn.initiate_request(Method::Post, url, &all_hdrs)
            .map_err(|e| format!("SSE init: {e}"))?;
        conn.write_all(body.as_bytes())
            .map_err(|e| format!("SSE write: {e}"))?;
        conn.initiate_response()
            .map_err(|e| format!("SSE resp: {e}"))?;
        let status = conn.status();
        if !(200..300).contains(&status) {
            return Ok(status);
        }

        let mut decoder = SseLineDecoder::default();
        let mut buf = [0u8; 2048];
        loop {
            let n = conn.read(&mut buf).map_err(|e| format!("SSE read: {e}"))?;
            let lines = if n == 0 {
                decoder.flush()
            } else {
                decoder.push_str(&String::from_utf8_lossy(&buf[..n]))
            };
            for line in lines {
                if !on_data(&line)? {
                    return Ok(status);
                }
            }
            if n == 0 {
                break;
            }
        }
        Ok(status)
    }
}

pub fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
