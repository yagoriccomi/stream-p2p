//! TURN relay candidates (slice 5), like the web client: /ice.json lists TURN servers with
//! short-lived credentials, reloaded every hour. Each allocation owns a UDP socket or a TCP/TLS
//! connection: a TURN server keys allocations by 5-tuple, so a renewed credential needs a fresh
//! local port. The relayed address is always UDP toward the peer; only the leg to the server
//! changes. Order per credential: UDP, then TCP, then TLS, each tried when the previous fails.
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::time::{Duration, Instant};

use serde_json::Value;
use str0m::Candidate;
use turn_client_proto::api::{SendError, TurnConfig, TurnEvent, TurnPollRet, TurnRecvRet};
use turn_client_proto::client::TurnClient;
use turn_client_proto::prelude::*;
use turn_client_proto::stun::agent::Transmit;
use turn_client_proto::stun::types::TransportType;
use turn_client_proto::types::TurnCredentials;
use turn_client_proto::tcp::TurnClientTcp;
use turn_client_proto::udp::TurnClientUdp;

const RELOAD: Duration = Duration::from_secs(3600); // web/app.js ICE_REFRESH_MS
const IDLE: Duration = Duration::from_secs(5); // a retired allocation nobody sends through is deleted
const UDP: TransportType = TransportType::Udp;
/// No relay address this long after the attempt: try the next transport.
const ALLOC_TIMEOUT: Duration = Duration::from_secs(5);
/// Media frames waiting this long for a TCP/TLS write are dropped, as a full UDP buffer would:
/// without it a slow server (or busy machine) grows an unbounded backlog, seconds of latency.
const STALE: Duration = Duration::from_millis(250);
/// Datagrams dropped by STALE or a full QUEUE, all allocations (stats "turn.stale").
pub static STALE_DROPS: AtomicU64 = AtomicU64::new(0);
/// Test hook: transports blocked until {"cmd":"heal"}, one bit per Kind (see fail_mask).
pub static FAIL: AtomicU8 = AtomicU8::new(0);
/// Bound of every per-allocation queue (frames): ~1.5 MB of 1200-byte datagrams, about
/// 1.5 s at 8 Mbps. Past it media is dropped (as a full UDP buffer), never the main loop blocked.
const QUEUE: usize = 1024;
/// Maximum receive work per input lane before servicing timers and media.
pub const RECV_BUDGET: usize = 64;

/// Non-blocking enqueue: false (and counted in STALE_DROPS) when the queue is full or closed.
fn offer<T>(tx: &SyncSender<T>, item: T) -> bool {
    match tx.try_send(item) {
        Ok(()) => true,
        Err(TrySendError::Full(_)) => {
            STALE_DROPS.fetch_add(1, Relaxed);
            false
        }
        Err(TrySendError::Disconnected(_)) => false,
    }
}

/// SP2P_TURN_FAIL: "all" or a list like "udp,tcp" (e2e --relay-tls forces TLS this way).
pub fn fail_mask(v: &str) -> u8 {
    v.split(',').map(|k| match k.trim() {
        "all" => 7,
        "udp" => 1,
        "tcp" => 2,
        "tls" => 4,
        _ => 0,
    }).fold(0, |a, b| a | b)
}

/// TLS connector. SP2P_TEST_TURN_CA (PEM path, e2e only) adds a test root; validation stays on.
fn tls_connector() -> Result<native_tls::TlsConnector, String> {
    let mut b = native_tls::TlsConnector::builder();
    if let Ok(p) = std::env::var("SP2P_TEST_TURN_CA") {
        let pem = std::fs::read(&p).map_err(|e| format!("{p}: {e}"))?;
        b.add_root_certificate(native_tls::Certificate::from_pem(&pem).map_err(|e| e.to_string())?);
    }
    b.build().map_err(|e| e.to_string())
}
/// Catalog §2.9 notice, printed as "Aviso: ..." when UDP, TCP and TLS all failed and a viewer
/// still does not connect.
pub const WARNING: &str = "Não foi possível conectar pelo servidor de apoio. Pode ser firewall ou rede da empresa.";
const MAX_ERRORS: usize = 10; // kept for the diagnostic
/// One write to the TCP/TLS stream: a whole TURN frame, and when it was queued if it is media
/// (droppable); None for TURN control messages, never dropped.
type Frame = (Vec<u8>, Option<Instant>);

