//! Cost estimation. Claude prices come from the published Claude Haiku 5.5
//! rate card (prompts up to 100K tokens); speech prices are configurable
//! because provider pricing changes. Always treat these as estimates.

use crate::claude::Usage;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Pricing {
    pub input_per_mtok: f64,
    pub output_per_mtok: f64,
    pub cache_read_mult: f64,
    pub cache_write_mult: f64,
    /// Web search, USD per search.
    pub web_search: f64,
    /// Deepgram Nova-3 streaming STT, USD per audio minute.
    pub stt_per_min: f64,
    /// Deepgram Flux (English) streaming STT, USD per audio minute.
    pub flux_per_min: f64,
    /// Deepgram keyterm prompting add-on, USD per audio minute.
    pub keyterm_per_min: f64,
    /// Deepgram Aura TTS, USD per 1,000 characters (verify current pricing).
    pub tts_per_1k_chars: f64,
}

impl Default for Pricing {
    fn default() -> Self {
        // Claude Haiku 5.5 (prompts up to 100K tokens): $0.10 / $0.50 per MTok;
        // cache reads 0.1x, 5-minute cache writes 1.25x. Deepgram pay-as-you-go
        // (deepgram.com/pricing, December 2026, marked as promotional): Flux
        // English $0.0065/min, Nova-3 $0.0048/min, keyterm prompting $0.0013/min;
        // billed per second of processed audio.
        Pricing { input_per_mtok: 0.10, output_per_mtok: 0.50, cache_read_mult: 0.1, cache_write_mult: 1.25, web_search: 0.01, stt_per_min: 0.0048, flux_per_min: 0.0065, keyterm_per_min: 0.0013, tts_per_1k_chars: 0.030 }
    }
}

impl Pricing {
    pub fn llm(&self, u: &Usage) -> f64 {
        (u.input_tokens as f64 * self.input_per_mtok
            + u.cache_read_input_tokens as f64 * self.input_per_mtok * self.cache_read_mult
            + u.cache_creation_input_tokens as f64 * self.input_per_mtok * self.cache_write_mult
            + u.output_tokens as f64 * self.output_per_mtok)
            / 1e6
            + u.web_searches as f64 * self.web_search
    }
    /// Speech cost: STT minutes at the engine's rate (plus the keyterm add-on
    /// when keyterms are sent) and TTS characters.
    pub fn speech(&self, stt_seconds: f64, tts_chars: u64, flux: bool, keyterms: bool) -> f64 {
        let per_min = if flux { self.flux_per_min } else { self.stt_per_min } + if keyterms { self.keyterm_per_min } else { 0.0 };
        stt_seconds / 60.0 * per_min + tts_chars as f64 / 1000.0 * self.tts_per_1k_chars
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn haiku_math() {
        let p = Pricing::default();
        let u = Usage { input_tokens: 1_000_000, output_tokens: 1_000_000, cache_creation_input_tokens: 0, cache_read_input_tokens: 0, ..Default::default() };
        assert!((p.llm(&u) - 0.60).abs() < 1e-9);
        let u = Usage { input_tokens: 0, output_tokens: 0, cache_creation_input_tokens: 0, cache_read_input_tokens: 1_000_000, ..Default::default() };
        assert!((p.llm(&u) - 0.01).abs() < 1e-9);
        let u = Usage { input_tokens: 0, output_tokens: 0, cache_creation_input_tokens: 1_000_000, cache_read_input_tokens: 0, ..Default::default() };
        assert!((p.llm(&u) - 0.125).abs() < 1e-9);
        // One minute of Flux with keyterms: 0.0065 + 0.0013.
        assert!((p.speech(60.0, 0, true, true) - 0.0078).abs() < 1e-9);
        assert!((p.speech(60.0, 0, false, false) - 0.0048).abs() < 1e-9);
    }
}
