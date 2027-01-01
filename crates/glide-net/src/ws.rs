//! Minimal blocking WebSocket client over native-tls with optional HTTP
//! CONNECT proxy support (honours HTTPS_PROXY), used for Deepgram streaming.

use native_tls::TlsConnector;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;
use tungstenite::client::IntoClientRequest;
use tungstenite::{Message, WebSocket};

pub type Ws = WebSocket<native_tls::TlsStream<TcpStream>>;

fn proxy_for(host: &str) -> Option<(String, u16)> {
    let p = std::env::var("HTTPS_PROXY").or_else(|_| std::env::var("https_proxy")).ok()?;
    if let Ok(np) = std::env::var("NO_PROXY").or_else(|_| std::env::var("no_proxy")) {
        if np.split(',').any(|d| {
            let d = d.trim().trim_start_matches('.');
            !d.is_empty() && (host == d || host.ends_with(&format!(".{d}")))
        }) {
            return None;
        }
    }
    let p = p.trim_start_matches("http://").trim_start_matches("https://");
    let p = p.rsplit('@').next()?.trim_end_matches('/');
    let (h, port) = p.rsplit_once(':').map(|(h, pt)| (h.to_string(), pt.parse().unwrap_or(80))).unwrap_or((p.to_string(), 80));
    Some((h, port))
}

/// Connect to `wss://host/path?query` with extra headers. The socket gets a
/// short read timeout so one thread can interleave sending and receiving.
pub fn connect(url: &str, headers: &[(&str, String)], read_timeout: Duration) -> Result<Ws, String> {
    let rest = url.strip_prefix("wss://").ok_or("only wss:// is supported")?;
    let host = rest.split(['/', '?']).next().unwrap_or(rest).to_string();
    let tcp = match proxy_for(&host) {
        Some((ph, pp)) => {
            let mut s = TcpStream::connect((ph.as_str(), pp)).map_err(|e| format!("proxy connect: {e}"))?;
            s.set_read_timeout(Some(Duration::from_secs(10))).ok();
            write!(s, "CONNECT {host}:443 HTTP/1.1\r\nHost: {host}:443\r\n\r\n").map_err(|e| e.to_string())?;
            let mut resp = Vec::new();
            let mut b = [0u8; 1];
            while !resp.ends_with(b"\r\n\r\n") && resp.len() < 8192 {
                s.read_exact(&mut b).map_err(|e| format!("proxy handshake: {e}"))?;
                resp.push(b[0]);
            }
            let line = String::from_utf8_lossy(&resp);
            if !line.split_whitespace().nth(1).map(|c| c == "200").unwrap_or(false) {
                return Err(format!("proxy refused CONNECT: {}", line.lines().next().unwrap_or("")));
            }
            s
        }
        None => TcpStream::connect((host.as_str(), 443)).map_err(|e| format!("connect {host}: {e}"))?,
    };
    tcp.set_nodelay(true).ok();
    tcp.set_read_timeout(Some(Duration::from_secs(10))).ok();
    let tls = TlsConnector::new().map_err(|e| e.to_string())?.connect(&host, tcp).map_err(|e| format!("tls: {e}"))?;
    let mut req = url.into_client_request().map_err(|e| e.to_string())?;
    for (k, v) in headers {
        let name = tungstenite::http::HeaderName::from_bytes(k.as_bytes()).map_err(|_| "bad header name")?;
        req.headers_mut().insert(name, v.parse().map_err(|_| "bad header")?);
    }
    let (ws, resp) = tungstenite::client(req, tls).map_err(|e| match e {
        tungstenite::HandshakeError::Failure(tungstenite::Error::Http(r)) => {
            let body = r.body().as_ref().map(|b| String::from_utf8_lossy(b).to_string()).unwrap_or_default();
            format!("websocket rejected ({}): {}", r.status(), body)
        }
        other => format!("websocket handshake: {other}"),
    })?;
    let _ = resp;
    ws.get_ref().get_ref().set_read_timeout(Some(read_timeout)).ok();
    // A write to a connection that died (PC asleep, router dropped it) must
    // not block the thread for good: fail it, so the caller reconnects.
    ws.get_ref().get_ref().set_write_timeout(Some(Duration::from_secs(3))).ok();
    Ok(ws)
}

/// Read one message if available within the socket's read timeout.
pub fn try_read(ws: &mut Ws) -> Result<Option<Message>, String> {
    match ws.read() {
        Ok(m) => Ok(Some(m)),
        Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

pub fn send(ws: &mut Ws, m: Message) -> Result<(), String> {
    match ws.send(m) {
        Ok(()) => Ok(()),
        Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
            // Partially written; flush later.
            Ok(())
        }
        Err(e) => Err(e.to_string()),
    }
}
