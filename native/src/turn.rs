//! TURN relay candidates (slice 5), like the web client: /ice.json lists TURN servers with
//! short-lived credentials, reloaded every hour. Each allocation owns a UDP socket: a TURN server
//! keys allocations by 5-tuple, so a renewed credential needs a fresh local port.
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use serde_json::Value;
use str0m::Candidate;
use turn_client_proto::api::{SendError, TurnConfig, TurnEvent, TurnPollRet, TurnRecvRet};
use turn_client_proto::prelude::*;
use turn_client_proto::stun::agent::Transmit;
use turn_client_proto::stun::types::TransportType;
use turn_client_proto::types::TurnCredentials;
use turn_client_proto::udp::TurnClientUdp;

const RELOAD: Duration = Duration::from_secs(3600); // web/app.js ICE_REFRESH_MS
const IDLE: Duration = Duration::from_secs(60); // an older allocation nobody sends through is dropped
const UDP: TransportType = TransportType::Udp;

pub struct Server {
    addr: SocketAddr,
    user: String,
    pass: String,
}

/// `turn:` URLs of /ice.json as (host:port, username, credential).
/// ponytail: UDP only; `turns:` and `?transport=tcp` need a TCP/TLS TURN client
/// (turn-client-proto TurnClientTcp + turn-client-rustls), add when a network blocks UDP.
pub fn turn_urls(ice: &Value) -> Vec<(String, String, String)> {
    let mut out = vec![];
    for s in ice["iceServers"].as_array().into_iter().flatten() {
        let (Some(user), Some(pass)) = (s["username"].as_str(), s["credential"].as_str()) else { continue };
        let urls = match &s["urls"] {
            Value::String(u) => vec![u.as_str()],
            Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
            _ => vec![],
        };
        for u in urls {
            let Some(rest) = u.strip_prefix("turn:") else { continue };
            let (host, query) = rest.split_once('?').unwrap_or((rest, ""));
            if query.contains("transport=tcp") || host.is_empty() {
                continue;
            }
            let host = if host.contains(':') { host.to_string() } else { format!("{host}:3478") };
            out.push((host, user.to_string(), pass.to_string()));
        }
    }
    out
}

/// GET <server>/ice.json. HTTP/1.0 so the body is never chunked.
fn fetch(server: &str) -> Result<Value, String> {
    let (scheme, rest) = server.split_once("://").ok_or("URL sem esquema")?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let tls = scheme.eq_ignore_ascii_case("https");
    let hostport = if host.contains(':') { host.to_string() } else { format!("{host}:{}", if tls { 443 } else { 80 }) };
    let addr = hostport.to_socket_addrs().map_err(|e| e.to_string())?.next().ok_or("host sem endereço")?;
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).map_err(|e| e.to_string())?;
    let _ = tcp.set_read_timeout(Some(Duration::from_secs(5)));
    let req = format!("GET /ice.json?id=native HTTP/1.0\r\nHost: {host}\r\n\r\n");
    let mut resp = vec![];
    if tls {
        let name = host.split(':').next().unwrap_or_default();
        let tls = native_tls::TlsConnector::new().map_err(|e| e.to_string())?;
        let mut s = tls.connect(name, tcp).map_err(|e| e.to_string())?;
        s.write_all(req.as_bytes()).and_then(|_| s.read_to_end(&mut resp)).map_err(|e| e.to_string())?;
    } else {
        let mut s = tcp;
        s.write_all(req.as_bytes()).and_then(|_| s.read_to_end(&mut resp)).map_err(|e| e.to_string())?;
    }
    let text = String::from_utf8_lossy(&resp);
    let (head, body) = text.split_once("\r\n\r\n").ok_or("resposta HTTP inválida")?;
    if !head.lines().next().unwrap_or_default().contains(" 200") {
        return Err(head.lines().next().unwrap_or_default().to_string());
    }
    serde_json::from_str(body).map_err(|e| e.to_string())
}

/// Thread: fetch /ice.json now and every hour; sends the resolved TURN servers (IPv4: the media
/// sockets are IPv4). Failures only log: the presenter keeps its host candidate.
pub fn watch(server: String) -> Receiver<Vec<Server>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || loop {
        match fetch(&server) {
            Ok(ice) => {
                let list: Vec<Server> = turn_urls(&ice)
                    .into_iter()
                    .filter_map(|(hp, user, pass)| {
                        let addr = hp.to_socket_addrs().ok()?.find(SocketAddr::is_ipv4);
                        if addr.is_none() {
                            eprintln!("TURN: {hp} sem endereço IPv4");
                        }
                        Some(Server { addr: addr?, user, pass })
                    })
                    .collect();
                if list.is_empty() {
                    eprintln!("TURN: nenhum servidor TURN UDP em /ice.json; só conexão direta");
                }
                if tx.send(list).is_err() {
                    return;
                }
            }
            Err(e) => eprintln!("TURN: /ice.json falhou ({e}); só conexão direta"),
        }
        std::thread::sleep(RELOAD);
    });
    rx
}

struct Alloc {
    client: TurnClientUdp,
    sock: UdpSocket,
    local: SocketAddr,
    used: Instant,
}

