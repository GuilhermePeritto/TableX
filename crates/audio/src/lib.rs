//! Audio: system output of the controlled peer → speakers of the controller.
//! The controller's microphone ([`MicCapture`]) reaches the Mac's apps
//! through the "TableX" audio driver ([`driver`]).
//!
//! Capture: ScreenCaptureKit on macOS (needs only the Screen Recording
//! permission), WASAPI loopback on Windows (through cpal). Playback: cpal on
//! both, behind a small jitter buffer. Wire format: [`tablex_proto::audio`].

pub mod driver;
mod framer;
mod mic;
pub mod mute;
mod play;
mod synthetic;

#[cfg(target_os = "windows")]
mod loopback;
#[cfg(target_os = "macos")]
mod macos;

pub use framer::{Framer, Resampler};
pub use mic::MicCapture;
pub use play::{MIC_MAX_MS, MIC_TARGET_MS, Player};

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("not available on this platform")]
    Unsupported,
    #[error("no audio device")]
    NoDevice,
    #[error("{0}")]
    Os(String),
}

/// How often a stream on the default device checks that it still is.
pub(crate) const DEFAULT_CHECK: std::time::Duration = std::time::Duration::from_secs(2);

/// Whether an open device keeps calling back. Unplugged headsets do not
/// always report an error: some just go quiet.
pub(crate) struct DeviceHealth {
    opened: std::time::Instant,
    /// Milliseconds after `opened` of the last callback.
    last_ms: std::sync::atomic::AtomicU64,
    failed: std::sync::atomic::AtomicBool,
}

impl Default for DeviceHealth {
    fn default() -> Self {
        Self {
            opened: std::time::Instant::now(),
            last_ms: Default::default(),
            failed: Default::default(),
        }
    }
}

impl DeviceHealth {
    const SILENT_MS: u64 = 3_000;

    fn now_ms(&self) -> u64 {
        self.opened.elapsed().as_millis() as u64
    }

    fn called(&self) {
        self.last_ms
            .store(self.now_ms(), std::sync::atomic::Ordering::Relaxed);
    }

    fn fail(&self) {
        self.failed
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    fn ok(&self) -> bool {
        self.ok_at(self.now_ms())
    }

    fn ok_at(&self, now_ms: u64) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        !self.failed.load(Relaxed)
            && now_ms.saturating_sub(self.last_ms.load(Relaxed)) < Self::SILENT_MS
    }
}

/// Interleaved f32 PCM.
pub struct PcmChunk {
    pub channels: u16,
    pub rate: u32,
    pub samples: Vec<f32>,
    pub capture_us: u64,
}

/// Captures what this machine plays (excluding TableX itself on macOS).
pub trait SystemAudioCapture: Send {
    fn start(&mut self, on_chunk: Box<dyn FnMut(PcmChunk) + Send>) -> Result<(), AudioError>;
    fn stop(&mut self);
    /// Starts again if the system interrupted it (e.g. the screen slept).
    /// Called every couple of seconds while started.
    fn recover(&mut self) {}
}

/// What the system capture saw (format, dropped buffers and why), for the
/// self-test. Empty where there is nothing to report.
pub fn capture_notes() -> String {
    #[cfg(target_os = "macos")]
    return macos::notes();
    #[allow(unreachable_code)]
    String::new()
}

/// A synthetic tone instead of this machine's sound (tests, self-test).
pub fn synthetic_capture() -> Box<dyn SystemAudioCapture> {
    Box::<synthetic::Synthetic>::default()
}

pub fn system_capture() -> Result<Box<dyn SystemAudioCapture>, AudioError> {
    if std::env::var_os("TABLEX_SYNTHETIC").is_some() {
        return Ok(Box::<synthetic::Synthetic>::default());
    }
    #[cfg(target_os = "macos")]
    return Ok(Box::new(macos::ScreenAudio::new()));
    #[cfg(target_os = "windows")]
    return Ok(Box::new(loopback::Loopback::new()));
    #[allow(unreachable_code)]
    Err(AudioError::Unsupported)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_that_goes_quiet_or_fails_is_unhealthy() {
        let h = DeviceHealth::default();
        assert!(h.ok_at(0) && h.ok_at(2_999));
        assert!(!h.ok_at(3_000), "never called back");
        h.last_ms
            .store(10_000, std::sync::atomic::Ordering::Relaxed);
        assert!(h.ok_at(12_000));
        assert!(!h.ok_at(13_000));
        h.called();
        assert!(h.ok());
        h.fail();
        assert!(!h.ok());
    }
}
