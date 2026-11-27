//! Session voice (slice 6): audio-only mesh with every other member, as web/voice.js. Every pair has
//! one connection; the lower id offers with one sendrecv Opus m-line. Signaling: `vsignal`, payload
//! `{sdp:{type,sdp}}` | `{candidate:{candidate,..}}` (no nid, like the web). The peers share the
//! presenter's UDP socket; `Rtc::accepts` routes each packet.
//!
//! Mic: WASAPI shared mode, stream category Communications (decision a008#6: Windows' own AEC and
//! NS). Picked over the Voice Capture DSP (CLSID_CWMAudioAEC) because it is one
//! `IAudioClient2::SetClientProperties` call on the client we already build: the communications
//! APOs of the endpoint do the work, and on Windows 11 the AEC reference is the render endpoint
//! (`IAcousticEchoCancellationControl`). The DSP needs a DMO, its property store and our own
//! render loopback pairing. `--voice-aec off` asks for a Raw stream instead (the echo e2e).
//! Remote voices: one decoder per peer, mixed with a volume per person on a render thread.
use std::collections::{HashMap, VecDeque};
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use opus1::{Application, Bitrate, Channels, OpusDecoder, OpusEncoder, SampleRate};
use serde_json::{json, Value};
use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
use str0m::format::Codec;
use str0m::media::{Direction, Frequency, MediaKind, MediaTime, Mid};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};

use crate::net::{CONNECT_TIMEOUT, PT_OPUS};
use crate::ws::Ws;

const RATE: usize = 48_000;
const FRAME: usize = RATE / 50; // 20 ms, mono
const KBPS: u32 = 32;
const MAX_MIC: usize = RATE / 5; // mic >200 ms ahead of the send clock: drop the oldest
const PRIME: usize = FRAME * 2; // 40 ms buffered before a voice starts playing (jitter)
const MAX_PLAY: usize = RATE / 5; // >200 ms queued for a voice: drop the oldest
const DECODE_MAX: usize = RATE * 120 / 1000; // longest Opus packet
const RETRY_BASE: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(5);

/// Gating as web/voice.js applyMic: the mic track is enabled when on and, with push-to-talk, held.
pub fn sending(mic: bool, ptt: bool, ptt_down: bool) -> bool {
    mic && (!ptt || ptt_down)
}

/// Applies microphone gain (0.0..=2.0) to mono PCM samples, clamping to -1.0..=1.0.
fn apply_mic_gain(samples: &mut [f32], gain: f32) {
    for s in samples.iter_mut() {
        *s = (*s * gain).clamp(-1.0, 1.0);
    }
}

/// One remote voice waiting to be played.
#[derive(Default)]
struct Queue {
    buf: VecDeque<f32>,
    vol: f32,
    primed: bool,
}

/// Next `n` output samples: each primed voice × its volume × `master` (the mixer's "Voz da
/// sessão", 0..2 like the web: above 1 is the boost), summed and clipped. Deafened drains the
/// queues and plays silence (the voices stay in sync for when you listen again).
fn mix(qs: &mut HashMap<String, Queue>, n: usize, deaf: bool, master: f32) -> Vec<f32> {
    let mut out = vec![0f32; n];
    for q in qs.values_mut() {
        if !q.primed && q.buf.len() >= PRIME {
            q.primed = true;
        }
        if !q.primed {
            continue;
        }
        let take = q.buf.len().min(n);
        for (o, s) in out.iter_mut().zip(q.buf.drain(..take)) {
            *o += s * q.vol * master;
        }
        q.primed = !q.buf.is_empty(); // ran dry: buffer again before resuming
    }
    if deaf {
        out.fill(0.0);
    }
    out.iter_mut().for_each(|s| *s = s.clamp(-1.0, 1.0));
    out
}

struct Mix {
    qs: HashMap<String, Queue>,
    deaf: bool,
    master: f32,
}

/// Running mean square of what went through (energy for stats and the e2e).
#[derive(Default, Clone, Copy)]
struct Energy {
    sq: f64,
    n: u64,
}

