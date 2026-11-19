//! One str0m peer per viewer: the presenter offers (video in the formats this PC encodes + audio Opus, both sendonly, the
//! same two m-lines as web/stream.js) and the viewer answers. Signaling payload as in the web:
//! `{sdp:{type,sdp}, nid}` | `{candidate:{candidate,sdpMid,..}, nid}`.
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use str0m::bwe::Bitrate;
use str0m::change::{SdpAnswer, SdpPendingOffer};
use str0m::format::{Codec as RtpCodec, FormatParams};
use str0m::media::{Direction, Frequency, MediaKind, Mid};
use str0m::{Candidate, Rtc, RtcConfig};

use crate::encode::{Codec, Profile};

pub const PT_H264: u8 = 102;
const PT_H265: u8 = 104;
const PT_AV1: u8 = 45;
const PT_VP9: u8 = 98;
const PT_VP8: u8 = 96;
pub const PT_OPUS: u8 = 111; // str0m's enable_opus PT
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10); // web/stream.js connectDeadline
const RECOVER_BASE: Duration = Duration::from_secs(1);
const RECOVER_MAX: Duration = Duration::from_secs(5);
/// Relay children: BWE starts at the intact stream's rate and probes past 1.25× of it, so the
/// rung can go back up (rung.rs).
pub const BWE_START_KBPS: u64 = 8000;
const BWE_DESIRED_KBPS: u64 = 12_000;

/// The IPv4 the default route uses (what a viewer on the LAN or this PC reaches), or SP2P_BIND_IP.
pub fn local_ip() -> String {
    match std::env::var("SP2P_BIND_IP") {
        Ok(ip) => ip,
        Err(_) => UdpSocket::bind("0.0.0.0:0")
            .and_then(|s| s.connect("8.8.8.8:53").and(s.local_addr()))
            .map(|a| a.ip().to_string())
            .unwrap_or_else(|_| "127.0.0.1".into()),
    }
}

/// ponytail: one host candidate plus TURN relays (turn.rs); more interfaces and srflx when a
/// network without TURN shows the need.
pub fn bind() -> std::io::Result<UdpSocket> {
    let sock = UdpSocket::bind((local_ip().as_str(), 0))?;
    sock.set_nonblocking(true)?;
    big_buffers(&sock);
    Ok(sock)
}

/// SO_SNDBUF/SO_RCVBUF of 4 MB (Windows default 64 KB): a 1080p keyframe is ~150 datagrams
/// sent in one burst.
pub fn big_buffers(sock: &UdpSocket) {
    use std::os::windows::io::AsRawSocket;
    use windows::Win32::Networking::WinSock::{setsockopt, SOCKET, SOL_SOCKET, SO_RCVBUF, SO_SNDBUF};
    let size = (4i32 << 20).to_ne_bytes();
    for opt in [SO_SNDBUF, SO_RCVBUF] {
        // SAFETY: valid socket handle owned by `sock`, 4-byte int option.
        unsafe { setsockopt(SOCKET(sock.as_raw_socket() as usize), SOL_SOCKET, opt, Some(&size)) };
    }
}

/// Random 8-hex-char negotiation id (web: randomId().slice(0, 8)).
pub fn nid() -> String {
    let g = windows::core::GUID::new().unwrap_or_default();
    format!("{:08x}", g.data1)
}

pub struct Peer {
    pub id: String,
    pub rtc: Rtc,
    pub video: Mid,
    pub audio: Mid,
    pub nid: String,
    /// The H.264 profile-level-id offered (and, once answered, sent).
    pub plid: u32,
    pub codec: Codec,
    pending: Option<SdpPendingOffer>,
    pub offered_at: Instant,
    pub connected: bool,
    pub tries: u32,
    /// Offered a host candidate (a direct path is possible); false with SP2P_RELAY_ONLY.
    pub direct: bool,
    /// Relay candidates given to this viewer.
    pub relays: Vec<Candidate>,
    /// Route of the media once connected: None direct, Some(transport to the TURN server).
    pub via: Option<Option<crate::turn::Kind>>,
    /// Last egress estimate toward this viewer (EgressBitrateEstimate).
    pub bwe_kbps: Option<u64>,
}

pub enum Answer {
    Ok,
    /// The viewer rejected the video format (e.g. Firefox and main/4d001f) [r19].
    Refused(String),
    /// Stale nid or no offer pending: ignored, like the web does.
    Stale,
}

