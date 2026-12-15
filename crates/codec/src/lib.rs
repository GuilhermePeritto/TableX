//! Hardware video encode/decode tuned for latency, not quality.
//!
//! Required settings on every backend: no B-frames / reordering, zero frame
//! delay, real-time rate control, infinite GOP with keyframes on demand.
//! Budget: encode ≤ 4 ms, decode ≤ 3 ms.

use tablex_capture::GpuFrame;
use tablex_proto::{StreamParams, VideoCodec};

pub mod annexb;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod win;

#[derive(Debug, thiserror::Error)]
pub enum CodecError {
    #[error("no hardware {0:?} encoder/decoder available")]
    NoHardware(VideoCodec),
    #[error("not implemented yet on this platform")]
    Unsupported,
    #[error("decoder needs a keyframe")]
    NeedKeyframe,
    #[error("{0}")]
    Os(String),
}

/// One encoded access unit (Annex-B).
pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub keyframe: bool,
    pub capture_us: u64,
}

pub trait Encoder: Send {
    /// Encodes synchronously and returns as soon as the bitstream is ready:
    /// every access unit that became ready, in order (usually exactly one;
    /// empty when rate control dropped the frame). Never drop one of these:
    /// later frames reference them.
    fn encode(
        &mut self,
        frame: GpuFrame,
        force_keyframe: bool,
    ) -> Result<Vec<EncodedFrame>, CodecError>;
    fn set_bitrate(&mut self, kbps: u32);
}

/// A decoded frame still on the GPU, ready for `tablex_render`.
pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub capture_us: u64,
    pub native: tablex_capture::NativeSurface,
}

unsafe impl Send for DecodedFrame {}

pub trait Decoder: Send {
    /// Returns the frame immediately (no output queue / reorder delay).
    fn decode(&mut self, data: &[u8], capture_us: u64) -> Result<Option<DecodedFrame>, CodecError>;
}

/// Codecs this machine can both encode and decode, preferred first.
pub fn supported_codecs() -> Vec<VideoCodec> {
    #[cfg(target_os = "windows")]
    return win::supported_codecs();
    #[cfg(not(target_os = "windows"))]
    vec![VideoCodec::Hevc, VideoCodec::H264]
}

/// One encoder this machine can open, as listed by [`encoder_candidates`].
#[derive(Clone)]
pub struct EncoderCandidate {
    /// Name for logs and the self-test ("NVIDIA H.264 Encoder MFT").
    pub name: String,
    pub hardware: bool,
    inner: CandidateInner,
}

impl std::fmt::Debug for EncoderCandidate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EncoderCandidate")
            .field("name", &self.name)
            .field("hardware", &self.hardware)
            .finish()
    }
}

#[derive(Clone)]
enum CandidateInner {
    #[cfg(target_os = "windows")]
    Mft(win::Activate),
    /// The platform has one encoder (VideoToolbox picks the hardware).
    #[cfg_attr(target_os = "windows", allow(dead_code))]
    Platform,
}

/// Every encoder for `params.codec`, best first: hardware of the GPU the
/// desktop runs on, then software. A session that loses one mid-way opens
/// the next ([`open_candidate`]). Open each candidate once: list again for
/// a second encoder of the same kind.
pub fn encoder_candidates(params: &StreamParams) -> Vec<EncoderCandidate> {
    #[cfg(target_os = "windows")]
    return win::encoder_candidates(params.codec);
    #[allow(unreachable_code)]
    {
        let _ = params;
        vec![EncoderCandidate {
            name: if cfg!(target_os = "macos") {
                "VideoToolbox".into()
            } else {
                "plataforma".into()
            },
            hardware: true,
            inner: CandidateInner::Platform,
        }]
    }
}

pub fn open_candidate(
    candidate: &EncoderCandidate,
    params: &StreamParams,
) -> Result<Box<dyn Encoder>, CodecError> {
    match &candidate.inner {
        #[cfg(target_os = "windows")]
        CandidateInner::Mft(activate) => {
            win::MediaFoundationEncoder::open_named(activate, &candidate.name, params)
                .map(|e| Box::new(e) as _)
        }
        CandidateInner::Platform => {
            #[cfg(target_os = "macos")]
            return macos::VideoToolboxEncoder::new(params).map(|e| Box::new(e) as _);
            #[allow(unreachable_code)]
            {
                let _ = params;
                Err(CodecError::Unsupported)
            }
        }
    }
}

/// The first candidate that opens.
pub fn encoder(params: &StreamParams) -> Result<Box<dyn Encoder>, CodecError> {
    let mut last_err = CodecError::NoHardware(params.codec);
    for candidate in encoder_candidates(params) {
        match open_candidate(&candidate, params) {
            Ok(encoder) => return Ok(encoder),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

pub fn decoder(params: &StreamParams) -> Result<Box<dyn Decoder>, CodecError> {
    #[cfg(target_os = "macos")]
    return macos::VideoToolboxDecoder::new(params).map(|d| Box::new(d) as _);
    #[cfg(target_os = "windows")]
    return win::MediaFoundationDecoder::new(params).map(|d| Box::new(d) as _);
    #[allow(unreachable_code)]
    {
        let _ = params;
        Err(CodecError::Unsupported)
    }
}