impl Alloc {
    fn relay(&self) -> Option<SocketAddr> {
        self.client.relayed_addresses().map(|(_, a)| a).next()
    }
}

pub struct Relays {
    list: Vec<Alloc>,
    base: Instant,
}

impl Relays {
    pub fn new() -> Relays {
        Relays { list: vec![], base: Instant::now() }
    }

    fn now(&self) -> turn_client_proto::stun::Instant {
        turn_client_proto::stun::Instant::from_std(self.base)
    }

    /// New credentials: allocate again, keep older allocations only while media flows through them.
    /// ponytail: dropped allocations are not deleted on the server; they expire there (10 min).
    pub fn add(&mut self, servers: Vec<Server>) {
        self.list.retain(|a| a.used.elapsed() < IDLE);
        let ip: std::net::IpAddr = crate::net::local_ip().parse().unwrap_or([127, 0, 0, 1].into());
        for s in servers {
            // Unspecified bind: the OS routes to any TURN (loopback in e2e, internet in real use).
            let sock = match UdpSocket::bind("0.0.0.0:0").and_then(|u| u.set_nonblocking(true).map(|_| u)) {
                Ok(u) => u,
                Err(e) => {
                    eprintln!("TURN: UDP: {e}");
                    continue;
                }
            };
            let Ok(port) = sock.local_addr().map(|a| a.port()) else { continue };
            let local = SocketAddr::new(ip, port);
            let client = TurnClientUdp::allocate(local, s.addr, TurnConfig::new(TurnCredentials::new(&s.user, &s.pass)));
            self.list.push(Alloc { client, sock, local, used: Instant::now() });
        }
        self.tick();
    }

    /// Relay candidates of the allocations ready now.
    pub fn candidates(&self) -> Vec<Candidate> {
        let mut v = vec![];
        for a in &self.list {
            if let Some(relay) = a.relay() {
                v.extend(Candidate::relayed(relay, a.local, "udp").ok());
            }
        }
        v
    }

    /// Send `data` through the allocation whose relay address is `from`. false: not a relay.
    pub fn send(&mut self, from: SocketAddr, to: SocketAddr, data: &[u8]) -> bool {
        let now = self.now();
        let Some(a) = self.list.iter_mut().find(|a| a.relay() == Some(from)) else { return false };
        a.used = Instant::now();
        match a.client.send_to(UDP, to, data, now) {
            Ok(Some(t)) => {
                let t = t.build();
                let _ = a.sock.send_to(&t.data, t.to);
            }
            // ponytail: the packet that finds no permission is dropped; ICE retransmits its checks.
            // Send indications only, no ChannelBind (4 bytes less per packet).
            Err(SendError::NoPermission) => {
                let _ = a.client.create_permission(UDP, to.ip(), now);
            }
            _ => {}
        }
        true
    }

    /// Next datagram from a peer through a relay: (peer, relay address, data).
    pub fn recv(&mut self) -> Option<(SocketAddr, SocketAddr, Vec<u8>)> {
        let now = self.now();
        let mut buf = [0u8; 2048];
        for a in &mut self.list {
            while let Ok((n, from)) = a.sock.recv_from(&mut buf) {
                if let TurnRecvRet::PeerData(d) = a.client.recv(Transmit::new(&buf[..n], UDP, from, a.local), now) {
                    let relay = a.client.relayed_addresses().map(|(_, r)| r).next()?;
                    return Some((d.peer, relay, d.data().to_vec()));
                }
            }
        }
        None
    }

    /// Drive refreshes and retransmits; logs allocation results; forgets closed allocations.
    pub fn tick(&mut self) {
        let now = self.now();
        self.list.retain_mut(|a| {
            let open = !matches!(a.client.poll(now), TurnPollRet::Closed);
            while let Some(t) = a.client.poll_transmit(now) {
                let _ = a.sock.send_to(&t.data, t.to);
            }
            while let Some(e) = a.client.poll_event() {
                match e {
                    TurnEvent::AllocationCreated(_, relay) => eprintln!("TURN: relay {relay} via {}", a.client.remote_addr()),
                    TurnEvent::AllocationCreateFailed(_) => eprintln!("TURN: {} recusou a alocação", a.client.remote_addr()),
                    _ => {}
                }
            }
            open
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls() {
        let ice = json!({"iceServers": [
            {"urls": "stun:stun.l.google.com:19302"},
            {"urls": ["turn:a.example:3478?transport=udp", "turn:a.example:80?transport=tcp", "turns:a.example:443"], "username": "u", "credential": "p"},
            {"urls": "turn:b.example", "username": "u2", "credential": "p2"},
            {"urls": "turn:c.example"}
        ]});
        let got = turn_urls(&ice);
        assert_eq!(got, vec![("a.example:3478".into(), "u".into(), "p".into()), ("b.example:3478".into(), "u2".into(), "p2".into())]);
        assert!(turn_urls(&json!({})).is_empty());
    }

    #[test]
    fn relay_candidate() {
        let c = Candidate::relayed("127.0.0.1:50000".parse().unwrap(), "127.0.0.1:4000".parse().unwrap(), "udp").unwrap();
        assert!(c.to_sdp_string().contains("typ relay"));
    }
}
