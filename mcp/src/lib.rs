use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tracing::{info, warn};

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
const MCP_REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const MCP_MAX_TOOL_NAME_LEN: usize = 64;

#[derive(Debug, Clone, Deserialize)]
pub struct McpConfigFile {
    #[serde(default, rename = "mcpServers")]
    pub mcp_servers: HashMap<String, McpServerConfig>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct McpServerConfig {
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    pub url: Option<String>,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default, alias = "allowTools")]
    pub allow_tools: Vec<String>,
    #[serde(default, alias = "denyTools")]
    pub deny_tools: Vec<String>,
    #[serde(default, alias = "directTools")]
    pub direct_tools: Vec<String>,
}

pub fn mcp_pattern_matches(pattern: &str, name: &str) -> bool {
    let p = pattern.trim().to_ascii_lowercase();
    let n = name.trim().to_ascii_lowercase();
    if p.is_empty() || n.is_empty() {
        return false;
    }
    if let Some(prefix) = p.strip_suffix('*') {
        n.starts_with(prefix)
    } else {
        n == p
    }
}

pub fn mcp_tool_allowed(scfg: &McpServerConfig, remote_name: &str, full_name: &str) -> bool {
    if !scfg.allow_tools.is_empty() {
        let matched = scfg
            .allow_tools
            .iter()
            .any(|p| mcp_pattern_matches(p, remote_name) || mcp_pattern_matches(p, full_name));
        if !matched {
            return false;
        }
    }
    if scfg
        .deny_tools
        .iter()
        .any(|p| mcp_pattern_matches(p, remote_name) || mcp_pattern_matches(p, full_name))
    {
        return false;
    }
    true
}

pub fn mcp_tool_is_direct(scfg: &McpServerConfig, remote_name: &str, full_name: &str) -> bool {
    !scfg.direct_tools.is_empty()
        && scfg
            .direct_tools
            .iter()
            .any(|p| mcp_pattern_matches(p, remote_name) || mcp_pattern_matches(p, full_name))
}

#[derive(Clone)]
struct RegisteredMcpTool {
    client: Arc<McpClient>,
    remote_name: String,
}

enum McpTransport {
    Stdio(Mutex<StdioTransport<BufReader<ChildStdout>, ChildStdin>>),
    Http(HttpMcpTransport),
}

struct McpClient {
    name: String,
    next_id: AtomicU64,
    transport: McpTransport,
    _child: Option<Mutex<Child>>,
}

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

struct HttpMcpTransport {
    client: reqwest::Client,
    url: String,
    headers: HashMap<String, String>,
    session_id: Mutex<Option<String>>,
}

