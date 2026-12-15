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
}

/// What the system capture saw (format, dropped buffers and why), for the
/// self-test. Empty where there is nothing to report.
pub fn capture_notes() -> String {
    #[cfg(target_os = "macos")]
    return macos::notes();
    #[allow(unreachable_code)]
    String::new()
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