impl Peer {
    /// New connection to `id` with an offer; returns the peer and the `signal` data to send.
    /// `relays`: TURN candidates ready now; a viewer offered before the allocation is ready gets
    /// them in the re-offer (needs_retry). ponytail: no trickle. SP2P_RELAY_ONLY drops the
    /// host candidate, to test the TURN path on one PC.
    /// `codec` is what the encoder makes; `offered` is what this PC encodes, announced in that
    /// order after `codec` (the SDP announces only what the machine does [20]).
    /// `bwe_kbps`: bandwidth estimation (TWCC) on, starting at that ceiling and reporting below it.
    pub fn offer(id: &str, addr: SocketAddr, relays: &[Candidate], codec: Codec, profile: Profile, offered: &[Codec], bwe_kbps: Option<u32>) -> (Peer, Value) {
        let k = bwe_kbps.map(|k| k as u64);
        Self::build(id, addr, relays, codec, profile.level_id(), offered, false, k.map(|k| (k, 300, k)))
    }

    /// A relay child (viewer.rs): RTP mode, the parent's packets go out with their payload intact,
    /// so the offer announces the parent's profile-level-id `plid` (what the stream really is), with
    /// a TWCC bandwidth estimate (EgressBitrateEstimate) for the rung (slice 4).
    pub fn relay_offer(id: &str, addr: SocketAddr, plid: u32) -> (Peer, Value) {
        Self::build(id, addr, &[], Codec::H264, plid, &[Codec::H264], true, Some((BWE_START_KBPS, BWE_START_KBPS / 10, BWE_DESIRED_KBPS)))
    }

    fn build(id: &str, addr: SocketAddr, relays: &[Candidate], codec: Codec, plid: u32, offered: &[Codec], rtp_mode: bool, bwe: Option<(u64, u64, u64)>) -> (Peer, Value) {
        // bwe: (start, min, desired) kbps.
        let mut b = Rtc::builder().set_rtp_mode(rtp_mode).set_stats_interval(rtp_mode.then_some(Duration::from_secs(2))).clear_codecs().enable_opus(true, false);
        if let Some((start, _, _)) = bwe {
            b = b.enable_bwe(Some(Bitrate::kbps(start)));
        }
        for c in std::iter::once(codec).chain(offered.iter().copied().filter(|&c| c != codec)) {
            add_codec(&mut b, c, plid);
        }
        let mut rtc = b.build(Instant::now());
        if let Some((_, min, desired)) = bwe {
            rtc.bwe().set_bitrate(Bitrate::kbps(min), Bitrate::kbps(desired));
        }
        let direct = std::env::var("SP2P_RELAY_ONLY").is_err();
        if direct {
            let _ = rtc.add_local_candidate(Candidate::host(addr, "udp").expect("host candidate"));
        }
        for c in relays {
            let _ = rtc.add_local_candidate(c.clone());
        }
        let mut api = rtc.sdp_api();
        let video = api.add_media(MediaKind::Video, Direction::SendOnly, Some("native".into()), Some("video".into()), None);
        let audio = api.add_media(MediaKind::Audio, Direction::SendOnly, Some("native".into()), Some("audio".into()), None);
        let (offer, pending) = api.apply().expect("offer with media");
        let nid = nid();
        let data = json!({"sdp": {"type": "offer", "sdp": offer.to_sdp_string()}, "nid": nid});
        let peer = Peer { id: id.into(), rtc, video, audio, nid, plid, codec, pending: Some(pending), offered_at: Instant::now(), connected: false, tries: 0, direct, relays: relays.to_vec(), via: None, bwe_kbps: None };
        (peer, data)
    }

    /// Handles `data` of a `signal` from this viewer. Never panics on what the browser sends.
    pub fn signal(&mut self, data: &Value) -> Answer {
        if data["nid"].as_str() != Some(self.nid.as_str()) {
            return Answer::Stale;
        }
        if let Some(c) = data["candidate"]["candidate"].as_str() {
            // mDNS (.local) candidates do not parse; the pair then forms peer-reflexive.
            if let Ok(c) = Candidate::from_sdp_string(c) {
                self.rtc.add_remote_candidate(c);
            }
            return Answer::Ok;
        }
        let Some(text) = data["sdp"]["sdp"].as_str().filter(|_| data["sdp"]["type"] == "answer") else { return Answer::Stale };
        let Some(pending) = self.pending.take() else { return Answer::Stale };
        if video_rejected(text) {
            return Answer::Refused("m=video recusada (porta 0)".into());
        }
        match SdpAnswer::from_sdp_string(text) {
            Ok(a) => match self.rtc.sdp_api().accept_answer(pending, a) {
                // A relay child (RTP mode, H.264 only) has no writer: check the remote PTs instead.
                Ok(()) if if self.codec == Codec::H264 { self.rtc.media(self.video).is_some_and(|m| !m.remote_pts().is_empty()) } else { self.pt().is_some() } => Answer::Ok,
                Ok(()) => Answer::Refused(format!("espectador não decodifica {}", self.codec.label())),
                Err(e) => Answer::Refused(format!("{e}")),
            },
            Err(e) => Answer::Refused(format!("{e}")),
        }
    }

