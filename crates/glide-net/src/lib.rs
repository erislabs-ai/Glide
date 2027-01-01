//! Network transports. Everything is blocking I/O on dedicated threads: no
//! async runtime, a few hundred KB of code, and nothing runs while idle.
//!
//! TLS uses the operating system (SChannel on Windows) via native-tls, so
//! there is no bundled crypto and certificates come from the Windows store.

pub mod claude;
pub mod flux;
pub mod local;
pub mod stt;
pub mod tts;
pub mod ws;

use std::sync::OnceLock;
use std::time::Duration;

/// One shared HTTP agent so TLS connections to api.anthropic.com and
/// api.deepgram.com are pooled and reused across requests (no handshake on
/// the critical path after the first request, or after `prewarm`).
pub fn http() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
        let tls = TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build();
        ureq::Agent::config_builder()
            .tls_config(tls)
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(8)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            .max_idle_age(Duration::from_secs(90))
            .user_agent("glide-by-yune/0.1")
            .build()
            .new_agent()
    })
}
