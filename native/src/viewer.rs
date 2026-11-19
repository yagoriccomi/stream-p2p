//! Slice 2, "Assistir": the native viewer. Joins a session by code, answers its parent's offer
//! (str0m), runs video through a jitter buffer into the GPU decoder (decode.rs) and onto a flip
//! swap chain in its own window, and plays Opus through WASAPI, lined up with the video by the
//! RTCP Sender Reports. Latency is read from the bench clock in the picture up to the vsync
//! (GetFrameStatistics). `{"cmd":"stats"}` on stdin prints the window's numbers and resets them.
//! Slice 3, relay: children the server hangs on us get the parent's RTP as it arrives, payload,
//! sequence numbers and timestamps intact (str0m RTP mode, ported from e2e/bench/native), as they
//! leave a packet buffer of our own jitterMs (the server sizes the children's buffers on that),
//! never waiting on our decoder. Their keyframe requests go up at most every 500 ms.
use std::collections::{HashMap, VecDeque};
use std::io::BufRead;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use opus1::{Channels, OpusDecoder, SampleRate};
use serde_json::{json, Value};
use str0m::change::SdpOffer;
use str0m::media::{KeyframeRequestKind, MediaKind, Mid};
use str0m::net::{Protocol, Receive};
use str0m::rtp::{RawPacket, RtpWrite, SeqNo};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};
use wasapi::{DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat};
use windows::core::{w, Result, HSTRING};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::decode::{Decoder, Frame};
use crate::encode::Profile;
use crate::net::{Answer, Peer, PT_H264, PT_OPUS};
use crate::encode::Codec;
use str0m::format::Codec as RtpCodec;

const PLI_GAP: f64 = 0.5; // at most one keyframe request per 500 ms
const RESET_S: f64 = 1.0; // arrival-minus-media time jumping this much is a new stream
const FREEZE_MS: f64 = 100.0; // e2e/native-1a.js LIMITS.freezeMs
const CLOCK_EVERY: u64 = 4; // read the bench clock on one frame in 4 (a small GPU readback)
const CLOCK_ROWS: u32 = 16; // the clock fills the top 1/8 of the picture
const OUT_W: u32 = 1920;
const OUT_H: u32 = 1080;
const MAX_AUDIO_S: f64 = 0.06; // more than this queued for the device: drop the oldest (bursts)
const BEHIND_S: f64 = 0.034; // two frames late: decode without presenting to catch up
const DEVICE_FILL_S: f64 = 0.03; // what we keep in the WASAPI buffer: enough for its period, no more
const RCVBUF: i32 = 4 << 20; // a 1080p keyframe arrives as one burst; Windows' default 64 KB drops it

/// Releases each item `target` s after the fastest arrival seen for its media time (seconds).
/// ponytail: fixed target from the server, no clock drift correction; adapt when long sessions drift.
pub struct Jitter<T> {
    base: Option<f64>,
    q: VecDeque<(f64, T)>,
}

impl<T> Jitter<T> {
    pub fn new() -> Self {
        Jitter { base: None, q: VecDeque::new() }
    }

    pub fn push(&mut self, arrival: f64, media: f64, target: f64, item: T) {
        let off = arrival - media;
        let base = match self.base {
            Some(b) if (off - b).abs() < RESET_S => b.min(off),
            _ => off,
        };
        self.base = Some(base);
        self.q.push_back((base + media + target.max(0.0), item));
    }

    pub fn pop(&mut self, now: f64) -> Option<T> {
        if self.q.front()?.0 <= now {
            self.q.pop_front().map(|(_, x)| x)
        } else {
            None
        }
    }

    /// How late (s) the oldest item is; negative while it is not due.
    pub fn late(&self, now: f64) -> f64 {
        self.q.front().map_or(f64::MIN, |(t, _)| now - t)
    }

    pub fn clear(&mut self) {
        (self.base, self.q) = (None, VecDeque::new());
    }
}

/// Keyframe request throttle.
#[derive(Default)]
pub struct Pli(Option<f64>);

impl Pli {
    pub fn take(&mut self, now: f64) -> bool {
        if self.0.is_some_and(|t| now - t < PLI_GAP) {
            return false;
        }
        self.0 = Some(now);
        true
    }
}

/// Sender wall time (s) of RTP time `rtp`, from the stream's last Sender Report (wrap-safe).
pub fn sender_time(sr_ntp: f64, sr_rtp: u64, rtp: u64, clock: f64) -> f64 {
    sr_ntp + (rtp as u32).wrapping_sub(sr_rtp as u32) as i32 as f64 / clock
}

/// Audio delay correction. `err`: how much later (s) video plays than audio, both against the
/// sender's clock. Steps at most 1 ms per packet (50 ms/s), dead band 5 ms. Only adds delay:
/// audio behind the video is the device queue's doing, and MAX_AUDIO_S already bounds that.
pub fn slew(adj: f64, err: f64) -> f64 {
    if err.abs() < 0.005 {
        return adj;
    }
    (adj + err.clamp(-0.001, 0.001)).clamp(0.0, 0.5)
}

/// The bench clock (capture.rs Synth::draw): 32 blocks, 24-bit ms stamp + 0xa5 in the top bits.
pub fn read_clock(luma: &[u8], w: usize) -> Option<u32> {
    let bw = w / 32;
    let bits = (0..32).fold(0u32, |b, i| b | ((luma.get(i * bw + bw / 2).is_some_and(|&y| y > 128) as u32) << i));
    (bits >> 24 == 0xa5).then_some(bits & 0xffffff)
}

/// ms from `stamp` (24-bit) to `now_ms`, modulo the 24-bit wrap.
pub fn age_ms(now_ms: u64, stamp: u32) -> f64 {
    ((now_ms as u32).wrapping_sub(stamp) & 0xffffff) as f64
}

fn unix_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64() * 1000.0
}

fn qpc() -> i64 {
    let mut t = 0;
    unsafe {
        let _ = QueryPerformanceCounter(&mut t);
    }
    t
}