    /// New TURN credentials: trickle the new relay candidates into this connection and drop the
    /// old ones, so ICE moves to the new allocation without a new PeerConnection. Returns the
    /// `signal` data to send.
    pub fn renew(&mut self, relays: Vec<Candidate>) -> Vec<Value> {
        let mut out = vec![];
        for c in &relays {
            if self.rtc.add_local_candidate(c.clone()).is_some() {
                out.push(json!({"candidate": {"candidate": c.to_sdp_string(), "sdpMid": self.video.to_string(), "sdpMLineIndex": 0}, "nid": self.nid}));
            }
        }
        for c in std::mem::replace(&mut self.relays, relays) {
            self.rtc.direct_api().invalidate_candidate(&c);
        }
        out
    }

    /// The relays given to this viewer are not `fresh` (the newest allocations).
    pub fn stale(&self, fresh: &[Candidate]) -> bool {
        !fresh.is_empty() && self.relays.iter().map(Candidate::addr).ne(fresh.iter().map(Candidate::addr))
    }

    /// PT the viewer accepted for the encoder's format.
    pub fn pt(&mut self) -> Option<str0m::media::Pt> {
        let want = rtp_codec(self.codec);
        self.rtc.writer(self.video)?.payload_params().find(|p| p.spec().codec == want).map(|p| p.pt())
    }

    /// Only TURN can carry this viewer: not connected and either no direct path was offered
    /// (3 s grace) or a direct attempt already ran out (re-offered). A slow direct connect is
    /// not this; main.rs warns "TURN fora" only when this holds and every relay failed.
    pub fn needs_turn(&self, now: Instant) -> bool {
        !self.connected && (self.tries > 0 || (!self.direct && now.duration_since(self.offered_at) >= Duration::from_secs(3)))
    }

    /// When to offer again: not connected 10 s after the offer, or the connection died.
    /// Backoff 1, 2, 4, 5 s like web/stream.js recover().
    pub fn needs_retry(&self, now: Instant) -> bool {
        let dead = !self.rtc.is_alive();
        let late = !self.connected && now.duration_since(self.offered_at) >= CONNECT_TIMEOUT;
        let backoff = RECOVER_MAX.min(RECOVER_BASE * 2u32.saturating_pow(self.tries.saturating_sub(1)));
        (dead || late) && (self.tries == 0 || now.duration_since(self.offered_at) >= backoff)
    }
}

fn rtp_codec(c: Codec) -> RtpCodec {
    match c {
        Codec::H264 => RtpCodec::H264,
        Codec::H265 => RtpCodec::H265,
        Codec::Av1 => RtpCodec::Av1,
        Codec::Vp9 => RtpCodec::Vp9,
        Codec::Vp8 => RtpCodec::Vp8,
    }
}

/// str0m 0.25 packetizes all five (H.265 from Annex B NALs, AV1 from OBUs).
fn add_codec(b: &mut RtcConfig, c: Codec, plid: u32) {
    let cc = b.codec_config();
    let (pt, format) = match c {
        Codec::H264 => return cc.add_h264(PT_H264.into(), Some((PT_H264 + 1).into()), true, plid),
        Codec::H265 => return cc.add_h265(PT_H265.into(), Some((PT_H265 + 1).into()), 1, 0, 93), // Main, level 3.1 like H.264
        Codec::Av1 => (PT_AV1, FormatParams::default()),
        Codec::Vp9 => (PT_VP9, FormatParams { profile_id: Some(0), ..Default::default() }),
        Codec::Vp8 => (PT_VP8, FormatParams::default()),
    };
    cc.add_config(pt.into(), Some((pt + 1).into()), rtp_codec(c), Frequency::NINETY_KHZ, None, format);
}

