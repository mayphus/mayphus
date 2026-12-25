//! Minimal RFC6455 WebSocket client supporting both `ws://` (TcpStream) and `wss://` (esp_tls).
//! Zero external crate dependencies; works against any Mayphus server URL.

use anyhow::{anyhow, Result};
use esp_idf_sys as sys;
use std::ffi::CString;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

#[derive(Debug)]
pub enum WsEvent {
    Text(String),
    Binary(Vec<u8>),
    Closed,
}

enum Transport {
    Plain(TcpStream),
    Tls { handle: *mut sys::esp_tls_t, fd: i32 },
}

unsafe impl Send for Transport {}

impl Transport {
    fn poll_readable(&self, timeout_ms: u32) -> Result<bool> {
        let fd = match self {
            Transport::Plain(stream) => {
                use std::os::unix::io::AsRawFd;
                stream.as_raw_fd()
            }
            Transport::Tls { handle, fd } => {
                let avail = unsafe { sys::esp_tls_get_bytes_avail(*handle) };
                if avail > 0 {
                    return Ok(true);
                }
                *fd
            }
        };
        if fd < 0 {
            return Err(anyhow!("invalid socket fd"));
        }
        unsafe {
            let mut rfds: sys::fd_set = std::mem::zeroed();
            // LWIP fd_set holds bits in fds_bits (up to FD_SETSIZE).
            let idx = (fd as usize) / 8;
            let bit = 1u8 << ((fd as usize) % 8);
            let bytes = std::slice::from_raw_parts_mut(
                (&mut rfds as *mut sys::fd_set) as *mut u8,
                std::mem::size_of::<sys::fd_set>(),
            );
            if idx >= bytes.len() {
                return Err(anyhow!("socket fd out of fd_set range: {fd}"));
            }
            bytes[idx] |= bit;

            let mut tv = sys::timeval {
                tv_sec: (timeout_ms / 1000) as _,
                tv_usec: ((timeout_ms % 1000) * 1000) as _,
            };
            let ret = sys::select(fd + 1, &mut rfds, std::ptr::null_mut(), std::ptr::null_mut(), &mut tv);
            if ret < 0 {
                return Err(anyhow!("select error: {ret}"));
            }
            Ok(ret > 0)
        }
    }

    fn read_some(&mut self, buf: &mut [u8], timeout_ms: u32) -> Result<usize> {
        match self {
            Transport::Plain(stream) => {
                stream.set_read_timeout(Some(Duration::from_millis(timeout_ms.max(1) as u64)))?;
                match stream.read(buf) {
                    Ok(n) => Ok(n),
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) =>
                    {
                        Ok(0)
                    }
                    Err(e) => Err(anyhow!("tcp read: {e}")),
                }
            }
            Transport::Tls { handle, .. } => {
                let h = *handle;
                if !self.poll_readable(timeout_ms)? {
                    return Ok(0);
                }
                let n = unsafe { sys::esp_tls_conn_read(h, buf.as_mut_ptr() as *mut _, buf.len()) };
                if n == sys::ESP_TLS_ERR_SSL_WANT_READ as isize
                    || n == sys::ESP_TLS_ERR_SSL_WANT_WRITE as isize
                {
                    Ok(0)
                } else if n < 0 {
                    Err(anyhow!("tls read failed: {n}"))
                } else {
                    Ok(n as usize)
                }
            }
        }
    }

    fn read_exact_blocking(&mut self, buf: &mut [u8], timeout_ms: u32) -> Result<()> {
        let mut off = 0usize;
        let mut idle_loops = 0u32;
        let max_loops = (timeout_ms / 50).max(20);
        while off < buf.len() {
            let n = self.read_some(&mut buf[off..], 50)?;
            if n == 0 {
                idle_loops += 1;
                if idle_loops > max_loops {
                    return Err(anyhow!("websocket read timed out"));
                }
                continue;
            }
            idle_loops = 0;
            off += n;
        }
        Ok(())
    }

    fn write_all(&mut self, data: &[u8]) -> Result<()> {
        match self {
            Transport::Plain(stream) => stream
                .write_all(data)
                .map_err(|e| anyhow!("tcp write: {e}")),
            Transport::Tls { handle, .. } => {
                let mut off = 0usize;
                while off < data.len() {
                    let n = unsafe {
                        sys::esp_tls_conn_write(
                            *handle,
                            data[off..].as_ptr() as *const _,
                            data.len() - off,
                        )
                    };
                    if n == sys::ESP_TLS_ERR_SSL_WANT_READ as isize
                        || n == sys::ESP_TLS_ERR_SSL_WANT_WRITE as isize
                    {
                        continue;
                    }
                    if n <= 0 {
                        return Err(anyhow!("tls write failed: {n}"));
                    }
                    off += n as usize;
                }
                Ok(())
            }
        }
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        if let Transport::Tls { handle, .. } = self {
            if !handle.is_null() {
                unsafe {
                    sys::esp_tls_conn_destroy(*handle);
                }
                *handle = std::ptr::null_mut();
            }
        }
    }
}

