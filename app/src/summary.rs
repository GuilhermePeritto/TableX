//! Per-session counters and the one-line summary logged when a session ends,
//! plus rotation of the previous log file.

use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use crate::latency::SPIKE_US;

/// Latency histogram: 0.1 ms buckets up to 1 s (longer samples land in the
/// last one), so a meeting of any length keeps a fixed amount of memory.
const BUCKET_US: u64 = 100;
const BUCKETS: usize = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Controlling,
    Sharing,
}

impl Role {
    fn label(self) -> &'static str {
        match self {
            Role::Controlling => "controlando",
            Role::Sharing => "compartilhando",
        }
    }
}

/// Moves `tablex.log` to `tablex-anterior.log`, replacing the older copy.
pub fn rotate_log(dir: &Path) {
    let current = dir.join("tablex.log");
    if current.exists() {
        let _ = std::fs::rename(&current, dir.join("tablex-anterior.log"));
    }
}

pub struct SessionSummary {
    role: Role,
    started: Instant,
    pub keys_sent: AtomicU64,
    pub keys_received: AtomicU64,
    pub audio_sent: AtomicU64,
    pub audio_received: AtomicU64,
    pub mic_sent: AtomicU64,
    pub mic_received: AtomicU64,
    pub frames_lost: AtomicU64,
    /// Sample count per [`BUCKET_US`] bucket.
    latencies_us: Mutex<Vec<u64>>,
    spikes: AtomicU64,
}

impl SessionSummary {
    pub fn new(role: Role) -> Self {
        Self {
            role,
            started: Instant::now(),
            keys_sent: AtomicU64::new(0),
            keys_received: AtomicU64::new(0),
            audio_sent: AtomicU64::new(0),
            audio_received: AtomicU64::new(0),
            mic_sent: AtomicU64::new(0),
            mic_received: AtomicU64::new(0),
            frames_lost: AtomicU64::new(0),
            latencies_us: Mutex::new(vec![0; BUCKETS]),
            spikes: AtomicU64::new(0),
        }
    }

    /// Records one latency sample (capture → display) in microseconds.
    pub fn latency(&self, us: u64) {
        let bucket = ((us / BUCKET_US) as usize).min(BUCKETS - 1);
        self.latencies_us.lock().unwrap()[bucket] += 1;
        if us > SPIKE_US {
            self.spikes.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn finish(&self) -> String {
        let buckets = self.latencies_us.lock().unwrap().clone();
        let count: u64 = buckets.iter().sum();
        // The bucket holding the sample at rank count·p/100 (sorted order).
        let pct = |p: u64| {
            let rank = (count * p / 100).min(count.saturating_sub(1));
            let mut seen = 0;
            buckets
                .iter()
                .position(|&c| {
                    seen += c;
                    seen > rank
                })
                .map_or(0.0, |b| (b as u64 * BUCKET_US) as f64 / 1000.0)
        };
        let n = |a: &AtomicU64| a.load(Ordering::Relaxed);
        format!(
            "sessão: {} {}s; latência p50 {:.1} ms p95 {:.1} ms; picos {}; quadros perdidos {}; \
             teclas env/rec {}/{}; som env/rec {}/{}; microfone env/rec {}/{}",
            self.role.label(),
            self.started.elapsed().as_secs(),
            pct(50),
            pct(95),
            n(&self.spikes),
            n(&self.frames_lost),
            n(&self.keys_sent),
            n(&self.keys_received),
            n(&self.audio_sent),
            n(&self.audio_received),
            n(&self.mic_sent),
            n(&self.mic_received),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotate_keeps_previous() {
        let dir = std::env::temp_dir().join(format!("tablex-rotate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("tablex.log"), "a").unwrap();
        rotate_log(&dir);
        assert_eq!(
            std::fs::read_to_string(dir.join("tablex-anterior.log")).unwrap(),
            "a"
        );
        assert!(!dir.join("tablex.log").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn summary_line() {
        let s = SessionSummary::new(Role::Controlling);
        s.keys_sent.fetch_add(3, Ordering::Relaxed);
        for us in [5000, 7000, 30000] {
            s.latency(us);
        }
        let line = s.finish();
        assert!(line.contains("teclas env/rec 3/0"), "{line}");
        assert!(line.contains("p50 7.0 ms"), "{line}");
        assert!(line.contains("picos 1"), "{line}");
    }

    #[test]
    fn latency_memory_is_bounded() {
        let s = SessionSummary::new(Role::Controlling);
        // An hour at 60 fps, plus one absurd sample.
        for i in 0..216_000u64 {
            s.latency(if i % 100 < 94 { 8_000 } else { 40_000 });
        }
        s.latency(u64::MAX);
        let line = s.finish();
        assert!(line.contains("p50 8.0 ms p95 40.0 ms"), "{line}");
        assert!(line.contains("picos 12961"), "{line}");
        assert_eq!(s.latencies_us.lock().unwrap().len(), BUCKETS);
    }
}
