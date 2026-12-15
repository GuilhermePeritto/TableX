//! Where the time of each displayed frame went (sender, network, decoder,
//! screen), which part caused a spike, and whether the connection is degraded.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Capture → display above this (in microseconds) is a spike.
pub const SPIKE_US: u64 = 16_000;
/// How much history [`Window`] keeps.
const SPAN: Duration = Duration::from_secs(2);
/// Lost frames above this share of the window degrade the connection.
const MAX_LOSS: f64 = 0.02;
/// Fewer frames than this in the window (a mostly static screen) say
/// nothing about the connection.
const MIN_FRAMES: usize = 30;

/// The parts of one frame's capture → display time, in microseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameTiming {
    /// Capture → sent, on the sender (capture delivery and encoding).
    pub encode_us: u64,
    /// Sent → last shard arrived (with the synced clock).
    pub network_us: u64,
    /// Waiting, not working: arrived → taken by the decoder thread, plus
    /// decoded → taken by the present thread (the screen's back-pressure,
    /// counted as `Tela`).
    pub queue_us: u64,
    /// Taken by the decoder → decoded.
    pub decode_us: u64,
    /// Taken by the present thread → presented.
    pub present_us: u64,
    /// The frame never arrived (the other fields are zero).
    pub lost: bool,
}

impl FrameTiming {
    pub fn total_us(&self) -> u64 {
        self.encode_us + self.network_us + self.queue_us + self.decode_us + self.present_us
    }

    /// The part that took the longest.
    fn cause(&self) -> Cause {
        [
            (self.network_us, Cause::Rede),
            (self.encode_us, Cause::Codificador),
            (self.decode_us, Cause::Decodificador),
            (self.present_us + self.queue_us, Cause::Tela),
        ]
        .into_iter()
        .fold(
            (0, Cause::Rede),
            |best, (us, c)| {
                if us > best.0 { (us, c) } else { best }
            },
        )
        .1
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    Rede,
    Codificador,
    Decodificador,
    Tela,
}

impl std::fmt::Display for Cause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Cause::Rede => "rede",
            Cause::Codificador => "codificador",
            Cause::Decodificador => "decodificador",
            Cause::Tela => "tela",
        })
    }
}

/// The log line for a spike.
pub fn spike_line(t: &FrameTiming, total_us: u64, cause: Cause) -> String {
    let ms = |us: u64| us as f64 / 1000.0;
    format!(
        "pico de {:.1} ms: rede {:.1} cod {:.1} decod {:.1} tela {:.1} fila {:.1} → causa provável {cause}",
        ms(total_us),
        ms(t.network_us),
        ms(t.encode_us),
        ms(t.decode_us),
        ms(t.present_us),
        ms(t.queue_us),
    )
}

/// The frames of the last 2 s.
#[derive(Default)]
pub struct Window {
    /// `None`: a frame decoded but not shown (a newer one was ready); it only
    /// counts in the loss ratio.
    frames: VecDeque<(Instant, Option<FrameTiming>)>,
}

impl Window {
    /// Adds a frame. `Some((total, cause))` when it was a spike (> 16 ms).
    pub fn push(&mut self, t: FrameTiming, now: Instant) -> Option<(u64, Cause)> {
        self.expire(now);
        self.frames.push_back((now, Some(t)));
        let total = t.total_us();
        (!t.lost && total > SPIKE_US).then(|| (total, t.cause()))
    }

    /// Adds `n` frames that arrived and were decoded but not shown.
    pub fn superseded(&mut self, n: usize, now: Instant) {
        self.expire(now);
        self.frames.extend(std::iter::repeat_n((now, None), n));
    }

    /// Forgets frames older than 2 s (also with no new frames arriving).
    pub fn expire(&mut self, now: Instant) {
        while self
            .frames
            .front()
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) > SPAN)
        {
            self.frames.pop_front();
        }
    }

    /// p95 above 16 ms, or more than 2 % of the frames lost (judged only with
    /// at least 30 frames in the window).
    pub fn degraded(&self) -> bool {
        if self.frames.len() < MIN_FRAMES {
            return false;
        }
        let shown = || self.frames.iter().filter_map(|(_, t)| *t);
        let lost = shown().filter(|t| t.lost).count();
        if lost as f64 / self.frames.len() as f64 > MAX_LOSS {
            return true;
        }
        let mut totals: Vec<u64> = shown().filter(|t| !t.lost).map(|t| t.total_us()).collect();
        if totals.is_empty() {
            return false;
        }
        totals.sort_unstable();
        totals[(totals.len() - 1) * 95 / 100] > SPIKE_US
    }
}

/// Shows the indicator after ≥ 1 s degraded and hides it after 3 s normal.
#[derive(Default)]
pub struct Hysteresis {
    shown: bool,
    /// Since when the raw state differs from `shown`.
    changing_since: Option<Instant>,
}

impl Hysteresis {
    const SHOW_AFTER: Duration = Duration::from_secs(1);
    const HIDE_AFTER: Duration = Duration::from_secs(3);

