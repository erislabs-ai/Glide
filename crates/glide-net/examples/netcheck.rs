//! Connectivity check without spending money: uses an invalid key on purpose
//! and expects 401s. `cargo run -p glide-net --example netcheck`
use glide_core::agent::{Llm, LlmError};
use glide_core::cancel::CancelToken;
use std::time::Instant;

fn main() {
    let key = std::env::var("ANTHROPIC_API_KEY").unwrap_or_else(|_| "sk-ant-invalid".into());
    let c = glide_net::claude::ClaudeClient::new(glide_core::claude::API_URL, key);
    let body = glide_core::claude::build_request(&Default::default(), "test", &[serde_json::json!({"role":"user","content":[{"type":"text","text":"hi"}]})]);
    for i in 0..2 {
        let t = Instant::now();
        let r = c.stream(&body, &CancelToken::never(), &mut |b| {
            print!("{}", String::from_utf8_lossy(b));
            true
        });
        match r {
            Err(LlmError::Http { status, body }) => println!("claude #{i}: HTTP {status} in {} ms: {}", t.elapsed().as_millis(), &body[..body.len().min(160)]),
            other => println!("claude #{i}: {other:?} in {} ms", t.elapsed().as_millis()),
        }
    }
    let dg = std::env::var("DEEPGRAM_API_KEY").unwrap_or_else(|_| "invalid".into());
    let t = Instant::now();
    let s = glide_net::stt::SttSession::start(glide_net::stt::SttConfig { api_key: dg, model: "nova-3".into(), language: "en".into(), sample_rate: 16000, keyterms: vec![] });
    match s.events.recv_timeout(std::time::Duration::from_secs(15)) {
        Ok(e) => println!("deepgram stt: {e:?} in {} ms", t.elapsed().as_millis()),
        Err(e) => println!("deepgram stt: timeout {e}"),
    }
}
