//! Per-session counters and the one-line summary logged when a session ends,
//! plus rotation of the previous log file.

use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// A latency sample above this (in microseconds) counts as a spike.
const SPIKE_US: u64 = 16_000;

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
    latencies_us: Mutex<Vec<u64>>,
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
            latencies_us: Mutex::new(Vec::new()),
        }
    }

    /// Records one latency sample in microseconds.
    #[allow(dead_code)] // wired up by the media tasks that follow
    pub fn latency(&self, us: u64) {
        self.latencies_us.lock().unwrap().push(us);
    }

    pub fn finish(&self) -> String {
        let mut samples = self.latencies_us.lock().unwrap().clone();
        samples.sort_unstable();
        let pct = |p: usize| {
            if samples.is_empty() {
                0.0
            } else {
                let i = (samples.len() * p / 100).min(samples.len() - 1);
                samples[i] as f64 / 1000.0
            }
        };
        let spikes = samples.iter().filter(|&&s| s > SPIKE_US).count();
        let n = |a: &AtomicU64| a.load(Ordering::Relaxed);
        format!(
            "sessão: {} {}s; latência p50 {:.1} ms p95 {:.1} ms; picos {}; quadros perdidos {}; \
             teclas env/rec {}/{}; som env/rec {}/{}; microfone env/rec {}/{}",
            self.role.label(),
            self.started.elapsed().as_secs(),
            pct(50),
            pct(95),
            spikes,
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
}
