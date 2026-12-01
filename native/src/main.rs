//! Stream P2P native presenter (slice 1a): creates a session on the server, prints the invite and
//! streams the screen (1080p60, H.264) + system audio (Opus) to web viewers.
//!
//! native.exe --server <url> [--name N] [--monitor I] [--synth] [--audio system|tone|off] [--exclude A,B]
//!            [--codec h264|h265|av1|vp9|vp8] [--profile 42e01f|42001f|4d001f] [--encoder hardware|software] [--kbps N] [--mode 720p30|1080p60|1440p60] [--upload MBPS]
//! stdout: the invite link, then JSON lines answering stdin commands (tests, and the 1b UI later):
//!   {"cmd":"stats"} | {"cmd":"bitrate","kbps":N} | {"cmd":"fault","n":N}
//!   {"cmd":"retry"} (TURN again) | {"cmd":"diag"} (TURN diagnostic, no credentials) | {"cmd":"audioSettings"}
//!   {"cmd":"heal"} clears SP2P_TURN_FAIL=all|udp,tcp / SP2P_AUDIO_FAIL=1 (test faults)
//! Catalog §2.9 warnings are stdout lines "Aviso: ...".
//!   | {"cmd":"source","monitor":I} | {"cmd":"source","window":HWND} | {"cmd":"source","synth":true}
//!     (the live source switch: same peers, new capture; the encoder reopens only on a new size)
//!   | {"cmd":"priority","value":"quality|balanced|fps"} (what gives way when the network tightens, live)
//!   | {"cmd":"bwe","kbps":N} (test: pretend the estimate is N; 0 = the real one again)
//!   | {"cmd":"cap","kbps":N} (test: drop what leaves the socket above N kbps, a real tight uplink; 0 = off)
//!   | {"cmd":"exclude","names":["Discord"]} (apps left out of the screen's sound, live; --exclude at start)
//! stderr: the log (catalog §2.9 plan-B messages included).
//!   {"cmd":"chat"|"rename"|"passTurn"|"mod",..} and `Evento: <json>` lines on stdout (slice 6b, room.rs)
//!   {"cmd":"requestTurn"|"cancelRequest"|"declineRequest"|"startStream"} | {"cmd":"pause","paused"} (slice 15b)
//!   {"cmd":"voice","mic"?,"ptt"?,"pttDown"?,"deaf"?,"volume"?:{"id","v"},"master"?,"out"?} (slice 6/15b, voice.rs)
//! --voice mic|tone|off: the session voice mesh (default mic); --voice-aec off: Raw mic, no AEC/NS.
//! --ui (slice 1b): the "Transmitir" window (picker + preview); the button runs this same exe
//! headless as a child process, so the 1a path is what streams.
//! No presenter flags (the user CLI of cli.rs, or a streamp2p:// link): the slice 9 app (shell.rs).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod audio;
mod blur;
mod capture;
mod cli;
mod decode;
mod encode;
mod msvc_shim;
mod net;
mod pixel;
mod room;
mod rung;
mod shell;
mod speedtest;
mod sysaudio;
mod transcode;
mod turn;
mod ui;
mod update;
mod viewer;
mod voice;
mod ws;

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::net::SocketAddr;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use str0m::media::{Frequency, MediaTime};
use str0m::net::{Protocol, Receive};
use str0m::bwe::BweKind;
use str0m::{Event, IceConnectionState, Input, Output};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_NV12;

use capture::{Screen, Synth};
use encode::{Codec, Encoder, Faults, Profile, E_UNEXPECTED};
use net::{Answer, Peer, PT_OPUS};

const DEFAULT_KBPS: u32 = 8000; // server/topology.js MODES['1080p60']
const KEY_MIN_GAP: Duration = Duration::from_millis(500);
/// Recreates of the same encoder before falling back: other format to H.264, then GPU to software [ADR §2.9].
const FALLBACK_AFTER: u64 = 3;
const NO_GPU: &str = "Sua placa de vídeo não codifica vídeo. A transmissão vai usar mais processador. Dica: baixe a resolução ou o fps.";

pub struct Args {
    server: String,
    name: String,
    monitor: Option<usize>,
    synth: bool,
    audio: String,
    profile: Profile,
    codec: Codec,
    software: bool,
    kbps: u32,
    upload_mbps: f64,
    window: Option<isize>,
    exclude: Option<Vec<String>>,
    priority: Priority,
    // TWCC estimate that drives --priority on a real link; --no-bwe turns it off (A/B latency).
    bwe: bool,
    ui: bool,
    render: ui::Render,
    bench: Option<u64>,
    // Filho da janela: stdin fechado = pai morreu (inclusive à força), então encerra.
    exit_on_eof: bool,
    lobby: bool,
    voice: String,
    voice_aec: bool,
    watch: Option<String>,
    latency: String,
    mode: String,
}

pub const USAGE: &str = "uso: native.exe --server <url> [--watch <código>] [--ui [--render swapchain|femtovg|skia|partial] [--bench <s>]] [--name <apelido>] [--monitor <n> | --window <hwnd>] [--synth] [--audio system|tone|off] [--codec h264|h265|av1|vp9|vp8] [--profile 42e01f|42001f|4d001f] [--encoder hardware|software] [--mode 720p30|1080p60|1440p60] [--kbps <n>] [--upload <Mbps>] [--exclude app1,app2] [--priority quality|balanced|fps] [--no-bwe] [--voice mic|tone|off] [--voice-aec on|off] [--latency auto|80|150|300]";

pub fn parse_args(mut it: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut a = Args { server: String::new(), name: "Transmissor".into(), monitor: None, synth: false, audio: "system".into(), profile: Profile::ConstrainedBaseline, codec: Codec::H264, software: false, kbps: DEFAULT_KBPS, upload_mbps: 50.0, window: None, exclude: None, priority: Priority::Balanced, bwe: true, ui: false, render: ui::Render::Swapchain, bench: None, exit_on_eof: false, lobby: false, voice: "mic".into(), voice_aec: true, watch: None, latency: "auto".into(), mode: "1080p60".into() };
    if let Ok(v) = std::env::var("SP2P_CODEC") {
        a.codec = Codec::parse(&v).ok_or_else(|| format!("SP2P_CODEC inválido: {v}"))?;
    }
    while let Some(k) = it.next() {
        let mut val = || it.next().ok_or_else(|| format!("{k} precisa de um valor\n{USAGE}"));
        match k.as_str() {
            "--server" => a.server = val()?,
            "--name" => a.name = val()?,
            "--monitor" => a.monitor = Some(val()?.parse().map_err(|_| "--monitor: número")?),
            "--window" => a.window = Some(val()?.parse().map_err(|_| "--window: HWND em decimal")?),
            "--ui" => a.ui = true,
            "--render" => {
                let v = val()?;
                a.render = ui::Render::parse(&v).ok_or_else(|| format!("--render inválido: {v}"))?
            }
            "--watch" => a.watch = Some(val()?),
            "--bench" => a.bench = Some(val()?.parse().map_err(|_| "--bench: segundos")?),
            "--lobby" => a.lobby = true,
            "--synth" => a.synth = true,
            "--exit-on-stdin-eof" => a.exit_on_eof = true,
            "--audio" => a.audio = val()?.to_string(),
            "--voice" => a.voice = val()?,
            "--voice-aec" => a.voice_aec = val()? != "off",
            // Apps left out of the screen's sound, by executable name without .exe ("" = none).
            "--exclude" => a.exclude = Some(val()?.split(',').map(str::trim).filter(|n| !n.is_empty()).map(String::from).collect()),
            "--profile" => {
                let v = val()?;
                a.profile = Profile::parse(&v).ok_or_else(|| format!("--profile inválido: {v}"))?
            }
            "--codec" => {
                let v = val()?;
                a.codec = Codec::parse(&v).ok_or_else(|| format!("--codec inválido: {v}"))?
            }
            "--encoder" => a.software = val()? == "software",
            "--kbps" => a.kbps = val()?.parse().ok().filter(|&k: &u32| (100..=100_000).contains(&k)).ok_or("--kbps: 100–100000")?,
            "--priority" => {
                let v = val()?;
                a.priority = Priority::parse(&v).ok_or_else(|| format!("--priority inválido: {v}"))?
            }
            "--no-bwe" => a.bwe = false,
            "--upload" => a.upload_mbps = val()?.parse().ok().filter(|&m: &f64| m > 0.0).ok_or("--upload: Mbps > 0")?,
            "--latency" => a.latency = val()?,
            "--mode" => {
                a.mode = val()?;
                if !ui::MODES.iter().any(|&(name, _)| name == a.mode) {
                    return Err(format!("--mode inválido: {}", a.mode));
                }
            }
            "-h" | "--help" => return Err(USAGE.into()),
            _ => return Err(format!("argumento desconhecido: {k}\n{USAGE}")),
        }
    }
    if a.server.is_empty() {
        return Err(USAGE.into());
    }
    if !["mic", "tone", "off"].contains(&a.voice.as_str()) {
        return Err(format!("--voice inválido: {}", a.voice));
    }
    if !["system", "tone", "off"].contains(&a.audio.as_str()) {
        return Err(format!("--audio inválido: {}", a.audio));
    }
    if !["auto", "80", "150", "300"].contains(&a.latency.as_str()) {
        return Err(format!("--latency inválido: {}", a.latency));
    }
    ws::ws_url(&a.server)?;
    Ok(a)
}

