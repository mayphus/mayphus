use reqwest::{Client, RequestBuilder};
use serde_json::Value;
use std::time::Duration;

#[derive(Clone)]
pub struct NodeClient {
    pub http: Client,
    pub base_url: String,
    pub token: String,
}

impl NodeClient {
    pub fn new(base_url: String, token: String, timeout_secs: u64) -> Result<Self, String> {
        let http = Client::builder()
            .timeout(Duration::from_secs(timeout_secs))
            .build()
            .map_err(|e| format!("http client: {e}"))?;
        Ok(Self {
            http,
            base_url: base_url.trim_end_matches('/').to_string(),
            token,
        })
    }

    fn apply_auth(&self, req: RequestBuilder) -> RequestBuilder {
        if self.token.is_empty() {
            req
        } else {
            req.bearer_auth(&self.token)
        }
    }

    pub async fn get_json(&self, path: &str) -> Result<Value, String> {
        let url = format!("{}{path}", self.base_url);
        let res = self
            .apply_auth(self.http.get(&url))
            .send()
            .await
            .map_err(|e| format!("GET {url} failed: {e}"))?;
        let status = res.status();
        if !status.is_success() {
            return Err(format!("GET {url} HTTP {status}"));
        }
        res.json()
            .await
            .map_err(|e| format!("invalid {path} JSON: {e}"))
    }

    pub async fn post_json(&self, path: &str, body: Option<&Value>) -> Result<Value, String> {
        let url = format!("{}{path}", self.base_url);
        let mut req = self.apply_auth(self.http.post(&url));
        if let Some(b) = body {
            req = req.json(b);
        }
        let res = req
            .send()
            .await
            .map_err(|e| format!("POST {url} failed: {e}"))?;
        let status = res.status();
        let text = res.text().await.unwrap_or_default();
        if !status.is_success() {
            let detail = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v.get("error").and_then(Value::as_str).map(String::from))
                .unwrap_or(text);
            return Err(format!("POST {url} HTTP {status}: {detail}"));
        }
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).map_err(|e| format!("invalid {path} JSON: {e}"))
    }
}