pub struct WsClient {
    tx: Transport,
    rx_frag: Vec<u8>,
    rx_frag_opcode: u8,
}

impl WsClient {
    pub fn connect(url: &str, token: &str, timeout_ms: u32) -> Result<Self> {
        let (tls, host, port, path) = parse_ws_url(url)?;
        let mut tx = if tls {
            let c_host = CString::new(host.as_str())?;
            let mut cfg: sys::esp_tls_cfg_t = unsafe { std::mem::zeroed() };
            cfg.crt_bundle_attach = Some(sys::esp_crt_bundle_attach);
            cfg.timeout_ms = timeout_ms.max(5_000) as i32;
            let handle = unsafe { sys::esp_tls_init() };
            if handle.is_null() {
                return Err(anyhow!("esp_tls_init failed"));
            }
            let rc = unsafe {
                sys::esp_tls_conn_new_sync(
                    c_host.as_ptr(),
                    host.len() as i32,
                    port as i32,
                    &cfg,
                    handle,
                )
            };
            if rc != 1 {
                unsafe {
                    sys::esp_tls_conn_destroy(handle);
                }
                return Err(anyhow!("wss connect failed: {host}:{port} (rc={rc})"));
            }
            let mut fd: i32 = -1;
            unsafe {
                let _ = sys::esp_tls_get_conn_sockfd(handle, &mut fd);
            }
            Transport::Tls { handle, fd }
        } else {
            let addr = format!("{host}:{port}")
                .to_socket_addrs()?
                .next()
                .ok_or_else(|| anyhow!("dns failed for {host}:{port}"))?;
            let stream = TcpStream::connect_timeout(&addr, Duration::from_millis(timeout_ms.max(3_000) as u64))?;
            let _ = stream.set_nodelay(true);
            stream.set_write_timeout(Some(Duration::from_millis(5_000)))?;
            Transport::Plain(stream)
        };

        let mut key_raw = [0u8; 16];
        unsafe {
            sys::esp_fill_random(key_raw.as_mut_ptr() as *mut _, key_raw.len());
        }
        let ws_key = b64_encode(&key_raw);
        let host_hdr = if (tls && port == 443) || (!tls && port == 80) {
            host.clone()
        } else {
            format!("{host}:{port}")
        };
        let mut req = format!(
            "GET {path} HTTP/1.1\r\n\
             Host: {host_hdr}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {ws_key}\r\n\
             Sec-WebSocket-Version: 13\r\n"
        );
        if !token.trim().is_empty() {
            req.push_str(&format!("Authorization: Bearer {}\r\n", token.trim()));
        }
        req.push_str("\r\n");
        tx.write_all(req.as_bytes())?;

        // Read HTTP upgrade headers byte-by-byte until \r\n\r\n (keeps any trailing WS frame bytes cleanly avoided).
        let mut resp = Vec::with_capacity(256);
        let mut b = [0u8; 1];
        while !resp.ends_with(b"\r\n\r\n") {
            tx.read_exact_blocking(&mut b, timeout_ms.max(5_000))?;
            resp.push(b[0]);
            if resp.len() > 4096 {
                return Err(anyhow!("websocket upgrade response too large"));
            }
        }
        let resp_str = String::from_utf8_lossy(&resp);
        let first_line = resp_str.lines().next().unwrap_or("");
        if !first_line.contains("101") {
            return Err(anyhow!("websocket upgrade rejected: {first_line}"));
        }

        Ok(Self {
            tx,
            rx_frag: Vec::new(),
            rx_frag_opcode: 0,
        })
    }

    pub fn send_text(&mut self, text: &str) -> Result<()> {
        self.send_frame(0x1, text.as_bytes())
    }

    pub fn send_binary(&mut self, data: &[u8]) -> Result<()> {
        self.send_frame(0x2, data)
    }

    pub fn send_close(&mut self) {
        let _ = self.send_frame(0x8, &1000u16.to_be_bytes());
    }

