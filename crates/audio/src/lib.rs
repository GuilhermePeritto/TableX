//! Audio: system output of the controlled peer → speakers of the controller,
//! microphone of the controller → virtual input device of the controlled peer.
//! Opus 48 kHz, 5–10 ms frames.

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("not implemented yet on this platform")]
    Unsupported,
    #[error("virtual microphone device not installed ({0})")]
    NoVirtualMic(&'static str),
    #[error("{0}")]
    Os(String),
}

/// Interleaved f32 PCM at 48 kHz.
pub struct PcmChunk {
    pub channels: u16,
    pub samples: Vec<f32>,
    pub capture_us: u64,
}

pub trait SystemAudioCapture: Send {
    fn start(&mut self, on_chunk: Box<dyn FnMut(PcmChunk) + Send>) -> Result<(), AudioError>;
    fn stop(&mut self);
}

pub trait AudioSink: Send {
    fn play(&mut self, chunk: PcmChunk) -> Result<(), AudioError>;
}

/// Name of the virtual device the remote microphone is written to.
pub const fn virtual_mic_device() -> &'static str {
    if cfg!(target_os = "macos") {
        "BlackHole 2ch"
    } else {
        "CABLE Input (VB-Audio Virtual Cable)"
    }
}