/// Own window + flip swap chain; the video processor turns the decoder's NV12 into BGRA here.
struct Screen {
    hwnd: windows::Win32::Foundation::HWND,
    sc: IDXGISwapChain1,
    d11: ID3D11Device,
    c11: ID3D11DeviceContext,
    vdev: ID3D11VideoDevice,
    vctx: ID3D11VideoContext,
    vp: Option<(u32, u32, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator)>,
    staging: Option<(u32, ID3D11Texture2D)>,
    qpc_hz: f64,
}

impl Screen {
    fn new(d11: &ID3D11Device, c11: &ID3D11DeviceContext, title: &str) -> Result<Screen> {
        use windows::core::Interface;
        unsafe {
            // ponytail: a plain STATIC top-level window; the Slint "Assistir" window comes with slice 6.
            let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), &HSTRING::from(title), WS_OVERLAPPEDWINDOW | WS_VISIBLE, CW_USEDEFAULT, CW_USEDEFAULT, 976, 579, None, None, None, None)?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: OUT_W,
                Height: OUT_H,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                ..Default::default()
            };
            let f: IDXGIFactory2 = CreateDXGIFactory1()?;
            let sc = f.CreateSwapChainForHwnd(d11, hwnd, &desc, None, None)?;
            let mut hz = 0;
            QueryPerformanceFrequency(&mut hz)?;
            Ok(Screen { hwnd, sc, d11: d11.clone(), c11: c11.clone(), vdev: d11.cast()?, vctx: c11.cast()?, vp: None, staging: None, qpc_hz: hz as f64 })
        }
    }

    /// Window messages; false once the window was closed.
    fn pump(&self) -> bool {
        unsafe {
            let mut m = MSG::default();
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
            IsWindow(Some(self.hwnd)).as_bool()
        }
    }

    /// Blits `f` (w×h shown) onto the back buffer and presents at the next vsync; the present id.
    fn show(&mut self, f: &Frame, w: u32, h: u32) -> Result<u32> {
        unsafe {
            if self.vp.as_ref().map(|v| (v.0, v.1)) != Some((w, h)) {
                let cd = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                    InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                    InputFrameRate: DXGI_RATIONAL { Numerator: 60, Denominator: 1 },
                    InputWidth: w,
                    InputHeight: h,
                    OutputFrameRate: DXGI_RATIONAL { Numerator: 60, Denominator: 1 },
                    OutputWidth: OUT_W,
                    OutputHeight: OUT_H,
                    Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
                };
                let venum = self.vdev.CreateVideoProcessorEnumerator(&cd)?;
                let vp = self.vdev.CreateVideoProcessor(&venum, 0)?;
                let src = RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 };
                self.vctx.VideoProcessorSetStreamSourceRect(&vp, 0, true, Some(&src));
                self.vctx.VideoProcessorSetOutputTargetRect(&vp, true, Some(&crate::ui::letterbox(w, h, OUT_W, OUT_H)));
                let black = D3D11_VIDEO_COLOR { Anonymous: D3D11_VIDEO_COLOR_0 { RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 } } };
                self.vctx.VideoProcessorSetOutputBackgroundColor(&vp, false, &black);
                self.vp = Some((w, h, vp, venum));
            }
            let (_, _, vp, venum) = self.vp.as_ref().unwrap();
            let ivd = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: f.slice } },
            };
            let mut iv = None;
            self.vdev.CreateVideoProcessorInputView(&f.tex, venum, &ivd, Some(&mut iv))?;
            let ovd = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
            };
            let bb: ID3D11Texture2D = self.sc.GetBuffer(0)?;
            let mut ov = None;
            self.vdev.CreateVideoProcessorOutputView(&bb, venum, &ovd, Some(&mut ov))?;
            let streams = [D3D11_VIDEO_PROCESSOR_STREAM { Enable: true.into(), pInputSurface: std::mem::ManuallyDrop::new(iv), ..Default::default() }];
            let r = self.vctx.VideoProcessorBlt(vp, ov.as_ref().unwrap(), 0, &streams);
            let [mut s] = streams;
            std::mem::ManuallyDrop::drop(&mut s.pInputSurface);
            r?;
            self.sc.Present(1, DXGI_PRESENT(0)).ok()?;
            self.sc.GetLastPresentCount()
        }
    }

    /// Queues a copy of the top rows of `f` (the clock) into a small staging texture.
    fn copy_clock(&mut self, f: &Frame) {
        unsafe {
            let mut d = D3D11_TEXTURE2D_DESC::default();
            f.tex.GetDesc(&mut d);
            if self.staging.as_ref().map(|s| s.0) != Some(d.Width) {
                let sd = D3D11_TEXTURE2D_DESC { Width: d.Width, Height: CLOCK_ROWS, MipLevels: 1, ArraySize: 1, Format: d.Format, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_STAGING, BindFlags: 0, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, MiscFlags: 0 };
                let mut t = None;
                if self.d11.CreateTexture2D(&sd, None, Some(&mut t)).is_err() {
                    return;
                }
                self.staging = Some((d.Width, t.unwrap()));
            }
            let b = D3D11_BOX { left: 0, top: 0, front: 0, right: d.Width, bottom: CLOCK_ROWS, back: 1 };
            self.c11.CopySubresourceRegion(&self.staging.as_ref().unwrap().1, 0, 0, 0, 0, &f.tex, f.slice, Some(&b));
        }
    }

    fn read_clock(&self, w: u32) -> Option<u32> {
        let (_, t) = self.staging.as_ref()?;
        unsafe {
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.c11.Map(t, 0, D3D11_MAP_READ, 0, Some(&mut m)).ok()?;
            let row = std::slice::from_raw_parts((m.pData as *const u8).add(m.RowPitch as usize * (CLOCK_ROWS as usize / 2)), w as usize);
            let v = read_clock(row, w as usize);
            self.c11.Unmap(t, 0);
            v
        }
    }

    /// (PresentCount, SyncQPCTime) of the last vsync that showed a present.
    fn vsync(&self) -> Option<(u32, i64)> {
        let mut st = DXGI_FRAME_STATISTICS::default();
        unsafe { self.sc.GetFrameStatistics(&mut st).ok()? };
        Some((st.PresentCount, st.SyncQPCTime))
    }
}