const HELD_CONTROL_LIMIT: usize = 64;

fn send_control(tx: &SyncSender<Frame>, held: &mut VecDeque<Vec<u8>>, mut fresh: impl Iterator<Item = Vec<u8>>) -> Result<(), &'static str> {
    while let Some(d) = held.pop_front().or_else(|| fresh.next()) {
        match tx.try_send((d, None)) {
            Ok(()) => continue,
            Err(TrySendError::Disconnected(_)) => return Err("canal de controle fechado"),
            Err(TrySendError::Full((d, _))) => held.push_front(d),
        }
        for d in fresh {
            if held.len() >= HELD_CONTROL_LIMIT {
                return Err("limite da fila de controle excedido");
            }
            held.push_back(d);
        }
        break;
    }
    Ok(())
}
// Pacing of datagrams to the TURN server. str0m runs without BWE (no pacer), so a keyframe leaves
// as one burst of ~150 datagrams, more than a TURN server's default 64 KB receive buffer holds
// (pion on Windows dropped ~5% of a 1080p60 stream). Chrome paces; this does the same, coarsely,
// on a thread per allocation so a slow main-loop turn does not starve it.
const PACE_BPS: f64 = 50e6 / 8.0; // bytes/s, ~6x the default 8 Mbps stream (200 Mbps still lost)
const PACE_BURST: f64 = 16_384.0; // bytes sent back to back at most

/// Transport of the leg to the TURN server, in fallback order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Udp,
    Tcp,
    Tls,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Udp => "udp",
            Kind::Tcp => "tcp",
            Kind::Tls => "tls",
        }
    }
}

#[derive(Clone)]
struct Target {
    kind: Kind,
    addr: SocketAddr,
    /// Host name for TLS (SNI and certificate check).
    host: String,
}

/// One credential (an iceServers entry) and its URLs in fallback order.
#[derive(Clone)]
pub struct Server {
    targets: Vec<Target>,
    user: String,
    pass: String,
}

