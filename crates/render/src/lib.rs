//! Presents decoded frames with the lowest possible latency: no vsync wait,
//! tearing allowed, present as soon as decode completes. Budget ≤ 4 ms.
//!
//! A viewer is split in two: the [`ViewerWindow`] lives on the UI/main thread
//! (window lifetime), the [`Presenter`] is `Send` and runs on a present thread.
//! [`ViewControls`] is shared between both (zoom etc.).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use tablex_codec::DecodedFrame;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod win;

#[derive(Debug, thiserror::Error)]
pub enum RenderError {
    #[error("must be called on the main thread")]
    NotMainThread,
    #[error("not implemented yet on this platform")]
    Unsupported,
    #[error("{0}")]
    Os(String),
}

/// Shape of the remote cursor, given to the local cursor over the viewer
/// (the local pointer moves with zero latency; only its image comes from
/// the remote).
#[derive(Debug, Clone, PartialEq)]
pub struct Cursor {
    pub width: u32,
    pub height: u32,
    pub hot_x: u32,
    pub hot_y: u32,
    /// Pixels per point.
    pub scale: f32,
    /// Straight RGBA8.
    pub rgba: Vec<u8>,
}

pub trait Presenter: Send {
    /// Draws the frame and presents it immediately (no vsync).
    fn present(&mut self, frame: DecodedFrame) -> Result<(), RenderError>;
    /// Presents the last frame again (after a zoom/size change).
    fn redraw(&mut self) -> Result<(), RenderError>;
}

/// Logical rectangle (points), origin at the top-left of the primary screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Whether a monitor is really on (HDMI plugged in but the screen powered
/// off still shows up as a monitor).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Power {
    On,
    /// Explicitly reported off or standby.
    Off,
    /// Not asked, or the monitor did not answer (off at the wall, or it does
    /// not speak DDC/CI): the caller decides.
    Unknown,
}

impl Power {
    pub fn label(self) -> &'static str {
        match self {
            Power::On => "ligado",
            Power::Off => "desligado",
            Power::Unknown => "desconhecido",
        }
    }
}

/// One of this machine's monitors.
#[derive(Debug, Clone, PartialEq)]
pub struct Monitor {
    /// Stable id: `\\.\DISPLAY1` on Windows, the display number on macOS.
    pub id: String,
    /// [`Power::Unknown`] from [`monitors`] (reading it is slow on Windows);
    /// fill it with [`monitor_power`].
    pub power: Power,
    /// Area in points (same coordinates as [`ViewerWindow::frame`]).
    pub rect: Rect,
    /// Size in pixels.
    pub width: u32,
    pub height: u32,
    /// Pixels per point.
    pub scale: f32,
    pub refresh_hz: f32,
    pub primary: bool,
    /// Area in the OS's own window coordinates (pixels on Windows).
    pub native: [i32; 4],
}

