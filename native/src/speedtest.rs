//! Upload test before streaming (web/app.js measureUpload): POST a blob to the server's
//! /speedtest, which times it on arrival and answers {bytes, ms}. A 1 MiB probe sizes the real
//! run to ~3 s (1–24 MiB). Same server route as the web, no protocol change.
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use serde_json::Value;

const PROBE: u64 = 1 << 20;
const TARGET_S: f64 = 3.0;
const MAX: u64 = 24 << 20; // the server accepts up to 32 MB
pub const MAX_MBPS: u32 = 1000;
const OFFLINE: &str = "Não deu para falar com o servidor. Confira a internet e meça de novo.";

/// Measured upload in Mbps (1..=1000) and whether the real value went above 1000.
pub fn measure(server: &str, mut progress: impl FnMut(u64, u64)) -> Result<(u32, bool), String> {
    let (bytes, ms) = post(server, PROBE, &mut |_| {})?;
    let size = if ms > 0.0 { (bytes as f64 * 1000.0 / ms * TARGET_S) as u64 } else { MAX }.clamp(PROBE, MAX);
    let (bytes, ms) = post(server, size, &mut |sent| progress(sent, size))?;
    Ok(mbps(bytes, ms))
}

fn mbps(bytes: u64, ms: f64) -> (u32, bool) {
    let raw = if ms > 0.0 { bytes as f64 * 8.0 / ms / 1000.0 } else { f64::INFINITY };
    ((raw.round() as u32).clamp(1, MAX_MBPS), raw > MAX_MBPS as f64)
}

/// One POST of `size` zero bytes; Ok((bytes, ms)) from the server's reply, Err the text to show.
fn post(server: &str, size: u64, progress: &mut dyn FnMut(u64)) -> Result<(u64, f64), String> {
    let (scheme, rest) = server.split_once("://").ok_or(OFFLINE)?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let tls = scheme.eq_ignore_ascii_case("https");
    let addr = if host.contains(':') { host.to_string() } else { format!("{host}:{}", if tls { 443 } else { 80 }) };
    let tcp = TcpStream::connect(&addr).map_err(|e| {
        eprintln!("speedtest: {addr}: {e}");
        OFFLINE.to_string()
    })?;
    let _ = tcp.set_read_timeout(Some(Duration::from_secs(60)));
    let _ = tcp.set_write_timeout(Some(Duration::from_secs(60)));
    if tls {
        let name = host.split(':').next().unwrap_or_default();
        let s = native_tls::TlsConnector::new().map_err(|e| e.to_string()).and_then(|c| c.connect(name, tcp).map_err(|e| e.to_string())).map_err(|e| {
            eprintln!("speedtest: TLS: {e}");
            OFFLINE.to_string()
        })?;
        exchange(s, host, size, progress)
    } else {
        exchange(tcp, host, size, progress)
    }
}

fn exchange(mut s: impl Read + Write, host: &str, size: u64, progress: &mut dyn FnMut(u64)) -> Result<(u64, f64), String> {
    let head = format!("POST /speedtest HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/octet-stream\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n");
    let io = |e: std::io::Error| {
        eprintln!("speedtest: {e}");
        OFFLINE.to_string()
    };
    s.write_all(head.as_bytes()).map_err(io)?;
    let chunk = [0u8; 64 << 10];
    let mut sent = 0;
    while sent < size {
        let n = chunk.len().min((size - sent) as usize);
        s.write_all(&chunk[..n]).map_err(io)?;
        sent += n as u64;
        progress(sent);
    }
    s.flush().map_err(io)?;
    let mut reply = vec![];
    let _ = s.read_to_end(&mut reply); // Connection: close, so the reply ends at EOF
    let reply = String::from_utf8_lossy(&reply);
    let status: u16 = reply.split(' ').nth(1).and_then(|c| c.parse().ok()).ok_or(OFFLINE)?;
    let body: Value = reply.split_once("\r\n\r\n").and_then(|(head, b)| {
        let chunked = head.to_ascii_lowercase().contains("transfer-encoding: chunked");
        serde_json::from_str(&if chunked { dechunk(b)? } else { b.to_string() }).ok()
    }).unwrap_or_default();
    if status != 200 {
        return Err(body["reason"].as_str().unwrap_or("O servidor recusou o teste de upload.").to_string());
    }
    // No {bytes, ms} (HTML from a proxy, a cut reply) or ms 0: not a measurement, never "1000+ Mbps".
    match (body["bytes"].as_u64(), body["ms"].as_f64()) {
        (Some(b), Some(ms)) if b > 0 && ms > 0.0 => Ok((b, ms)),
        _ => Err("O servidor não devolveu a medição. Meça de novo.".into()),
    }
}