/// `turn:`/`turns:` URLs of /ice.json as (transport, host:port, username, credential).
pub fn turn_urls(ice: &Value) -> Vec<(Kind, String, String, String)> {
    let mut out = vec![];
    for s in ice["iceServers"].as_array().into_iter().flatten() {
        let (Some(user), Some(pass)) = (s["username"].as_str(), s["credential"].as_str()) else { continue };
        let urls = match &s["urls"] {
            Value::String(u) => vec![u.as_str()],
            Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
            _ => vec![],
        };
        for u in urls {
            let (tls, rest) = match (u.strip_prefix("turns:"), u.strip_prefix("turn:")) {
                (Some(r), _) => (true, r),
                (_, Some(r)) => (false, r),
                _ => continue,
            };
            let (host, query) = rest.split_once('?').unwrap_or((rest, ""));
            if host.is_empty() {
                continue;
            }
            let kind = if tls { Kind::Tls } else if query.contains("transport=tcp") { Kind::Tcp } else { Kind::Udp };
            let host = if host.contains(':') { host.to_string() } else { format!("{host}:{}", if tls { 5349 } else { 3478 }) };
            out.push((kind, host, user.to_string(), pass.to_string()));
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
                let mut list: Vec<Server> = vec![];
                for (kind, hp, user, pass) in turn_urls(&ice) {
                    let Some(addr) = hp.to_socket_addrs().ok().and_then(|mut a| a.find(SocketAddr::is_ipv4)) else {
                        eprintln!("TURN: {hp} sem endereço IPv4");
                        continue;
                    };
                    let host = hp.rsplit_once(':').map_or(hp.as_str(), |h| h.0).to_string();
                    let t = Target { kind, addr, host };
                    match list.iter_mut().find(|s| s.user == user && s.pass == pass) {
                        Some(s) => s.targets.push(t),
                        None => list.push(Server { targets: vec![t], user, pass }),
                    }
                }
                for s in &mut list {
                    s.targets.sort_by_key(|t| t.kind); // stable: URL order within a transport
                }
                if list.is_empty() {
                    eprintln!("TURN: nenhum servidor TURN em /ice.json; só conexão direta");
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

enum Io {
    Udp { sock: UdpSocket, paced: SyncSender<(Vec<u8>, SocketAddr)> },
    /// TCP or TLS byte stream run by a thread (stream()); a closed channel means it died.
    Stream { tx: SyncSender<Frame>, rx: Receiver<Vec<u8>>, paced: SyncSender<(Vec<u8>, SocketAddr)> },
}

struct Alloc {
    client: TurnClient,
    io: Io,
    kind: Kind,
    local: SocketAddr,
    used: Instant,
    born: Instant,
    /// Credential generation (one per /ice.json load); older ones are retired.
    gen: u32,
    deleted: bool,
    failed: bool,
    /// Transports still to try if this one never gets a relay address.
    rest: Vec<Target>,
    user: String,
    pass: String,
    /// TURN control a full stream queue refused; TCP requests are never retransmitted
    /// (stun-proto), so it is retried every poll, in order, before newer control.
    held: VecDeque<Vec<u8>>,
}

fn open(t: &Target, user: &str, pass: &str, ip: std::net::IpAddr) -> Option<(TurnClient, Io, SocketAddr)> {
    if FAIL.load(Relaxed) & (1 << t.kind as u8) != 0 {
        return None;
    }
    let config = TurnConfig::new(TurnCredentials::new(user, pass)); // relayed transport: UDP
    if t.kind == Kind::Udp {
        // Unspecified bind: the OS routes to any TURN (loopback in e2e, internet in real use).
        let sock = match UdpSocket::bind("0.0.0.0:0").and_then(|u| u.set_nonblocking(true).map(|_| u)) {
            Ok(u) => u,
            Err(e) => {
                eprintln!("TURN: UDP: {e}");
                return None;
            }
        };
        crate::net::big_buffers(&sock);
        let local = SocketAddr::new(ip, sock.local_addr().ok()?.port());
        let paced = sock.try_clone().map(|s| pacer(move |d, to| s.send_to(d, to).map(drop))).ok()?;
        return Some((TurnClientUdp::allocate(local, t.addr, config).into(), Io::Udp { sock, paced }, local));
    }
    // ponytail: the stream connects on its thread, so the local port is unknown here; port 0 only
    // labels the relay candidate's base (raddr), nothing is ever sent from it.
    let local = SocketAddr::new(ip, 0);
    let tls = if t.kind == Kind::Tls {
        match tls_connector() {
            Ok(c) => Some((c, t.host.clone())),
            Err(e) => {
                eprintln!("TURN: TLS: {e}");
                return None;
            }
        }
    } else {
        None
    };
    let (tx, rx) = stream(t.addr, tls);
    // The server turns each TCP burst into UDP toward the viewer: pace it like a UDP socket.
    let paced = {
        let tx = tx.clone();
        pacer(move |d, _| tx.send((d.to_vec(), Some(Instant::now()))).map_err(std::io::Error::other))
    };
    Some((TurnClientTcp::allocate(local, t.addr, config).into(), Io::Stream { tx, rx, paced }, local))
}

/// Thread owning a TCP (or TLS over TCP) connection to `addr`: bytes sent on the returned Sender
/// are written, bytes read come out of the Receiver. Ends, dropping its Sender, when it fails.
fn stream(addr: SocketAddr, tls: Option<(native_tls::TlsConnector, String)>) -> (SyncSender<Frame>, Receiver<Vec<u8>>) {
    let (out_tx, out_rx) = mpsc::sync_channel::<Frame>(QUEUE);
    // Full inbound queue blocks the reader: TCP flow control then slows the server, nothing lost.
    let (in_tx, in_rx) = mpsc::sync_channel(QUEUE);
    std::thread::spawn(move || {
        let kind = if tls.is_some() { "TLS" } else { "TCP" };
        if let Err(e) = pump(addr, tls, out_rx, in_tx) {
            eprintln!("TURN: {kind} {addr}: {e}");
        }
    });
    (out_tx, in_rx)
}

trait Duplex: Read + Write {}
impl<T: Read + Write> Duplex for T {}

fn pump(addr: SocketAddr, tls: Option<(native_tls::TlsConnector, String)>, rx: Receiver<Frame>, tx: SyncSender<Vec<u8>>) -> std::io::Result<()> {
    let tcp = TcpStream::connect_timeout(&addr, ALLOC_TIMEOUT)?;
    tcp.set_nodelay(true)?;
    let ctl = tcp.try_clone()?; // same socket: toggles blocking under the TLS stream
    let mut s: Box<dyn Duplex> = match tls {
        Some((c, host)) => Box::new(c.connect(&host, tcp).map_err(std::io::Error::other)?),
        None => Box::new(tcp),
    };
    // One thread does both directions (a TLS stream cannot be split): blocking writes, then a
    // non-blocking read. ponytail: sleeps 1 ms when idle; an IOCP/mio loop if it ever matters.
    // A frame is dropped whole or written whole (write_all, or the connection dies), so the
    // ChannelData/STUN framing never breaks; only datagrams are lost, as over UDP.
    let mut buf = vec![0u8; 65536];
    let mut blocking = true;
    let (mut dropped, mut told) = (0u64, Instant::now());
    loop {
        let mut idle = true;
        loop {
            match rx.try_recv() {
                Ok((_, Some(t))) if t.elapsed() > STALE => {
                    dropped += 1;
                    STALE_DROPS.fetch_add(1, Relaxed);
                }
                Ok((d, _)) => {
                    if !blocking {
                        ctl.set_nonblocking(false)?;
                        blocking = true;
                    }
                    let w = Instant::now();
                    s.write_all(&d)?;
                    // The server stopped reading (seen with pion starved of CPU): say when.
                    if w.elapsed() > STALE {
                        eprintln!("TURN: {addr} não leu por {} ms", w.elapsed().as_millis());
                    }
                    idle = false;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(()),
            }
        }
        if !idle {
            s.flush()?;
        }
        if dropped > 0 && told.elapsed() >= Duration::from_secs(1) {
            eprintln!("TURN: {addr}: {dropped} pacotes descartados (fila > {} ms)", STALE.as_millis());
            (dropped, told) = (0, Instant::now());
        }
        if blocking {
            ctl.set_nonblocking(true)?;
            blocking = false;
        }
        match s.read(&mut buf) {
            Ok(0) => return Err(std::io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => {
                idle = false;
                if tx.send(buf[..n].to_vec()).is_err() {
                    return Ok(());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e),
        }
        if idle {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// Token bucket sender; ends when the allocation (its Sender) is dropped.
/// Queue bounded by QUEUE: transmit() drops the newest datagram when full (offer).
fn pacer(mut send: impl FnMut(&[u8], SocketAddr) -> std::io::Result<()> + Send + 'static) -> SyncSender<(Vec<u8>, SocketAddr)> {
    let (tx, rx) = mpsc::sync_channel::<(Vec<u8>, SocketAddr)>(QUEUE);
    std::thread::spawn(move || {
        let (mut tokens, mut filled) = (PACE_BURST, Instant::now());
        for (data, to) in rx {
            loop {
                let now = Instant::now();
                tokens = (tokens + now.duration_since(filled).as_secs_f64() * PACE_BPS).min(PACE_BURST);
                filled = now;
                if tokens >= data.len() as f64 {
                    match send(&data, to) {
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

    fn new(t: &Target, rest: Vec<Target>, user: String, pass: String, gen: u32, ip: std::net::IpAddr) -> Option<Alloc> {
        let (client, io, local) = open(t, &user, &pass, ip)?;
        let now = Instant::now();
        Some(Alloc { client, io, kind: t.kind, local, used: now, born: now, gen, deleted: false, failed: false, rest, user, pass, held: VecDeque::new() })
    }

    fn transmit(&self, data: Vec<u8>, to: SocketAddr) {
        match &self.io {
            Io::Udp { paced, .. } | Io::Stream { paced, .. } => drop(offer(paced, (data, to))),
        }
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
    next_recv: usize,
    /// Last /ice.json servers ("tentar de novo" allocates them again) and why transports failed.
    servers: Vec<Server>,
    errors: VecDeque<String>,
}

impl Relays {
    pub fn new() -> Relays {
        Relays { list: vec![], base: Instant::now(), gen: 0, sent: 0, recvd: 0, no_perm: 0, next_recv: 0, servers: vec![], errors: VecDeque::new() }
    }

    fn now(&self) -> turn_client_proto::stun::Instant {
        turn_client_proto::stun::Instant::from_std(self.base)
    }

    /// New credentials: allocate again. An allocation refreshes with the credential it was made
    /// with, so it dies when that expires (coturn 6 h, Cloudflare 24 h); viewers on an older one
    /// are moved by main.rs (Peer::renew) and it is deleted once idle (tick).
    pub fn add(&mut self, servers: Vec<Server>) {
        self.gen += 1;
        self.servers = servers.clone();
        for s in servers {
            self.start(s.targets, s.user, s.pass, self.gen);
        }
        self.tick();
    }

    /// Allocate on the first target that opens; the others wait in `rest` for a failure.
    fn start(&mut self, mut targets: Vec<Target>, user: String, pass: String, gen: u32) {
        let ip: std::net::IpAddr = crate::net::local_ip().parse().unwrap_or([127, 0, 0, 1].into());
        while !targets.is_empty() {
            let t = targets.remove(0);
            if let Some(a) = Alloc::new(&t, targets.clone(), user.clone(), pass.clone(), gen, ip) {
                self.list.push(a);
                return;
            }
            let why = if FAIL.load(Relaxed) != 0 { "bloqueado (SP2P_TURN_FAIL)" } else { "não abriu" };
            self.error(format!("{} {}: {why}", t.kind.name(), t.addr));
        }
    }

    fn error(&mut self, e: String) {
        if self.errors.len() == MAX_ERRORS {
            self.errors.pop_front();
        }
        self.errors.push_back(e);
    }

    /// Every TURN transport (UDP, TCP, TLS) of the newest credential failed: no relay, none pending.
    pub fn down(&self) -> bool {
        !self.servers.is_empty() && !self.list.iter().any(|a| a.gen == self.gen)
    }

    /// "Tentar de novo": allocate the last servers again, UDP first.
    pub fn retry(&mut self) {
        self.add(self.servers.clone());
    }

    /// "Copiar diagnóstico": servers, allocations and recent errors. Never the credentials.
    pub fn diagnostic(&self) -> String {
        use std::fmt::Write;
        let mut d = String::new();
        let _ = writeln!(d, "servidor de apoio (TURN): {} credencial(is), geração {}", self.servers.len(), self.gen);
        for (i, s) in self.servers.iter().enumerate() {
            let t: Vec<String> = s.targets.iter().map(|t| format!("{} {} ({})", t.kind.name(), t.addr, t.host)).collect();
            let _ = writeln!(d, "credencial {}: {}", i + 1, t.join(", "));
        }
        for a in &self.list {
            let state = a.relay().map_or("pendente".to_string(), |r| format!("relay {r}"));
            let _ = writeln!(d, "alocação geração {} {} {}: {state}", a.gen, a.kind.name(), a.client.remote_addr());
        }
        let _ = writeln!(d, "enviados {}, recebidos {}, sem permissão {}", self.sent, self.recvd, self.no_perm);
        for e in &self.errors {
            let _ = writeln!(d, "erro: {e}");
        }
        d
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

    /// Send `data` through the allocation whose relay address is `from`; its transport to the
    /// TURN server, or None: not a relay.
    pub fn send(&mut self, from: SocketAddr, to: SocketAddr, data: &[u8]) -> Option<Kind> {
        let now = self.now();
        let a = self.list.iter_mut().find(|a| a.relay() == Some(from))?;
        a.used = Instant::now();
        match a.client.send_to(UDP, to, data, now) {
            Ok(Some(t)) => {
                let t = t.build();
                self.sent += 1;
                a.transmit(t.data, t.to);
            }
            // ponytail: the packet that finds no permission is dropped; ICE retransmits its checks.
            // Send indications only, no ChannelBind (4 bytes less per packet).
            Err(SendError::NoPermission) => {
                self.no_perm += 1;
                let _ = a.client.create_permission(UDP, to.ip(), now);
            }
            _ => {}
        }
        Some(a.kind)
    }

    /// Service each allocation in turn. Poll buffered frames before reading another chunk.
    pub fn recv(&mut self, mut deliver: impl FnMut(SocketAddr, SocketAddr, &[u8])) -> bool {
        let now = self.now();
        let mut buf = [0u8; 2048];
        let count = self.list.len();
        let mut idle = 0;
        let mut busy = false;
        for _ in 0..RECV_BUDGET {
            if idle == count { break; }
            let i = self.next_recv % count;
            self.next_recv = (i + 1) % count;
            let a = &mut self.list[i];
            let relay = a.relay();
            let mut got = |data: &[u8], peer| {
                if let Some(relay) = relay {
                    self.recvd += 1;
                    deliver(peer, relay, data);
                }
            };
            match &a.io {
                Io::Udp { sock, .. } => {
                    let Ok((n, from)) = sock.recv_from(&mut buf) else { idle += 1; continue };
                    if let TurnRecvRet::PeerData(d) = a.client.recv(Transmit::new(&buf[..n], UDP, from, a.local), now) {
                        got(d.data(), d.peer);
                    }
                }
                Io::Stream { rx, .. } => {
                    // A chunk may hold several TURN frames, or part of one: the client buffers them.
                    if let Some(d) = a.client.poll_recv(now) {
                        got(d.data(), d.peer);
                    } else {
                        let chunk = match rx.try_recv() {
                            Ok(c) => c,
                            Err(e) => {
                                a.failed |= e == TryRecvError::Disconnected;
                                idle += 1;
                                continue;
                            }
                        };
                        let remote = a.client.remote_addr();
                        if let TurnRecvRet::PeerData(d) = a.client.recv(Transmit::new(chunk.as_slice(), TransportType::Tcp, remote, a.local), now) {
                            got(d.data(), d.peer);
                        }
                    }
                }
            }
            busy = true;
            idle = 0;
        }
        busy
    }

    /// Drive refreshes and retransmits; logs allocation results; forgets closed allocations.
    pub fn tick(&mut self) {
        let now = self.now();
        let base = self.base;
        let gen = self.gen;
        let mut next = vec![];
        let mut errors = vec![];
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
            if a.deleted && !open {
                eprintln!("TURN: alocação antiga {} ({}) liberada", a.client.remote_addr(), a.kind.name());
                return false;
            }
            let remote = a.client.remote_addr();
            match &a.io {
                Io::Udp { sock, .. } => {
                    while let Some(t) = a.client.poll_transmit(now) {
                        drop(sock.send_to(&t.data, t.to));
                    }
                }
                // Control is never silently dropped: retry in order or fail the allocation.
                Io::Stream { tx, .. } => {
                    let fresh = std::iter::from_fn(|| a.client.poll_transmit(now).map(|t| t.data.to_vec()));
                    if let Err(why) = send_control(tx, &mut a.held, fresh) {
                        errors.push(format!("{} {remote}: {why}; alocação encerrada", a.kind.name()));
                        a.failed = true;
                    }
                }
            }
            while let Some(e) = a.client.poll_event() {
                match e {
                    TurnEvent::AllocationCreated(_, relay) => eprintln!("TURN: relay {relay} via {remote} ({})", a.kind.name()),
                    TurnEvent::AllocationCreateFailed(_) => {
                        eprintln!("TURN: {remote} ({}) recusou a alocação", a.kind.name());
                        a.failed = true;
                    }
                    e => eprintln!("TURN: {:.1}s {e:?}", base.elapsed().as_secs_f64()),
                }
            }
            // Never got a relay: fall back to the next transport (UDP, TCP, TLS).
            if !a.deleted && a.relay().is_none() && (a.failed || !open || a.born.elapsed() >= ALLOC_TIMEOUT) {
                let why = if a.failed || !open { "recusou ou a conexão caiu" } else { "sem resposta em 5 s" };
                errors.push(format!("{} {remote}: {why}", a.kind.name()));
                match a.rest.first() {
                    Some(t) => {
                        eprintln!("TURN: {remote} ({}) sem alocação; tentando {} {}", a.kind.name(), t.kind.name(), t.addr);
                        next.push((std::mem::take(&mut a.rest), std::mem::take(&mut a.user), std::mem::take(&mut a.pass), a.gen));
                    }
                    None => eprintln!("TURN: {remote} ({}) sem alocação; sem outro transporte", a.kind.name()),
                }
                return false;
            }
            open && !a.failed
        });
        for e in errors {
            self.error(e);
        }
        for (targets, user, pass, gen) in next {
            self.start(targets, user, pass, gen);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn control_only_stream_yields_and_resumes() {
        let local = SocketAddr::from(([127, 0, 0, 1], 1234));
        let remote = SocketAddr::from(([127, 0, 0, 1], 3478));
        let config = TurnConfig::new(TurnCredentials::new("user", "pass"));
        let (input, rx) = mpsc::sync_channel(RECV_BUDGET + 3);
        // STUN Binding indications: distinct transaction IDs, no peer media.
        let indication = |id: usize| {
            let mut bytes = vec![0u8; 20];
            bytes[..8].copy_from_slice(&[0, 0x11, 0, 0, 0x21, 0x12, 0xa4, 0x42]);
            bytes[16..].copy_from_slice(&(id as u32).to_be_bytes());
            bytes
        };
        for id in 0..RECV_BUDGET + 3 { input.try_send(indication(id)).unwrap(); }
        drop(input);
        let now = Instant::now();
        let mut relays = Relays::new();
        relays.list.push(Alloc {
            client: TurnClientTcp::allocate(local, remote, config).into(),
            io: Io::Stream { tx: mpsc::sync_channel(1).0, rx, paced: mpsc::sync_channel(1).0 },
            kind: Kind::Tcp, local, used: now, born: now, gen: 0, deleted: false, failed: false,
            rest: vec![], user: String::new(), pass: String::new(), held: VecDeque::new(),
        });
        assert!(relays.recv(|_, _, _| panic!("unexpected media")));
        assert!(!relays.list[0].failed);
        let Io::Stream { rx, .. } = &relays.list[0].io else { unreachable!() };
        assert_eq!(rx.try_recv().unwrap(), indication(RECV_BUDGET));
        assert!(relays.recv(|_, _, _| panic!("unexpected media")));
        assert!(relays.list[0].failed); // EOF only after the remaining chunks.
        assert!(!relays.recv(|_, _, _| panic!("unexpected media")));
    }

    #[test]
    fn control_recovers_in_fifo_order() {
        let (tx, rx) = mpsc::sync_channel(1);
        let mut held = VecDeque::new();
        send_control(&tx, &mut held, (0..3).map(|n| vec![n])).unwrap();
        assert_eq!(rx.recv().unwrap(), (vec![0], None));
        send_control(&tx, &mut held, std::iter::once(vec![3])).unwrap();
        for n in 1..=3 {
            assert_eq!(rx.try_recv().unwrap(), (vec![n], None));
            send_control(&tx, &mut held, std::iter::empty()).unwrap();
        }
        assert!(held.is_empty());
    }

    #[test]
    fn control_overflow_fails_at_limit() {
        let (tx, _rx) = mpsc::sync_channel(0);
        let mut held = VecDeque::new();
        send_control(&tx, &mut held, (0..HELD_CONTROL_LIMIT).map(|_| vec![1])).unwrap();
        assert_eq!(send_control(&tx, &mut held, std::iter::once(vec![2])), Err("limite da fila de controle excedido"));
        assert_eq!(held.len(), HELD_CONTROL_LIMIT);
    }

    #[test]
    fn urls() {
        let ice = json!({"iceServers": [
            {"urls": "stun:stun.l.google.com:19302"},
            {"urls": ["turn:a.example:3478?transport=udp", "turn:a.example:80?transport=tcp", "turns:a.example:443"], "username": "u", "credential": "p"},
            {"urls": "turn:b.example", "username": "u2", "credential": "p2"},
            {"urls": "turn:c.example"}
        ]});
        let got = turn_urls(&ice);
        let row = |k, h: &str, u: &str, p: &str| (k, h.to_string(), u.to_string(), p.to_string());
        assert_eq!(
            got,
            vec![
                row(Kind::Udp, "a.example:3478", "u", "p"),
                row(Kind::Tcp, "a.example:80", "u", "p"),
                row(Kind::Tls, "a.example:443", "u", "p"),
                row(Kind::Udp, "b.example:3478", "u2", "p2"),
            ]
        );
        let tls = json!({"iceServers": [{"urls": "turns:t.example", "username": "u", "credential": "p"}]});
        assert_eq!(turn_urls(&tls)[0].1, "t.example:5349");
        assert!(turn_urls(&json!({})).is_empty());
    }

    #[test]
    fn diagnostic_has_no_credentials() {
        let mut r = Relays::new();
        let t = |kind, port| Target { kind, addr: SocketAddr::from(([127, 0, 0, 1], port)), host: "turn.example".into() };
        r.servers = vec![Server { targets: vec![t(Kind::Udp, 3478), t(Kind::Tcp, 3478), t(Kind::Tls, 5349)], user: "1700000000:sp2p".into(), pass: "s3cr3t-pass".into() }];
        r.error("udp 127.0.0.1:3478: sem resposta em 5 s".into());
        assert!(r.down(), "no allocation of the newest generation");
        let d = r.diagnostic();
        assert!(d.contains("udp 127.0.0.1:3478 (turn.example), tcp 127.0.0.1:3478 (turn.example), tls 127.0.0.1:5349 (turn.example)"), "{d}");
        assert!(d.contains("erro: udp 127.0.0.1:3478: sem resposta em 5 s"), "{d}");
        assert!(!d.contains("s3cr3t-pass") && !d.contains("1700000000:sp2p"), "credentials leaked: {d}");
        for i in 0..20 {
            r.error(format!("e{i}"));
        }
        assert_eq!(r.diagnostic().matches("erro:").count(), MAX_ERRORS);
        assert!(!Relays::new().down(), "no TURN configured is not TURN down");
    }

    #[test]
    fn relay_candidate() {
        let c = Candidate::relayed("127.0.0.1:50000".parse().unwrap(), "127.0.0.1:4000".parse().unwrap(), "udp").unwrap();
        assert!(c.to_sdp_string().contains("typ relay"));
    }

    /// The TCP/TLS pump round-trips bytes through TLS with a self-signed certificate.
    /// End to end: e2e/native-1a.js --relay-tls (same certificate as test CA).
    #[test]
    fn fail_mask_kinds() {
        assert_eq!(fail_mask("all"), 7);
        assert_eq!(fail_mask("udp,tcp"), 1 << Kind::Udp as u8 | 1 << Kind::Tcp as u8);
        assert_eq!(fail_mask(""), 0);
    }

    #[test]
    fn tls_pump() {
        // Test-only self-signed RSA pair (SChannel's from_pkcs8 takes RSA keys only).
        let id = native_tls::Identity::from_pkcs8(include_bytes!("testdata/localhost.crt"), include_bytes!("testdata/localhost.key")).unwrap();
        let acceptor = native_tls::TlsAcceptor::new(id).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut s = acceptor.accept(listener.accept().unwrap().0).unwrap();
            let mut buf = [0u8; 64];
            let n = s.read(&mut buf).unwrap();
            s.write_all(&buf[..n]).unwrap();
            std::thread::sleep(Duration::from_millis(500));
        });
        let c = native_tls::TlsConnector::builder().danger_accept_invalid_certs(true).build().unwrap();
        let (tx, rx) = stream(addr, Some((c, "localhost".into())));
        tx.send((b"allocate".to_vec(), None)).unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), b"allocate");
    }

    #[test]
    fn pacer_queue_saturates_and_recovers() {
        let (gate_tx, gate) = mpsc::channel::<()>();
        let (sent_tx, sent) = mpsc::channel::<u8>();
        let tx = pacer(move |d, _| {
            let _ = gate.recv(); // blocked "socket" until the test opens it
            sent_tx.send(d[0]).unwrap();
            Ok(())
        });
        let to: SocketAddr = "127.0.0.1:9".parse().unwrap();
        let before = STALE_DROPS.load(Relaxed);
        let ok = (0..QUEUE + 50).filter(|_| offer(&tx, (vec![1], to))).count();
        assert!(ok <= QUEUE + 1, "queue unbounded: {ok}");
        assert!(STALE_DROPS.load(Relaxed) - before >= 49, "full queue must count drops");
        drop(gate_tx); // socket drains
        for _ in 0..ok {
            sent.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        assert!(offer(&tx, (vec![2], to)), "queue must accept again after draining");
        assert_eq!(sent.recv_timeout(Duration::from_secs(5)).unwrap(), 2);
    }
}