impl HttpMcpTransport {
    fn new(url: String, headers: HashMap<String, String>) -> Self {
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

    async fn request(&self, id: u64, method: &str, params: Value) -> Result<Value, String> {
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

    async fn notify(&self, method: &str) -> Result<(), String> {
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

fn extract_rpc_result(val: &Value) -> Result<Value, String> {
    if let Some(err) = val.get("error") {
        let msg = err
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("mcp rpc error");
        return Err(msg.to_string());
    }
    Ok(val.get("result").cloned().unwrap_or_else(|| json!({})))
}

fn parse_sse_jsonrpc(sse_body: &str, expected_id: u64) -> Result<Value, String> {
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

impl McpClient {
    async fn connect_stdio(name: String, cfg: &McpServerConfig) -> Result<Self, String> {
        let cmd_str = cfg
            .command
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("mcp server '{name}': missing command"))?;
        let mut cmd = Command::new(cmd_str);
        cmd.args(&cfg.args)
            .envs(&cfg.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("mcp server '{name}' spawn failed: {e}"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| format!("mcp server '{name}': missing stdout"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| format!("mcp server '{name}': missing stdin"))?;
        let mut transport = StdioTransport::new(BufReader::new(stdout), stdin);
        transport.initialize().await?;
        Ok(Self {
            name,
            next_id: AtomicU64::new(2),
            transport: McpTransport::Stdio(Mutex::new(transport)),
            _child: Some(Mutex::new(child)),
        })
    }

    async fn connect_http(name: String, cfg: &McpServerConfig) -> Result<Self, String> {
        let url = cfg
            .url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("mcp server '{name}': missing url"))?
            .to_string();
        let transport = HttpMcpTransport::new(url, cfg.headers.clone());
        let _ = transport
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
        let _ = transport.notify("notifications/initialized").await;
        Ok(Self {
            name,
            next_id: AtomicU64::new(2),
            transport: McpTransport::Http(transport),
            _child: None,
        })
    }

    async fn rpc(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        match &self.transport {
            McpTransport::Stdio(m) => m.lock().await.request(id, method, params).await,
            McpTransport::Http(h) => h.request(id, method, params).await,
        }
    }

    async fn list_tools(&self) -> Result<Vec<Value>, String> {
        let res = self.rpc("tools/list", json!({})).await?;
        Ok(res
            .get("tools")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default())
    }

    async fn call_tool(&self, remote_name: &str, args: &Value) -> Result<Value, String> {
        let res = self
            .rpc(
                "tools/call",
                json!({
                    "name": remote_name,
                    "arguments": args
                }),
            )
            .await?;
        Ok(format_mcp_tool_result(&res))
    }
}

pub fn format_mcp_tool_result(res: &Value) -> Value {
    let is_error = res.get("isError").and_then(|v| v.as_bool()) == Some(true);
    let mut text_parts = Vec::new();
    if let Some(content) = res.get("content").and_then(|v| v.as_array()) {
        for block in content {
            if let Some(t) = block.get("text").and_then(|v| v.as_str()) {
                if !t.is_empty() {
                    text_parts.push(t.to_string());
                }
            }
        }
    }
    json!({
        "ok": !is_error,
        "text": text_parts.join("\n"),
        "raw": res
    })
}

pub fn sanitize_mcp_ident(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push('_');
        }
    }
    out.trim_matches('_').to_string()
}

pub fn namespaced_mcp_tool_name(server: &str, tool: &str) -> String {
    let s = sanitize_mcp_ident(server);
    let t = sanitize_mcp_ident(tool);
    let full = format!("mcp_{s}_{t}");
    if full.len() <= MCP_MAX_TOOL_NAME_LEN {
        full
    } else {
        full.chars().take(MCP_MAX_TOOL_NAME_LEN).collect()
    }
}

pub use mayphus::types::{normalize_mcp_input_schema, normalize_tool_schema};

const MAX_STDIO_MCP_RETRIES: u8 = 3;

#[derive(Default, Clone)]
pub struct McpManager {
    tools: Arc<StdRwLock<HashMap<String, RegisteredMcpTool>>>,
    decls: Arc<StdRwLock<Vec<Value>>>,
    server_count: Arc<AtomicUsize>,
    pending: Arc<Mutex<Vec<(String, McpServerConfig, u8)>>>,
}

impl McpManager {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.decls.read().map(|d| d.is_empty()).unwrap_or(true)
    }

    pub async fn has_pending(&self) -> bool {
        !self.pending.lock().await.is_empty()
    }

    pub fn server_count(&self) -> usize {
        self.server_count.load(Ordering::Relaxed)
    }

    pub fn tool_decls(&self) -> Vec<Value> {
        self.decls.read().map(|d| d.clone()).unwrap_or_default()
    }

    pub fn has_tool(&self, name: &str) -> bool {
        self.tools
            .read()
            .map(|t| t.contains_key(name))
            .unwrap_or(false)
    }

    pub async fn call_tool(&self, name: &str, args: &Value) -> Result<Value, String> {
        let entry = {
            let map = self
                .tools
                .read()
                .map_err(|_| "mcp tools lock poisoned".to_string())?;
            map.get(name)
                .cloned()
                .ok_or_else(|| format!("unknown mcp tool: {name}"))?
        };
        entry.client.call_tool(&entry.remote_name, args).await
    }

    async fn connect_and_register_server(
        &self,
        server_name: &str,
        scfg: &McpServerConfig,
    ) -> Result<Vec<Value>, String> {
        let client_res = if scfg
            .url
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty())
        {
            McpClient::connect_http(server_name.to_string(), scfg).await
        } else {
            McpClient::connect_stdio(server_name.to_string(), scfg).await
        };
        let client = Arc::new(client_res?);
        let remote_tools = client.list_tools().await?;

        let mut new_decls = Vec::new();
        let mut filtered = 0usize;
        {
            let mut tools_map = self
                .tools
                .write()
                .map_err(|_| "mcp tools lock poisoned".to_string())?;
            let mut decls = self
                .decls
                .write()
                .map_err(|_| "mcp decls lock poisoned".to_string())?;
            for rt in remote_tools {
                let Some(remote_name) = rt.get("name").and_then(|v| v.as_str()) else {
                    continue;
                };
                let full_name = namespaced_mcp_tool_name(server_name, remote_name);
                if !mcp_tool_allowed(scfg, remote_name, &full_name) {
                    filtered += 1;
                    continue;
                }
                if tools_map.contains_key(&full_name) {
                    continue;
                }
                let description = rt
                    .get("description")
                    .and_then(|v| v.as_str())
                    .unwrap_or(remote_name);
                let parameters = normalize_mcp_input_schema(rt.get("inputSchema"));
                let mut decl = json!({
                    "name": full_name,
                    "description": description,
                    "parameters": parameters
                });
                if mcp_tool_is_direct(scfg, remote_name, &full_name) {
                    decl["directVoice"] = json!(true);
                }
                decls.push(decl.clone());
                new_decls.push(decl);
                tools_map.insert(
                    full_name,
                    RegisteredMcpTool {
                        client: client.clone(),
                        remote_name: remote_name.to_string(),
                    },
                );
            }
        }
        self.server_count.fetch_add(1, Ordering::Relaxed);
        let added = new_decls.len();
        if filtered > 0 {
            info!(
                "mcp server '{}' ready ({added} tools, filtered {filtered})",
                client.name
            );
        } else {
            info!("mcp server '{}' ready ({added} tools)", client.name);
        }
        Ok(new_decls)
    }

    pub async fn load_from_dir(data_dir: &Path) -> Self {
        let path = data_dir.join("mcp.json");
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return Self::empty();
        };
        let cfg: McpConfigFile = match serde_json::from_str(&raw) {
            Ok(c) => c,
            Err(e) => {
                warn!("failed to parse {}: {e}", path.display());
                return Self::empty();
            }
        };

        let mgr = Self::empty();
        let mut servers: Vec<(String, McpServerConfig)> = cfg.mcp_servers.into_iter().collect();
        servers.sort_by(|a, b| a.0.cmp(&b.0));

        let mut failed = Vec::new();
        for (server_name, scfg) in servers {
            if scfg.disabled {
                continue;
            }
            if let Err(err) = mgr.connect_and_register_server(&server_name, &scfg).await {
                warn!("mcp server '{server_name}' connect failed (will retry): {err}");
                failed.push((server_name, scfg, 0));
            }
        }
        if !failed.is_empty() {
            *mgr.pending.lock().await = failed;
        }
        mgr
    }