impl Energy {
    fn add(&mut self, pcm: &[f32]) {
        self.sq += pcm.iter().map(|&s| (s as f64) * (s as f64)).sum::<f64>();
        self.n += pcm.len() as u64;
    }
    fn json(self) -> Value {
        json!({"sq": self.sq, "n": self.n})
    }
}

struct VPeer {
    rtc: Rtc,
    mid: Option<Mid>,
    pending: Option<SdpPendingOffer>,
    offering: bool,
    offered_at: Instant,
    connected: bool,
    tries: u32,
    dec: OpusDecoder,
    recv: Energy,
    packets: u64,
}

impl VPeer {
    fn new(addr: SocketAddr, offering: bool) -> VPeer {
        let mut rtc = Rtc::builder().clear_codecs().enable_opus(true, false).build(Instant::now());
        rtc.add_local_candidate(Candidate::host(addr, "udp").expect("host candidate"));
        let dec = OpusDecoder::new(SampleRate::Hz48000, Channels::Mono).expect("opus decoder");
        VPeer { rtc, mid: None, pending: None, offering, offered_at: Instant::now(), connected: false, tries: 0, dec, recv: Energy::default(), packets: 0 }
    }
}

pub enum MicSrc {
    Mic(Receiver<Vec<f32>>),
    Tone(usize),
    Off,
}

pub struct Voice {
    me: String,
    peers: HashMap<String, VPeer>,
    src: MicSrc,
    mic_q: VecDeque<f32>,
    enc: OpusEncoder,
    pkt: Vec<u8>,
    samples: u64,
    next: Instant,
    pub mic: bool,
    pub ptt: bool,
    pub ptt_down: bool,
    mix: Arc<Mutex<Mix>>,
    volumes: HashMap<String, f32>,
    stop: Arc<AtomicBool>,
    mic_thread: Option<std::thread::JoinHandle<()>>,
    want_mic: bool,
    aec_want: bool,
    mic_dev: String,
    mic_gain: f32,
    /// Output device id ("" = Windows' default communications output) and its render thread's stop.
    out: String,
    out_stop: Arc<AtomicBool>,
    /// `out` shared with the mic thread, which re-points the AEC reference when it changes.
    aec_ref: Arc<Mutex<String>>,
    sent: Energy,
    sent_packets: u64,
    pub aec: Option<bool>,
}

impl Voice {
    /// `kind`: "mic" | "tone" | "off". No mic or no speaker is not fatal: the log says why and
    /// the voice goes on listen-only / send-only.
    pub fn new(kind: &str, aec: bool) -> Voice {
        let stop = Arc::new(AtomicBool::new(false));
        let mix = Arc::new(Mutex::new(Mix { qs: HashMap::new(), deaf: false, master: 1.0 }));
        let aec_ref = Arc::new(Mutex::new(String::new()));
        let want_mic = !matches!(kind, "tone" | "off");
        let src = match kind {
            "tone" => MicSrc::Tone(0),
            _ => MicSrc::Off,
        };
        let mut enc = OpusEncoder::new(SampleRate::Hz48000, Channels::Mono, Application::Voip).expect("opus");
        enc.set_bitrate(Bitrate::BitsPerSecond(std::num::NonZeroU32::new(KBPS * 1000).unwrap()));
        let mut v = Voice {
            me: String::new(), peers: HashMap::new(), src, mic_q: VecDeque::new(), enc, pkt: vec![0; 1500], samples: 0,
            next: Instant::now(), mic: kind != "off", ptt: false, ptt_down: false, mix, volumes: HashMap::new(), stop,
            mic_thread: None, want_mic, aec_want: aec, mic_dev: String::new(), mic_gain: 1.0,
            out: String::new(), out_stop: Arc::new(AtomicBool::new(false)), aec_ref, sent: Energy::default(), sent_packets: 0, aec: None,
        };
        if want_mic {
            v.start_mic();
        }
        v.play();
        v
    }