/// This machine's monitors, left to right (then top to bottom).
/// macOS: main thread only (empty elsewhere).
pub fn monitors() -> Vec<Monitor> {
    #[cfg(target_os = "macos")]
    let mut list = macos::monitors();
    #[cfg(target_os = "windows")]
    let mut list = win::monitors();
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let mut list: Vec<Monitor> = Vec::new();
    list.sort_by(|a, b| {
        (a.rect.x, a.rect.y)
            .partial_cmp(&(b.rect.x, b.rect.y))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    list
}

/// Power state of the monitor `id` (DDC/CI on Windows: tens of ms, so call
/// it per request, never per frame). Always `On` on macOS.
pub fn monitor_power(id: &str) -> Power {
    #[cfg(target_os = "windows")]
    return win::monitor_power(id);
    #[allow(unreachable_code)]
    {
        let _ = id;
        Power::On
    }
}

/// Maps a DDC/CI power-mode reply (VCP 0xD6) to a [`Power`]: 1 = on,
/// 2..=5 = standby/suspend/off. A failed call or an unlisted value is
/// `Unknown`, never `Off`: monitors without DDC/CI must stay usable.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn power_from_vcp(ok: bool, value: u32) -> Power {
    match (ok, value) {
        (true, 1) => Power::On,
        (true, 2..=5) => Power::Off,
        _ => Power::Unknown,
    }
}

/// Identifies a set of monitors: sorted `id:WIDTHxHEIGHT` joined by `|`.
pub fn fingerprint(monitors: &[Monitor]) -> String {
    let mut parts: Vec<String> = monitors
        .iter()
        .map(|m| format!("{}:{}x{}", m.id, m.width, m.height))
        .collect();
    parts.sort();
    parts.join("|")
}

/// Puts this app's window titled `title` above every other window, on every
/// Space / desktop (also over full-screen apps). With `activate`, also
/// brings TableX to the front and gives that window the keyboard focus
/// (access requests). Returns false if no such window exists yet.
pub fn raise_window(title: &str, activate: bool) -> bool {
    #[cfg(target_os = "macos")]
    return macos::raise_window(title, activate);
    #[cfg(target_os = "windows")]
    return win::raise_window(title, activate);
    #[allow(unreachable_code)]
    {
        let _ = (title, activate);
        false
    }
}

/// Gets the key messages of viewer windows: scan code, extended flag, virtual
/// key, down. Returns whether it took the key.
pub type ViewerKeys = fn(u16, bool, u16, bool) -> bool;

static VIEWER_KEYS: std::sync::OnceLock<ViewerKeys> = std::sync::OnceLock::new();

/// Sets who gets the keys that reach a viewer window (Windows only; the first
/// call wins).
pub fn set_viewer_keys(handler: ViewerKeys) {
    let _ = VIEWER_KEYS.set(handler);
}

/// Native id of the window in front (Windows HWND; 0 elsewhere).
pub fn foreground_id() -> u64 {
    #[cfg(target_os = "windows")]
    return win::foreground_id();
    #[allow(unreachable_code)]
    0
}

/// Title of the window in front (Windows) / name of the app in front
/// (macOS), for diagnostics.
pub fn foreground_window_title() -> Option<String> {
    #[cfg(target_os = "macos")]
    return macos::frontmost_app();
    #[cfg(target_os = "windows")]
    return win::foreground_title();
    #[allow(unreachable_code)]
    None
}

/// Main-thread handle of a viewer window.
pub trait ViewerWindow {
    /// False once the user closed the window.
    fn is_open(&self) -> bool;
    /// Visible and the app is in front (overlays are shown only then).
    fn is_active(&self) -> bool;
    fn is_fullscreen(&self) -> bool;
    /// Borderless window covering its screen (same behaviour on every OS).
    fn set_fullscreen(&self, fullscreen: bool);
    /// Content area of the window.
    fn frame(&self) -> Option<Rect>;
    /// Mouse position, in the same coordinates as [`ViewerWindow::frame`].
    fn cursor(&self) -> Option<(f32, f32)>;
    /// Pointer image over the video (`None` = normal arrow).
    fn set_cursor(&self, cursor: Option<&Cursor>);
    /// Re-applies the pointer image while the mouse is over the window
    /// (macOS resets it when other windows change it). Call every UI frame.
    fn refresh_cursor(&self);
    /// Minimise/restore (the KVM hotkey hands the screen back to the local desktop).
    fn set_minimized(&self, minimized: bool);
    /// The viewer window itself has keyboard focus (keys go to the remote).
    fn has_focus(&self) -> bool;
    /// Moves the (windowed) window onto `monitor`, so that full screen
    /// then covers that monitor.
    fn place_on(&self, monitor: &Monitor);
    fn focus(&self);
    fn close(&self);
    /// Native window id (HWND on Windows; 0 where unused).
    fn native_id(&self) -> u64 {
        0
    }
}

/// Settings shared by the UI and the presenter.
pub struct ViewControls {
    zoom_bits: AtomicU32,
    dirty: AtomicBool,
}

impl Default for ViewControls {
    fn default() -> Self {
        Self {
            zoom_bits: AtomicU32::new(1.0f32.to_bits()),
            dirty: AtomicBool::new(false),
        }
    }
}

impl ViewControls {
    pub const MIN_ZOOM: f32 = 0.25;
    pub const MAX_ZOOM: f32 = 4.0;

    /// 1.0 = the whole remote screen fits the window.
    pub fn zoom(&self) -> f32 {
        f32::from_bits(self.zoom_bits.load(Ordering::Relaxed))
    }

    pub fn set_zoom(&self, zoom: f32) {
        let z = zoom.clamp(Self::MIN_ZOOM, Self::MAX_ZOOM);
        self.zoom_bits.store(z.to_bits(), Ordering::Relaxed);
        self.dirty.store(true, Ordering::Relaxed);
    }

    /// Asks the presenter to redraw (window resized, etc.).
    pub fn invalidate(&self) {
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::Relaxed)
    }
}

/// Where a frame of `frame` size lands in a `target` drawable at `zoom`:
/// the viewport (x, y, w, h) and the visible texture region (u0, v0, du, dv).
pub fn fit(frame: (f64, f64), target: (f64, f64), zoom: f64) -> ([f64; 4], [f32; 4]) {
    let (fw, fh) = frame;
    let (tw, th) = target;
    let s = (tw / fw).min(th / fh) * zoom;
    let (cw, ch) = (fw * s, fh * s);
    let (vw, vh) = (cw.min(tw), ch.min(th));
    let (du, dv) = (vw / cw, vh / ch);
    (
        [(tw - vw) / 2.0, (th - vh) / 2.0, vw, vh],
        [
            ((1.0 - du) / 2.0) as f32,
            ((1.0 - dv) / 2.0) as f32,
            du as f32,
            dv as f32,
        ],
    )
}

