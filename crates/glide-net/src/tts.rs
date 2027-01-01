//! Deepgram Aura text-to-speech over streaming HTTP. Each speakable chunk is
//! one request on a pooled (already-handshaken) connection; audio is handed to
//! the player as bytes arrive, so playback starts before synthesis finishes.

use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct TtsConfig {
    pub api_key: String,
    pub voice: String,
    pub sample_rate: u32,
}

impl TtsConfig {
    pub fn url(&self) -> String {
        format!("https://api.deepgram.com/v1/speak?model={}&encoding=linear16&sample_rate={}&container=none", self.voice, self.sample_rate)
    }
}

/// Stream `text` as 16-bit mono PCM. Stops early when `gen` no longer equals
/// `my_gen` (barge-in). Returns the number of characters billed.
pub fn speak(cfg: &TtsConfig, text: &str, gen: &Arc<AtomicU64>, my_gen: u64, on_pcm: &mut dyn FnMut(&[i16])) -> Result<usize, String> {
    let body = serde_json::json!({ "text": text }).to_string();
    let mut resp = crate::http()
        .post(&cfg.url())
        .header("Authorization", &format!("Token {}", cfg.api_key))
        .header("content-type", "application/json")
        .send(body.as_bytes())
        .map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    if status != 200 {
        return Err(format!("TTS error {status}: {}", resp.body_mut().read_to_string().unwrap_or_default()));
    }
    let mut r = resp.body_mut().as_reader();
    let mut buf = [0u8; 4096];
    let mut carry: Option<u8> = None;
    let mut pcm: Vec<i16> = Vec::with_capacity(2048);
    loop {
        if gen.load(Ordering::SeqCst) != my_gen {
            return Ok(text.len());
        }
        let n = r.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        pcm.clear();
        let mut bytes = &buf[..n];
        if let Some(lo) = carry.take() {
            pcm.push(i16::from_le_bytes([lo, bytes[0]]));
            bytes = &bytes[1..];
        }
        let mut it = bytes.chunks_exact(2);
        for c in &mut it {
            pcm.push(i16::from_le_bytes([c[0], c[1]]));
        }
        if let [b] = it.remainder() {
            carry = Some(*b);
        }
        on_pcm(&pcm);
    }
    Ok(text.len())
}

/// Warm the pooled connection to api.deepgram.com (a 401/400 still opens TLS).
pub fn prewarm(cfg: &TtsConfig) {
    let _ = crate::http().get("https://api.deepgram.com/v1/projects").header("Authorization", &format!("Token {}", cfg.api_key)).call().map(|mut r| {
        let _ = r.body_mut().read_to_vec();
    });
}