    /// (Re)starts the capture thread on `self.mic_dev` ("" = default communications mic).
    fn start_mic(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.src = MicSrc::Off;
        self.mic_q.clear();
        if let Some(h) = self.mic_thread.take() {
            let _ = h.join();
        }
        self.stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let (s, r, dev, aec) = (self.stop.clone(), self.aec_ref.clone(), self.mic_dev.clone(), self.aec_want);
        self.mic_thread = Some(std::thread::spawn(move || {
            if let Err(e) = mic_thread(tx, aec, r, s, dev, &ready_tx) {
                let _ = ready_tx.send(Err(e));
            }
        }));
        match ready_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(on)) => {
                self.aec = Some(on);
                eprintln!("voz: microfone ligado (AEC/NS do Windows: {})", if on { "sim, referência na saída escolhida" } else if aec { "categoria Communications; controle de AEC indisponível" } else { "desligado (Raw)" });
                self.src = MicSrc::Mic(rx);
            }
            Ok(Err(e)) => {
                self.aec = None;
                eprintln!("voz: sem microfone ({e}); você só ouve");
                self.src = MicSrc::Off;
            }
            Err(_) => {
                self.aec = None;
                eprintln!("voz: o microfone não respondeu em 3 s; você só ouve");
                self.src = MicSrc::Off;
            }
        }
    }

    /// (Re)starts the render thread on `self.out`; the old one stops within 100 ms.
    fn play(&mut self) {
        self.out_stop.store(true, Ordering::SeqCst);
        self.out_stop = Arc::new(AtomicBool::new(false));
        let (m, s, out) = (self.mix.clone(), self.out_stop.clone(), self.out.clone());
        std::thread::spawn(move || {
            if let Err(e) = render_thread(m, s, &out) {
                eprintln!("voz: sem saída de som ({e}); as vozes não tocam");
            }
        });
    }

    /// Members changed (session snapshot): drop who left, offer to who is new and has a higher id.
    pub fn sync(&mut self, me: &str, ids: &[String], addr: SocketAddr, ws: &Ws) {
        self.me = me.to_string();
        self.peers.retain(|id, _| ids.contains(id));
        self.mix.lock().unwrap().qs.retain(|id, _| ids.contains(id));
        for id in ids {
            if id.as_str() > me && !self.peers.contains_key(id) {
                self.offer(id, addr, ws, 0);
            }
        }
    }

    fn offer(&mut self, id: &str, addr: SocketAddr, ws: &Ws, tries: u32) {
        let mut p = VPeer::new(addr, true);
        p.tries = tries;
        let mut api = p.rtc.sdp_api();
        let mid = api.add_media(MediaKind::Audio, Direction::SendRecv, Some("voice".into()), Some("mic".into()), None);
        let Some((offer, pending)) = api.apply() else { return };
        p.mid = Some(mid);
        p.pending = Some(pending);
        ws.send(json!({"type": "vsignal", "to": id, "data": {"sdp": {"type": "offer", "sdp": offer.to_sdp_string()}}}));
        self.add(id, p);
    }

    fn add(&mut self, id: &str, p: VPeer) {
        let vol = self.volumes.get(id).copied().unwrap_or(1.0);
        self.mix.lock().unwrap().qs.insert(id.to_string(), Queue { vol, ..Default::default() });
        self.peers.insert(id.to_string(), p);
    }

    /// `vsignal` from `from`. Never panics on what the browser sends.
    pub fn signal(&mut self, from: &str, data: &Value, addr: SocketAddr, ws: &Ws) {
        let sdp = data["sdp"]["sdp"].as_str();
        match data["sdp"]["type"].as_str() {
            Some("offer") => {
                let Some(offer) = sdp.and_then(|s| SdpOffer::from_sdp_string(s).ok()) else { return };
                self.drop_peer(from);
                let mut p = VPeer::new(addr, false);
                match p.rtc.sdp_api().accept_offer(offer) {
                    Ok(answer) => {
                        ws.send(json!({"type": "vsignal", "to": from, "data": {"sdp": {"type": "answer", "sdp": answer.to_sdp_string()}}}));
                        self.add(from, p);
                    }
                    Err(e) => eprintln!("voz {}: oferta recusada ({e})", short(from)),
                }
            }
            Some("answer") => {
                let Some(p) = self.peers.get_mut(from) else { return };
                let (Some(pending), Some(answer)) = (p.pending.take(), sdp.and_then(|s| SdpAnswer::from_sdp_string(s).ok())) else { return };
                if let Err(e) = p.rtc.sdp_api().accept_answer(pending, answer) {
                    eprintln!("voz {}: resposta inválida ({e})", short(from));
                }
            }
            _ => {
                if let (Some(p), Some(c)) = (self.peers.get_mut(from), data["candidate"]["candidate"].as_str()) {
                    if let Ok(c) = Candidate::from_sdp_string(c) {
                        p.rtc.add_remote_candidate(c);
                    }
                }
            }
        }
    }

    pub fn drop_peer(&mut self, id: &str) {
        self.peers.remove(id);
        self.mix.lock().unwrap().qs.remove(id);
    }

    pub fn clear(&mut self) {
        self.peers.clear();
        self.mix.lock().unwrap().qs.clear();
    }

    /// stdin `{"cmd":"voice", "mic"?, "ptt"?, "pttDown"?, "deaf"?, "volume"?: {"id", "v": 0..2},
    /// "master"?: 0..2, "out"?: device id ("" = default), "micDev"?: device id ("" = default),
    /// "micGain"?: 0..2}`.
    pub fn command(&mut self, v: &Value) {
        let b = |k: &str| v[k].as_bool();
        self.mic = b("mic").unwrap_or(self.mic);
        self.ptt = b("ptt").unwrap_or(self.ptt);
        self.ptt_down = b("pttDown").unwrap_or(self.ptt_down);
        if let Some(g) = v["micGain"].as_f64() {
            self.mic_gain = g.clamp(0.0, 2.0) as f32;
        }
        if let Some(dev) = v["micDev"].as_str().filter(|d| *d != self.mic_dev) {
            self.mic_dev = dev.to_string();
            if self.want_mic {
                self.start_mic();
            }
        }
        if let Some(out) = v["out"].as_str().filter(|o| *o != self.out) {
            self.out = out.to_string();
            *self.aec_ref.lock().unwrap() = self.out.clone();
            self.play();
        }
        let mut m = self.mix.lock().unwrap();
        m.deaf = b("deaf").unwrap_or(m.deaf);
        m.master = v["master"].as_f64().map_or(m.master, |x| x.clamp(0.0, 2.0) as f32);
        if let (Some(id), Some(vol)) = (v["volume"]["id"].as_str(), v["volume"]["v"].as_f64()) {
            let vol = vol.clamp(0.0, 2.0) as f32;
            self.volumes.insert(id.to_string(), vol);
            if let Some(q) = m.qs.get_mut(id) {
                q.vol = vol;
            }
        }
    }

    pub fn stats(&self) -> Value {
        let peers: serde_json::Map<String, Value> = self.peers.iter().map(|(id, p)| {
            (id.clone(), json!({"connected": p.connected, "packets": p.packets, "recv": p.recv.json()}))
        }).collect();
        let mix = self.mix.lock().unwrap();
        json!({"mic": self.mic, "ptt": self.ptt, "pttDown": self.ptt_down, "deaf": mix.deaf, "master": mix.master, "out": self.out,
            "micDev": self.mic_dev, "micGain": self.mic_gain,
            "sending": sending(self.mic, self.ptt, self.ptt_down), "aec": self.aec,
            "sentPackets": self.sent_packets, "sent": self.sent.json(), "peers": peers})
    }

    /// One 20 ms Opus packet per tick on the wall clock, to every connected peer when gated open.
    pub fn tick(&mut self, now: Instant) -> bool {
        let mut busy = false;
        if let MicSrc::Mic(rx) = &self.src {
            while let Ok(c) = rx.try_recv() {
                self.mic_q.extend(c);
            }
            let excess = self.mic_q.len().saturating_sub(MAX_MIC);
            self.mic_q.drain(..excess);
        }
        while self.next <= now {
            busy = true;
            let mut pcm = vec![0f32; FRAME];
            match &mut self.src {
                MicSrc::Mic(_) => {
                    let n = self.mic_q.len().min(FRAME);
                    pcm.iter_mut().zip(self.mic_q.drain(..n)).for_each(|(d, s)| *d = s);
                }
                MicSrc::Tone(i) => {
                    for s in pcm.iter_mut() {
                        *s = (*i as f32 * 660.0 * std::f32::consts::TAU / RATE as f32).sin() * 0.2;
                        *i += 1;
                    }
                }
                MicSrc::Off => {}
            }
            let rtp = MediaTime::new(self.samples, Frequency::FORTY_EIGHT_KHZ);
            self.samples += FRAME as u64;
            self.next += Duration::from_millis(20);
            if now.duration_since(self.next) > Duration::from_millis(200) {
                self.next = now; // stalled: don't burst
            }
            if !sending(self.mic, self.ptt, self.ptt_down) || matches!(self.src, MicSrc::Off) {
                continue; // gated: nothing leaves, the RTP clock keeps running
            }
            apply_mic_gain(&mut pcm, self.mic_gain);
            let n = self.enc.encode(&pcm, FRAME, &mut self.pkt).unwrap_or(0);
            let mut out = false;
            for p in self.peers.values_mut().filter(|p| p.connected) {
                let Some(mid) = p.mid else { continue };
                let pt = p.rtc.writer(mid).and_then(|w| w.payload_params().find(|pp| pp.spec().codec == Codec::Opus).map(|pp| pp.pt()));
                if let Some(w) = p.rtc.writer(mid) {
                    out |= w.write(pt.unwrap_or(PT_OPUS.into()), now, rtp, self.pkt[..n].to_vec()).is_ok();
                }
            }
            if out {
                self.sent.add(&pcm);
                self.sent_packets += 1;
            }
        }
        busy
    }

    pub fn accepts(&mut self, input: Input) -> bool {
        match self.peers.values_mut().find(|p| p.rtc.accepts(&input)) {
            Some(p) => {
                let _ = p.rtc.handle_input(input);
                true
            }
            None => false,
        }
    }

    /// Drives every peer: timeouts, transmits, decoded audio into the mixer. Returns the next timeout.
    pub fn poll(&mut self, sock: &UdpSocket, now: Instant, force: bool, mut timeout: Instant) -> Instant {
        let mut dec = vec![0f32; DECODE_MAX];
        for (id, p) in self.peers.iter_mut() {
            if force || now >= timeout {
                let _ = p.rtc.handle_input(Input::Timeout(now));
            }
            loop {
                match p.rtc.poll_output() {
                    Ok(Output::Timeout(t)) => {
                        timeout = timeout.min(t);
                        break;
                    }
                    Ok(Output::Transmit(t)) => {
                        let _ = sock.send_to(&t.contents, t.destination);
                    }
                    Ok(Output::Event(Event::Connected)) => {
                        p.connected = true;
                        p.tries = 0;
                        eprintln!("voz {}: conectado", short(id));
                    }
                    Ok(Output::Event(Event::MediaAdded(m))) => p.mid = Some(m.mid),
                    Ok(Output::Event(Event::MediaData(d))) => {
                        if let Ok(n) = p.dec.decode(&d.data, DECODE_MAX, &mut dec) {
                            p.recv.add(&dec[..n]);
                            p.packets += 1;
                            if let Some(q) = self.mix.lock().unwrap().qs.get_mut(id) {
                                q.buf.extend(&dec[..n]);
                                let excess = q.buf.len().saturating_sub(MAX_PLAY);
                                q.buf.drain(..excess);
                            }
                        }
                    }
                    Ok(Output::Event(Event::IceConnectionStateChange(IceConnectionState::Disconnected))) => {
                        eprintln!("voz {}: desconectado", short(id));
                    }
                    Ok(Output::Event(_)) => {}
                    Err(e) => {
                        eprintln!("voz {}: {e}", short(id));
                        p.rtc.disconnect();
                        break;
                    }
                }
            }
        }
        timeout
    }

    /// The offering side redoes connections that never came up or died (web: recover), 1/2/4/5 s.
    pub fn retry(&mut self, now: Instant, addr: SocketAddr, ws: &Ws) {
        let ids: Vec<(String, u32)> = self.peers.iter().filter(|(_, p)| {
            let backoff = RETRY_MAX.min(RETRY_BASE * 2u32.saturating_pow(p.tries));
            let late = !p.connected && now.duration_since(p.offered_at) >= CONNECT_TIMEOUT;
            p.offering && (late || !p.rtc.is_alive()) && now.duration_since(p.offered_at) >= backoff
        }).map(|(id, p)| (id.clone(), p.tries + 1)).collect();
        for (id, tries) in ids {
            eprintln!("voz {}: refazendo a conexão (tentativa {tries})", short(&id));
            self.offer(&id, addr, ws, tries);
        }
    }
}

