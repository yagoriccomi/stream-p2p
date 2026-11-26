//! Stream audio: system sound (WASAPI loopback, sysaudio.rs) or a test tone → Opus 48 kHz stereo,
//! one 20 ms packet per tick. Gaps are filled with silence so the viewer's clock keeps running.
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use opus1::{Application, Bitrate, Channels, OpusEncoder, SampleRate};

pub const RATE: usize = crate::sysaudio::RATE;
pub const FRAME: usize = RATE / 50; // 20 ms per channel
const CH: usize = 2;
const MAX_QUEUE: usize = RATE / 5 * CH; // >200 ms behind: drop the oldest (clock drift, stalls)
const KBPS: u32 = 128;
/// Catalog §2.9 notice when system audio cannot start; video goes on (Source::Off) meanwhile.
pub const WARNING: &str = "Não conseguimos acessar o áudio. Confira as permissões do Windows.";
/// Test hook: SP2P_AUDIO_FAIL=1 makes every start fail until {"cmd":"heal"}.
pub static FAIL: AtomicBool = AtomicBool::new(false);
const RETRY_MAX: Duration = Duration::from_secs(5);

pub enum Source {
    System(Receiver<Vec<f32>>),
    Tone(usize),
    Off,
}

pub struct Audio {
    src: Source,
    /// System audio failed: a thread retries with backoff and hands over the stream once it starts.
    retry: Option<Receiver<Receiver<Vec<f32>>>>,
    queue: VecDeque<f32>,
    enc: OpusEncoder,
    pub samples: u64, // per channel, sent so far: the RTP clock
    pkt: Vec<u8>,
    window: Option<isize>,
    exclude: Option<Vec<String>>,
}

impl Audio {
    /// `kind`: "system" | "tone" | "off"; `window`: the shared window's HWND, whose program alone
    /// is heard. System audio failing is not fatal (catalog §2.9): the stream goes on with video
    /// and silence, and the log says why.
    /// `exclude`: app names left out of the screen's sound (a window is its program alone).
    pub fn new(kind: &str, window: Option<isize>, exclude: Option<Vec<String>>) -> Audio {
        let mut retry = None;
        let src = match kind {
            "tone" => Source::Tone(0),
            "off" => Source::Off,
            _ => match start(window, exclude.clone()) {
                Ok(rx) => Source::System(rx),
                Err(e) => {
                    eprintln!("áudio: não conseguimos acessar o áudio ({e}); transmitindo só vídeo e tentando de novo");
                    crate::notice(WARNING);
                    let (tx, rx) = mpsc::channel();
                    retry = Some(rx);
                    let exclude = exclude.clone();
                    // ponytail: retries for the process lifetime; Audio lives as long as main.
                    std::thread::spawn(move || {
                        let mut wait = Duration::from_secs(1);
                        loop {
                            std::thread::sleep(wait);
                            wait = (wait * 2).min(RETRY_MAX);
                            match start(window, exclude.clone()) {
                                Ok(s) => return drop(tx.send(s)),
                                Err(e) => eprintln!("áudio: ainda sem acesso ({e}); de novo em {} s", wait.as_secs()),
                            }
                        }
                    });
                    Source::Off
                }
            },
        };
        let mut enc = OpusEncoder::new(SampleRate::Hz48000, Channels::Stereo, Application::Audio).expect("opus");
        enc.set_bitrate(Bitrate::BitsPerSecond(std::num::NonZeroU32::new(KBPS * 1000).unwrap()));
        Audio { src, retry, queue: VecDeque::new(), enc, samples: 0, pkt: vec![0; 1500], window, exclude }
    }

    pub fn source(&self) -> &'static str {
        match self.src {
            Source::System(_) => "system",
            Source::Tone(_) => "tone",
            Source::Off if self.retry.is_some() => "retrying",
            Source::Off => "off",
        }
    }

    /// Next 20 ms Opus packet.
    pub fn next(&mut self) -> Vec<u8> {
        if let Some(rx) = self.retry.as_ref().and_then(|r| r.try_recv().ok()) {
            (self.src, self.retry) = (Source::System(rx), None);
        }
        let mut pcm = vec![0f32; FRAME * CH];
        match &mut self.src {
            Source::System(rx) => {
                while let Ok(chunk) = rx.try_recv() {
                    self.queue.extend(chunk);
                }
                let excess = self.queue.len().saturating_sub(MAX_QUEUE);
                self.queue.drain(..excess);
                for (d, s) in pcm.iter_mut().zip(self.queue.drain(..self.queue.len().min(FRAME * CH))) {
                    *d = s;
                }
            }
            Source::Tone(n) => {
                for f in pcm.chunks_mut(CH) {
                    let v = (*n as f32 * 440.0 * std::f32::consts::TAU / RATE as f32).sin() * 0.2;
                    f.fill(v);
                    *n += 1;
                }
            }
            Source::Off => {}
        }
        self.samples += FRAME as u64;
        let n = self.enc.encode(&pcm, FRAME, &mut self.pkt).unwrap_or(0);
        self.pkt[..n].to_vec()
    }
}

