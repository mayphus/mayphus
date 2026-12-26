use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::Mutex;

pub(crate) const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
pub(crate) const MCP_REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

pub struct StdioTransport<R, W> {
    reader: R,
    writer: W,
}

impl<R, W> StdioTransport<R, W>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    pub fn new(reader: R, writer: W) -> Self {
        Self { reader, writer }
    }

    pub async fn send_json(&mut self, msg: &Value) -> Result<(), String> {
        let mut line = serde_json::to_string(msg).map_err(|e| format!("mcp encode: {e}"))?;
        line.push('\n');
        self.writer
            .write_all(line.as_bytes())
            .await
            .map_err(|e| format!("mcp write: {e}"))?;
        self.writer
            .flush()
            .await
            .map_err(|e| format!("mcp flush: {e}"))
    }

    pub async fn request(&mut self, id: u64, method: &str, params: Value) -> Result<Value, String> {
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        self.send_json(&req).await?;

        let read_fut = async {
            let mut line = String::new();
            loop {
                line.clear();
                let n = self
                    .reader
                    .read_line(&mut line)
                    .await
                    .map_err(|e| format!("mcp read: {e}"))?;
                if n == 0 {
                    return Err("mcp server closed stdout".to_string());
                }
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                if val.get("id").and_then(|v| v.as_u64()) != Some(id) {
                    continue;
                }
                return extract_rpc_result(&val);
            }
        };

        tokio::time::timeout(MCP_REQUEST_TIMEOUT, read_fut)
            .await
            .map_err(|_| format!("mcp request '{method}' timed out"))?
    }

    pub async fn initialize(&mut self) -> Result<(), String> {
        let _ = self
            .request(
                1,
                "initialize",
                json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {
                        "name": "mayphus",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }),
            )
            .await?;
        let notif = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        });
        self.send_json(&notif).await
    }
}

pub(crate) struct HttpMcpTransport {
    client: reqwest::Client,
    url: String,
    headers: HashMap<String, String>,
    session_id: Mutex<Option<String>>,
}

impl HttpMcpTransport {
    pub(crate) fn new(url: String, headers: HashMap<String, String>) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .pool_idle_timeout(Duration::from_secs(90))
            .tcp_nodelay(true)
            .timeout(MCP_REQUEST_TIMEOUT)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            client,
            url,
            headers,
            session_id: Mutex::new(None),
        }
    }

    async fn send_raw(&self, payload: &Value, expected_id: Option<u64>) -> Result<Value, String> {
        let mut req = self
            .client
            .post(&self.url)
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json")
            .json(payload);
        for (k, v) in &self.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        if let Some(sid) = self.session_id.lock().await.clone() {
            req = req.header("Mcp-Session-Id", sid);
        }
        let resp = req.send().await.map_err(|e| format!("mcp http: {e}"))?;
        if let Some(sid) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            *self.session_id.lock().await = Some(sid.to_string());
        }
        let status = resp.status();
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let body = resp.text().await.map_err(|e| format!("mcp http body: {e}"))?;
        if !status.is_success() {
            return Err(format!("mcp http {status}: {body}"));
        }
        if expected_id.is_none() || body.trim().is_empty() {
            return Ok(json!({}));
        }
        let want_id = expected_id.unwrap();
        if content_type.contains("text/event-stream") {
            let val = parse_sse_jsonrpc(&body, want_id)?;
            extract_rpc_result(&val)
        } else {
            let val: Value =
                serde_json::from_str(&body).map_err(|e| format!("mcp json decode: {e}"))?;
            extract_rpc_result(&val)
        }
    }

    pub(crate) async fn request(&self, id: u64, method: &str, params: Value) -> Result<Value, String> {
        self.send_raw(
            &json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": params
            }),
            Some(id),
        )
        .await
    }

    pub(crate) async fn notify(&self, method: &str) -> Result<(), String> {
        let _ = self
            .send_raw(
                &json!({
                    "jsonrpc": "2.0",
                    "method": method
                }),
                None,
            )
            .await?;
        Ok(())
    }
}

pub(crate) fn extract_rpc_result(val: &Value) -> Result<Value, String> {
    if let Some(err) = val.get("error") {
        let msg = err
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("mcp rpc error");
        return Err(msg.to_string());
    }
    Ok(val.get("result").cloned().unwrap_or_else(|| json!({})))
}

pub(crate) fn parse_sse_jsonrpc(sse_body: &str, expected_id: u64) -> Result<Value, String> {
    let mut data_lines: Vec<&str> = Vec::new();
    for line in sse_body.lines().chain(std::iter::once("")) {
        let trimmed = line.trim_end_matches('\r');
        if trimmed.is_empty() {
            if !data_lines.is_empty() {
                let raw = data_lines.join("\n");
                data_lines.clear();
                if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                    if val.get("id").and_then(|v| v.as_u64()) == Some(expected_id) {
                        return Ok(val);
                    }
                }
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("data:") {
            data_lines.push(rest.trim_start());
        }
    }
    Err(format!("mcp sse stream ended without response id={expected_id}"))
}