/// Stable per-PC id, like the web's localStorage device: the server uses it to evict our own
/// ghost connection on reconnect instead of answering 409.
fn device_id() -> String {
    let dir = std::path::PathBuf::from(std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".into())).join("stream-p2p");
    let path = dir.join("native-device.txt");
    if let Ok(id) = std::fs::read_to_string(&path) {
        if id.trim().len() >= 8 {
            return id.trim().to_string();
        }
    }
    let id = format!("{:?}", windows::core::GUID::new().unwrap_or_default()).to_lowercase();
    let _ = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&path, &id));
    id
}

/// Warning for the user (catalog §2.9): a stdout line the UI/e2e reads, and the log.
pub fn notice(msg: &str) {
    let mut o = std::io::stdout().lock();
    let _ = writeln!(o, "Aviso: {msg}");
    let _ = o.flush();
}

/// Windows privacy page for the microphone/audio permission (never `cmd /c start`).
fn open_audio_settings() {
    use windows::core::{w, PCWSTR};
    use windows::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
    unsafe { ShellExecuteW(None, w!("open"), w!("ms-settings:privacy-microphone"), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
}

fn out(v: Value) {
    let mut o = std::io::stdout().lock();
    let _ = writeln!(o, "{v}");
    let _ = o.flush();
}

fn d3d() -> (ID3D11Device, ID3D11DeviceContext) {
    let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
    for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
        let (mut device, mut ctx) = (None, None);
        let r = unsafe { D3D11CreateDevice(None, driver, HMODULE::default(), flags, None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut ctx)) };
        if r.is_ok() {
            if driver == D3D_DRIVER_TYPE_WARP {
                eprintln!("gpu: sem dispositivo D3D11 de hardware; usando WARP (software)");
            }
            let device: ID3D11Device = device.unwrap();
            unsafe {
                if let Ok(mt) = windows::core::Interface::cast::<ID3D11Multithread>(&device) {
                    let _ = mt.SetMultithreadProtected(true);
                }
            }
            return (device, ctx.unwrap());
        }
    }
    eprintln!("erro: nenhum dispositivo Direct3D 11 disponível");
    std::process::exit(1);
}

/// Hardware MFT first; without one, the Microsoft software MFT (catalog §2.9 "sem GPU").
/// Formats other than H.264 exist only on the GPU: if that MFT fails, H.264 takes over.
/// Err only when even the software MFT does not open: the caller decides (exit at start, retry later).
fn make_encoder(device: &ID3D11Device, ctx: &ID3D11DeviceContext, w: u32, h: u32, fps: u32, codec: Codec, software: bool, profile: Profile, bps: u32) -> windows::core::Result<Encoder> {
    if codec != Codec::H264 {
        match Encoder::new(device, ctx, w, h, fps, codec, false, profile, bps) {
            Ok(e) => return Ok(e),
            Err(e) => eprintln!("aviso: este PC não codifica {} ({e}); usando H.264", codec.label()),
        }
    }
    if !software {
        match Encoder::new(device, ctx, w, h, fps, Codec::H264, false, profile, bps) {
            Ok(e) => return Ok(e),
            Err(e) => eprintln!("aviso: Sua placa de vídeo não codifica vídeo ({e}). A transmissão vai usar mais processador (MFT H.264 de software)."),
        }
    }
    if std::env::var("SP2P_TEST_SW_FAIL").is_ok() {
        return Err(windows::core::Error::new(E_UNEXPECTED, "falha injetada no MFT de software (teste)"));
    }
    Encoder::new(device, ctx, w, h, fps, Codec::H264, true, profile, bps)
}

/// Encoder did not reopen: warn and schedule the next try. Backoff 1 s doubling to 30 s.
/// ponytail: the old (failing) encoder stays in `enc` until a reopen works; no frames are fed meanwhile.
fn reopen_failed(e: &windows::core::Error, codec: Codec, sw: bool, wait: Duration) -> (Instant, Duration, Codec, bool) {
    let wait = (wait * 2).clamp(Duration::from_secs(1), Duration::from_secs(30));
    eprintln!("aviso: O codificador falhou, reiniciando. ({e}; nova tentativa em {} s)", wait.as_secs());
    println!("Aviso: O codificador falhou, reiniciando.");
    (Instant::now() + wait, wait, codec, sw)
}

enum Source {
    Screen(Screen),
    Synth(Synth),
}

/// Output height for a target rate. Down below 2500/1000 kbps (NVENC at 1080p does not go under
/// ~2 Mbps, so the BWE collapses); back up only 25% above the line (no flapping).
fn rung(kbps: u32, cur: u32, max_h: u32) -> u32 {
    let up = |line: u32| if cur < max_h.min(if line == 2500 { 1080 } else { 720 }) { line * 5 / 4 } else { line };
    if kbps < up(1000) { 540 } else if kbps < up(2500) { 720 } else { max_h }
}

impl Source {
    /// Rebuilds the scaler (Screen) or the frame size (Synth) for a height cap.
    fn scale(&mut self, max_h: u32) -> windows::core::Result<()> {
        match self {
            Source::Screen(s) => s.scale(max_h),
            Source::Synth(s) => {
                *s = Synth::new(max_h * 16 / 9, max_h);
                Ok(())
            }
        }
    }

    fn size(&self) -> (u32, u32) {
        match self {
            Source::Screen(s) => (s.w, s.h),
            Source::Synth(s) => (s.w, s.h),
        }
    }
}

/// The `source` command's target: `synth`, a `window` (HWND) or a `monitor` index.
fn open_source(v: &Value, device: &ID3D11Device, ctx: &ID3D11DeviceContext, max_h: u32, fps: u32) -> windows::core::Result<Source> {
    if v["synth"].as_bool() == Some(true) {
        return Ok(Source::Synth(Synth::new(max_h * 16 / 9, max_h)));
    }
    let item = capture::item(v["monitor"].as_u64().map(|m| m as usize), v["window"].as_i64().map(|h| h as isize))?;
    Screen::new(device, ctx, &item, max_h, fps).map(Source::Screen)
}

/// What gives way when the network tightens (web/stream.js PRIORITIES, default balanced).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Priority {
    Quality,
    Balanced,
    Fps,
}

