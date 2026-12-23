//! Adapts the video bitrate to what the network takes. The chosen quality is
//! the ceiling: a good link stays there, a congested one goes down quickly
//! and comes back slowly, so the picture softens instead of freezing.

/// The send buffer refusing frames for this long is congestion (one large
/// keyframe going out is not).
const BLOCKED_US: u64 = 30_000;
/// Between two reductions: the last one needs time to show its effect.
const DOWN_GAP_US: u64 = 500_000;
/// Without trouble for this long, start raising…
const CALM_US: u64 = 3_000_000;
/// …one step at a time.
const UP_GAP_US: u64 = 1_000_000;

pub struct RateControl {
    max_kbps: u32,
    kbps: u32,
    /// The viewer always asks for a keyframe as it opens: not a loss.
    started: u64,
    blocked_since: Option<u64>,
    last_trouble: u64,
    last_change: u64,
}

impl RateControl {
    pub fn new(max_kbps: u32, now_us: u64) -> Self {
        Self {
            max_kbps,
            kbps: max_kbps,
            started: now_us,
            blocked_since: None,
            last_trouble: now_us,
            last_change: now_us,
        }
    }

    pub fn kbps(&self) -> u32 {
        self.kbps
    }

    /// Still legible on a 1080p desktop.
    fn floor(&self) -> u32 {
        (self.max_kbps / 5).max(2_000).min(self.max_kbps)
    }

    /// A frame could not be sent: the previous ones are still waiting.
    /// `Some(new bitrate)` when it changes.
    pub fn blocked(&mut self, now_us: u64) -> Option<u32> {
        let since = *self.blocked_since.get_or_insert(now_us);
        if now_us.saturating_sub(since) < BLOCKED_US {
            return None;
        }
        self.reduce(70, now_us)
    }

    /// The viewer lost frames beyond what FEC repairs. A gentler step than
    /// congestion: on Wi-Fi it is often just interference.
    pub fn lost(&mut self, now_us: u64) -> Option<u32> {
        self.blocked_since = None; // that keyframe went out
        if now_us.saturating_sub(self.started) < CALM_US {
            return None;
        }
        self.reduce(85, now_us)
    }

    fn reduce(&mut self, percent: u64, now_us: u64) -> Option<u32> {
        self.last_trouble = now_us;
        if now_us.saturating_sub(self.last_change) < DOWN_GAP_US {
            return None;
        }
        self.set((self.kbps as u64 * percent / 100) as u32, now_us)
    }

    /// A frame went out: raises the bitrate again after a calm stretch.
    pub fn sent(&mut self, now_us: u64) -> Option<u32> {
        self.blocked_since = None;
        if self.kbps == self.max_kbps
            || now_us.saturating_sub(self.last_trouble) < CALM_US
            || now_us.saturating_sub(self.last_change) < UP_GAP_US
        {
            return None;
        }
        self.set(self.kbps.saturating_add(self.max_kbps / 12 + 1), now_us)
    }

    fn set(&mut self, kbps: u32, now_us: u64) -> Option<u32> {
        let kbps = kbps.clamp(self.floor(), self.max_kbps);
        self.last_change = now_us;
        if kbps == self.kbps {
            return None;
        }
        self.kbps = kbps;
        Some(kbps)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u64 = 1_000_000;

    #[test]
    fn a_good_link_stays_at_the_chosen_quality() {
        let mut r = RateControl::new(50_000, 0);
        for i in 0..600 {
            assert_eq!(r.sent(i * 16_000), None);
        }
        assert_eq!(r.kbps(), 50_000);
    }

    #[test]
    fn one_large_frame_is_not_congestion() {
        let mut r = RateControl::new(50_000, 0);
        for ms in 0..20 {
            assert_eq!(r.blocked(5 * S + ms * 1_000), None);
        }
        r.sent(5 * S + 20_000);
        // The count starts again at the next blocked frame.
        assert_eq!(r.blocked(5 * S + 40_000), None);
        assert_eq!(r.kbps(), 50_000);
    }

    #[test]
    fn a_requested_keyframe_ends_the_block_too() {
        let mut r = RateControl::new(50_000, 0);
        r.blocked(S);
        r.lost(S + 10_000);
        assert_eq!(r.blocked(S + 600_000), None);
    }

    #[test]
    fn congestion_reduces_step_by_step_down_to_a_floor() {
        let mut r = RateControl::new(50_000, 0);
        r.blocked(S);
        assert_eq!(r.blocked(S + 30_000), Some(35_000));
        // Not again before the reduction can have an effect.
        assert_eq!(r.blocked(S + 60_000), None);
        for i in 0..100 {
            r.blocked(2 * S + i * 100_000);
        }
        assert_eq!(r.kbps(), 10_000);
    }

    #[test]
    fn recovers_slowly_to_the_ceiling_and_never_above() {
        let mut r = RateControl::new(50_000, 0);
        assert_eq!(r.lost(5 * S), Some(42_500));
        assert_eq!(r.sent(6 * S), None, "too soon after the loss");
        assert!(r.sent(8 * S).unwrap() > 42_500);
        for i in 0..2_000 {
            r.sent(8 * S + i * 16_000);
        }
        assert_eq!(r.kbps(), 50_000);
    }

    #[test]
    fn the_viewer_opening_is_not_a_loss() {
        let mut r = RateControl::new(50_000, 0);
        assert_eq!(r.lost(S), None);
        assert_eq!(r.kbps(), 50_000);
    }

    #[test]
    fn a_ceiling_under_the_floor_is_respected() {
        let mut r = RateControl::new(1_000, 0);
        assert_eq!(r.lost(5 * S), None);
        assert_eq!(r.kbps(), 1_000);
    }
}
