//! Screen capture. One trait, one implementation per OS.
//!
//! Latency budget: ≤ 2 ms from the compositor producing a frame to the frame
//! being handed to the encoder, GPU surface to GPU surface, no CPU copy.

use tablex_proto::{DisplayInfo, StreamParams};

pub mod cursor;
#[cfg(target_os = "macos")]
mod macos;
pub mod virtual_display;
#[cfg(target_os = "windows")]
mod win;
#[cfg(target_os = "windows")]
pub use win::{D3d, VideoConverter, d3d, gpu_name};

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("screen recording permission not granted")]
    PermissionDenied,
    #[error("display {0} not found")]
    NoSuchDisplay(u32),
    #[error("not implemented yet on this platform")]
    Unsupported,
    #[error("{0}")]
    Os(String),
}

/// Opaque handle to a GPU frame (IOSurface on macOS, ID3D11Texture2D on Windows).
/// Kept as a raw pointer so it can move to the encoder without copying.
#[derive(Clone)]
pub struct GpuFrame {
    pub display_id: u32,
    pub width: u32,
    pub height: u32,
    /// Capture time, microseconds, local monotonic clock (see `tablex_session::clock`).
    pub capture_us: u64,
    pub native: NativeSurface,
}

/// Cloning shares the surface (no pixel copy).
#[derive(Clone)]
pub enum NativeSurface {
    /// IOSurface-backed NV12 pixel buffer.
    #[cfg(target_os = "macos")]
    PixelBuffer(objc2_core_foundation::CFRetained<objc2_core_video::CVPixelBuffer>),
    /// NV12 D3D11 texture (or one slice of a texture array) on the shared
    /// device from [`d3d`]. `keepalive` holds whatever owns the texture (e.g. the
    /// decoder's output sample) until the frame is dropped.
    #[cfg(target_os = "windows")]
    D3D11 {
        texture: ::windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
        subresource: u32,
        keepalive: Option<::windows::core::IUnknown>,
    },
    /// CPU NV12 buffer (fallback/tests).
    Nv12(Vec<u8>),
}

// GPU handles are retained/AddRef'd and safe to hand to the encoder thread.
unsafe impl Send for GpuFrame {}

/// Whether a started capture is still delivering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    Running,
    /// The system ended it (screen slept, display changed): start it again.
    Interrupted,
    /// The person ended it from the system's own controls: do not restart.
    StoppedByUser,
}

pub trait ScreenCapturer: Send {
    fn displays(&self) -> Result<Vec<DisplayInfo>, CaptureError>;
    /// Starts capturing `params.display_id`, scaled on the GPU to
    /// `params.width`×`params.height` at up to `params.fps`. Only frames whose
    /// content changed are delivered. `on_frame` runs on a high-priority
    /// capture thread and must not block.
    fn start(
        &mut self,
        params: &StreamParams,
        on_frame: Box<dyn FnMut(GpuFrame) + Send>,
    ) -> Result<(), CaptureError>;
    fn stop(&mut self);
    /// Polled about twice a second while capturing.
    fn health(&self) -> Health {
        Health::Running
    }
}

/// The capturer for the current OS.
/// Where display `id` sits on the desktop, in input-injection coordinates:
/// macOS global points, Windows physical pixels of the virtual desktop.
/// `[x, y, width, height]`.
pub fn display_rect(id: u32) -> Option<[f64; 4]> {
    #[cfg(target_os = "macos")]
    return macos::display_rect(id);
    #[cfg(target_os = "windows")]
    return win::display_rect(id);
    #[allow(unreachable_code)]
    {
        let _ = id;
        None
    }
}

pub fn platform() -> Result<Box<dyn ScreenCapturer>, CaptureError> {
    #[cfg(target_os = "macos")]
    return macos::ScreenCaptureKit::new().map(|c| Box::new(c) as _);
    #[cfg(target_os = "windows")]
    return win::DesktopDuplication::new().map(|c| Box::new(c) as _);
    #[allow(unreachable_code)]
    Err(CaptureError::Unsupported)
}

/// A synthetic desktop-like source for benchmarks and tests (no permission
/// needed). `None` where not implemented yet.
pub fn test_pattern() -> Option<Box<dyn ScreenCapturer>> {
    #[cfg(target_os = "macos")]
    return Some(Box::new(macos::TestPattern::new()));
    #[cfg(target_os = "windows")]
    return Some(Box::new(win::TestPattern::new()));
    #[allow(unreachable_code)]
    None
}