impl Priority {
    fn parse(s: &str) -> Option<Priority> {
        Some(match s {
            "quality" => Priority::Quality,
            "balanced" => Priority::Balanced,
            "fps" => Priority::Fps,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Priority::Quality => "quality",
            Priority::Balanced => "balanced",
            Priority::Fps => "fps",
        }
    }

    /// Encoder kbps and frame rate for an estimate `est` under the ceiling `cap`. Quality keeps the
    /// bits per frame (sharp text) by dropping fps; fps keeps 60 and lets each frame get blurrier;
    /// balanced holds 60 until the estimate halves, then drops fps down to 30.
    /// ponytail: fps blurs instead of lowering the resolution (the web's maintain-framerate); a smaller
    /// output means a new video processor and encoder, a live resize if blur shows on text.
    fn degrade(self, est: Option<u64>, cap: u32, max_fps: u32) -> (u32, u32) {
        let Some(est) = est else { return (cap, max_fps) };
        let kbps = ((est * 3 / 4) as u32).clamp(300, cap); // ponytail: 25% headroom, str0m probes overshoot the link ~20% and the HW encoder overshoots its target
        let ratio = kbps as f64 / cap as f64;
        let fps = match self {
            Priority::Fps => max_fps as f64,
            Priority::Balanced if ratio >= 0.5 => max_fps as f64,
            Priority::Balanced => (max_fps as f64 * ratio * 2.0).max(30.0),
            Priority::Quality if ratio >= 0.9 => max_fps as f64,
            Priority::Quality => (max_fps as f64 * ratio).max(15.0),
        };
        (kbps, fps.round() as u32)
    }
}

/// Test-only tight uplink ({"cmd":"cap"}): a bottleneck queue at `bps`, 1 s deep (a home router's buffer), drops past that.
/// ponytail: one fixed queue; loss without queuing or a shared link is untested.
struct Uplink {
    bps: f64,
    free_at: Instant,
    queue: std::collections::VecDeque<(Instant, Vec<u8>, SocketAddr)>,
}

impl Uplink {
    fn new(kbps: u64) -> Self {
        Uplink { bps: kbps as f64 * 1000.0, free_at: Instant::now(), queue: Default::default() }
    }
    fn push(&mut self, data: &[u8], to: SocketAddr) {
        let now = Instant::now();
        let start = self.free_at.max(now);
        if start - now > Duration::from_millis(1000) {
            return;
        }
        self.free_at = start + Duration::from_secs_f64(data.len() as f64 * 8.0 / self.bps);
        self.queue.push_back((self.free_at, data.to_vec(), to));
    }
    fn flush(&mut self, sock: &std::net::UdpSocket) {
        let now = Instant::now();
        while self.queue.front().is_some_and(|q| q.0 <= now) {
            let (_, data, to) = self.queue.pop_front().unwrap();
            let _ = sock.send_to(&data, to);
        }
    }
}

#[derive(Default)]
struct Counters {
    captured: u64,
    encoded: u64,
    bytes: u64,
    keys: u64,
    dropped: u64,
    faults: u64,
    recreates: u64,
    enc_ms: f64,
    max_out_gap_ms: f64,
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.first().map(String::as_str) == Some("--render-screen") {
        std::process::exit(pixel::main(&argv[1..])); // pixel tests: software render to PNG, no window
    }
    if let Some(code) = shell::main(&argv) {
        std::process::exit(code); // slice 9: the app (CLI, deep link, tray), not the presenter
    }
    // A presenter run of the GUI-subsystem exe from a terminal borrows it for the log; pipes stay.
    if unsafe { windows::Win32::System::Console::GetStdHandle(windows::Win32::System::Console::STD_ERROR_HANDLE) }.map_or(true, |h| h.is_invalid() || h.0.is_null()) {
        let _ = unsafe { windows::Win32::System::Console::AttachConsole(windows::Win32::System::Console::ATTACH_PARENT_PROCESS) };
    }
    let mut args = parse_args(std::env::args().skip(1)).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(2);
    });
    if args.ui {
        ui::run(&args); // winit needs the main thread as STA: no RoInitialize(MTA) here
        return;
    }
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        windows::Win32::Media::timeBeginPeriod(1);
        let _ = windows::Win32::System::WinRT::RoInitialize(windows::Win32::System::WinRT::RO_INIT_MULTITHREADED);
    }
    str0m::crypto::from_feature_flags().install_process_default();
    turn::FAIL.store(turn::fail_mask(&std::env::var("SP2P_TURN_FAIL").unwrap_or_default()), std::sync::atomic::Ordering::Relaxed);
    audio::FAIL.store(std::env::var("SP2P_AUDIO_FAIL").is_ok(), std::sync::atomic::Ordering::Relaxed);
    if let Some(code) = &args.watch {
        viewer::run(&args.server, code, if args.name == "Transmissor" { "Espectador" } else { &args.name }, &args.voice, args.voice_aec);
        return;
    }

    let signaling = ws::Ws::connect(&args.server).unwrap_or_else(|e| {
        eprintln!("erro: {e}");
        std::process::exit(2);
    });
    let device_id = device_id();
    let (cmd_tx, cmd_rx) = mpsc::channel::<Value>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str(&line) {
                if cmd_tx.send(v).is_err() {
                    break;
                }
            }
        }
    });

    let mut me = String::new();
    let mut code: Option<String> = None;
    let mut vc = voice::Voice::new(&args.voice, args.voice_aec);

    let sock = net::bind().unwrap_or_else(|e| {
        eprintln!("erro: UDP: {e}");
        std::process::exit(1);
    });
    let addr: SocketAddr = sock.local_addr().unwrap();
    eprintln!("rede: {addr} (UDP)");

    let mut buf = vec![0u8; 2000];
    let sync_voice = |vc: &mut voice::Voice, s: &Value, me: &str| {
        let ids: Vec<String> = s["members"].as_array().into_iter().flatten().filter_map(|m| m["id"].as_str().map(String::from)).collect();
        vc.sync(me, &ids, addr, &signaling);
    };
    let voice_event = |vc: &mut voice::Voice, m: &Value| {
        match m["type"].as_str().unwrap_or_default() {
            "vsignal" => vc.signal(m["from"].as_str().unwrap_or_default(), &m["data"], addr, &signaling),
            "peerLeft" => vc.drop_peer(m["id"].as_str().unwrap_or_default()),
            "forceMute" => {
                vc.mic = false;
                signaling.send(json!({"type": "mic", "on": false}));
                eprintln!("voz: {} silenciou seu microfone para todos", m["by"].as_str().unwrap_or("?"));
            }
            _ => {}
        }
    };
    let voice_command = |vc: &mut voice::Voice, v: &Value, joined: bool| {
        let was = vc.mic;
        vc.command(v);
        if args.voice == "off" { vc.mic = false; }
        if joined && vc.mic != was { signaling.send(json!({"type":"mic", "on":vc.mic})); }
    };
    if args.lobby {
        vc.mic = args.voice == "tone";
        let mut announce_mic = true;
        loop {
            while let Ok(m) = signaling.rx.try_recv() {
                match m["type"].as_str() {
                    Some("hello") => {
                        me = m["id"].as_str().unwrap_or_default().into();
                        announce_mic = true;
                        signaling.send(match &code {
                            Some(c) => json!({"type":"join", "code":c, "name":args.name, "device":device_id}),
                            None => json!({"type":"create", "name":args.name, "device":device_id}),
                        });
                    }
                    Some("session") => {
                        if let Some(n) = m["session"]["members"].as_array().into_iter().flatten().find(|p| p["id"] == me).and_then(|p| p["name"].as_str()) {
                            args.name = n.into();
                        }
                        if code.is_none() {
                            if let Some(c) = m["session"]["code"].as_str() {
                                code = Some(c.into());
                                println!("Convite: {}", ws::invite(&args.server, c));
                                let _ = std::io::stdout().flush();
                            }
                        }
                        if announce_mic {
                            signaling.send(json!({"type":"mic", "on":vc.mic}));
                            announce_mic = false;
                        }
                        sync_voice(&mut vc, &m["session"], &me);
                    }
                    Some("_closed") => vc.clear(),
                    _ => {}
                }
                voice_event(&mut vc, &m);
                if let Some(e) = room::event(&m, &me) {
                    println!("{e}");
                    let _ = std::io::stdout().flush();
                }
                if m["type"] == "ended" || (m["type"] == "error" && m["op"] == "join" && code.is_some()) { return; }
            }
            let now = Instant::now();
            for _ in 0..turn::RECV_BUDGET {
                let Ok((n, from)) = sock.recv_from(&mut buf) else { break };
                if let Ok(contents) = buf[..n].try_into() {
                    vc.accepts(Input::Receive(now, Receive { proto: Protocol::Udp, source: from, destination: addr, contents }));
                }
            }
            vc.tick(now);
            vc.poll(&sock, now, true, now);
            vc.retry(now, addr, &signaling);
            match cmd_rx.recv_timeout(Duration::from_millis(5)) {
                Err(mpsc::RecvTimeoutError::Disconnected) if args.exit_on_eof => return,
                Err(_) => {}
                Ok(v) => {
                    if v["cmd"] == "publish" && code.is_some() {
                        args.window = v["window"].as_i64().filter(|h| *h != 0).map(|h| h as isize);
                        args.monitor = v["monitor"].as_u64().map(|i| i as usize);
                        if args.window.is_none() && args.monitor.is_none() { continue; }
                        args.synth = false;
                        if v["audio"] == false { args.audio = "off".into(); }
                        if let Some(p) = v["priority"].as_str().and_then(Priority::parse) { args.priority = p; }
                        if let Some(c) = v["codec"].as_str().and_then(Codec::parse) { args.codec = c; }
                        if let Some(n) = v["upload"].as_f64().filter(|n| *n > 0.0) { args.upload_mbps = n; }
                        if let Some(l) = v["latency"].as_str() { args.latency = l.into(); }
                        if let Some(m) = v["mode"].as_str() { args.mode = m.into(); }
                        if let Some(k) = v["kbps"].as_u64().filter(|k| *k > 0) { args.kbps = k as u32; }
                        break;
                    }
                    if v["cmd"] == "voice" { voice_command(&mut vc, &v, code.is_some()); }
                    if let Some(w) = room::to_ws(&v) { signaling.send(w); }
                    if v["cmd"] == "end" { signaling.send(json!({"type":"end"})); }
                    if v["cmd"] == "settings" { signaling.send(json!({"type":"settings", "patch":v["patch"]})); }
                    if v["cmd"] == "exclude" { args.exclude = v["names"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()); }
                }
            }
        }
    }
    let (device, ctx) = d3d();
    let (max_h, fps) = capture::mode(&args.mode);
    let mut source = if args.synth {
        Source::Synth(Synth::new(max_h * 16 / 9, max_h))
    } else {
        match capture::item(args.monitor, args.window).and_then(|item| Screen::new(&device, &ctx, &item, max_h, fps)) {
            Ok(s) => Source::Screen(s),
            Err(e) => {
                eprintln!("erro: não foi possível capturar a tela: {e}");
                std::process::exit(1);
            }
        }
    };
    let (mut w, mut h) = source.size();
    let mut src_kind = if args.window.is_some() { "window" } else { "monitor" }; // web's st.src
    let mut profile = args.profile;
    let probed = encode::probe();
    eprintln!("formatos deste PC: {}", probed.iter().map(|(c, n)| format!("{} ({n})", c.label())).collect::<Vec<_>>().join(", "));
    // ponytail: the software MFT is H.264 only; --encoder software forces H.264.
    let mut offered: Vec<Codec> = probed.iter().map(|p| p.0).filter(|&c| !args.software || c == Codec::H264).collect();
    let (want, mut notice) = encode::pick(args.codec, &offered);
    let mut enc = make_encoder(&device, &ctx, w, h, fps, want, args.software, profile, args.kbps * 1000).unwrap_or_else(|e| {
        eprintln!("erro: nem o codificador H.264 de software abriu: {e}");
        std::process::exit(1); // only the first open may exit; later ones retry (`retry`)
    });
    if enc.codec != want {
        offered.retain(|&c| c != want);
        notice = Some(encode::unsupported(want));
    }
    if let Some(n) = &notice {
        eprintln!("aviso: {n}");
    }
    // Plan B by necessity (not --encoder software): the window warns after the invite [ADR §2.9].
    let no_gpu = enc.software && !args.software;
    eprintln!("codificador: {} {} ({w}x{h}@{fps}, {} kbps, perfil {:06x})", enc.codec.label(), enc.name, args.kbps, profile.level_id());
    let mut priority = args.priority;
    let mut cap_kbps = args.kbps; // --kbps or the last "bitrate" command: BWE never goes above it
    let mut bwe_override: Option<u64> = None;
    let mut uplink: Option<Uplink> = None;
    let mut target_fps = fps;
    let mut next_feed = Instant::now();
    let mut degrade_at = Instant::now();
    let mut ceiling: Option<(u32, Instant)> = None; // see the collapse ceiling in the priority block
    let mut audio = audio::Audio::new(&args.audio, args.window, args.exclude.clone());
    let turn_rx = turn::watch(args.server.clone());
    let mut relays = turn::Relays::new();

    let start = Instant::now();
    let mut start_sent = false;
    let mut announce_mic = !args.lobby;
    let latency_json = match args.latency.as_str() {
        "80" => json!(80),
        "150" => json!(150),
        "300" => json!(300),
        _ => json!("auto"),
    };
    let start_msg = |src: &str| json!({"type": "startStream", "mode": args.mode, "uploadKbps": args.upload_mbps * 1000.0, "audio": args.audio != "off", "source": src, "latency": latency_json});
    if args.lobby {
        signaling.send(start_msg(src_kind));
        signaling.send(json!({"type":"mic", "on":vc.mic}));
        start_sent = true;
        if let Some(n) = &notice { println!("Aviso: {n}"); }
        if no_gpu { println!("Aviso: {NO_GPU}"); }
    }
    // Paused (web video.setPaused): black frames on the same track, no renegotiation.
    let mut paused = false;
    let black_tex = |w: u32, h: u32| {
        let mut f = vec![16u8; (w * h) as usize]; // NV12 black: Y 16, UV 128
        f.resize((w * h * 3 / 2) as usize, 128);
        capture::tex(&device, w, h, DXGI_FORMAT_NV12, Some(&f)).expect("black frame")
    };
    let mut black = black_tex(w, h);
    let mut cap_h = max_h; // resolution rung (`rung`)
    let mut peers: HashMap<String, Peer> = HashMap::new();
    let mut need_input = 0u32;
    let mut want_key = false;
    let mut last_key = Instant::now() - KEY_MIN_GAP;
    let mut fed_at: HashMap<i64, Instant> = HashMap::new();
    let mut c = Counters::default();
    let mut live: Vec<Value> = vec![];
    let mut watch_gap_until: Option<Instant> = None;
    let mut last_out = Instant::now();
    let mut faults = Faults::new();
    // Encoder that did not reopen [ADR §2.9]: (when, backoff, codec, software). Video pauses meanwhile.
    let mut retry: Option<(Instant, Duration, Codec, bool)> = None;
    let mut inject = 0u32;
    let mut audio_next = Instant::now();
    let mut src_stats_at = Instant::now();
    let mut src_bytes = 0u64;
    let mut src_frames = 0u64;
    let mut host_send_err = 0u64;
    let mut turn_warned = false;

    loop {
        let mut busy = false;

        // ── signaling ──
        while let Ok(m) = signaling.rx.try_recv() {
            busy = true;
            if std::env::var("SP2P_DEBUG").is_ok() {
                eprintln!("ws <- {m}");
            }
            if let Some(e) = room::event(&m, &me) {
                println!("{e}"); // slice 6b: the window's chat/people/status (room.rs)
                let _ = std::io::stdout().flush();
            }
            voice_event(&mut vc, &m);
            match m["type"].as_str().unwrap_or_default() {
                "_open" => eprintln!("servidor: conectado"),
                "_closed" => {
                    eprintln!("servidor: conexão caiu ({}); tentando de novo", m["reason"].as_str().unwrap_or("?"));
                    start_sent = false;
                    peers.clear();
                    vc.clear();
                }
                "hello" => {
                    me = m["id"].as_str().unwrap_or_default().to_string();
                    announce_mic = true;
                    match &code {
                        None => signaling.send(json!({"type": "create", "name": args.name, "device": device_id})),
                        Some(c) => signaling.send(json!({"type": "join", "code": c, "name": args.name, "device": device_id})),
                    }
                }
                "session" => {
                    let s = &m["session"];
                    if let Some(n) = s["members"].as_array().into_iter().flatten().find(|p| p["id"] == me).and_then(|p| p["name"].as_str()) {
                        args.name = n.into();
                    }
                    let first = code.is_none();
                    code = s["code"].as_str().map(String::from).or(code);
                    sync_voice(&mut vc, s, &me);
                    if announce_mic {
                        signaling.send(json!({"type": "mic", "on": vc.mic}));
                        announce_mic = false;
                    }
                    if first {
                        if let Some(c) = &code {
                            println!("Convite: {}", ws::invite(&args.server, c));
                            if let Some(n) = &notice {
                                println!("Aviso: {n}");
                            }
                            if no_gpu {
                                // ponytail: hint only, no button; the presenter is fixed at 1080p60. Add a shortcut when the window picks the mode.
                                println!("Aviso: {NO_GPU}");
                            }
                            let _ = std::io::stdout().flush();
                        }
                    }
                    if !start_sent && s["presenterId"].as_str() != Some(me.as_str()) {
                        start_sent = true;
                        signaling.send(start_msg(src_kind));
                        eprintln!("transmissão: iniciada ({})", args.mode);
                    }
                }
                "error" if m["op"] == "join" && code.is_some() => return,
                "child" => {
                    let id = m["id"].as_str().unwrap_or_default().to_string();
                    let (p, data) = Peer::offer(&id, addr, &relays.candidates(), enc.codec, profile, &offered, args.bwe.then_some(cap_kbps));
                    signaling.send(json!({"type": "signal", "to": id, "data": data}));
                    eprintln!("espectador {}: oferta enviada", &id[..id.len().min(6)]);
                    peers.insert(id, p);
                }
                "childGone" => {
                    peers.remove(m["id"].as_str().unwrap_or_default());
                }
                "signal" => {
                    let from = m["from"].as_str().unwrap_or_default().to_string();
                    let Some(p) = peers.get_mut(&from) else { continue };
                    if let Answer::Refused(why) = p.signal(&m["data"]) {
                        let was = p.plid;
                        if p.codec != Codec::H264 {
                            // One encoder for everyone: this viewer does not decode the chosen
                            // format, so all fall back to H.264, which every browser decodes.
                            let n = format!("espectador não decodifica {}; usando H.264", p.codec.label());
                            eprintln!("aviso: {n} ({why})");
                            live.push(json!({"event": "fallback", "from": p.codec.label(), "to": "H.264", "atMs": start.elapsed().as_millis() as u64}));
                            notice = Some(n);
                            let (bps, sw) = (enc.bitrate, args.software);
                            match make_encoder(&device, &ctx, w, h, fps, Codec::H264, sw, profile, bps) {
                                Ok(e) => drop(std::mem::replace(&mut enc, e)),
                                Err(e) => retry = Some(reopen_failed(&e, Codec::H264, sw, Duration::ZERO)),
                            }
                            need_input = 0;
                            fed_at.clear();
                            let ids: Vec<String> = peers.keys().cloned().collect();
                            for id in ids {
                                let (np, data) = Peer::offer(&id, addr, &relays.candidates(), enc.codec, profile, &offered, args.bwe.then_some(cap_kbps));
                                signaling.send(json!({"type": "signal", "to": id, "data": data}));
                                peers.insert(id, np);
                            }
                            continue;
                        }
                        if was == Profile::ConstrainedBaseline.level_id() {
                            eprintln!("espectador {}: recusou H.264 42e01f ({why}); desistindo dele", &from[..from.len().min(6)]);
                            peers.remove(&from);
                            continue;
                        }
                        // One encoder for everyone: constrained baseline decodes in any H.264 decoder,
                        // so switching the encoder keeps the other viewers working.
                        eprintln!("espectador {}: formato recusado ({:06x}: {why}), usando H.264 42e01f", &from[..from.len().min(6)], was);
                        if profile != Profile::ConstrainedBaseline {
                            profile = Profile::ConstrainedBaseline;
                            let (sw, bps, codec) = (enc.software, enc.bitrate, enc.codec);
                            match make_encoder(&device, &ctx, w, h, fps, codec, sw, profile, bps) {
                                Ok(e) => drop(std::mem::replace(&mut enc, e)),
                                Err(e) => retry = Some(reopen_failed(&e, codec, sw, Duration::ZERO)),
                            }
                            need_input = 0;
                            fed_at.clear();
                        }
                        let (np, data) = Peer::offer(&from, addr, &relays.candidates(), enc.codec, profile, &offered, args.bwe.then_some(cap_kbps));
                        signaling.send(json!({"type": "signal", "to": from, "data": data}));
                        peers.insert(from, np);
                        live.push(json!({"event": "fallback", "from": format!("{was:06x}"), "to": "42e01f", "atMs": start.elapsed().as_millis() as u64}));
                    }
                }
                "streamEnded" => peers.clear(),
                "ended" => {
                    eprintln!("sessão encerrada: {}", m["reason"].as_str().unwrap_or_default());
                    return;
                }
                "error" => eprintln!("servidor: erro {} em {}: {}", m["code"], m["op"].as_str().unwrap_or("?"), m["reason"].as_str().unwrap_or_default()),
                "notice" => eprintln!("servidor: {}", m["reason"].as_str().unwrap_or_default()),
                _ => {}
            }
        }

        // ── local commands ──
        loop {
            let v = match cmd_rx.try_recv() {
                Ok(v) => v,
                // Let the presenter release its encoder before process teardown.
                Err(mpsc::TryRecvError::Disconnected) if args.exit_on_eof => return,
                Err(_) => break,
            };
            match v["cmd"].as_str().unwrap_or_default() {
                "stats" => out(json!({"stats": {
                    "w": w, "h": h, "encoder": enc.name, "codec": enc.codec.label(), "offered": offered.iter().map(|c| c.label()).collect::<Vec<_>>(), "notice": notice, "software": enc.software, "profile": format!("{:06x}", profile.level_id()),
                    "bitrate": enc.bitrate, "captured": c.captured, "encoded": c.encoded, "bytes": c.bytes, "keys": c.keys,
                    "dropped": c.dropped, "faults": c.faults, "recreates": c.recreates,
                    "skipped": match &source { Source::Screen(s) => s.skipped, _ => 0 },
                    "encodeMsAvg": if c.encoded > 0 { c.enc_ms / c.encoded as f64 } else { 0.0 },
                    "peers": peers.len(), "connected": peers.values().filter(|p| p.connected).count(),
                    "audioSamples": audio.samples, "audioSource": audio.source(), "turnDown": turn_warned, "code": code, "live": live, "me": me, "voice": vc.stats(),
                    "turn": {"sent": relays.sent, "recvd": relays.recvd, "noPerm": relays.no_perm, "stale": turn::STALE_DROPS.load(std::sync::atomic::Ordering::Relaxed)},
                    // UI flag for the "servidor de apoio" notice: TURN transport per relayed viewer.
                    "relayed": peers.values().filter_map(|p| p.via.flatten()).map(|k| k.name()).collect::<Vec<_>>(), "hostSendErr": host_send_err,
                    "priority": priority.name(), "targetFps": target_fps, "bweKbps": peers.values().filter_map(|p| p.bwe_kbps).min(), "capKbps": cap_kbps,
                }})),
                "bitrate" => {
                    let kbps = v["kbps"].as_u64().unwrap_or(0) as u32;
                    let t0 = Instant::now();
                    let r = if (100..=100_000).contains(&kbps) { enc.set_bitrate(kbps * 1000).map_err(|e| e.to_string()) } else { Err("kbps fora de 100–100000".into()) };
                    if r.is_ok() {
                        cap_kbps = kbps;
                    }
                    c.max_out_gap_ms = 0.0;
                    watch_gap_until = Some(Instant::now() + Duration::from_secs(1));
                    live.push(json!({"cmd": "bitrate", "kbps": kbps, "ok": r.is_ok(), "error": r.err(), "applyMs": t0.elapsed().as_secs_f64() * 1000.0, "atMs": start.elapsed().as_millis() as u64}));
                }
                "retry" => relays.retry(),
                "diag" => out(json!({"diag": relays.diagnostic()})),
                "audioSettings" => open_audio_settings(),
                "heal" => {
                    turn::FAIL.store(0, std::sync::atomic::Ordering::Relaxed);
                    audio::FAIL.store(false, std::sync::atomic::Ordering::Relaxed);
                }
                "fault" => inject += v["n"].as_u64().unwrap_or(1) as u32,
                "chat" | "rename" | "passTurn" | "mod" | "requestTurn" | "cancelRequest" | "declineRequest" => {
                    if let Some(w) = room::to_ws(&v) {
                        signaling.send(w);
                    }
                }
                // The turn came back (granted or free): same request as the first start.
                "startStream" => {
                    paused = false;
                    signaling.send(start_msg(src_kind));
                }
                "pause" => {
                    paused = v["paused"].as_bool().unwrap_or(!paused);
                    want_key = true; // viewers see the change at once
                    signaling.send(json!({"type": "streamState", "paused": paused}));
                }
                "settings" => {
                    if v["patch"].is_object() {
                        signaling.send(json!({"type": "settings", "patch": v["patch"]}));
                    }
                }
                "end" => signaling.send(json!({"type": "end"})),
                "setLatency" => {
                    let lat = match &v["latency"] {
                        Value::String(s) if s == "auto" => Some(json!("auto")),
                        Value::String(s) if matches!(s.as_str(), "80" | "150" | "300") => Some(json!(s.parse::<u64>().unwrap())),
                        Value::Number(n) if matches!(n.as_u64(), Some(80 | 150 | 300)) => Some(json!(n)),
                        _ => None,
                    };
                    if let Some(lat) = lat {
                        signaling.send(json!({"type": "setLatency", "latency": lat}));
                    }
                }
                "streamAudio" => {
                    if let Some(on) = v["on"].as_bool() {
                        audio.set_enabled(on);
                        signaling.send(json!({"type": "streamState", "audio": on}));
                    }
                }
                "voice" => voice_command(&mut vc, &v, code.is_some()),
                "priority" => {
                    let p = v["value"].as_str().and_then(Priority::parse);
                    live.push(json!({"cmd": "priority", "value": v["value"], "ok": p.is_some(), "atMs": start.elapsed().as_millis() as u64}));
                    priority = p.unwrap_or(priority);
                    degrade_at = Instant::now(); // applies on this tick
                }
                "bwe" => {
                    bwe_override = v["kbps"].as_u64().filter(|&k| k > 0);
                    degrade_at = Instant::now();
                }
                "cap" => uplink = v["kbps"].as_u64().filter(|&k| k > 0).map(Uplink::new),
                "exclude" => {
                    let names: Vec<String> = v["names"].as_array().into_iter().flatten().filter_map(|n| n.as_str().map(String::from)).collect();
                    live.push(json!({"cmd": "exclude", "names": names, "atMs": start.elapsed().as_millis() as u64}));
                    audio.set_exclude(names);
                }
                "source" => {
                    let t0 = Instant::now();
                    let r = open_source(&v, &device, &ctx, cap_h, fps).map(|next| {
                        source = next;
                        if source.size() != (w, h) {
                            (w, h) = source.size();
                            black = black_tex(w, h);
                            match make_encoder(&device, &ctx, w, h, fps, enc.codec, enc.software, profile, enc.bitrate) {
                                Ok(e) => drop(std::mem::replace(&mut enc, e)),
                                Err(e) => retry = Some(reopen_failed(&e, enc.codec, enc.software, Duration::ZERO)),
                            }
                            need_input = 0;
                            fed_at.clear();
                        }
                        want_key = true;
                        src_kind = if v["window"].is_i64() { "window" } else { "monitor" };
                        audio.retarget(v["window"].as_i64().map(|h| h as isize));
                        if start_sent {
                            signaling.send(json!({"type": "streamState", "source": src_kind}));
                        }
                    });
                    if let Err(e) = &r {
                        eprintln!("captura: troca de fonte falhou ({e}); segue a anterior");
                        println!("Aviso: Não deu para trocar a fonte. A transmissão segue com a anterior.");
                    }
                    live.push(json!({"cmd": "source", "ok": r.is_ok(), "error": r.err().map(|e| e.to_string()), "w": w, "h": h, "ms": t0.elapsed().as_secs_f64() * 1000.0, "atMs": start.elapsed().as_millis() as u64}));
                }
                _ => {}
            }
        }

        // ── encoder ──
        if let Some((at, wait, codec, sw)) = retry {
            if Instant::now() >= at {
                retry = match make_encoder(&device, &ctx, w, h, fps, codec, sw, profile, enc.bitrate) {
                    Ok(e) => {
                        drop(std::mem::replace(&mut enc, e));
                        need_input = 0;
                        fed_at.clear();
                        last_key = Instant::now();
                        eprintln!("codificador: reaberto ({} {})", enc.codec.label(), enc.name);
                        None
                    }
                    Err(e) => Some(reopen_failed(&e, codec, sw, wait)),
                };
            }
        }
        let mut outputs = vec![];
        let mut failed: Option<windows::core::Error> = None;
        let mut take = |enc: &mut Encoder, outputs: &mut Vec<(Vec<u8>, i64)>, failed: &mut Option<windows::core::Error>| {
            let r = enc.take();
            if inject > 0 {
                inject -= 1;
                *failed = Some(windows::core::Error::new(E_UNEXPECTED, "falha injetada (teste)"));
                return false;
            }
            match r {
                Ok(Some(o)) => {
                    outputs.push(o);
                    true
                }
                Ok(None) => false,
                Err(e) => {
                    *failed = Some(e);
                    false
                }
            }
        };
        // A failed encoder waiting for its reopen is not polled: its errors would restart the backoff.
        while let Some(t) = retry.is_none().then(|| enc.poll_event()).flatten() {
            busy = true;
            if t == windows::Win32::Media::MediaFoundation::METransformNeedInput.0 as u32 {
                need_input += 1;
            } else if t == windows::Win32::Media::MediaFoundation::METransformHaveOutput.0 as u32 {
                take(&mut enc, &mut outputs, &mut failed);
            }
        }
        if enc.sync() {
            need_input = 1;
        }

        // ── priority: follow the slowest viewer's estimate, twice a second ──
        if degrade_at <= Instant::now() {
            degrade_at = Instant::now() + Duration::from_millis(500);
            let est = bwe_override.or_else(|| peers.values().filter(|p| p.connected).filter_map(|p| p.bwe_kbps).min());
            let (mut kbps, adapted_fps) = priority.degrade(est, cap_kbps, fps);
            // A collapse (estimate under half the current rate) means the link overflowed: the
            // estimate climbed past it. Hold 70% of the rate that broke it for 30 s, or it climbs
            // straight back into the same overflow (measured: 1660 kbps on a 1500 link, 0 fps for 5 s).
            // ponytail: a fixed 30 s ceiling; a moving link needs this to expire sooner.
            let cur_kbps = enc.bitrate / 1000;
            if kbps < cur_kbps / 2 && cur_kbps > 600 {
                ceiling = Some((cur_kbps * 7 / 10, Instant::now() + Duration::from_secs(30)));
            }
            if let Some((c, until)) = ceiling {
                if until > Instant::now() { kbps = kbps.min(c) } else { ceiling = None }
            }
            // ±10% dead band around the current rate (not the cap: at 800 kbps of a 8 Mbps cap that
            // band hid a drop to 300): every estimate wobbles, the encoder needs no change for each.
            let cur = enc.bitrate as f64 / 1000.0;
            if (kbps as f64 - cur).abs() > cur * 0.1 || (kbps == cap_kbps && enc.bitrate != cap_kbps * 1000) {
                let _ = enc.set_bitrate(kbps * 1000);
            }
            target_fps = adapted_fps;
            let r = rung(kbps, cap_h, max_h);
            if r != cap_h && retry.is_none() {
                match source.scale(r) {
                    Ok(()) => {
                        cap_h = r;
                        if source.size() != (w, h) {
                            (w, h) = source.size();
                            eprintln!("degrau: {kbps} kbps → {w}x{h}");
                            black = black_tex(w, h);
                            // Same reopen as a source switch; a fresh encoder starts on an IDR.
                            match make_encoder(&device, &ctx, w, h, fps, enc.codec, enc.software, profile, kbps * 1000) {
                                Ok(e) => drop(std::mem::replace(&mut enc, e)),
                                Err(e) => retry = Some(reopen_failed(&e, enc.codec, enc.software, Duration::ZERO)),
                            }
                            need_input = 0;
                            fed_at.clear();
                            want_key = true;
                        }
                    }
                    Err(e) => eprintln!("degrau: escala falhou ({e})"),
                }
            }
        }
        let t0 = Instant::now();
        // Fewer frames for quality: the encoder only takes one every 1/target_fps.
        let pace_ok = t0 >= next_feed;
        let need_input_paced = if pace_ok { need_input } else { 0 };
        let nv12 = match &mut source {
            Source::Screen(s) => s.next(need_input_paced > 0, want_key && last_key.elapsed() >= KEY_MIN_GAP).unwrap_or_else(|e| {
                eprintln!("captura: {e}");
                None
            }),
            Source::Synth(s) if need_input_paced > 0 => {
                capture::tex(&device, s.w, s.h, DXGI_FORMAT_NV12, Some(s.draw())).ok()
            }
            Source::Synth(_) => None,
        };
        if let Some(nv12) = nv12.filter(|_| retry.is_none()).map(|f| if paused { black.clone() } else { f }) {
            busy = true;
            let iv = Duration::from_nanos(1_000_000_000 / target_fps.max(1) as u64);
            next_feed = (next_feed + iv).max(t0 + iv / 2); // on schedule, never a burst after a late frame
            c.captured += 1;
            if want_key && last_key.elapsed() >= KEY_MIN_GAP {
                enc.force_key();
                c.keys += 1;
                want_key = false;
                last_key = Instant::now();
            }
            let ts = (start.elapsed().as_nanos() / 100) as i64;
            fed_at.insert(ts, t0);
            if let Err(e) = enc.feed(&nv12, ts) {
                failed = Some(e);
            }
            need_input = need_input.saturating_sub(1);
            if enc.sync() {
                while take(&mut enc, &mut outputs, &mut failed) {}
            }
        }

        // Catalog §2.9: an MFT error drops the frame; a repeat recreates the encoder (with an IDR).
        if let Some(e) = failed {
            c.faults += 1;
            c.dropped += 1;
            if faults.hit(Instant::now()) {
                // ponytail: lifetime count, no decay; a rare fault days apart still adds up. Time window if it shows.
                let (mut sw, bps, mut codec) = (enc.software, enc.bitrate, enc.codec);
                let n = if c.recreates + 1 < FALLBACK_AFTER {
                    "O codificador falhou, reiniciando."
                } else if codec != Codec::H264 {
                    codec = Codec::H264;
                    "O codificador falhou de novo. Mudamos para H.264."
                } else if !sw {
                    sw = true;
                    "O codificador da placa de vídeo falhou de novo. A transmissão vai usar mais processador."
                } else {
                    "O codificador falhou, reiniciando."
                };
                eprintln!("aviso: {n} ({e})");
                println!("Aviso: {n}"); // the window shows it (ui.rs start)
                if (codec, sw) != (enc.codec, enc.software) {
                    notice = Some(n.into()); // stats: the format/encoder in use changed
                }
                let t = Instant::now();
                match make_encoder(&device, &ctx, w, h, fps, codec, sw, profile, bps) {
                    Ok(e) => drop(std::mem::replace(&mut enc, e)),
                    Err(e) => retry = Some(reopen_failed(&e, codec, sw, Duration::ZERO)),
                }
                need_input = 0;
                fed_at.clear();
                c.recreates += 1;
                last_key = Instant::now();
                live.push(json!({"event": "recreate", "error": format!("{:#010x}", e.code().0), "codec": enc.codec.label(), "software": enc.software, "ms": t.elapsed().as_secs_f64() * 1000.0, "atMs": start.elapsed().as_millis() as u64}));
                if peers.values().any(|p| p.codec != enc.codec) {
                    offered.retain(|&c| c == enc.codec);
                    let ids: Vec<String> = peers.keys().cloned().collect();
                    for id in ids {
                        let (np, data) = Peer::offer(&id, addr, &relays.candidates(), enc.codec, profile, &offered, args.bwe.then_some(cap_kbps));
                        signaling.send(json!({"type": "signal", "to": id, "data": data}));
                        peers.insert(id, np);
                    }
                }
            } else {
                eprintln!("codificador: erro {:#010x}, quadro descartado", e.code().0);
            }
        }

        for (data, ts) in outputs {
            let now = Instant::now();
            c.encoded += 1;
            c.bytes += data.len() as u64;
            src_bytes += data.len() as u64;
            src_frames += 1;
            if let Some(at) = fed_at.remove(&ts) {
                c.enc_ms += at.elapsed().as_secs_f64() * 1000.0;
            }
            if watch_gap_until.is_some_and(|u| now <= u) {
                c.max_out_gap_ms = c.max_out_gap_ms.max(now.duration_since(last_out).as_secs_f64() * 1000.0);
            } else if watch_gap_until.take().is_some() {
                if let Some(ev) = live.iter_mut().rev().find(|e| e["cmd"] == "bitrate") {
                    ev["maxEncoderGapMs"] = json!(c.max_out_gap_ms);
                }
            }
            last_out = now;
            let rtp = MediaTime::new((ts as u64) * 9 / 1000, Frequency::NINETY_KHZ); // 100 ns → 90 kHz
            for p in peers.values_mut().filter(|p| p.connected) {
                if let (Some(pt), true) = (p.pt(), p.codec == enc.codec) {
                    let wr = p.rtc.writer(p.video).expect("pt() found the writer");
                    let _ = wr.write(pt, now, rtp, data.clone());
                }
            }
        }

        // ── audio: one 20 ms Opus packet per tick, on the wall clock ──
        let now = Instant::now();
        while audio_next <= now {
            busy = true;
            let pkt = audio.next();
            let rtp = MediaTime::new(audio.samples - audio::FRAME as u64, Frequency::FORTY_EIGHT_KHZ);
            for p in peers.values_mut().filter(|p| p.connected) {
                if let Some(wr) = p.rtc.writer(p.audio) {
                    let _ = wr.write(PT_OPUS.into(), now, rtp, pkt.clone());
                }
            }
            audio_next += Duration::from_millis(20);
            if now.duration_since(audio_next) > Duration::from_millis(200) {
                audio_next = now; // stalled: don't burst
            }
        }

        busy |= vc.tick(now);

        // ── srcStats: what leaves the presenter (web/app.js sends it too) ──
        if src_stats_at.elapsed() >= Duration::from_secs(2) && !peers.is_empty() {
            let secs = src_stats_at.elapsed().as_secs_f64();
            signaling.send(json!({"type": "srcStats", "capture": {"w": w, "h": h, "fps": fps}, "w": w, "h": h,
                "fps": (src_frames as f64 / secs).round(), "kbps": (src_bytes as f64 * 8.0 / 1000.0 / secs).round(), "codec": "H264", "limit": "none"}));
            (src_bytes, src_frames, src_stats_at) = (0, 0, Instant::now());
        }

        // ── network ──
        let mut timeout = Instant::now() + Duration::from_millis(50);
        if let Ok(servers) = turn_rx.try_recv() {
            relays.add(servers);
        }
        relays.tick();
        // Catalog §2.9: UDP, TCP and TLS all failed and a viewer only TURN can carry still does
        // not connect (Peer::needs_turn; a slow direct connect is not this). Once per outage;
        // "retry" allocates again.
        let stuck = peers.values().any(|p| p.needs_turn(Instant::now()));
        if !relays.down() {
            turn_warned = false;
        } else if stuck && !turn_warned {
            turn_warned = true;
            crate::notice(turn::WARNING);
            eprintln!("{}", relays.diagnostic());
        }
        let mut drain = |p: &mut Peer, want_key: &mut bool, relays: &mut turn::Relays, host_send_err: &mut u64| -> Instant {
            // Drain due pacer work, but don't advance str0m's clock to a future deadline.
            // Bound each drain so a busy pacer can't starve capture.
            let mut fed = 0;
            loop {
                match p.rtc.poll_output() {
                    Ok(Output::Timeout(t)) => {
                        let now = Instant::now();
                        if t > now || fed >= 2000 {
                            return t;
                        }
                        fed += 1;
                        let _ = p.rtc.handle_input(Input::Timeout(now));
                    }
                    Ok(Output::Transmit(t)) => {
                        // Test cap (slice 15a): only the host path is throttled.
                        let kind = match uplink.as_mut() {
                            Some(u) => {
                                u.push(&t.contents, t.destination);
                                None
                            }
                            None => relays.send(t.source, t.destination, &t.contents),
                        };
                        if kind.is_none() && uplink.is_none() && sock.send_to(&t.contents, t.destination).is_err() {
                            *host_send_err += 1;
                        }
                        // Catalog notice (ADR): media through TURN, logged once per route change.
                        if p.connected && p.via != Some(kind) {
                            p.via = Some(kind);
                            match kind {
                                Some(k) => eprintln!("aviso: espectador {} conectado pelo servidor de apoio (TURN {}). Pode ter um pouco mais de atraso.", &p.id[..p.id.len().min(6)], k.name()),
                                None => eprintln!("espectador {}: conexão direta", &p.id[..p.id.len().min(6)]),
                            }
                        }
                    }
                    Ok(Output::Event(Event::Connected)) => {
                        p.connected = true;
                        p.tries = 0;
                        // The pacer smooths to the estimate and adds delay; frames go out as they come (bench RELAY_BWE).
                        for mid in [p.video, p.audio] {
                            match p.rtc.direct_api().stream_tx_by_mid(mid, None) {
                                Some(tx) => tx.set_unpaced(true),
                                None => eprintln!("espectador {}: sem stream_tx para {mid}", &p.id[..p.id.len().min(6)]),
                            }
                        }
                        *want_key = true;
                        eprintln!("espectador {}: conectado", &p.id[..p.id.len().min(6)]);
                    }
                    Ok(Output::Event(Event::KeyframeRequest(_))) => *want_key = true,
                    Ok(Output::Event(Event::EgressBitrateEstimate(BweKind::Twcc { estimate, .. } | BweKind::Remb { estimate, .. }))) => {
                        p.bwe_kbps = Some(estimate.as_u64() / 1000);
                    }
                    Ok(Output::Event(Event::IceConnectionStateChange(IceConnectionState::Disconnected))) => {
                        eprintln!("espectador {}: desconectado", &p.id[..p.id.len().min(6)]);
                    }
                    Ok(Output::Event(_)) => {}
                    Err(e) => {
                        eprintln!("espectador {}: {e}", &p.id[..p.id.len().min(6)]);
                        p.rtc.disconnect();
                        return Instant::now() + Duration::from_secs(1);
                    }
                }
            }
        };
        for p in peers.values_mut() {
            timeout = timeout.min(drain(p, &mut want_key, &mut relays, &mut host_send_err));
        }
        for _ in 0..turn::RECV_BUDGET {
            let Ok((n, from)) = sock.recv_from(&mut buf) else { break };
            busy = true;
            if let Ok(contents) = buf[..n].try_into() {
                let input = Input::Receive(Instant::now(), Receive { proto: Protocol::Udp, source: from, destination: addr, contents });
                if let Some(p) = peers.values_mut().find(|p| p.rtc.accepts(&input)) {
                    let _ = p.rtc.handle_input(input);
                } else {
                    vc.accepts(input);
                }
            }
        }
        busy |= relays.recv(|source, destination, data| {
            if let Ok(contents) = data.try_into() {
                let input = Input::Receive(Instant::now(), Receive { proto: Protocol::Udp, source, destination, contents });
                if let Some(p) = peers.values_mut().find(|p| p.rtc.accepts(&input)) {
                    let _ = p.rtc.handle_input(input);
                }
            }
        });
        let now = Instant::now();
        let mut media_deadline = now + Duration::from_millis(50);
        for p in peers.values_mut() {
            if now >= timeout || busy {
                let _ = p.rtc.handle_input(Input::Timeout(now));
            }
            media_deadline = media_deadline.min(drain(p, &mut want_key, &mut relays, &mut host_send_err));
        }
        vc.poll(&sock, now, busy, timeout);
        vc.retry(now, addr, &signaling);

        // ── re-offer to viewers that never connected or dropped (web/stream.js recover) ──
        // New TURN credentials: move connected viewers to the new allocation before the old dies.
        let fresh = relays.candidates();
        for p in peers.values_mut().filter(|p| p.connected && p.stale(&fresh)) {
            eprintln!("espectador {}: renovando TURN", &p.id[..p.id.len().min(6)]);
            for data in p.renew(fresh.clone()) {
                signaling.send(json!({"type": "signal", "to": p.id, "data": data}));
            }
        }
        // Not connected yet and a relay showed up after the offer (TURN fell back from UDP to
        // TCP/TLS): offer again now instead of waiting out CONNECT_TIMEOUT.
        let retry: Vec<String> = peers.values().filter(|p| p.needs_retry(now) || (!p.connected && p.stale(&fresh))).map(|p| p.id.clone()).collect();
        for id in retry {
            let tries = peers[&id].tries + 1;
            eprintln!("espectador {}: refazendo a conexão (tentativa {tries})", &id[..id.len().min(6)]);
            let (mut np, data) = Peer::offer(&id, addr, &fresh, enc.codec, profile, &offered, args.bwe.then_some(cap_kbps));
            np.tries = tries;
            signaling.send(json!({"type": "signal", "to": id, "data": data}));
            peers.insert(id, np);
        }

        if let Some(u) = uplink.as_mut() {
            u.flush(&sock);
        }
        if !busy {
            std::thread::sleep(media_wait(Instant::now(), media_deadline));
        }
    }
}