    pub fn update(&mut self, degraded: bool, now: Instant) -> bool {
        if degraded == self.shown {
            self.changing_since = None;
            return self.shown;
        }
        let since = *self.changing_since.get_or_insert(now);
        let wait = if degraded {
            Self::SHOW_AFTER
        } else {
            Self::HIDE_AFTER
        };
        if now.saturating_duration_since(since) >= wait {
            self.shown = degraded;
            self.changing_since = None;
        }
        self.shown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn timing(network: u64, decode: u64, present: u64) -> FrameTiming {
        FrameTiming {
            network_us: network,
            decode_us: decode,
            present_us: present,
            ..Default::default()
        }
    }

    const LOST: FrameTiming = FrameTiming {
        encode_us: 0,
        network_us: 0,
        queue_us: 0,
        decode_us: 0,
        present_us: 0,
        lost: true,
    };

    #[test]
    fn spike_attributed_to_largest_part() {
        let mut w = Window::default();
        let r = w.push(timing(20_000, 2_000, 1_000), Instant::now());
        assert_eq!(r, Some((23_000, Cause::Rede)));
    }

    #[test]
    fn spike_from_encoder() {
        let mut w = Window::default();
        let t = FrameTiming {
            encode_us: 15_000,
            ..timing(1_000, 2_000, 1_000)
        };
        assert_eq!(
            w.push(t, Instant::now()),
            Some((19_000, Cause::Codificador))
        );
    }

    #[test]
    fn no_spike_under_16ms() {
        let mut w = Window::default();
        let now = Instant::now();
        assert_eq!(w.push(timing(10_000, 3_000, 2_000), now), None);
        assert_eq!(w.push(timing(16_000, 0, 0), now), None);
        assert!(!w.degraded());
    }

    #[test]
    fn degraded_on_loss() {
        let mut w = Window::default();
        let start = Instant::now();
        for i in 0..100u64 {
            let t = if [10, 40, 70].contains(&i) {
                LOST
            } else {
                timing(5_000, 2_000, 1_000)
            };
            w.push(t, start + ms(i * 10));
        }
        assert!(w.degraded());
    }

    #[test]
    fn not_degraded_when_healthy() {
        let mut w = Window::default();
        let start = Instant::now();
        for i in 0..100u64 {
            let t = if i == 50 {
                timing(30_000, 0, 0) // one spike is not a degraded link
            } else {
                timing(5_000, 2_000, 1_000)
            };
            w.push(t, start + ms(i * 10));
        }
        assert!(!w.degraded());
    }

    #[test]
    fn degraded_on_slow_p95() {
        let mut w = Window::default();
        let start = Instant::now();
        for i in 0..40u64 {
            w.push(timing(18_000, 1_000, 1_000), start + ms(i * 16));
        }
        assert!(w.degraded());
    }

    #[test]
    fn window_forgets_after_2s() {
        let mut w = Window::default();
        let start = Instant::now();
        for i in 0..40u64 {
            w.push(timing(30_000, 0, 0), start + ms(i * 10));
        }
        assert!(w.degraded());
        for i in 0..40u64 {
            w.push(timing(5_000, 0, 0), start + ms(2_500 + i * 10));
        }
        assert!(!w.degraded());
        w.expire(start + ms(5_000));
        assert!(w.frames.is_empty());
    }

    #[test]
    fn indicator_hysteresis() {
        let mut h = Hysteresis::default();
        let t0 = Instant::now();
        assert!(!h.update(true, t0));
        assert!(!h.update(true, t0 + ms(900)));
        assert!(h.update(true, t0 + ms(1_000)));
        // A short good stretch does not hide it.
        assert!(h.update(false, t0 + ms(1_500)));
        assert!(h.update(true, t0 + ms(2_000)));
        assert!(h.update(false, t0 + ms(2_100)));
        assert!(h.update(false, t0 + ms(5_000)));
        assert!(!h.update(false, t0 + ms(5_100)));
        // A short bad stretch does not show it.
        assert!(!h.update(true, t0 + ms(6_000)));
        assert!(!h.update(false, t0 + ms(6_500)));
        assert!(!h.update(true, t0 + ms(7_000)));
    }

    #[test]
    fn spike_log_line() {
        let t = timing(20_000, 2_000, 1_000);
        assert_eq!(
            spike_line(&t, 23_000, Cause::Rede),
            "pico de 23.0 ms: rede 20.0 cod 0.0 decod 2.0 tela 1.0 fila 0.0 → causa provável rede"
        );
    }

    #[test]
    fn queue_wait_counts_as_screen() {
        // Waiting behind the previous present() is the screen's back-pressure.
        let mut w = Window::default();
        let t = FrameTiming {
            queue_us: 9_000,
            ..timing(1_000, 5_000, 4_000)
        };
        assert_eq!(w.push(t, Instant::now()), Some((19_000, Cause::Tela)));
        assert!(spike_line(&t, 19_000, Cause::Tela).contains("decod 5.0 tela 4.0 fila 9.0"));
    }

    #[test]
    fn few_frames_not_judged() {
        // A mostly static screen: one lost and one slow frame are not a degraded link.
        let mut w = Window::default();
        let start = Instant::now();
        for i in 0..10u64 {
            let t = match i {
                3 => LOST,
                6 => timing(40_000, 0, 0),
                _ => timing(5_000, 1_000, 1_000),
            };
            w.push(t, start + ms(i * 100));
        }
        assert!(!w.degraded());
    }

    #[test]
    fn superseded_frames_count_against_loss() {
        // 2 lost of 42 is 4.8 %; with the 60 frames decoded but not shown
        // (a backed-up decoder) it is 2 of 102, under 2 %.
        let mut w = Window::default();
        let start = Instant::now();
        for i in 0..40u64 {
            w.push(timing(5_000, 1_000, 1_000), start + ms(i * 10));
        }
        w.push(LOST, start + ms(400));
        w.push(LOST, start + ms(410));
        assert!(w.degraded());
        w.superseded(60, start + ms(420));
        assert!(!w.degraded());
    }
}
