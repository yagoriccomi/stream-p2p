//! Slice 4: which rung a relay child gets, from its bandwidth estimate [ADR §2.4]. Below 0.9× the
//! intact stream's rate for ~1 s, it goes one rung down (720p re-encoded for it alone); back up
//! above 1.25× for 10 s; at least 10 s in each state (the first drop is not held back). The
//! switch itself waits for a keyframe (viewer.rs).
use std::time::{Duration, Instant};

pub const DOWN: f64 = 0.9;
pub const UP: f64 = 1.25;
pub const DOWN_AFTER: Duration = Duration::from_secs(1);
pub const UP_AFTER: Duration = Duration::from_secs(10);
pub const MIN_STAY: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Rung {
    Full,
    Low,
}

pub struct Ladder {
    pub rung: Rung,
    switched: Option<Instant>,
    /// Since when the estimate has been on the switching side of the threshold.
    since: Option<Instant>,
}

impl Ladder {
    pub fn new() -> Ladder {
        Ladder { rung: Rung::Full, switched: None, since: None }
    }

    /// One estimate (bps) against the intact stream's rate (bps); Some(rung) when it changes.
    pub fn update(&mut self, now: Instant, estimate: f64, full: f64) -> Option<Rung> {
        let (cross, hold, next) = match self.rung {
            Rung::Full => (estimate < DOWN * full, DOWN_AFTER, Rung::Low),
            Rung::Low => (estimate > UP * full, UP_AFTER, Rung::Full),
        };
        if !cross || full <= 0.0 {
            self.since = None;
            return None;
        }
        let since = *self.since.get_or_insert(now);
        let stayed = self.switched.is_none_or(|t| now.duration_since(t) >= MIN_STAY);
        if now.duration_since(since) < hold || !stayed {
            return None;
        }
        (self.rung, self.switched, self.since) = (next, Some(now), None);
        Some(next)
    }
}

/// How a child's video is sent while its rung changes: the switch waits for a keyframe of the
/// stream it goes to, and its sequence numbers stay continuous across both sources.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    Full,
    /// Low wanted: the intact video stops at the next frame boundary (`cut`), then the first
    /// re-encoded keyframe newer than what was sent takes over.
    ToLow,
    Low,
    /// Full wanted: re-encoded frames go on until the parent's next keyframe starts.
    ToFull,
}

pub struct Lane {
    pub ladder: Ladder,
    pub est: Option<f64>,
    pub mode: Mode,
    pub cut: bool,
    last_seq: Option<u64>,
    last_rtp: Option<u32>,
    off: i64, // intact sequence number + off = the child's
}

impl Lane {
    pub fn new() -> Lane {
        Lane { ladder: Ladder::new(), est: None, mode: Mode::Full, cut: false, last_seq: None, last_rtp: None, off: 0 }
    }

    fn newer(&self, rtp: u32) -> bool {
        self.last_rtp.is_none_or(|l| rtp.wrapping_sub(l) as i32 > 0)
    }

    /// The child's sequence number for an intact video packet, or None to skip it. Returns
    /// (seq, cut_now): cut_now asks the transcoder for a keyframe.
    pub fn intact(&mut self, seq: u64, rtp: u32, marker: bool, first_of_au: bool, key_start: bool) -> Option<(u64, bool)> {
        let mut cut_now = false;
        match self.mode {
            Mode::Low => return None,
            Mode::ToLow if self.cut => return None,
            Mode::ToLow => {
                (self.cut, cut_now) = (marker, marker);
            }
            Mode::ToFull if first_of_au && key_start && self.newer(rtp) => {
                self.mode = Mode::Full;
                self.off = self.last_seq.map_or(0, |l| l as i64 + 1 - seq as i64);
            }
            Mode::ToFull => return None,
            Mode::Full => {}
        }
        let s = (seq as i64 + self.off) as u64;
        self.last_seq = Some(self.last_seq.map_or(s, |l| l.max(s)));
        self.last_rtp = Some(rtp);
        Some((s, cut_now))
    }