fn media_wait(now: Instant, deadline: Instant) -> Duration {
    // ponytail: preserve the 1 ms poll cap for other inputs; multiplex wakeups if needed.
    deadline.saturating_duration_since(now).min(Duration::from_millis(1))
}

#[cfg(test)]
mod tests {
    #[test]
    fn media_wait_respects_deadline_and_poll_interval() {
        use super::{media_wait, Duration, Instant};

        let now = Instant::now();
        assert_eq!(media_wait(now, now - Duration::from_micros(1)), Duration::ZERO);
        assert_eq!(media_wait(now, now + Duration::from_micros(1)), Duration::from_micros(1));
        assert_eq!(media_wait(now, now + Duration::from_secs(1)), Duration::from_millis(1));
    }

    #[test]
    fn rung_steps_down_and_up_with_hysteresis() {
        use super::rung;
        for (mode, height, fps) in [("720p30", 720, 30), ("1440p60", 1440, 60)] {
            assert_eq!(capture::mode(mode), (height, fps));
            assert_eq!(rung(8000, 540, height), height);
            assert_eq!(Priority::Fps.degrade(None, 8000, fps), (8000, fps));
            assert_eq!(capture::fit(640, 480, height * 16 / 9, height), (640, 480));
        }
        assert_eq!(rung(8000, 1080, 1080), 1080);
        assert_eq!(rung(2400, 1080, 1080), 720);
        assert_eq!(rung(900, 720, 1080), 540);
        assert_eq!(rung(300, 1080, 1080), 540);
        assert_eq!(rung(1100, 540, 1080), 540); // inside the band: stays
        assert_eq!(rung(1300, 540, 1080), 720);
        assert_eq!(rung(2600, 720, 1080), 720);
        assert_eq!(rung(3200, 720, 1080), 1080);
        assert_eq!(rung(1100, 720, 1080), 720);
    }
    use super::*;