/// WASAPI render of the decoded PCM (48 kHz stereo f32); `lat` = what is queued, in µs.
fn play(rx: Receiver<Vec<f32>>, lat: Arc<AtomicU64>) -> std::result::Result<(), String> {
    let err = |e: wasapi::WasapiError| e.to_string();
    wasapi::initialize_mta().ok().map_err(|e| e.to_string())?;
    let device = DeviceEnumerator::new().map_err(err)?.get_default_device(&Direction::Render).map_err(err)?;
    let mut client = device.get_iaudioclient().map_err(err)?;
    let format = WaveFormat::new(32, 32, &SampleType::Float, crate::audio::RATE, 2, None);
    client.initialize_client(&format, &Direction::Render, &StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 200_000 }).map_err(err)?;
    let event = client.set_get_eventhandle().map_err(err)?;
    let render = client.get_audiorenderclient().map_err(err)?;
    client.start_stream().map_err(err)?;
    let mut q: VecDeque<f32> = VecDeque::new();
    let max = (MAX_AUDIO_S * crate::audio::RATE as f64) as usize * 2;
    loop {
        loop {
            match rx.try_recv() {
                Ok(v) => q.extend(v),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(()),
            }
        }
        if q.len() > max {
            q.drain(..q.len() - max);
        }
        // Only real samples: an underrun plays silence without adding latency for good.
        let pad = client.get_current_padding().map_err(err)? as usize;
        let room = ((DEVICE_FILL_S * crate::audio::RATE as f64) as usize).saturating_sub(pad);
        let n = (client.get_available_space_in_frames().map_err(err)? as usize).min(q.len() / 2).min(room);
        let bytes: Vec<u8> = q.drain(..n * 2).flat_map(f32::to_le_bytes).collect();
        render.write_to_device(n, &bytes, None).map_err(err)?;
        let pad = pad + n;
        lat.store(((q.len() / 2 + pad) as f64 * 1e6 / crate::audio::RATE as f64) as u64, Ordering::Relaxed);
        let _ = event.wait_for_event(10);
    }
}

struct Au {
    data: Arc<[u8]>,
    rtp: u64,
    key: bool,
    contiguous: bool,
}

/// An RTP packet waiting in the relay buffer.
struct Fwd {
    pt: u8,
    seq: SeqNo,
    rtp: u32,
    marker: bool,
    ext: str0m::rtp::ExtensionValues,
    data: Arc<[u8]>,
    at: Instant, // read off the socket
}

struct Up {
    rtc: Rtc,
    from: String,
    nid: String,
    video: Option<Mid>,
    audio: Option<Mid>,
    seq: [Option<SeqNo>; 2], // last extended sequence number seen (video, audio)
    seen: Seen,              // video sequence numbers already forwarded (main or RTX)
}

/// profile-level-id of the first H.264 payload type in the m=video line of `sdp`.
pub fn answer_plid(sdp: &str) -> Option<u32> {
    let pts = sdp.lines().find_map(|l| l.strip_prefix("m=video "))?.split(' ').skip(2).collect::<Vec<_>>();
    let h264 = |pt: &&str| sdp.lines().any(|l| l.strip_prefix("a=rtpmap:").and_then(|r| r.strip_prefix(*pt)).is_some_and(|r| r.starts_with(" H264/")));
    let pt = pts.into_iter().find(h264)?;
    let fmtp = sdp.lines().find_map(|l| l.strip_prefix("a=fmtp:")?.strip_prefix(pt)?.strip_prefix(' '))?;
    let v = fmtp.split(';').find_map(|kv| kv.trim().strip_prefix("profile-level-id="))?;
    u32::from_str_radix(v, 16).ok()
}

/// Strips the RTX header (RFC 4588): (original sequence number, payload). None for padding.
pub fn un_rtx(data: &[u8]) -> Option<(u16, &[u8])> {
    (data.len() > 2).then(|| (u16::from_be_bytes([data[0], data[1]]), &data[2..]))
}

/// The last SEEN_N extended sequence numbers, by slot: a resend of one already seen is a dupe.
const SEEN_N: usize = 4096;
pub struct Seen(Box<[u64; SEEN_N]>);

impl Default for Seen {
    fn default() -> Self {
        Seen(Box::new([u64::MAX; SEEN_N]))
    }
}

impl Seen {
    /// false when `seq` was already inserted.
    pub fn insert(&mut self, seq: SeqNo) -> bool {
        let slot = &mut self.0[*seq as usize % SEEN_N];
        std::mem::replace(slot, *seq) != *seq
    }
}

#[derive(Default)]
struct Stats {
    presents: u64,
    lat: Vec<f64>,
    vsync_miss: u32,
    freezes: u32,
    max_gap_ms: f64,
    plis: u32,
    keys: u32,
    dropped: u32,
    decode_errors: u32,
    audio_packets: u64,
    sumsq: f64,
    samples: u64,
    skew_ms: Vec<f64>,
    fwd_pkts: u64,
    fwd_ms: Vec<f64>,
    up_plis: u32,
}

fn pct(v: &mut [f64], p: usize) -> Option<f64> {
    v.sort_by(f64::total_cmp);
    (!v.is_empty()).then(|| (v[(v.len() * p / 100).min(v.len() - 1)] * 10.0).round() / 10.0)
}