    pub async fn retry_pending(&self) -> Vec<Value> {
        let batch = {
            let mut guard = self.pending.lock().await;
            if guard.is_empty() {
                return Vec::new();
            }
            std::mem::take(&mut *guard)
        };
        let mut newly_added = Vec::new();
        let mut still_pending = Vec::new();
        for (server_name, scfg, attempts) in batch {
            match self.connect_and_register_server(&server_name, &scfg).await {
                Ok(decls) => newly_added.extend(decls),
                Err(err) => {
                    let next_attempts = attempts.saturating_add(1);
                    let is_http = scfg
                        .url
                        .as_deref()
                        .map(str::trim)
                        .is_some_and(|s| !s.is_empty());
                    if !is_http && next_attempts >= MAX_STDIO_MCP_RETRIES {
                        warn!("mcp server '{server_name}' (stdio) failed {next_attempts} retries; giving up: {err}");
                    } else {
                        warn!("mcp server '{server_name}' retry failed: {err}");
                        still_pending.push((server_name, scfg, next_attempts));
                    }
                }
            }
        }
        if !still_pending.is_empty() {
            let mut guard = self.pending.lock().await;
            guard.extend(still_pending);
        }
        newly_added
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    #[test]
    fn normalizes_mcp_tool_names_and_schemas() {
        assert_eq!(
            namespaced_mcp_tool_name("my-server", "fetch.page"),
            "mcp_my_server_fetch_page"
        );
        let long_name = namespaced_mcp_tool_name("a-very-long-server-name", "and_an_extremely_long_remote_tool_name_here");
        assert!(long_name.len() <= MCP_MAX_TOOL_NAME_LEN);

        let schema = normalize_mcp_input_schema(Some(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "url": { "type": "string", "description": "Target URL" },
                "tags": { "type": "array", "items": { "type": ["string", "null"] } }
            },
            "required": ["url"]
        })));
        assert_eq!(schema["type"], "OBJECT");
        assert!(schema.get("$schema").is_none());
        assert!(schema.get("additionalProperties").is_none());
        assert_eq!(schema["properties"]["url"]["type"], "STRING");
        assert_eq!(schema["properties"]["tags"]["type"], "ARRAY");
        assert_eq!(schema["properties"]["tags"]["items"]["type"], "STRING");
        assert_eq!(schema["required"], json!(["url"]));
    }

    #[test]
    fn normalizes_home_assistant_anyof_oneof_and_typeless_schemas() {
        let ha_live_ctx = normalize_mcp_input_schema(Some(&json!({
            "type": "object",
            "properties": {
                "domain": {
                    "description": "Filter entities by domain",
                    "anyOf": [
                        { "type": "string" },
                        { "type": "array", "items": { "type": "string" } },
                        { "type": "null" }
                    ]
                },
                "area": {
                    "anyOf": [{ "type": "string" }, { "type": "null" }]
                },
                "percentage": {
                    "description": "Fan speed percentage",
                    "anyOf": [{ "type": "integer" }, { "type": "number" }, { "type": "null" }]
                },
                "mode": {
                    "description": "Preset mode",
                    "oneOf": [{ "type": "null" }, { "enum": ["eco", "boost"] }]
                },
                "state": {
                    "enum": ["on", "off"]
                },
                "unknown_param": {}
            }
        })));
        let props = &ha_live_ctx["properties"];
        assert_eq!(props["domain"]["type"], "STRING");
        assert_eq!(props["domain"]["description"], "Filter entities by domain");
        assert_eq!(props["area"]["type"], "STRING");
        assert_eq!(props["percentage"]["type"], "INTEGER");
        assert_eq!(props["percentage"]["description"], "Fan speed percentage");
        assert_eq!(props["mode"]["type"], "STRING");
        assert_eq!(props["mode"]["description"], "Preset mode");
        assert_eq!(props["mode"]["enum"], json!(["eco", "boost"]));
        assert_eq!(props["state"]["type"], "STRING");
        assert_eq!(props["state"]["enum"], json!(["on", "off"]));
        assert_eq!(props["unknown_param"]["type"], "STRING");
        assert!(props["unknown_param"].get("properties").is_none());
    }

    #[tokio::test]
    async fn stdio_transport_initialize_list_and_call_over_duplex() {
        let (client_io, server_io) = tokio::io::duplex(4096);
        let (c_read, c_write) = tokio::io::split(client_io);
        let (s_read, mut s_write) = tokio::io::split(server_io);

        let server_task = tokio::spawn(async move {
            let mut reader = BufReader::new(s_read);
            let mut line = String::new();
            while reader.read_line(&mut line).await.unwrap() > 0 {
                let req: Value = serde_json::from_str(line.trim()).unwrap();
                line.clear();
                let method = req["method"].as_str().unwrap_or("");
                let id = req.get("id").and_then(|v| v.as_u64());
                match method {
                    "initialize" => {
                        let resp = json!({
                            "jsonrpc": "2.0",
                            "id": id.unwrap(),
                            "result": { "protocolVersion": MCP_PROTOCOL_VERSION, "capabilities": { "tools": {} } }
                        });
                        // Emit a notification first to verify request() ignores non-matching lines.
                        let notif = json!({ "jsonrpc": "2.0", "method": "notifications/message", "params": {} });
                        s_write.write_all(format!("{notif}\n{resp}\n").as_bytes()).await.unwrap();
                    }
                    "notifications/initialized" => {}
                    "tools/list" => {
                        let resp = json!({
                            "jsonrpc": "2.0",
                            "id": id.unwrap(),
                            "result": {
                                "tools": [{
                                    "name": "ping",
                                    "description": "Echo a message",
                                    "inputSchema": {
                                        "type": "object",
                                        "properties": { "msg": { "type": "string" } },
                                        "required": ["msg"]
                                    }
                                }]
                            }
                        });
                        s_write.write_all(format!("{resp}\n").as_bytes()).await.unwrap();
                    }
                    "tools/call" => {
                        let msg = req["params"]["arguments"]["msg"].as_str().unwrap_or("");
                        let resp = json!({
                            "jsonrpc": "2.0",
                            "id": id.unwrap(),
                            "result": {
                                "content": [{ "type": "text", "text": format!("pong:{msg}") }],
                                "isError": false
                            }
                        });
                        s_write.write_all(format!("{resp}\n").as_bytes()).await.unwrap();
                    }
                    _ => {}
                }
            }
        });

        let mut transport = StdioTransport::new(BufReader::new(c_read), c_write);
        transport.initialize().await.expect("initialize");
        let list = transport.request(2, "tools/list", json!({})).await.expect("tools/list");
        assert_eq!(list["tools"][0]["name"], "ping");
        let call = transport
            .request(3, "tools/call", json!({ "name": "ping", "arguments": { "msg": "hi" } }))
            .await
            .expect("tools/call");
        let formatted = format_mcp_tool_result(&call);
        assert_eq!(formatted["ok"], true);
        assert_eq!(formatted["text"], "pong:hi");

        drop(transport);
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn http_transport_supports_sse_and_session_header() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server_task = tokio::spawn(async move {
            for i in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = tokio::io::AsyncReadExt::read(&mut sock, &mut buf).await.unwrap();
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let body = req_str.split("\r\n\r\n").nth(1).unwrap_or("{}");
                let val: Value = serde_json::from_str(body).unwrap_or_else(|_| json!({}));
                let method = val["method"].as_str().unwrap_or("");
                let id = val.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
                let resp = if i == 0 || method == "initialize" {
                    let sse = format!(
                        "event: message\ndata: {}\n\n",
                        json!({ "jsonrpc": "2.0", "id": id, "result": { "protocolVersion": MCP_PROTOCOL_VERSION } })
                    );
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nMcp-Session-Id: sess-42\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                        sse.len()
                    )
                } else if method == "notifications/initialized" {
                    "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                } else {
                    assert!(req_str.to_ascii_lowercase().contains("mcp-session-id: sess-42"));
                    let body_out = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "tools": [{ "name": "status", "description": "Check status" }] }
                    })
                    .to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_out}",
                        body_out.len()
                    )
                };
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let cfg = McpServerConfig {
            command: None,
            args: vec![],
            env: HashMap::new(),
            url: Some(format!("http://{addr}/mcp")),
            headers: HashMap::new(),
            disabled: false,
            allow_tools: vec![],
            deny_tools: vec![],
            direct_tools: vec![],
        };
        let client = McpClient::connect_http("demo".into(), &cfg)
            .await
            .expect("http connect");
        let tools = client.list_tools().await.expect("list tools");
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], "status");
        let _ = server_task.await;
    }

    #[test]
    fn filters_mcp_tools_with_allow_and_deny_patterns() {
        let cfg: McpServerConfig = serde_json::from_value(json!({
            "url": "http://127.0.0.1:8123/api/mcp",
            "allowTools": ["intent__*", "light__HassLightSet", "mcp_ha_frigate_query"],
            "denyTools": ["intent__HassCancelAllTimers"]
        }))
        .expect("parse mcp server cfg");

        assert!(mcp_tool_allowed(&cfg, "intent__HassTurnOn", "mcp_ha_intent_HassTurnOn"));
        assert!(!mcp_tool_allowed(&cfg, "intent__HassCancelAllTimers", "mcp_ha_intent_HassCancelAllTimers"));
        assert!(mcp_tool_allowed(&cfg, "light__HassLightSet", "mcp_ha_light_HassLightSet"));
        assert!(mcp_tool_allowed(&cfg, "frigate_query", "mcp_ha_frigate_query"));
        assert!(!mcp_tool_allowed(&cfg, "config__delete_area", "mcp_ha_config_delete_area"));
    }

    #[test]
    fn marks_direct_voice_mcp_tools() {
        let cfg: McpServerConfig = serde_json::from_value(json!({
            "url": "http://127.0.0.1:8123/api/mcp",
            "allowTools": ["intent__*"],
            "directTools": ["intent__HassTurnOn", "intent__HassTurnOff"]
        }))
        .expect("parse mcp server cfg");

        assert!(mcp_tool_is_direct(&cfg, "intent__HassTurnOn", "mcp_ha_intent__hassturnon"));
        assert!(mcp_tool_is_direct(&cfg, "intent__HassTurnOff", "mcp_ha_intent__hassturnoff"));
        assert!(!mcp_tool_is_direct(&cfg, "intent__HassGetState", "mcp_ha_intent__hassgetstate"));
    }

    #[tokio::test]
    async fn retries_pending_http_server_and_registers_tools() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let scfg = McpServerConfig {
            command: None,
            args: vec![],
            env: HashMap::new(),
            url: Some(format!("http://{addr}/mcp")),
            headers: HashMap::new(),
            disabled: false,
            allow_tools: vec![],
            deny_tools: vec![],
            direct_tools: vec![],
        };
        let mgr = McpManager::empty();
        mgr.pending.lock().await.push(("late".into(), scfg, 0));
        assert!(mgr.has_pending().await);
        assert!(mgr.is_empty());

        let server_task = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = tokio::io::AsyncReadExt::read(&mut sock, &mut buf).await.unwrap();
                let req_text = String::from_utf8_lossy(&buf[..n]);
                let body = req_text.split("\r\n\r\n").nth(1).unwrap_or("{}");
                let msg: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let resp = match msg["method"].as_str().unwrap_or("") {
                    "initialize" => {
                        let b = json!({
                            "jsonrpc": "2.0",
                            "id": msg["id"],
                            "result": { "protocolVersion": MCP_PROTOCOL_VERSION, "capabilities": { "tools": {} } }
                        })
                        .to_string();
                        format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{b}", b.len())
                    }
                    "notifications/initialized" => {
                        "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n".to_string()
                    }
                    "tools/list" => {
                        let b = json!({
                            "jsonrpc": "2.0",
                            "id": msg["id"],
                            "result": { "tools": [{ "name": "ping", "description": "Ping", "inputSchema": { "type": "object" } }] }
                        })
                        .to_string();
                        format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{b}", b.len())
                    }
                    _ => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_string(),
                };
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let added = mgr.retry_pending().await;
        assert_eq!(added.len(), 1);
        assert_eq!(added[0]["name"], "mcp_late_ping");
        assert!(mgr.has_tool("mcp_late_ping"));
        assert!(!mgr.has_pending().await);
        assert_eq!(mgr.server_count(), 1);
        let _ = server_task.await;
    }

    #[test]
    fn validates_mcp_config_json() {
        assert!(validate_mcp_config_json("{not json").is_err());
        assert!(validate_mcp_config_json(r#"{"mcpServers":"bad"}"#).is_err());
        let ok = validate_mcp_config_json(
            r#"{"mcpServers":{"cal":{"url":"http://127.0.0.1:8080/mcp"}}}"#,
        )
        .expect("valid mcp json");
        assert!(ok.contains("mcpServers"));
        assert!(ok.contains("http://127.0.0.1:8080/mcp"));
    }
}

pub fn routes() -> axum::Router<mayphus::node::AppState> {
    axum::Router::new().route(
        "/api/mcp/config",
        axum::routing::get(handle_mcp_config_get).post(handle_mcp_config_save),
    )
}

pub async fn handle_mcp_config_get(
    axum::extract::State(state): axum::extract::State<mayphus::node::AppState>,
) -> axum::response::Response {
    use axum::{http::StatusCode, response::IntoResponse, Json};
    let path = state.config.data_dir.join("mcp.json");
    let content = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| "{\n  \"mcpServers\": {}\n}\n".to_string());
    let loaded_tools = state
        .local_tools_snapshot()
        .iter()
        .filter(|t| {
            t.get("name")
                .and_then(|v| v.as_str())
                .is_some_and(|n| n.starts_with("mcp_"))
        })
        .count();
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "content": content,
            "loadedTools": loaded_tools,
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
pub struct McpConfigSaveRequest {
    pub content: String,
}

pub fn validate_mcp_config_json(raw: &str) -> Result<String, String> {
    let parsed: McpConfigFile =
        serde_json::from_str(raw).map_err(|e| format!("invalid mcp.json: {e}"))?;
    let val: Value = serde_json::from_str(raw).map_err(|e| format!("invalid JSON: {e}"))?;
    let _ = parsed;
    serde_json::to_string_pretty(&val)
        .map(|s| s + "\n")
        .map_err(|e| format!("format json: {e}"))
}

pub async fn handle_mcp_config_save(
    axum::extract::State(state): axum::extract::State<mayphus::node::AppState>,
    axum::Json(req): axum::Json<McpConfigSaveRequest>,
) -> axum::response::Response {
    use axum::{http::StatusCode, response::IntoResponse, Json};
    let formatted = match validate_mcp_config_json(&req.content) {
        Ok(s) => s,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": e })),
            )
                .into_response();
        }
    };
    let path = state.config.data_dir.join("mcp.json");
    if let Err(e) = std::fs::create_dir_all(&state.config.data_dir) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response();
    }
    if let Err(e) = std::fs::write(&path, formatted) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response();
    }
    mayphus::config::set_mode_600(&path);
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "restartRecommended": true })),
    )
        .into_response()
}