    fn args(v: &[&str]) -> Result<Args, String> {
        parse_args(v.iter().map(|s| s.to_string()))
    }

    #[test]
    fn priority_degrades_what_was_asked() {
        assert_eq!(Priority::Balanced.degrade(None, 8000, 60), (8000, 60));
        assert_eq!(Priority::Fps.degrade(Some(2000), 8000, 60), (1500, 60));
        assert_eq!(Priority::Quality.degrade(Some(2000), 8000, 60), (1500, 15));
        assert_eq!(Priority::Quality.degrade(Some(6000), 8000, 60), (4500, 34));
        assert_eq!(Priority::Balanced.degrade(Some(6000), 8000, 60), (4500, 60));
        assert_eq!(Priority::Balanced.degrade(Some(3000), 8000, 60), (2250, 34));
        assert_eq!(Priority::Balanced.degrade(Some(50_000), 8000, 60), (8000, 60)); // never above the ceiling
        assert_eq!(Priority::Fps.degrade(Some(100), 8000, 60), (300, 60)); // floor
        assert_eq!(args(&["--server", "http://x", "--priority", "quality"]).unwrap().priority, Priority::Quality);
        assert!(args(&["--server", "http://x", "--priority", "x"]).is_err());
    }

    #[test]
    fn cli() {
        let a = args(&["--server", "http://localhost:3000", "--name", "Ana"]).unwrap();
        assert_eq!((a.name.as_str(), a.kbps, a.profile, a.synth), ("Ana", 8000, Profile::ConstrainedBaseline, false));
        assert!(args(&[]).is_err());
        assert!(args(&["--server"]).is_err());
        assert!(args(&["--server", "localhost"]).is_err());
        assert!(args(&["--server", "http://x", "--profile", "high"]).is_err());
        assert!(args(&["--server", "http://x", "--kbps", "5"]).is_err());
        assert_eq!(args(&["--server", "http://x", "--profile", "main"]).unwrap().profile, Profile::Main);
        let u = args(&["--server", "http://x", "--ui", "--render", "swapchain", "--window", "1234"]).unwrap();
        assert_eq!((u.ui, u.render, u.window), (true, ui::Render::Swapchain, Some(1234)));
        assert!(args(&["--server", "http://x", "--render", "gdi"]).is_err());
        assert_eq!(args(&["--server", "http://x", "--exclude", "Discord, WhatsApp,"]).unwrap().exclude, Some(vec!["Discord".into(), "WhatsApp".into()]));
        assert_eq!(args(&["--server", "http://x"]).unwrap().latency, "auto");
        for v in ["auto", "80", "150", "300"] {
            assert_eq!(args(&["--server", "http://x", "--latency", v]).unwrap().latency, v);
        }
        assert!(args(&["--server", "http://x", "--latency", "999"]).is_err());
    }

