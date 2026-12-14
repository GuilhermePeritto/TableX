//! Monotonic microsecond clock and NTP-style offset estimation, used to
//! measure capture→present latency across the two machines.

use std::sync::OnceLock;
use std::time::Instant;

static EPOCH: OnceLock<Instant> = OnceLock::new();

/// Microseconds since the process started (monotonic).
pub fn now_us() -> u64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_micros() as u64
}

/// Offset estimate from the lowest-RTT sample among the last pings (a sliding
/// window, so it follows drift and route changes instead of keeping an old
/// best forever).
#[derive(Debug, Default, Clone)]
pub struct ClockSync {
    /// (rtt, offset) of recent pongs, oldest first.
    samples: std::collections::VecDeque<(u64, i64)>,
    best_rtt_us: Option<u64>,
    /// remote_clock - local_clock, microseconds.
    offset_us: i64,
}

/// Pings are sent every 500 ms: 20 samples = the last 10 seconds.
const WINDOW: usize = 20;

impl ClockSync {
    /// `t0` local send, `t1` remote receive, `t2` remote send, `t3` local receive.
    pub fn on_pong(&mut self, t0: u64, t1: u64, t2: u64, t3: u64) {
        let rtt = t3.saturating_sub(t0).saturating_sub(t2.saturating_sub(t1));
        let offset = ((t1 as i64 - t0 as i64) + (t2 as i64 - t3 as i64)) / 2;
        self.samples.push_back((rtt, offset));
        if self.samples.len() > WINDOW {
            self.samples.pop_front();
        }
        let &(rtt, offset) = self.samples.iter().min_by_key(|s| s.0).expect("not empty");
        self.best_rtt_us = Some(rtt);
        self.offset_us = offset;
    }

    pub fn rtt_us(&self) -> Option<u64> {
        self.best_rtt_us
    }

    /// Converts a timestamp from the remote clock to the local clock.
    pub fn to_local(&self, remote_us: u64) -> u64 {
        (remote_us as i64 - self.offset_us).max(0) as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimates_offset_with_symmetric_delay() {
        let mut c = ClockSync::default();
        // Remote clock is 1_000_000 µs ahead, one-way delay 200 µs, 50 µs processing.
        let t0 = 10_000;
        let t1 = t0 + 200 + 1_000_000;
        let t2 = t1 + 50;
        let t3 = t0 + 450;
        c.on_pong(t0, t1, t2, t3);
        assert_eq!(c.rtt_us(), Some(400));
        assert_eq!(c.to_local(t1), t0 + 200);
    }

    #[test]
    fn forgets_old_best_sample() {
        let mut c = ClockSync::default();
        c.on_pong(0, 100, 100, 200); // rtt 200
        for i in 1..=WINDOW as u64 {
            let t0 = i * 1_000_000;
            c.on_pong(t0, t0 + 500, t0 + 500, t0 + 1000); // rtt 1000
        }
        assert_eq!(c.rtt_us(), Some(1000));
    }
}
