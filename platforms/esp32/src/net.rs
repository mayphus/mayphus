use anyhow::{anyhow, Result};
use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::hal::modem::Modem;
use esp_idf_svc::http::client::{Configuration as HttpConfig, EspHttpConnection};
use esp_idf_svc::http::Method;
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
    // Eliminate modem sleep jitter (100-300 ms per packet) for low-latency TLS/SSE.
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

fn url_origin(url: &str) -> &str {
    let after_scheme = url
        .find("://")
        .map(|i| i + 3)
        .unwrap_or(0);
    match url[after_scheme..].find('/') {
        Some(rel) => &url[..after_scheme + rel],
        None => url,
    }
}

/// Persistent keep-alive HTTPS transport for ESP-IDF.
/// Reuses one warm TLS connection per origin and transparently reconnects once if stale.
pub struct EspHttpTransport {
    conn: Option<EspHttpConnection>,
    last_origin: String,
    had_sse_header: bool,
}

impl Default for EspHttpTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl EspHttpTransport {
    pub fn new() -> Self {
        Self {
            conn: None,
            last_origin: String::new(),
            had_sse_header: false,
        }
    }

    fn open_new() -> Result<EspHttpConnection, String> {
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

    fn ensure_conn(&mut self, url: &str) -> Result<bool, String> {
        let origin = url_origin(url);
        let reused = self.conn.is_some() && self.last_origin == origin;
        if !reused {
            self.conn = Some(Self::open_new()?);
            self.last_origin = origin.to_string();
            self.had_sse_header = false;
        }
        Ok(reused)
    }

    fn drop_conn(&mut self) {
        self.conn = None;
        self.last_origin.clear();
        self.had_sse_header = false;
    }

    fn build_headers<'a>(
        headers: &[(&'a str, &'a str)],
        len_s: &'a str,
        need_sse_disable: bool,
    ) -> (Vec<(&'a str, &'a str)>, bool) {
        let mut all = Vec::with_capacity(headers.len() + 3);
        let mut has_sse = false;
        for &(k, v) in headers {
            if k.eq_ignore_ascii_case("X-DashScope-SSE") {
                has_sse = v.eq_ignore_ascii_case("enable");
            }
            all.push((k, v));
        }
        if need_sse_disable && !has_sse {
            all.push(("X-DashScope-SSE", "disable"));
        }
        all.push(("Connection", "keep-alive"));
        all.push(("Content-Length", len_s));
        (all, has_sse)
    }

    fn drain_remaining(conn: &mut EspHttpConnection) {
        let mut drain = [0u8; 512];
        for _ in 0..8 {
            match conn.read(&mut drain) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
    }

    fn post_json_once(
        &mut self,
        url: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> Result<(u16, String), String> {
        let len_s = body.len().to_string();
        let (all_hdrs, has_sse) = Self::build_headers(headers, &len_s, self.had_sse_header);
        let conn = self.conn.as_mut().ok_or("missing http conn")?;
        conn.initiate_request(Method::Post, url, &all_hdrs)
            .map_err(|e| format!("POST init: {e}"))?;
        self.had_sse_header = has_sse;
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

    fn post_sse_once(
        &mut self,
        url: &str,
        headers: &[(&str, &str)],
        body: &str,
        on_data: &mut dyn FnMut(&str) -> Result<bool, String>,
    ) -> Result<(u16, bool), String> {
        let len_s = body.len().to_string();
        let (all_hdrs, has_sse) = Self::build_headers(headers, &len_s, self.had_sse_header);
        let conn = self.conn.as_mut().ok_or("missing http conn")?;
        conn.initiate_request(Method::Post, url, &all_hdrs)
            .map_err(|e| format!("SSE init: {e}"))?;
        self.had_sse_header = has_sse;
        conn.write_all(body.as_bytes())
            .map_err(|e| format!("SSE write: {e}"))?;
        conn.initiate_response()
            .map_err(|e| format!("SSE resp: {e}"))?;
        let status = conn.status();
        if !(200..300).contains(&status) {
            Self::drain_remaining(conn);
            return Ok((status, false));
        }

        let mut decoder = SseLineDecoder::default();
        let mut buf = [0u8; 2048];
        let mut emitted_any = false;
        loop {
            let n = conn.read(&mut buf).map_err(|e| format!("SSE read: {e}"))?;
            let lines = if n == 0 {
                decoder.flush()
            } else {
                decoder.push_str(&String::from_utf8_lossy(&buf[..n]))
            };
            for line in lines {
                emitted_any = true;
                if !on_data(&line)? {
                    if n > 0 {
                        Self::drain_remaining(conn);
                    }
                    return Ok((status, true));
                }
            }
            if n == 0 {
                break;
            }
        }
        Ok((status, emitted_any))
    }
}

impl HttpTransport for EspHttpTransport {
    fn get_text(&mut self, url: &str) -> Result<String, String> {
        let mut conn = Self::open_new()?;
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
        let reused = self.ensure_conn(url)?;
        match self.post_json_once(url, headers, body) {
            Ok(res) => Ok(res),
            Err(e) if reused => {
                log::warn!("keep-alive POST retry after: {e}");
                self.drop_conn();
                self.ensure_conn(url)?;
                self.post_json_once(url, headers, body)
            }
            Err(e) => {
                self.drop_conn();
                Err(e)
            }
        }
    }

    fn post_sse(
        &mut self,
        url: &str,
        headers: &[(&str, &str)],
        body: &str,
        on_data: &mut dyn FnMut(&str) -> Result<bool, String>,
    ) -> Result<u16, String> {
        let reused = self.ensure_conn(url)?;
        match self.post_sse_once(url, headers, body, on_data) {
            Ok((status, _)) => Ok(status),
            Err(e) if reused => {
                log::warn!("keep-alive SSE retry after: {e}");
                self.drop_conn();
                self.ensure_conn(url)?;
                self.post_sse_once(url, headers, body, on_data).map(|(st, _)| st)
            }
            Err(e) => {
                self.drop_conn();
                Err(e)
            }
        }
    }
}

pub fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