    fn send_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<()> {
        let mut mask = [0u8; 4];
        unsafe {
            sys::esp_fill_random(mask.as_mut_ptr() as *mut _, 4);
        }
        let mut hdr = Vec::with_capacity(14);
        hdr.push(0x80 | opcode);
        let len = payload.len();
        if len < 126 {
            hdr.push(0x80 | (len as u8));
        } else if len <= u16::MAX as usize {
            hdr.push(0x80 | 126);
            hdr.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            hdr.push(0x80 | 127);
            hdr.extend_from_slice(&(len as u64).to_be_bytes());
        }
        hdr.extend_from_slice(&mask);
        self.tx.write_all(&hdr)?;

        if !payload.is_empty() {
            let mut masked = Vec::with_capacity(payload.len());
            for (i, &byte) in payload.iter().enumerate() {
                masked.push(byte ^ mask[i & 3]);
            }
            self.tx.write_all(&masked)?;
        }
        Ok(())
    }

    /// Returns `Ok(None)` if no frame arrives within `timeout_ms`.
    pub fn recv_frame(&mut self, timeout_ms: u32) -> Result<Option<WsEvent>> {
        loop {
            let mut h2 = [0u8; 2];
            let n = self.tx.read_some(&mut h2, timeout_ms)?;
            if n == 0 {
                return Ok(None);
            }
            if n == 1 {
                self.tx.read_exact_blocking(&mut h2[1..2], 2_000)?;
            }
            let fin = (h2[0] & 0x80) != 0;
            let opcode = h2[0] & 0x0F;
            let masked = (h2[1] & 0x80) != 0;
            let mut len = (h2[1] & 0x7F) as usize;
            if len == 126 {
                let mut ext = [0u8; 2];
                self.tx.read_exact_blocking(&mut ext, 2_000)?;
                len = u16::from_be_bytes(ext) as usize;
            } else if len == 127 {
                let mut ext = [0u8; 8];
                self.tx.read_exact_blocking(&mut ext, 2_000)?;
                let len64 = u64::from_be_bytes(ext);
                if len64 > 2 * 1024 * 1024 {
                    return Err(anyhow!("ws frame too large: {len64}"));
                }
                len = len64 as usize;
            }
            let mut mask = [0u8; 4];
            if masked {
                self.tx.read_exact_blocking(&mut mask, 2_000)?;
            }
            let mut payload = vec![0u8; len];
            if len > 0 {
                self.tx.read_exact_blocking(&mut payload, 5_000)?;
                if masked {
                    for (i, b) in payload.iter_mut().enumerate() {
                        *b ^= mask[i & 3];
                    }
                }
            }

            match opcode {
                0x8 => return Ok(Some(WsEvent::Closed)),
                0x9 => {
                    let _ = self.send_frame(0xA, &payload);
                    continue;
                }
                0xA => continue,
                0x0 => {
                    self.rx_frag.extend_from_slice(&payload);
                    if fin {
                        let data = std::mem::take(&mut self.rx_frag);
                        let op = self.rx_frag_opcode;
                        self.rx_frag_opcode = 0;
                        return if op == 0x1 {
                            Ok(Some(WsEvent::Text(String::from_utf8_lossy(&data).to_string())))
                        } else {
                            Ok(Some(WsEvent::Binary(data)))
                        };
                    }
                }
                0x1 => {
                    if fin {
                        return Ok(Some(WsEvent::Text(String::from_utf8_lossy(&payload).to_string())));
                    }
                    self.rx_frag_opcode = 0x1;
                    self.rx_frag = payload;
                }
                0x2 => {
                    if fin {
                        return Ok(Some(WsEvent::Binary(payload)));
                    }
                    self.rx_frag_opcode = 0x2;
                    self.rx_frag = payload;
                }
                _ => continue,
            }
        }
    }
}

fn parse_ws_url(url: &str) -> Result<(bool, String, u16, String)> {
    let (tls, rest, default_port) = if let Some(r) = url.strip_prefix("wss://") {
        (true, r, 443u16)
    } else if let Some(r) = url.strip_prefix("ws://") {
        (false, r, 80u16)
    } else {
        return Err(anyhow!("invalid ws url (expected ws:// or wss://): {url}"));
    };
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], rest[i..].to_string()),
        None => (rest, "/".to_string()),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => {
            (h.to_string(), p.parse::<u16>()?)
        }
        _ => (hostport.to_string(), default_port),
    };
    if host.is_empty() {
        return Err(anyhow!("empty websocket host in {url}"));
    }
    Ok((tls, host, port, path))
}

fn b64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(((input.len() + 2) / 3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}