/// The answer turned the video m-line down: port 0 (RFC 3264 §6).
pub fn video_rejected(sdp: &str) -> bool {
    sdp.lines().any(|l| l.starts_with("m=video 0 "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use str0m::change::SdpOffer;

    fn addr() -> SocketAddr {
        "127.0.0.1:5000".parse().unwrap()
    }

    /// A viewer that only takes `profile` answers our offer.
    fn answer_from(offer: &Value, profile: u32) -> String {
        let mut b = Rtc::builder().clear_codecs().enable_opus(true, false);
        b.codec_config().add_h264(PT_H264.into(), None, true, profile);
        let mut rtc = b.build(Instant::now());
        rtc.add_local_candidate(Candidate::host("127.0.0.1:5001".parse().unwrap(), "udp").unwrap());
        let offer = SdpOffer::from_sdp_string(offer["sdp"]["sdp"].as_str().unwrap()).unwrap();
        rtc.sdp_api().accept_offer(offer).unwrap().to_sdp_string()
    }

    #[test]
    fn offer_has_video_and_audio_sendonly() {
        let (_, data) = Peer::offer("v1", addr(), &[], Codec::H264, Profile::ConstrainedBaseline, &[Codec::H264], None);
        let sdp = data["sdp"]["sdp"].as_str().unwrap();
        assert!(sdp.contains("m=video") && sdp.contains("m=audio"));
        assert!(sdp.contains("profile-level-id=42e01f"));
        assert!(sdp.contains("opus/48000/2"));
        assert_eq!(data["nid"].as_str().unwrap().len(), 8);
    }

    #[test]
    fn accepts_matching_answer() {
        let (mut p, data) = Peer::offer("v1", addr(), &[], Codec::H264, Profile::ConstrainedBaseline, &[Codec::H264], None);
        let ans = answer_from(&data, 0x42e01f);
        assert!(matches!(p.signal(&json!({"sdp": {"type": "answer", "sdp": ans}, "nid": p.nid})), Answer::Ok));
    }

    /// Firefox and main/4d001f [r19]: the answer rejects the video m-line and carries no
    /// a=ice-ufrag/pwd. The old presenter panicked here; now it is a refusal.
    #[test]
    fn firefox_like_rejection_is_a_refusal_not_a_panic() {
        let (mut p, data) = Peer::offer("v1", addr(), &[], Codec::H264, Profile::Main, &[Codec::H264], None);
        let ff = "v=0\r\no=mozilla...THIS_IS_SDPARTA-99.0 1 0 IN IP4 0.0.0.0\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 1\r\n\
                  m=video 0 UDP/TLS/RTP/SAVPF 0\r\nc=IN IP4 0.0.0.0\r\na=inactive\r\na=mid:0\r\n\
                  m=audio 0 UDP/TLS/RTP/SAVPF 111\r\nc=IN IP4 0.0.0.0\r\na=inactive\r\na=mid:1\r\n";
        assert!(matches!(p.signal(&json!({"sdp": {"type": "answer", "sdp": ff}, "nid": p.nid})), Answer::Refused(_)));
        // Garbage answers are refusals too, never panics.
        let (mut p, _) = Peer::offer("v2", addr(), &[], Codec::H264, Profile::Main, &[Codec::H264], None);
        assert!(matches!(p.signal(&json!({"sdp": {"type": "answer", "sdp": "v=0\r\n"}, "nid": p.nid})), Answer::Refused(_)));
        let _ = data;
    }

    /// Only what the PC encodes, chosen format first; a viewer without it is a refusal.
    #[test]
    fn offer_order_and_unsupported_viewer() {
        let (mut p, data) = Peer::offer("v1", addr(), &[], Codec::H265, Profile::ConstrainedBaseline, &[Codec::H264, Codec::H265], None);
        let sdp = data["sdp"]["sdp"].as_str().unwrap();
        let m = sdp.lines().find(|l| l.starts_with("m=video")).unwrap();
        assert!(m.contains(&format!("{PT_H265} {} {PT_H264}", PT_H265 + 1)), "{m}");
        assert!(sdp.contains("H265/90000") && !sdp.contains("AV1") && !sdp.contains("VP8"));
        let ans = answer_from(&data, 0x42e01f); // H.264-only viewer
        assert!(matches!(p.signal(&json!({"sdp": {"type": "answer", "sdp": ans}, "nid": p.nid})), Answer::Refused(_)));
    }

    #[test]
    fn stale_nid_and_bad_candidates_are_ignored() {
        let (mut p, _) = Peer::offer("v1", addr(), &[], Codec::H264, Profile::ConstrainedBaseline, &[Codec::H264], None);
        assert!(matches!(p.signal(&json!({"sdp": {"type": "answer", "sdp": "x"}, "nid": "other"})), Answer::Stale));
        let mdns = json!({"candidate": {"candidate": "candidate:1 1 udp 2122260223 abc.local 5000 typ host", "sdpMid": "0"}, "nid": p.nid});
        assert!(matches!(p.signal(&mdns), Answer::Ok));
    }

    /// A relay child gets the parent's profile, packetization-mode 1 and level-asymmetry-allowed;
    /// a child taking it answers fine, one that does not is a refusal, never a panic.
    #[test]
    fn relay_offer_carries_parent_profile() {
        for plid in [0x42e01f, 0x42001f, 0x4d001f, 0x64001f] {
            let (mut p, data) = Peer::relay_offer("c1", addr(), plid);
            let sdp = data["sdp"]["sdp"].as_str().unwrap();
            let fmtp = format!("a=fmtp:{PT_H264} level-asymmetry-allowed=1;packetization-mode=1;profile-level-id={plid:06x}");
            assert!(sdp.contains(&fmtp), "{plid:06x}: {sdp}");
            assert_eq!(sdp.matches("profile-level-id=").count(), 1, "only the parent's profile");
            assert_eq!(p.plid, plid);
            let ans = answer_from(&data, plid);
            assert!(matches!(p.signal(&json!({"sdp": {"type": "answer", "sdp": ans}, "nid": p.nid})), Answer::Ok), "{plid:06x}");
        }
        // A baseline-only child facing main: str0m answers without H.264, or with the m-line off.
        let (mut p, data) = Peer::relay_offer("c2", addr(), 0x4d001f);
        let ans = answer_from(&data, 0x42e01f);
        assert!(!ans.contains("profile-level-id=42e01f"));
        let _ = p.signal(&json!({"sdp": {"type": "answer", "sdp": ans}, "nid": p.nid}));
    }

    #[test]
    fn retry_deadline_and_backoff() {
        let (mut p, _) = Peer::offer("v1", addr(), &[], Codec::H264, Profile::ConstrainedBaseline, &[Codec::H264], None);
        let t = p.offered_at;
        assert!(!p.needs_retry(t + Duration::from_secs(9)));
        assert!(p.needs_retry(t + CONNECT_TIMEOUT));
        p.connected = true;
        assert!(!p.needs_retry(t + Duration::from_secs(60)), "connected and alive: keep");
    }

    #[test]
    fn needs_turn_only_when_direct_cannot_help() {
        let (mut p, _) = Peer::offer("v1", addr(), &[], Codec::H264, Profile::ConstrainedBaseline, &[Codec::H264], None);
        let t = p.offered_at + Duration::from_secs(5);
        p.direct = true;
        assert!(!p.needs_turn(t), "slow direct connect: no TURN involved");
        p.tries = 1;
        assert!(p.needs_turn(t), "direct attempt ran out");
        p.connected = true;
        assert!(!p.needs_turn(t));
        (p.connected, p.tries, p.direct) = (false, 0, false);
        assert!(!p.needs_turn(p.offered_at + Duration::from_secs(2)), "relay-only: grace");
        assert!(p.needs_turn(t), "relay-only and not connected");
    }

    #[test]
    fn renew_swaps_relay_candidates() {
        let relay = |port| Candidate::relayed(([127, 0, 0, 1], port).into(), addr(), "udp").unwrap();
        let (mut p, _) = Peer::offer("v1", addr(), &[relay(6000)], Codec::H264, Profile::ConstrainedBaseline, &[Codec::H264], None);
        assert!(!p.stale(&[relay(6000)]) && !p.stale(&[]), "same relay or none ready: keep");
        assert!(p.stale(&[relay(6001)]));
        let sig = p.renew(vec![relay(6001)]);
        assert_eq!(sig.len(), 1);
        assert!(sig[0]["candidate"]["candidate"].as_str().unwrap().contains(" 6001 typ relay"));
        assert_eq!(sig[0]["nid"], p.nid.as_str());
        assert!(!p.stale(&[relay(6001)]));
    }

    /// A dead connection is offered again 1, 2, 4, then 5 s (the cap) after the last offer.
    #[test]
    fn retry_backoff_1_2_4_5_s() {
        let (mut p, _) = Peer::offer("v1", addr(), &[], Codec::H264, Profile::ConstrainedBaseline, &[Codec::H264], None);
        p.rtc.disconnect();
        let t = p.offered_at;
        assert!(p.needs_retry(t), "first try: at once");
        for (tries, s) in [(1, 1), (2, 2), (3, 4), (4, 5), (9, 5)] {
            p.tries = tries;
            let wait = Duration::from_secs(s);
            assert!(!p.needs_retry(t + wait - Duration::from_millis(1)), "try {tries}: before {s} s");
            assert!(p.needs_retry(t + wait), "try {tries}: at {s} s");
        }
    }
}