/// Body of a `Transfer-Encoding: chunked` reply; None if cut short.
fn dechunk(mut b: &str) -> Option<String> {
    let mut out = String::new();
    loop {
        let (size, rest) = b.split_once("\r\n")?;
        let n = usize::from_str_radix(size.split(';').next()?.trim(), 16).ok()?;
        if n == 0 {
            return Some(out);
        }
        out.push_str(rest.get(..n)?);
        b = rest.get(n..)?.strip_prefix("\r\n")?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// A fake /speedtest: reads the request, answers like server/index.js.
    fn fake(status: &'static str, body: &'static str) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            for c in l.incoming().take(2) {
                let mut c = c.unwrap();
                let mut buf = vec![0u8; 1 << 16];
                let mut got = vec![];
                while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = c.read(&mut buf).unwrap();
                    got.extend_from_slice(&buf[..n]);
                }
                let text = String::from_utf8_lossy(&got).to_string();
                let len: usize = text.lines().find_map(|l| l.strip_prefix("Content-Length: ")).unwrap().trim().parse().unwrap();
                let mut read = got.len() - text.find("\r\n\r\n").unwrap() - 4;
                while read < len {
                    read += c.read(&mut buf).unwrap();
                }
                // Chunked, as Node's res.end(json) sends it.
                let _ = write!(c, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n", body.len());
            }
        });
        format!("http://{addr}")
    }

    #[test]
    fn measures_like_the_web() {
        assert_eq!(mbps(10 << 20, 1000.0), (84, false));
        assert_eq!(mbps(24 << 20, 10.0), (1000, true));
        assert_eq!(mbps(1, 1000.0), (1, false));
        // 1 MiB in 100 ms: the run is sized to 3 s at that rate, capped at 24 MiB.
        let server = fake("200 OK", r#"{"bytes":1048576,"ms":100}"#);
        let mut last = (0, 0);
        assert_eq!(measure(&server, |s, t| last = (s, t)).unwrap(), (84, false));
        assert_eq!(last, (24 << 20, 24 << 20));
        let server = fake("429 Too Many Requests", r#"{"code":429,"reason":"Medição repetida rápido demais."}"#);
        assert_eq!(measure(&server, |_, _| {}).unwrap_err(), "Medição repetida rápido demais.");
        assert_eq!(measure("http://127.0.0.1:1", |_, _| {}).unwrap_err(), OFFLINE);
    }

    #[test]
    fn unreadable_reply_is_an_error_not_1000_mbps() {
        const NO: &str = "O servidor não devolveu a medição. Meça de novo.";
        for body in ["<html>{oops}</html>", r#"{"bytes":1048576,"ms":0}"#, r#"{"ok":true}"#] {
            assert_eq!(measure(&fake("200 OK", body), |_, _| {}).unwrap_err(), NO, "{body}");
        }
        // Several chunks, split mid-JSON.
        assert_eq!(dechunk("5\r\n{\"a\":\r\n2\r\n1}\r\n0\r\n\r\n").as_deref(), Some(r#"{"a":1}"#));
        assert_eq!(dechunk("9\r\n{\"a\""), None);
    }

    /// Against the real server: SP2P_SPEEDTEST=http://127.0.0.1:3000 cargo test speedtest
    #[test]
    fn real_server_when_asked() {
        let Ok(server) = std::env::var("SP2P_SPEEDTEST") else { return };
        let (m, _) = measure(&server, |_, _| {}).unwrap();
        eprintln!("speedtest real: {m} Mbps");
        assert!(m >= 1);
    }
}
