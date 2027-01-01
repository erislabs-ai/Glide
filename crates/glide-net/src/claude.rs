//! Claude Messages API over streaming HTTPS.

use glide_core::agent::{Llm, LlmError};
use glide_core::cancel::CancelToken;
use glide_core::claude::API_VERSION;
use serde_json::Value;
use std::io::Read;

pub struct ClaudeClient {
    pub url: String,
    pub api_key: String,
}

impl ClaudeClient {
    pub fn new(url: impl Into<String>, api_key: impl Into<String>) -> Self {
        ClaudeClient { url: url.into(), api_key: api_key.into() }
    }

    /// Open (and pool) the TLS connection before it is needed, e.g. when the
    /// user starts speaking. Uses the free models endpoint.
    pub fn prewarm(&self) {
        let models = self.url.replace("/v1/messages", "/v1/models?limit=1");
        let _ = crate::http().get(&models).header("x-api-key", &self.api_key).header("anthropic-version", API_VERSION).call().map(|mut r| {
            let _ = r.body_mut().read_to_vec();
        });
    }

    /// One non-streamed request (used for the cache pre-warm); returns the
    /// response's `usage`.
    pub fn send_once(&self, body: &Value) -> Result<glide_core::claude::Usage, String> {
        let bytes = serde_json::to_vec(body).map_err(|e| e.to_string())?;
        let mut resp = crate::http()
            .post(&self.url)
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", API_VERSION)
            .header("content-type", "application/json")
            .send(&bytes[..])
            .map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let text = resp.body_mut().read_to_string().unwrap_or_default();
        if status != 200 {
            return Err(format!("{status}: {}", text.chars().take(300).collect::<String>()));
        }
        let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        Ok(glide_core::claude::Usage::from_json(&v["usage"]))
    }
}

impl Llm for ClaudeClient {
    fn stream(&self, body: &Value, cancel: &CancelToken, on_chunk: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), LlmError> {
        if cancel.is_cancelled() {
            return Err(LlmError::Cancelled);
        }
        let bytes = serde_json::to_vec(body).map_err(|e| LlmError::Network(e.to_string()))?;
        let mut resp = crate::http()
            .post(&self.url)
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", API_VERSION)
            .header("content-type", "application/json")
            .header("accept", "text/event-stream")
            .send(&bytes[..])
            .map_err(|e| LlmError::Network(e.to_string()))?;
        let status = resp.status().as_u16();
        if status != 200 {
            let body = resp.body_mut().read_to_string().unwrap_or_default();
            return Err(LlmError::Http { status, body });
        }
        let mut reader = resp.body_mut().as_reader();
        let mut buf = [0u8; 4096];
        loop {
            if cancel.is_cancelled() {
                return Err(LlmError::Cancelled);
            }
            match reader.read(&mut buf) {
                Ok(0) => return Ok(()),
                Ok(n) => {
                    if !on_chunk(&buf[..n]) {
                        return Err(LlmError::Cancelled);
                    }
                }
                Err(e) => return Err(LlmError::Network(e.to_string())),
            }
        }
    }
}