/// Inverse of [`fit`]: a point in the target (same units as `target`) →
/// normalised position (0..=1) in the frame, or `None` over the letterbox.
pub fn to_frame(
    frame: (f64, f64),
    target: (f64, f64),
    zoom: f64,
    point: (f64, f64),
) -> Option<(f32, f32)> {
    let ([vx, vy, vw, vh], [u0, v0, du, dv]) = fit(frame, target, zoom);
    let (px, py) = ((point.0 - vx) / vw, (point.1 - vy) / vh);
    if !(0.0..=1.0).contains(&px) || !(0.0..=1.0).contains(&py) {
        return None;
    }
    Some((u0 + px as f32 * du, v0 + py as f32 * dv))
}

/// Inverse of [`to_frame`]: normalised frame position → point in the
/// target (same units as `target`), or `None` when zoomed out of view.
pub fn from_frame(
    frame: (f64, f64),
    target: (f64, f64),
    zoom: f64,
    norm: (f32, f32),
) -> Option<(f64, f64)> {
    let ([vx, vy, vw, vh], [u0, v0, du, dv]) = fit(frame, target, zoom);
    let px = (norm.0 - u0) / du;
    let py = (norm.1 - v0) / dv;
    if !(0.0..=1.0).contains(&px) || !(0.0..=1.0).contains(&py) {
        return None;
    }
    Some((vx + px as f64 * vw, vy + py as f64 * vh))
}

pub struct Viewer {
    pub window: Box<dyn ViewerWindow>,
    pub presenter: Box<dyn Presenter>,
    pub controls: Arc<ViewControls>,
}

/// Opens a viewer window sized for a `width`×`height` remote display.
/// macOS: must be called on the main thread.
pub fn open_viewer(title: &str, width: u32, height: u32) -> Result<Viewer, RenderError> {
    let controls = Arc::new(ViewControls::default());
    #[cfg(target_os = "macos")]
    return macos::open(title, width, height, controls);
    #[cfg(target_os = "windows")]
    return win::open(title, width, height, controls);
    #[allow(unreachable_code)]
    {
        let _ = (title, width, height, controls);
        Err(RenderError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::fit;

    #[test]
    fn letterbox_and_zoom() {
        // 16:9 frame into a 4:3 target: bars top and bottom, full texture.
        let (vp, uv) = fit((1920.0, 1080.0), (1600.0, 1200.0), 1.0);
        assert_eq!(vp, [0.0, 150.0, 1600.0, 900.0]);
        assert_eq!(uv, [0.0, 0.0, 1.0, 1.0]);
        // 2x zoom fills the target and shows the centre half of the frame width.
        let (vp, uv) = fit((1920.0, 1080.0), (1600.0, 1200.0), 2.0);
        assert_eq!(vp, [0.0, 0.0, 1600.0, 1200.0]);
        assert_eq!(uv[2], 0.5);
        assert!((uv[0] - 0.25).abs() < 1e-6);
    }

    #[test]
    fn pointer_maps_back_to_the_frame() {
        use super::to_frame;
        let (f, t) = ((1920.0, 1080.0), (1600.0, 1200.0));
        // Letterbox bar → nothing; centre → centre; bottom-right of video.
        assert_eq!(to_frame(f, t, 1.0, (800.0, 100.0)), None);
        assert_eq!(to_frame(f, t, 1.0, (800.0, 600.0)), Some((0.5, 0.5)));
        assert_eq!(to_frame(f, t, 1.0, (1600.0, 1050.0)), Some((1.0, 1.0)));
        // 2x zoom: the window's left edge is a quarter into the frame.
        let (x, y) = to_frame(f, t, 2.0, (0.0, 600.0)).unwrap();
        assert!((x - 0.25).abs() < 1e-6 && (y - 0.5).abs() < 1e-6);
    }

    #[test]
    fn frame_maps_back_to_the_window() {
        use super::{from_frame, to_frame};
        let (f, t) = ((1920.0, 1080.0), (1600.0, 1200.0));
        for zoom in [1.0, 2.0] {
            for p in [(800.0, 600.0), (1000.0, 700.0), (500.0, 400.0)] {
                let Some(n) = to_frame(f, t, zoom, p) else {
                    continue;
                };
                let (x, y) = from_frame(f, t, zoom, n).unwrap();
                assert!((x - p.0).abs() < 1e-3 && (y - p.1).abs() < 1e-3);
            }
        }
        // Zoomed in: the frame's corner is off-screen.
        assert_eq!(from_frame(f, t, 2.0, (0.0, 0.0)), None);
    }
}

#[cfg(test)]
mod power_tests {
    use super::*;

    #[test]
    fn vcp_reply_maps_to_power() {
        assert_eq!(power_from_vcp(false, 4), Power::Unknown);
        assert_eq!(power_from_vcp(false, 0), Power::Unknown);
        assert_eq!(power_from_vcp(true, 1), Power::On);
        for v in 2..=5 {
            assert_eq!(power_from_vcp(true, v), Power::Off);
        }
        assert_eq!(power_from_vcp(true, 0), Power::Unknown);
        assert_eq!(power_from_vcp(true, 6), Power::Unknown);
    }
}
