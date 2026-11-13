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
const IDLE: Duration = Duration::from_secs(5); // a retired allocation nobody sends through is deleted
const UDP: TransportType = TransportType::Udp;
// Pacing of datagrams to the TURN server. str0m runs without BWE (no pacer), so a keyframe leaves
// as one burst of ~150 datagrams, more than a TURN server's default 64 KB receive buffer holds
// (pion on Windows dropped ~5% of a 1080p60 stream). Chrome paces; this does the same, coarsely,
// on a thread per allocation so a slow main-loop turn does not starve it.
const PACE_BPS: f64 = 50e6 / 8.0; // bytes/s, ~6x the default 8 Mbps stream (200 Mbps still lost)
const PACE_BURST: f64 = 16_384.0; // bytes sent back to back at most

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
        // SP2P_ICE_RELOAD_S: shorter period, to test credential renewal (e2e --renew).
        let s = std::env::var("SP2P_ICE_RELOAD_S").ok().and_then(|s| s.parse().ok());
        std::thread::sleep(s.map_or(RELOAD, Duration::from_secs));
    });
    rx
}

struct Alloc {
    client: TurnClientUdp,
    sock: UdpSocket,
    local: SocketAddr,
    used: Instant,
    /// Credential generation (one per /ice.json load); older ones are retired.
    gen: u32,
    deleted: bool,
    paced: mpsc::Sender<(Vec<u8>, SocketAddr)>,
}

/// Token bucket sender; ends when the allocation (its Sender) is dropped.
/// ponytail: unbounded queue, fine while PACE_BPS is far above the stream; bound it (drop
/// oldest) if bitrates near PACE_BPS ever appear.
fn pacer(sock: UdpSocket) -> mpsc::Sender<(Vec<u8>, SocketAddr)> {
    let (tx, rx) = mpsc::channel::<(Vec<u8>, SocketAddr)>();
    std::thread::spawn(move || {
        let (mut tokens, mut filled) = (PACE_BURST, Instant::now());
        for (data, to) in rx {
            loop {
                let now = Instant::now();
                tokens = (tokens + now.duration_since(filled).as_secs_f64() * PACE_BPS).min(PACE_BURST);
                filled = now;
                if tokens >= data.len() as f64 {
                    match sock.send_to(&data, to) {
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                        _ => break, // ponytail: other send errors drop the datagram, as on the host socket
                    }
                }
                std::thread::yield_now();
            }
            tokens -= data.len() as f64;
        }
    });
    tx
}

impl Alloc {
    fn relay(&self) -> Option<SocketAddr> {
        self.client.relayed_addresses().map(|(_, a)| a).next()
    }
}

pub struct Relays {
    list: Vec<Alloc>,
    base: Instant,
    gen: u32,
    /// Counters for stats: datagrams sent/received through TURN, packets dropped for lack of permission.
    pub sent: u64,
    pub recvd: u64,
    pub no_perm: u64,
}

impl Relays {
    pub fn new() -> Relays {
        Relays { list: vec![], base: Instant::now(), gen: 0, sent: 0, recvd: 0, no_perm: 0 }
    }

    fn now(&self) -> turn_client_proto::stun::Instant {
        turn_client_proto::stun::Instant::from_std(self.base)
    }

    /// New credentials: allocate again. An allocation refreshes with the credential it was made
    /// with, so it dies when that expires (coturn 6 h, Cloudflare 24 h); viewers on an older one
    /// are moved by main.rs (Peer::renew) and it is deleted once idle (tick).
    pub fn add(&mut self, servers: Vec<Server>) {
        self.gen += 1;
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
            crate::net::big_buffers(&sock);
            let Ok(port) = sock.local_addr().map(|a| a.port()) else { continue };
            let local = SocketAddr::new(ip, port);
            let Ok(paced) = sock.try_clone().map(pacer) else { continue };
            let client = TurnClientUdp::allocate(local, s.addr, TurnConfig::new(TurnCredentials::new(&s.user, &s.pass)));
            self.list.push(Alloc { client, sock, local, used: Instant::now(), gen: self.gen, deleted: false, paced });
        }
        self.tick();
    }

    /// Relay candidates of the newest allocations ready now.
    pub fn candidates(&self) -> Vec<Candidate> {
        let mut v = vec![];
        for a in self.list.iter().filter(|a| a.gen == self.gen) {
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
                self.sent += 1;
                let _ = a.paced.send((t.data, t.to));
            }
            // ponytail: the packet that finds no permission is dropped; ICE retransmits its checks.
            // Send indications only, no ChannelBind (4 bytes less per packet).
            Err(SendError::NoPermission) => {
                self.no_perm += 1;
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
                    self.recvd += 1;
                    return Some((d.peer, relay, d.data().to_vec()));
                }
            }
        }
        None
    }

    /// Drive refreshes and retransmits; logs allocation results; forgets closed allocations.
    pub fn tick(&mut self) {
        let now = self.now();
        let base = self.base;
        let gen = self.gen;
        self.list.retain_mut(|a| {
            if a.gen < gen && !a.deleted && a.used.elapsed() >= IDLE {
                // REFRESH lifetime 0: the server frees the relay port now.
                a.deleted = true;
                eprintln!("TURN: alocação antiga {:?} fechada", a.relay());
                if a.client.delete(now).is_err() {
                    return false;
                }
            }
            let open = !matches!(a.client.poll(now), TurnPollRet::Closed);
            while let Some(t) = a.client.poll_transmit(now) {
                let _ = a.sock.send_to(&t.data, t.to);
            }
            while let Some(e) = a.client.poll_event() {
                match e {
                    TurnEvent::AllocationCreated(_, relay) => eprintln!("TURN: relay {relay} via {}", a.client.remote_addr()),
                    TurnEvent::AllocationCreateFailed(_) => eprintln!("TURN: {} recusou a alocação", a.client.remote_addr()),
                    e => eprintln!("TURN: {:.1}s {e:?}", base.elapsed().as_secs_f64()),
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