    /// Whether a re-encoded access unit goes to this child.
    pub fn low(&mut self, rtp: u32, key: bool) -> bool {
        let send = match self.mode {
            Mode::Low | Mode::ToFull => self.newer(rtp),
            Mode::ToLow if self.cut && key && self.newer(rtp) => {
                self.mode = Mode::Low;
                true
            }
            _ => false,
        };
        if send {
            self.last_rtp = Some(rtp);
        }
        send
    }

    /// The next sequence number for a re-encoded packet.
    pub fn next_seq(&mut self) -> u64 {
        let s = self.last_seq.map_or(0, |l| l + 1);
        self.last_seq = Some(s);
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: f64 = 8e6;

    fn feed(l: &mut Ladder, t0: Instant, from_ms: u64, to_ms: u64, est: f64) -> Option<(u64, Rung)> {
        (from_ms..to_ms).step_by(100).find_map(|ms| l.update(t0 + Duration::from_millis(ms), est, FULL).map(|r| (ms, r)))
    }

    #[test]
    fn lane_switches_on_keyframes_with_continuous_sequence_numbers() {
        let mut l = Lane::new();
        assert_eq!(l.intact(100, 1000, false, true, false), Some((100, false)));
        assert_eq!(l.intact(101, 1000, true, false, false), Some((101, false)));
        l.mode = Mode::ToLow;
        assert!(!l.low(1000, true), "not cut yet");
        assert_eq!(l.intact(102, 2500, false, true, false), Some((102, false)));
        assert_eq!(l.intact(103, 2500, true, false, false), Some((103, true)), "cut at the frame boundary");
        assert_eq!(l.intact(104, 4000, false, true, false), None);
        assert!(!l.low(2500, true), "same picture as the last intact frame");
        assert!(!l.low(4000, false), "waits for a keyframe");
        assert!(l.low(5500, true));
        assert_eq!(l.mode, Mode::Low);
        assert_eq!((l.next_seq(), l.next_seq()), (104, 105));
        assert_eq!(l.intact(106, 7000, false, true, true), None, "on the low rung the intact video waits");
        l.mode = Mode::ToFull;
        assert!(l.low(7000, false));
        assert_eq!(l.next_seq(), 106);
        assert_eq!(l.intact(110, 8500, false, true, false), None, "not a keyframe");
        assert_eq!(l.intact(112, 10_000, false, false, true), None, "not the first packet of the frame");
        assert_eq!(l.intact(120, 11_500, false, true, true), Some((107, false)));
        assert_eq!(l.mode, Mode::Full);
        assert!(!l.low(13_000, true), "back on the intact stream");
        assert_eq!(l.intact(121, 11_500, true, false, false), Some((108, false)));
    }

    #[test]
    fn down_after_1_s_below_and_not_on_a_blip() {
        let t0 = Instant::now();
        let mut l = Ladder::new();
        assert_eq!(feed(&mut l, t0, 0, 900, 2e6), None, "900 ms below: not yet");
        assert_eq!(feed(&mut l, t0, 900, 1000, 9e6), None, "back above: the count starts over");
        assert_eq!(feed(&mut l, t0, 1000, 5000, 7.1e6), Some((2000, Rung::Low)), "1 s below 0.9x");
        assert_eq!(feed(&mut l, t0, 5000, 6000, 7.3e6), None, "0.9x..1.25x: stays");
    }

    #[test]
    fn up_after_10_s_above_and_10_s_minimum_in_each_state() {
        let t0 = Instant::now();
        let mut l = Ladder::new();
        assert_eq!(feed(&mut l, t0, 0, 2000, 1e6), Some((1000, Rung::Low)));
        // Above 1.25x from 1.1 s: 10 s held reaches 11.1 s, the minimum stay ends at 11 s.
        assert_eq!(feed(&mut l, t0, 1100, 30_000, 10.1e6), Some((11_100, Rung::Full)));
        // A drop right after going up waits for the 10 s minimum, not just 1 s.
        assert_eq!(feed(&mut l, t0, 11_200, 40_000, 1e6), Some((21_100, Rung::Low)));
        // 1.2x is not enough to go back up.
        assert_eq!(feed(&mut l, t0, 21_200, 60_000, 9.6e6), None);
    }
}