impl Drop for Voice {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.out_stop.store(true, Ordering::SeqCst);
    }
}

fn devices(dir: wasapi::Direction) -> Vec<(String, String)> {
    std::thread::spawn(move || {
        use wasapi::*;
        if initialize_mta().is_err() {
            return vec![];
        }
        let Ok(list) = DeviceEnumerator::new().and_then(|e| e.get_device_collection(&dir)) else { return vec![] };
        (&list).into_iter().flatten().filter_map(|d| Some((d.get_id().ok()?, d.get_friendlyname().ok()?))).collect()
    })
    .join()
    .unwrap_or_default()
}

/// Active outputs as (id, name), for the mixer's "Saída" (web: enumerateDevices 'audiooutput').
/// Own MTA thread: the window thread is STA.
pub fn outputs() -> Vec<(String, String)> {
    devices(wasapi::Direction::Render)
}

/// Active capture devices as (id, name), for mic selection (web: enumerateDevices 'audioinput').
/// Own MTA thread: the window thread is STA.
pub fn inputs() -> Vec<(String, String)> {
    devices(wasapi::Direction::Capture)
}

/// AEC reference for output `out`: `None` lets Windows use the default render endpoint.
fn aec_endpoint(out: &str) -> Option<String> {
    (!out.is_empty()).then(|| out.to_string())
}