    /// Tests that set process-wide env vars run one at a time.
    static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Recovery never exits [ADR §2.9]: with even the software MFT failing, `make_encoder` is Err
    /// and the backoff grows 1, 2, 4 ... 30 s.
    #[test]
    fn software_mft_failure_is_err_with_backoff() {
        let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (device, ctx) = d3d();
        std::env::set_var("SP2P_TEST_SW_FAIL", "1");
        let r = make_encoder(&device, &ctx, 640, 360, 60, Codec::H264, true, Profile::ConstrainedBaseline, 2_000_000);
        std::env::remove_var("SP2P_TEST_SW_FAIL");
        assert_eq!(r.err().map(|e| e.code()), Some(E_UNEXPECTED));
        let mut wait = Duration::ZERO;
        let mut seen = vec![];
        for _ in 0..7 {
            let e = windows::core::Error::new(E_UNEXPECTED, "x");
            wait = reopen_failed(&e, Codec::H264, true, wait).1;
            seen.push(wait.as_secs());
        }
        assert_eq!(seen, [1, 2, 4, 8, 16, 30, 30]);
    }

    /// No GPU encoder (simulated): only H.264 is offered and the software MFT takes over [ADR §2.9].
    /// ponytail: process-wide env var; a parallel test then sees no GPU too (the 0x8000FFFF test
    /// skips itself). Run with --test-threads=1 if a hardware-only test is added.
    #[test]
    fn no_hw_encoder_picks_software_h264() {
        let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("SP2P_NO_HW_ENCODER", "1");
        let probed = encode::probe();
        let (device, ctx) = d3d();
        let enc = make_encoder(&device, &ctx, 640, 360, 60, Codec::H265, false, Profile::ConstrainedBaseline, 2_000_000);
        std::env::remove_var("SP2P_NO_HW_ENCODER");
        assert_eq!(probed, vec![(Codec::H264, "software".to_string())]);
        let enc = enc.unwrap();
        assert_eq!((enc.codec, enc.software), (Codec::H264, true));
    }