pub fn run(server: &str, code: &str, name: &str) {
    let t0 = Instant::now();
    let secs = |i: Instant| i.duration_since(t0).as_secs_f64();
    let (d11, c11) = crate::d3d();
    let mut dec = Decoder::new(&d11, Codec::H264).unwrap_or_else(|e| {
        eprintln!("erro: decodificador H.264 na GPU: {e}");
        std::process::exit(1);
    });
    // The answer announces only what this PC decodes; VP8/VP9 are not announced (ponytail: no
    // libvpx), so the presenter falls back to H.264 [20].
    let decodes = Decoder::probe(&d11);
    eprintln!("decodifica: {}", decodes.iter().map(|c| c.label()).collect::<Vec<_>>().join(", "));
    let mut screen = Screen::new(&d11, &c11, &format!("Stream P2P · Assistindo {code}")).unwrap_or_else(|e| {
        eprintln!("erro: janela de vídeo: {e}");
        std::process::exit(1);
    });
    let sock = crate::net::bind().unwrap_or_else(|e| {
        eprintln!("erro: UDP: {e}");
        std::process::exit(1);
    });
    unsafe {
        use std::os::windows::io::AsRawSocket;
        use windows::Win32::Networking::WinSock::{setsockopt, SOCKET, SOL_SOCKET, SO_RCVBUF};
        setsockopt(SOCKET(sock.as_raw_socket() as usize), SOL_SOCKET, SO_RCVBUF, Some(&RCVBUF.to_ne_bytes()));
    }
    let addr = sock.local_addr().unwrap();
    eprintln!("rede: {addr} (UDP)");
    let signaling = crate::ws::Ws::connect(server).unwrap_or_else(|e| {
        eprintln!("erro: {e}");
        std::process::exit(2);
    });
    let device_id = crate::device_id();
    let (cmd_tx, cmd_rx) = mpsc::channel::<Value>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(std::result::Result::ok) {
            if let Ok(v) = serde_json::from_str(&line) {
                if cmd_tx.send(v).is_err() {
                    break;
                }
            }
        }
    });
    let (pcm_tx, pcm_rx) = mpsc::channel::<Vec<f32>>();
    let dev_lat = Arc::new(AtomicU64::new(0));
    let lat2 = dev_lat.clone();
    std::thread::spawn(move || {
        if let Err(e) = play(pcm_rx, lat2) {
            eprintln!("aviso: sem áudio ({e})");
        }
    });
    let mut opus = OpusDecoder::new(SampleRate::Hz48000, Channels::Stereo).expect("opus");
    let mut pcm = vec![0f32; 5760 * 2];

    let mut up: Option<Up> = None;
    let mut jitter_ms = 0.0f64;
    let mut need_ms = 0.0f64;
    let mut vj: Jitter<Au> = Jitter::new();
    let mut aj: Jitter<(Arc<[u8]>, u64)> = Jitter::new();
    let (mut vsr, mut asr): (Option<(f64, u64)>, Option<(f64, u64)>) = (None, None);
    let mut adj = 0.0f64; // extra audio delay (s) that lines it up with the video
    let mut v_off: Option<f64> = None; // video: shown wall time minus sender time (s)
    let mut need_key = true;
    let mut pli = Pli::default();
    let mut frames = 0u64;
    let mut last_present: Option<f64> = None;
    let mut pending: Option<(u32, i64, f64, u32, f64)> = None; // present id, qpc, unix ms, stamp, deadline
    let mut st = Stats::default();
    let mut st_at = Instant::now();
    let mut size = (0, 0);
    let mut buf = vec![0u8; 2000];
    // Test hook: drop 1 in N incoming packets (exercises freeze + PLI end to end).
    let loss: u64 = std::env::var("SP2P_TEST_LOSS").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut rx_n = 0u64;
    let mut kids: HashMap<String, Peer> = HashMap::new();
    let mut kid_key = false; // a child asked for a keyframe
    let mut kid_rtt: HashMap<String, f64> = HashMap::new();
    let mut fwd: [Jitter<Fwd>; 2] = [Jitter::new(), Jitter::new()]; // relay buffer (video, audio)
    let mut plid = Profile::ConstrainedBaseline.level_id(); // the parent's H.264 profile, offered to children

    loop {
        if !screen.pump() {
            return;
        }
        let mut busy = false;

        // ── signaling ──
        while let Ok(m) = signaling.rx.try_recv() {
            busy = true;
            match m["type"].as_str().unwrap_or_default() {
                "_open" => eprintln!("servidor: conectado"),
                "_closed" => {
                    eprintln!("servidor: conexão caiu ({}); tentando de novo", m["reason"].as_str().unwrap_or("?"));
                    up = None;
                    kids.clear();
                }
                "hello" => signaling.send(json!({"type": "join", "code": code, "name": name, "device": device_id})),
                "error" => {
                    eprintln!("servidor: {} {}", m["code"], m["reason"].as_str().unwrap_or_default());
                    if m["op"] == "join" {
                        std::process::exit(1);
                    }
                }
                "assigned" => {
                    let parent = m["parent"].as_str().unwrap_or_default();
                    jitter_ms = m["jitterMs"].as_f64().unwrap_or(0.0);
                    eprintln!("assistindo: pai {}, buffer {jitter_ms} ms", parent.chars().take(6).collect::<String>());
                }
                "jitter" => jitter_ms = m["jitterMs"].as_f64().unwrap_or(jitter_ms),
                "child" => {
                    let id = m["id"].as_str().unwrap_or_default().to_string();
                    let (p, data) = Peer::relay_offer(&id, addr, plid);
                    signaling.send(json!({"type": "signal", "to": id, "data": data}));
                    eprintln!("repasse: oferta para {}", &id[..id.len().min(6)]);
                    kids.insert(id, p);
                }
                "childGone" => {
                    kids.remove(m["id"].as_str().unwrap_or_default());
                }
                "streamEnded" => {
                    eprintln!("transmissão encerrada");
                    up = None;
                    kids.clear();
                }
                "signal" => {
                    let (from, data) = (m["from"].as_str().unwrap_or_default(), &m["data"]);
                    if let Some(p) = kids.get_mut(from) {
                        if let Answer::Refused(why) = p.signal(data) {
                            // The relay forwards the parent's H.264 as is: no other profile to fall
                            // back to without transcoding (slice 4). The web relay re-encodes, so it
                            // has no such case; this child stays without video from us.
                            eprintln!("aviso: repasse: {} recusou H.264 {:06x} do pai ({why}); sem transcodificação, filho fica sem vídeo", &from[..from.len().min(6)], p.plid);
                            kids.remove(from);
                        }
                        continue;
                    }
                    let nid = data["nid"].as_str().unwrap_or_default();
                    if let Some(sdp) = data["sdp"]["sdp"].as_str().filter(|_| data["sdp"]["type"] == "offer") {
                        // A new offer (first, re-parent or the parent's recover) replaces the link.
                        let answer = SdpOffer::from_sdp_string(sdp).map_err(|e| e.to_string()).and_then(|o| {
                            let b = Rtc::builder().enable_raw_packets(true).clear_codecs().enable_opus(true, false).enable_h264(true);
                            let b = b.enable_h265(decodes.contains(&Codec::H265)).enable_av1(decodes.contains(&Codec::Av1));
                            let mut rtc = b.set_stats_interval(Some(Duration::from_secs(2))).build(Instant::now());
                            rtc.add_local_candidate(Candidate::host(addr, "udp").expect("host candidate"));
                            let a = rtc.sdp_api().accept_offer(o).map_err(|e| e.to_string())?;
                            Ok((rtc, a.to_sdp_string()))
                        });
                        match answer {
                            Ok((rtc, a)) => {
                                // Children announce what we forward: the parent sends the first H.264
                                // of our answer. A new profile (re-parent) re-offers to every child.
                                let got = answer_plid(&a).unwrap_or(plid);
                                if got != plid {
                                    plid = got;
                                    eprintln!("repasse: pai envia H.264 {plid:06x}");
                                    for (id, c) in kids.iter_mut() {
                                        let (np, data) = Peer::relay_offer(id, addr, plid);
                                        signaling.send(json!({"type": "signal", "to": id, "data": data}));
                                        *c = np;
                                    }
                                }
                                signaling.send(json!({"type": "signal", "to": from, "data": {"sdp": {"type": "answer", "sdp": a}, "nid": nid}}));
                                up = Some(Up { rtc, from: from.into(), nid: nid.into(), video: None, audio: None, seq: [None; 2], seen: Seen::default() });
                                (vsr, asr, v_off, need_key) = (None, None, None, true);
                                vj.clear();
                                aj.clear();
                            }
                            Err(e) => eprintln!("oferta recusada: {e}"),
                        }
                    } else if let (Some(u), Some(c)) = (up.as_mut(), data["candidate"]["candidate"].as_str()) {
                        if u.from == from && u.nid == nid {
                            if let Ok(c) = Candidate::from_sdp_string(c) {
                                u.rtc.add_remote_candidate(c);
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        // ── network: one datagram at a time, so each forwarded packet keeps its own arrival ──
        loop {
        let got = sock.recv_from(&mut buf);
        let now = Instant::now();
        if let Ok((n, from)) = got {
            busy = true;
            let Ok(contents) = buf[..n].try_into() else { continue };
            let input = Input::Receive(now, Receive { proto: Protocol::Udp, source: from, destination: addr, contents });
            if let Some(u) = up.as_mut().filter(|u| u.rtc.accepts(&input)) {
                rx_n += 1;
                if loss == 0 || rx_n % loss != 0 {
                    let _ = u.rtc.handle_input(input);
                }
            } else if let Some(c) = kids.values_mut().find(|c| c.rtc.accepts(&input)) {
                let _ = c.rtc.handle_input(input);
            }
        }
        if let Some(u) = up.as_mut() {
            if got.is_err() {
                let _ = u.rtc.handle_input(Input::Timeout(now));
            }
            loop {
                match u.rtc.poll_output() {
                    Ok(Output::Timeout(_)) => break,
                    Ok(Output::Transmit(t)) => {
                        let _ = sock.send_to(&t.contents, t.destination);
                    }
                    Ok(Output::Event(Event::Connected)) => eprintln!("vídeo: conectado"),
                    Ok(Output::Event(Event::IceConnectionStateChange(IceConnectionState::Disconnected))) => eprintln!("vídeo: desconectado"),
                    Ok(Output::Event(Event::MediaAdded(a))) => match a.kind {
                        MediaKind::Video => u.video = Some(a.mid),
                        MediaKind::Audio => u.audio = Some(a.mid),
                    },
                    // The server sizes every buffer from each hop's RTT and need (web/app.js hopRtt).
                    Ok(Output::Event(Event::PeerStats(p))) => {
                        // Same number as the web: the selected ICE pair's current RTT.
                        if let Some(rtt) = p.selected_candidate_pair.and_then(|c| c.current_round_trip_time).or(p.rtt) {
                            signaling.send(json!({"type": "hopRtt", "ms": rtt.as_millis(), "needMs": need_ms.round()}));
                        }
                    }
                    // ponytail: need = 3 × RTP jitter (the web's fallback), not jitterBufferMinimumDelay.
                    Ok(Output::Event(Event::MediaIngressStats(m))) if Some(m.mid) == u.video => need_ms = 3.0 * m.jitter as f64 / 90.0,
                    // The relay: each RTP packet as it arrives (after SRTP and dedupe), to every child.
                    // ponytail: str0m's raw-packet tap copies each packet once more (~1 MB/s at
                    // 8 Mbps); RTP mode upstream would need our own depacketizer for the viewer.
                    // Packets the parent resends over RTX (our NACKs) are unwrapped to their original
                    // SSRC/seq and forwarded too, once: children behind a lossy parent hop would
                    // otherwise freeze until a keyframe.
                    Ok(Output::Event(Event::RawPacket(p))) => {
                        let RawPacket::RtpRx(mut h, mut data) = *p else { continue };
                        let mid = match u.rtc.direct_api().stream_rx(&h.ssrc).map(|s| s.mid()) {
                            Some(m) => m,
                            None => {
                                // The tap sees RTX before str0m unwraps it: keyed by the repair SSRC.
                                let Some(v) = u.video else { continue };
                                let Some(main) = u.rtc.direct_api().stream_rx_by_mid(v, None).filter(|s| s.rtx() == Some(h.ssrc)).map(|s| s.ssrc()) else { continue };
                                let Some((osn, body)) = un_rtx(&data) else { continue }; // padding probe
                                (h.ssrc, h.sequence_number, data) = (main, osn, body.to_vec());
                                v
                            }
                        };
                        let (pt, i) = if Some(mid) == u.video { (PT_H264, 0) } else if Some(mid) == u.audio { (PT_OPUS, 1) } else { continue };
                        let seq = h.sequence_number(u.seq[i]);
                        u.seq[i] = u.seq[i].max(Some(seq));
                        if i == 0 && !u.seen.insert(seq) {
                            continue; // already forwarded: a repeated resend
                        }
                        if kids.is_empty() {
                            continue;
                        }
                        // Held for our own buffer, like the web relay forwards what it plays: the
                        // server sizes the children's buffers on that (server/topology.js).
                        let clock = if i == 0 { 90_000.0 } else { 48_000.0 };
                        fwd[i].push(secs(now), h.timestamp as f64 / clock, jitter_ms / 1000.0, Fwd { pt, seq, rtp: h.timestamp, marker: h.marker, ext: h.ext_vals, data: data.into(), at: now });
                    }
                    Ok(Output::Event(Event::MediaData(d))) => {
                        let sr = d.last_sender_info.map(|s| (s.ntp_time.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64(), s.rtp_time.numer()));
                        let arrival = secs(d.network_time);
                        if Some(d.mid) == u.video {
                            let codec = match d.params.spec().codec {
                                RtpCodec::H265 => Codec::H265,
                                RtpCodec::Av1 => Codec::Av1,
                                _ => Codec::H264,
                            };
                            if codec != dec.codec {
                                match Decoder::new(&d11, codec) {
                                    Ok(n) => {
                                        eprintln!("vídeo: formato {}", codec.label());
                                        dec = n;
                                        need_key = true;
                                    }
                                    // Should not happen (the answer announces only what probe opened).
                                    Err(e) => eprintln!("aviso: este PC não decodifica {} ({e})", codec.label()),
                                }
                            }
                            vsr = sr.or(vsr);
                            let key = d.is_keyframe();
                            vj.push(arrival, d.time.as_seconds(), jitter_ms / 1000.0, Au { data: d.data, rtp: d.time.numer(), key, contiguous: d.contiguous });
                        } else if Some(d.mid) == u.audio {
                            asr = sr.or(asr);
                            aj.push(arrival, d.time.as_seconds(), jitter_ms / 1000.0 + adj, (d.data, d.time.numer()));
                        }
                    }
                    Ok(Output::Event(_)) => {}
                    Err(e) => {
                        eprintln!("vídeo: {e}");
                        u.rtc.disconnect();
                        break;
                    }
                }
            }
        }
        if got.is_err() {
            break;
        }
        }
        // ── relay: packets due out of our buffer go to every connected child ──
        let now = Instant::now();
        for (i, q) in fwd.iter_mut().enumerate() {
            loop {
                let late = q.late(secs(now));
                let Some(p) = q.pop(secs(now)) else { break };
                for c in kids.values_mut().filter(|c| c.connected) {
                    let m = if i == 0 { c.video } else { c.audio };
                    if let Some(tx) = c.rtc.direct_api().stream_tx_by_mid(m, None) {
                        tx.write_rtp(RtpWrite::new(p.pt.into(), p.seq, p.rtp, now, p.data.clone()).marker(p.marker).ext_vals(p.ext.clone()).nackable(true));
                        st.fwd_pkts += 1;
                    }
                }
                // Due (or arrived, if it came after its due time) to written: what the relay adds.
                if st.fwd_ms.len() < 100_000 {
                    st.fwd_ms.push(late.min(now.duration_since(p.at).as_secs_f64()) * 1000.0);
                }
            }
        }
        if kids.is_empty() {
            fwd.iter_mut().for_each(Jitter::clear);
        }
        let tnow = Instant::now();
        for c in kids.values_mut() {
            let _ = c.rtc.handle_input(Input::Timeout(tnow));
            loop {
                match c.rtc.poll_output() {
                    Ok(Output::Timeout(_)) => break,
                    Ok(Output::Transmit(t)) => {
                        let _ = sock.send_to(&t.contents, t.destination);
                    }
                    Ok(Output::Event(Event::Connected)) => {
                        (c.connected, c.tries, kid_key) = (true, 0, true);
                        eprintln!("repasse: {} conectado", &c.id[..c.id.len().min(6)]);
                    }
                    Ok(Output::Event(Event::KeyframeRequest(_))) => kid_key = true,
                    Ok(Output::Event(Event::PeerStats(p))) => {
                        if let Some(rtt) = p.selected_candidate_pair.and_then(|x| x.current_round_trip_time).or(p.rtt) {
                            kid_rtt.insert(c.id.clone(), rtt.as_secs_f64() * 1000.0);
                        }
                    }
                    Ok(Output::Event(_)) => {}
                    Err(e) => {
                        eprintln!("repasse {}: {e}", &c.id[..c.id.len().min(6)]);
                        c.rtc.disconnect();
                        break;
                    }
                }
            }
        }
        // Re-offer to children that never connected or dropped (deadline 10 s, backoff 1/2/4/5 s).
        let retry: Vec<String> = kids.values().filter(|p| p.needs_retry(tnow)).map(|p| p.id.clone()).collect();
        for id in retry {
            let tries = kids[&id].tries + 1;
            eprintln!("repasse: refazendo a conexão com {} (tentativa {tries})", &id[..id.len().min(6)]);
            let (mut np, data) = Peer::relay_offer(&id, addr, plid);
            np.tries = tries;
            signaling.send(json!({"type": "signal", "to": id, "data": data}));
            kids.insert(id, np);
        }
        let ts = secs(now);

        // ── video: jitter buffer → decoder; one picture per pass (Present waits for the vsync),
        // more only to catch up when the buffer runs behind ──
        let mut shown: Option<(Frame, u64)> = None;
        while shown.is_none() || vj.late(ts) > BEHIND_S {
            let Some(au) = vj.pop(ts) else { break };
            busy = true;
            if !au.contiguous {
                need_key = true; // loss: freeze on the last picture until a keyframe
            }
            if need_key && !au.key {
                st.dropped += 1;
                continue;
            }
            if au.key {
                need_key = false;
                st.keys += 1;
            }
            match dec.decode(&au.data, (au.rtp * 1000 / 9) as i64) {
                Ok(Some(f)) => shown = Some((f, au.rtp)),
                Ok(None) => {}
                Err(e) => {
                    if st.decode_errors == 0 {
                        eprintln!("decodificador: {e}");
                    }
                    st.decode_errors += 1;
                    need_key = true;
                }
            }
        }
        if let Some((f, rtp)) = shown {
            frames += 1;
            let clock = frames % CLOCK_EVERY == 0;
            if clock {
                screen.copy_clock(&f);
            }
            if (dec.w, dec.h) != size {
                size = (dec.w, dec.h);
                eprintln!("vídeo: {}x{}", size.0, size.1);
            }
            match screen.show(&f, dec.w, dec.h) {
                Ok(id) => {
                    let (q, ms) = (qpc(), unix_ms());
                    st.presents += 1;
                    if let Some(l) = last_present {
                        let gap = (ts - l) * 1000.0;
                        st.max_gap_ms = st.max_gap_ms.max(gap);
                        st.freezes += (gap > FREEZE_MS) as u32;
                    }
                    last_present = Some(ts);
                    if let Some((ntp, sr_rtp)) = vsr {
                        v_off = Some(ms / 1000.0 - sender_time(ntp, sr_rtp, rtp, 90_000.0));
                    }
                    if clock {
                        if let Some(stamp) = screen.read_clock(dec.w) {
                            if pending.is_some() {
                                st.vsync_miss += 1;
                            }
                            pending = Some((id, q, ms, stamp, ts + 0.1));
                        }
                    }
                }
                Err(e) => eprintln!("apresentação: {e}"),
            }
        }
        if let Some((id, q, ms, stamp, deadline)) = pending {
            match screen.vsync() {
                Some((n, sync)) if n == id => {
                    let at = ms + (sync - q) as f64 * 1000.0 / screen.qpc_hz;
                    st.lat.push(age_ms(at as u64, stamp));
                    pending = None;
                }
                Some((n, _)) if n > id => {
                    st.vsync_miss += 1;
                    pending = None;
                }
                _ if ts > deadline => {
                    st.vsync_miss += 1;
                    pending = None;
                }
                _ => {}
            }
        }

        // ── audio: jitter buffer → Opus → WASAPI, delay nudged toward the video ──
        while let Some((pkt, rtp)) = aj.pop(ts) {
            busy = true;
            st.audio_packets += 1;
            let Ok(n) = opus.decode(&pkt, 5760, &mut pcm) else { continue };
            let out = &pcm[..n * 2];
            st.sumsq += out.iter().map(|x| (*x as f64).powi(2)).sum::<f64>();
            st.samples += out.len() as u64;
            let _ = pcm_tx.send(out.to_vec());
            if let (Some(v), Some((ntp, sr_rtp))) = (v_off, asr) {
                let a_off = unix_ms() / 1000.0 + dev_lat.load(Ordering::Relaxed) as f64 / 1e6 - sender_time(ntp, sr_rtp, rtp, 48_000.0);
                adj = slew(adj, v - a_off);
                st.skew_ms.push((v - a_off) * 1000.0);
            }
        }

        // ── keyframe request while frozen, or for a child (one throttle: at most 1 per 500 ms up) ──
        if let Some(u) = up.as_mut() {
            if (need_key || kid_key) && u.rtc.is_connected() && pli.take(ts) {
                if let Some(mut w) = u.video.and_then(|m| u.rtc.writer(m)) {
                    if w.request_keyframe(None, KeyframeRequestKind::Pli).is_ok() {
                        st.plis += 1;
                        st.up_plis += kid_key as u32;
                        kid_key = false;
                    }
                }
            }
        }

        // ── stats ──
        while let Ok(c) = cmd_rx.try_recv() {
            if c["cmd"] == "stats" {
                let s = std::mem::take(&mut st);
                let secs = st_at.elapsed().as_secs_f64();
                st_at = Instant::now();
                let mut lat = s.lat;
                let mut skew = s.skew_ms;
                let mut fwd = s.fwd_ms;
                let rms = if s.samples > 0 { (s.sumsq / s.samples as f64).sqrt() } else { 0.0 };
                crate::out(json!({
                    "fps": (s.presents as f64 / secs * 10.0).round() / 10.0, "w": size.0, "h": size.1, "codec": dec.codec.label(),
                    "latencyMs": {"median": pct(&mut lat, 50), "p95": pct(&mut lat, 95), "samples": lat.len(), "vsyncMiss": s.vsync_miss},
                    "freezes": s.freezes, "maxGapMs": s.max_gap_ms.round(), "plis": s.plis, "keyframes": s.keys, "dropped": s.dropped, "decodeErrors": s.decode_errors,
                    "jitterMs": jitter_ms, "workingSetMB": (crate::ui::working_set_mb() * 10.0).round() / 10.0,
                    "audio": {"packets": s.audio_packets, "rmsDb": if rms > 0.0 { (20.0 * rms.log10()).round() } else { -100.0 },
                              "avSkewMs": pct(&mut skew, 50), "adjMs": (adj * 1000.0).round(), "deviceMs": dev_lat.load(Ordering::Relaxed) / 1000},
                    "relay": {"children": kids.len(), "connected": kids.values().filter(|c| c.connected).count(), "packets": s.fwd_pkts,
                              "fwdMsP50": pct(&mut fwd, 50), "fwdMsP95": pct(&mut fwd, 95), "fwdMsMax": fwd.last().copied(), "childPlis": s.up_plis,
                              "childRttMs": kid_rtt.iter().filter(|(k, _)| kids.contains_key(*k)).map(|(_, v)| v.round()).collect::<Vec<_>>()},
                }));
            }
        }

        if !busy {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The relay learns the parent's profile from its own answer, for each profile a parent offers.
    #[test]
    fn parent_profile_from_answer() {
        for plid in [0x42e01fu32, 0x42001f, 0x4d001f] {
            let (_, offer) = Peer::offer("relay", "127.0.0.1:5000".parse().unwrap(), &[], Codec::H264, match plid {
                0x42e01f => Profile::ConstrainedBaseline,
                0x42001f => Profile::Baseline,
                _ => Profile::Main,
            }, &[Codec::H264]);
            let mut rtc = Rtc::builder().clear_codecs().enable_opus(true, false).enable_h264(true).build(Instant::now());
            rtc.add_local_candidate(Candidate::host("127.0.0.1:5001".parse().unwrap(), "udp").unwrap());
            let o = SdpOffer::from_sdp_string(offer["sdp"]["sdp"].as_str().unwrap()).unwrap();
            let a = rtc.sdp_api().accept_offer(o).unwrap().to_sdp_string();
            assert_eq!(answer_plid(&a), Some(plid), "{a}");
        }
        // First H.264 PT in m-line order wins; PT 10 is not mistaken for 102 (shared prefix).
        let sdp = "m=video 9 UDP/TLS/RTP/SAVPF 96 102 10\r\na=rtpmap:96 VP8/90000\r\na=rtpmap:10 H264/90000\r\n\
                   a=rtpmap:102 H264/90000\r\na=fmtp:10 profile-level-id=640c1f\r\na=fmtp:102 packetization-mode=1;profile-level-id=4d001f\r\n";
        assert_eq!(answer_plid(sdp), Some(0x4d001f));
        assert_eq!(answer_plid("m=audio 9 x 111\r\n"), None);
    }

    #[test]
    fn rtx_unwrapped_and_forwarded_once() {
        assert_eq!(un_rtx(&[0x12, 0x34, 9, 8]), Some((0x1234, &[9u8, 8][..])));
        assert_eq!(un_rtx(&[0x12, 0x34]), None); // padding probe
        let mut s = Seen::default();
        assert!(s.insert(7.into()));
        assert!(!s.insert(7.into()), "the RTX copy of a packet already forwarded");
        assert!(s.insert(((SEEN_N + 7) as u64).into()), "a later lap reuses the slot");
    }

    #[test]
    fn jitter_holds_target_after_fastest_arrival() {
        let mut j = Jitter::new();
        j.push(10.0, 0.0, 0.05, 'a'); // base 10.0
        j.push(10.040, 1.0 / 60.0, 0.05, 'b'); // 23 ms late: due at base + 16.7 ms + 50 ms
        assert_eq!(j.pop(10.049), None);
        assert!((j.late(10.06) - 0.01).abs() < 1e-9);
        assert_eq!(j.pop(10.050), Some('a'));
        assert_eq!(j.pop(10.066), None);
        assert_eq!(j.pop(10.067), Some('b'));
        // A faster arrival moves the base earlier; a jump past RESET_S starts over.
        j.push(10.020, 2.0 / 60.0, 0.05, 'c');
        assert_eq!(j.pop(10.071), Some('c'));
        j.push(50.0, 0.1, 0.05, 'd');
        assert_eq!(j.pop(50.049), None);
        assert_eq!(j.pop(50.051), Some('d'));
    }

    #[test]
    fn pli_at_most_every_500_ms() {
        let mut p = Pli::default();
        assert!(p.take(1.0));
        assert!(!p.take(1.2));
        assert!(!p.take(1.499));
        assert!(p.take(1.5));
        assert!(!p.take(1.6));
    }

    #[test]
    fn av_sync_math() {
        // 90 kHz: 9000 ticks after the SR is 100 ms later; wraps at 2^32.
        assert!((sender_time(1000.0, 90_000, 99_000, 90_000.0) - 1000.1).abs() < 1e-9);
        assert!((sender_time(1000.0, u32::MAX as u64 - 899, 17_100, 90_000.0) - 1000.2).abs() < 1e-9);
        assert!((sender_time(1000.0, 48_000, 47_520, 48_000.0) - 999.99).abs() < 1e-9);
        // Audio 30 ms ahead of video: delay grows 1 ms per packet, then holds in the dead band.
        let mut adj = 0.0;
        for _ in 0..40 {
            adj = slew(adj, 0.030 - adj);
        }
        assert!((0.025 - 1e-9..=0.026 + 1e-9).contains(&adj), "{adj}"); // stops within the 5 ms band
        assert_eq!(slew(0.0, -0.004), 0.0);
        assert_eq!(slew(0.0, -0.010), 0.0);
        assert_eq!(slew(0.1, -0.010), 0.099);
        assert_eq!(slew(0.5, 1.0), 0.5);
    }

    #[test]
    fn clock() {
        let stamp = 0x00abcdef;
        let bits = stamp | 0xa5 << 24;
        let row: Vec<u8> = (0..1920).map(|x| if bits >> (x / 60) & 1 == 1 { 235 } else { 16 }).collect();
        assert_eq!(read_clock(&row, 1920), Some(stamp));
        assert_eq!(read_clock(&[16; 1920], 1920), None);
        assert_eq!(age_ms(0x1_000_005, 0xfffffe), 7.0);
    }
}