fn short(id: &str) -> &str {
    &id[..id.len().min(6)]
}

/// Capture device `dev_id` ("" = default communications mic), 48 kHz mono f32 (Windows converts).
/// Sends `Ok(aec_active)` once running.
fn mic_thread(out: Sender<Vec<f32>>, aec: bool, aec_ref: Arc<Mutex<String>>, stop: Arc<AtomicBool>, dev_id: String, ready: &Sender<Result<bool, String>>) -> Result<(), String> {
    use wasapi::*;
    let err = |e: WasapiError| e.to_string();
    initialize_mta().ok().map_err(|e| e.to_string())?;
    let en = DeviceEnumerator::new().map_err(err)?;
    let picked = (!dev_id.is_empty()).then(|| {
        en.get_device_collection(&Direction::Capture).ok().and_then(|list| {
            (&list).into_iter().flatten().find(|d| d.get_id().ok().as_deref() == Some(dev_id.as_str()))
        })
    }).flatten();
    let device = match picked {
        Some(d) => d,
        None => en.get_default_device_for_role(&Direction::Capture, &Role::Communications).map_err(err)?,
    };
    let mut client = device.get_iaudioclient().map_err(err)?;
    let props = AudioClientProperties::new();
    let props = if aec { props.set_category(StreamCategory::Communications) } else { props.set_option(StreamOption::Raw) };
    if let Err(e) = client.set_properties(props) {
        eprintln!("voz: categoria do microfone recusada ({e}); seguindo com o padrão");
    }
    let format = WaveFormat::new(32, 32, &SampleType::Float, RATE, 1, None);
    client.initialize_client(&format, &Direction::Capture, &StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 200_000 }).map_err(err)?;
    // Windows 11: the echo reference must be the render endpoint where the voices play (`aec_ref`);
    // it is re-pointed live when the user picks another output.
    let mut applied = aec_ref.lock().unwrap().clone();
    let ctl = if aec && client.is_aec_supported().unwrap_or(false) { client.get_aec_control().ok() } else { None };
    let ctl = ctl.filter(|c| c.set_echo_cancellation_render_endpoint(aec_endpoint(&applied)).is_ok());
    let aec_on = ctl.is_some();
    let event = client.set_get_eventhandle().map_err(err)?;
    let reader = client.get_audiocaptureclient().map_err(err)?;
    client.start_stream().map_err(err)?;
    let _ = ready.send(Ok(aec_on));
    let mut chunk = VecDeque::new();
    while !stop.load(Ordering::SeqCst) {
        if let Some(c) = &ctl {
            let want = aec_ref.lock().unwrap().clone();
            if want != applied {
                if let Err(e) = c.set_echo_cancellation_render_endpoint(aec_endpoint(&want)) {
                    eprintln!("voz: AEC não seguiu a nova saída ({e})");
                }
                applied = want;
            }
        }
        if event.wait_for_event(100).is_err() {
            continue;
        }
        while reader.get_next_packet_size().map_err(err)?.unwrap_or(0) > 0 {
            let before = chunk.len();
            let info = reader.read_from_device_to_deque(&mut chunk).map_err(err)?;
            if info.flags.silent {
                chunk.range_mut(before..).for_each(|b| *b = 0);
            }
        }
        let whole = chunk.len() / 4 * 4;
        let pcm: Vec<f32> = chunk.drain(..whole).collect::<Vec<u8>>().chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
        if !pcm.is_empty() && out.send(pcm).is_err() {
            break;
        }
    }
    let _ = client.stop_stream();
    Ok(())
}