    /// Cause of the MFT's 0x8000FFFF [ADR §2.9]: ProcessOutput on the async MFT without a pending
    /// HaveOutput event. The MFT keeps working afterwards (so one error only drops the frame).
    #[test]
    fn take_without_pending_output_is_e_unexpected() {
        use windows::Win32::Media::MediaFoundation::{METransformHaveOutput, METransformNeedInput};
        let (device, ctx) = d3d();
        let Ok(mut enc) = Encoder::new(&device, &ctx, 640, 360, 60, Codec::H264, false, Profile::ConstrainedBaseline, 2_000_000) else {
            return; // no GPU MFT (or SP2P_NO_HW_ENCODER from the test beside this one)
        };
        if enc.sync() {
            return; // no GPU MFT here: the sync software MFT answers NEED_MORE_INPUT instead
        }
        assert_eq!(enc.take().unwrap_err().code(), E_UNEXPECTED);
        let mut synth = Synth::new(640, 360);
        let (t0, mut got) = (Instant::now(), 0);
        while got < 3 && t0.elapsed() < Duration::from_secs(5) {
            while let Some(t) = enc.poll_event() {
                if t == METransformNeedInput.0 as u32 {
                    let nv12 = capture::tex(&device, 640, 360, DXGI_FORMAT_NV12, Some(synth.draw())).unwrap();
                    enc.feed(&nv12, got * 166_666).unwrap();
                } else if t == METransformHaveOutput.0 as u32 {
                    got += enc.take().unwrap().map_or(0, |_| 1);
                    assert_eq!(enc.take().unwrap_err().code(), E_UNEXPECTED, "a second take has nothing pending");
                }
            }
        }
        assert_eq!(got, 3, "the MFT recovers after the error");
    }
}