/// Same program as the web after a source switch: a window narrows the sound to its program,
/// the screen goes back to everything but this app. Tone and off stay as they are.
impl Audio {
    pub fn retarget(&mut self, window: Option<isize>) {
        self.window = window;
        if matches!(self.src, Source::System(_)) {
            self.src = system(window, self.exclude.clone());
        }
    }

    /// Apps left out of the screen's sound, live. Already mixing per app: the mixer picks the list
    /// up within a tick; otherwise the capture restarts as a mix (one short gap of silence).
    pub fn set_exclude(&mut self, names: Vec<String>) {
        let mixing = self.exclude.is_some() && self.window.is_none();
        self.exclude = Some(names.clone());
        match &self.src {
            Source::System(_) if mixing => crate::sysaudio::set_exclude(names),
            Source::System(_) => self.src = system(self.window, self.exclude.clone()),
            _ => {}
        }
    }

    pub fn set_enabled(&mut self, on: bool) {
        if !on {
            self.retry = None;
            self.queue.clear();
            if matches!(self.src, Source::System(_)) {
                crate::sysaudio::stop();
            }
            self.src = Source::Off;
        } else if matches!(self.src, Source::Off) {
            self.retry = None;
            self.src = system(self.window, self.exclude.clone());
        }
    }
}

fn system(window: Option<isize>, exclude: Option<Vec<String>>) -> Source {
    match start(window, exclude) {
        Ok(rx) => Source::System(rx),
        Err(e) => {
            eprintln!("áudio: não conseguimos acessar o áudio ({e}); transmitindo só vídeo");
            Source::Off
        }
    }
}

fn start(window: Option<isize>, exclude: Option<Vec<String>>) -> Result<Receiver<Vec<f32>>, String> {
    if FAIL.load(Relaxed) {
        return Err("acesso negado (SP2P_AUDIO_FAIL)".into());
    }
    let (tx, rx) = mpsc::channel();
    let r = match window {
        Some(h) => crate::sysaudio::start(tx.clone(), Some(h as u64), None, None).map(|_| "da janela compartilhada").or_else(|e| {
            eprintln!("áudio: som da janela falhou ({e}); usando o som do sistema");
            crate::sysaudio::start(tx, None, None, None).map(|_| "do sistema (loopback, sem o próprio app)")
        }),
        None if exclude.is_some() => crate::sysaudio::start(tx, None, None, exclude).map(|_| "do sistema, app por app (sem os desligados)"),
        None => crate::sysaudio::start(tx, None, None, None).map(|_| "do sistema (loopback, sem o próprio app)"),
    };
    let what = r?;
    eprintln!("áudio: som {what}");
    Ok(rx)
}

impl Drop for Audio {
    fn drop(&mut self) {
        if matches!(self.src, Source::System(_)) {
            crate::sysaudio::stop();
        }
    }
}

#[cfg(test)]
mod tests {
    // FAIL is global: the system-audio tests take turns.
    static SYSTEM: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn tone_encodes_20ms_packets() {
        let mut a = super::Audio::new("tone", None, None);
        let p = a.next();
        assert!(p.len() > 10, "opus packet: {} bytes", p.len());
        assert_eq!(a.samples, 960);
    }

    #[test]
    fn exclude_list_reaches_the_mixer_live() {
        let _turn = SYSTEM.lock().unwrap_or_else(|e| e.into_inner());
        let now = || crate::sysaudio::EXCLUDE.lock().unwrap().clone();
        let mut a = super::Audio::new("system", None, Some(vec!["Discord".into()]));
        assert!(matches!(a.src, super::Source::System(_)));
        assert_eq!(now(), ["Discord"]);
        a.set_exclude(vec!["WhatsApp".into()]); // same capture, new list
        assert_eq!(now(), ["WhatsApp"]);
        let mut b = super::Audio::new("tone", None, None);
        b.set_exclude(vec!["x".into()]); // a tone stays a tone
        assert!(matches!(b.src, super::Source::Tone(_)));
    }

    #[test]
    fn window_audio_needs_a_live_window() {
        let (tx, _rx) = std::sync::mpsc::channel();
        // An HWND that names no window: the window path is taken and refused before any WASAPI call.
        assert_eq!(crate::sysaudio::start(tx, Some(0x7fff_fff0), None, None), Err("a janela escolhida não existe mais".into()));
    }

    #[test]
    fn denied_system_audio_sends_silence() {
        let _turn = SYSTEM.lock().unwrap_or_else(|e| e.into_inner());
        super::FAIL.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut a = super::Audio::new("system", None, None);
        super::FAIL.store(false, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(a.source(), "retrying");
        assert!(!a.next().is_empty(), "silence still encodes");
    }

    #[test]
    fn set_enabled_toggles_without_panic() {
        let _turn = SYSTEM.lock().unwrap_or_else(|e| e.into_inner());
        let mut a = super::Audio::new("off", None, None);
        assert_eq!(a.source(), "off");
        a.set_enabled(false);
        assert_eq!(a.source(), "off");
        // Graceful fallback when system audio fails.
        super::FAIL.store(true, std::sync::atomic::Ordering::Relaxed);
        a.set_enabled(true);
        super::FAIL.store(false, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(a.source(), "off");
        // Enable then disable again without panic.
        a.set_enabled(true);
        a.set_enabled(false);
        assert_eq!(a.source(), "off");
    }
}