/// Output `out` ("" = default communications), 48 kHz mono f32: every 10 ms, fill what the device
/// has room for from the mix.
fn render_thread(shared: Arc<Mutex<Mix>>, stop: Arc<AtomicBool>, out: &str) -> Result<(), String> {
    use wasapi::*;
    let err = |e: WasapiError| e.to_string();
    initialize_mta().ok().map_err(|e| e.to_string())?;
    let en = DeviceEnumerator::new().map_err(err)?;
    let device = if out.is_empty() { en.get_default_device_for_role(&Direction::Render, &Role::Communications) } else { en.get_device(out) }.map_err(err)?;
    let mut client = device.get_iaudioclient().map_err(err)?;
    let format = WaveFormat::new(32, 32, &SampleType::Float, RATE, 1, None);
    client.initialize_client(&format, &Direction::Render, &StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 400_000 }).map_err(err)?;
    let event = client.set_get_eventhandle().map_err(err)?;
    let writer = client.get_audiorenderclient().map_err(err)?;
    client.start_stream().map_err(err)?;
    while !stop.load(Ordering::SeqCst) {
        let _ = event.wait_for_event(100);
        let room = client.get_available_space_in_frames().map_err(err)? as usize;
        if room == 0 {
            continue;
        }
        let pcm = { let mut m = shared.lock().unwrap(); let (deaf, master) = (m.deaf, m.master); mix(&mut m.qs, room, deaf, master) };
        let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
        writer.write_to_device(room, &bytes, None).map_err(err)?;
    }
    let _ = client.stop_stream();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_like_the_web() {
        assert!(sending(true, false, false));
        assert!(!sending(true, true, false));
        assert!(sending(true, true, true));
        assert!(!sending(false, true, true));
    }

    #[test]
    fn mix_volume_prime_and_deafen() {
        let mut qs = HashMap::new();
        qs.insert("a".to_string(), Queue { buf: vec![0.5; PRIME].into(), vol: 1.0, primed: false });
        qs.insert("b".to_string(), Queue { buf: vec![0.5; PRIME].into(), vol: 0.5, primed: false });
        qs.insert("c".to_string(), Queue { buf: vec![0.5; 10].into(), vol: 1.0, primed: false }); // not primed yet
        let out = mix(&mut qs, 4, false, 1.0);
        assert!((out[0] - 0.75).abs() < 1e-6, "{out:?}");
        assert_eq!(qs["c"].buf.len(), 10);
        let out = mix(&mut qs, 4, false, 0.5);
        assert!((out[0] - 0.375).abs() < 1e-6, "{out:?}");
        let out = mix(&mut qs, 4, true, 1.0);
        assert_eq!(out, vec![0.0; 4]);
        assert_eq!(qs["a"].buf.len(), PRIME - 12, "deafened still drains");
        qs.get_mut("a").unwrap().vol = 4.0;
        assert_eq!(mix(&mut qs, 1, false, 1.0)[0], 1.0, "clipped");
    }

    #[test]
    fn boost_above_100_and_master_clamp() {
        let mut qs = HashMap::new();
        qs.insert("a".to_string(), Queue { buf: vec![0.1; PRIME].into(), vol: 2.0, primed: false });
        let out = mix(&mut qs, 1, false, 2.0);
        assert!((out[0] - 0.4).abs() < 1e-6, "200 % × 200 % = 4×: {out:?}");
        let mut v = Voice::new("off", false);
        v.command(&json!({"master": 5.0}));
        assert_eq!(v.mix.lock().unwrap().master, 2.0);
        v.command(&json!({"master": 1.5, "volume": {"id": "x", "v": 9.0}}));
        assert_eq!((v.mix.lock().unwrap().master, v.volumes["x"]), (1.5, 2.0));
    }

    #[test]
    fn aec_reference_follows_output() {
        assert_eq!(aec_endpoint(""), None, "default output: Windows picks the reference");
        assert_eq!(aec_endpoint("{0.0.0.00000000}.{abc}"), Some("{0.0.0.00000000}.{abc}".into()));
        let mut v = Voice::new("off", false);
        v.command(&json!({"out": "{x}"}));
        assert_eq!(*v.aec_ref.lock().unwrap(), "{x}");
        v.command(&json!({"out": ""}));
        assert_eq!(*v.aec_ref.lock().unwrap(), "");
    }

    #[test]
    fn tone_gated_by_ptt() {
        let mut v = Voice::new("off", false);
        v.src = MicSrc::Tone(0);
        v.mic = true;
        v.ptt = true;
        v.next = Instant::now() - Duration::from_millis(100);
        v.tick(Instant::now());
        assert_eq!(v.samples, 6 * FRAME as u64, "RTP clock runs while gated");
    }

    #[test]
    fn mic_gain_scales_and_clamps() {
        let mut s = vec![0.4, -0.6, 0.8, -0.9];
        apply_mic_gain(&mut s, 0.0);
        assert_eq!(s, vec![0.0, 0.0, 0.0, 0.0]);

        let mut s = vec![0.4, -0.6, 0.8, -0.9];
        apply_mic_gain(&mut s, 1.0);
        assert_eq!(s, vec![0.4, -0.6, 0.8, -0.9]);

        let mut s = vec![0.4, -0.6, 0.8, -0.9];
        apply_mic_gain(&mut s, 2.0);
        assert!((s[0] - 0.8).abs() < 1e-6);
        assert_eq!(s[1], -1.0);
        assert_eq!(s[2], 1.0);
        assert_eq!(s[3], -1.0);
    }

    #[test]
    fn command_updates_mic_gain_and_dev() {
        let mut v = Voice::new("off", false);
        assert_eq!(v.mic_gain, 1.0);
        assert_eq!(v.mic_dev, "");

        v.command(&json!({"micGain": 5.0}));
        assert_eq!(v.mic_gain, 2.0);
        v.command(&json!({"micGain": -1.0}));
        assert_eq!(v.mic_gain, 0.0);
        v.command(&json!({"micGain": 1.35}));
        assert!((v.mic_gain - 1.35).abs() < 1e-6);

        v.command(&json!({"micDev": "{mic-1}"}));
        assert_eq!(v.mic_dev, "{mic-1}");
        v.command(&json!({"micDev": ""}));
        assert_eq!(v.mic_dev, "");
    }
}