pub async fn attach(opts: &mut mayphus::NodeRunOptions) {
    opts.extra_protected_routes.push(routes());
    let mcp = McpManager::load_from_dir(&opts.config.data_dir).await;
    let has_pending_mcp = mcp.has_pending().await;
    if !mcp.is_empty() || has_pending_mcp {
        let existing: std::collections::HashSet<String> = opts
            .local_tools
            .iter()
            .filter_map(|t| t.get("name").and_then(|v| v.as_str()).map(String::from))
            .collect();
        let mut added = 0usize;
        for decl in mcp.tool_decls() {
            if let Some(name) = decl.get("name").and_then(|v| v.as_str()) {
                if !existing.contains(name) {
                    opts.local_tools.push(decl.clone());
                    added += 1;
                }
            }
        }
        if added > 0 {
            info!(
                "loaded {added} MCP tools from {} servers",
                mcp.server_count()
            );
        }
        let base_exec = opts.tool_executor.take();
        let mcp_exec = mcp.clone();
        let wrapped: mayphus::node::ToolExecutor = Arc::new(move |name: String, args: Value| {
            let mcp_bg = mcp_exec.clone();
            let base = base_exec.clone();
            Box::pin(async move {
                if mcp_bg.has_tool(&name) {
                    return mcp_bg.call_tool(&name, &args).await;
                }
                if let Some(exec) = base {
                    return exec(name, args).await;
                }
                Err(format!("Unknown local tool: {name}"))
            })
        });
        opts.tool_executor = Some(wrapped);
    }
    if has_pending_mcp {
        let mcp_retry = mcp.clone();
        opts.on_start.push(Box::new(move |state_retry| {
            tokio::spawn(async move {
                let delays = [5u64, 10, 20, 30, 60, 120, 300];
                let mut attempt = 0usize;
                loop {
                    let secs = delays[attempt.min(delays.len() - 1)];
                    attempt = attempt.saturating_add(1);
                    tokio::time::sleep(Duration::from_secs(secs)).await;
                    let added = mcp_retry.retry_pending().await;
                    if !added.is_empty() {
                        let count = state_retry.add_local_tools(added);
                        info!("background MCP retry registered {count} new tools");
                        mayphus::mesh::broadcast_peers_snapshot(&state_retry).await;
                        mayphus::mesh::refresh_outbound_registrations(&state_retry).await;
                    }
                    if !mcp_retry.has_pending().await {
                        break;
                    }
                }
            });
        }));
    }
}
