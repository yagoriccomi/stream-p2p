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
}

impl Audio {
    /// `kind`: "system" | "tone" | "off". System audio failing is not fatal (catalog §2.9):
    /// the stream goes on with video and silence, and the log says why.
    pub fn new(kind: &str) -> Audio {
        let mut retry = None;
        let src = match kind {
            "tone" => Source::Tone(0),
            "off" => Source::Off,
            _ => match start() {
                Ok(rx) => Source::System(rx),
                Err(e) => {
                    eprintln!("áudio: não conseguimos acessar o áudio ({e}); transmitindo só vídeo e tentando de novo");
                    crate::notice(WARNING);
                    let (tx, rx) = mpsc::channel();
                    retry = Some(rx);
                    // ponytail: retries for the process lifetime; Audio lives as long as main.
                    std::thread::spawn(move || {
                        let mut wait = Duration::from_secs(1);
                        loop {
                            std::thread::sleep(wait);
                            match start() {
                                Ok(s) => return drop(tx.send(s)),
                                Err(e) => eprintln!("áudio: ainda sem acesso ({e}); de novo em {} s", wait.as_secs()),
                            }
                            wait = (wait * 2).min(RETRY_MAX);
                        }
                    });
                    Source::Off
                }
            },
        };
        let mut enc = OpusEncoder::new(SampleRate::Hz48000, Channels::Stereo, Application::Audio).expect("opus");
        enc.set_bitrate(Bitrate::BitsPerSecond(std::num::NonZeroU32::new(KBPS * 1000).unwrap()));
        Audio { src, retry, queue: VecDeque::new(), enc, samples: 0, pkt: vec![0; 1500] }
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

fn start() -> Result<Receiver<Vec<f32>>, String> {
    if FAIL.load(Relaxed) {
        return Err("acesso negado (SP2P_AUDIO_FAIL)".into());
    }
    let (tx, rx) = mpsc::channel();
    crate::sysaudio::start(tx, None, None, None)?;
    eprintln!("áudio: som do sistema (loopback, sem o próprio app)");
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
    #[test]
    fn tone_encodes_20ms_packets() {
        let mut a = super::Audio::new("tone");
        let p = a.next();
        assert!(p.len() > 10, "opus packet: {} bytes", p.len());
        assert_eq!(a.samples, 960);
    }

    #[test]
    fn denied_system_audio_sends_silence() {
        super::FAIL.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut a = super::Audio::new("system");
        assert_eq!(a.source(), "retrying");
        assert!(!a.next().is_empty(), "silence still encodes");
    }
}
