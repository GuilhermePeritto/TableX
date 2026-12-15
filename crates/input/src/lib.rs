//! Input grabbing (on the controlling peer) and injection (on the controlled
//! peer). Keys travel as USB HID usages (see [`keymap`]), so the remote's own
//! keyboard layout produces the characters. Budget: hook → injection ≤ 2 ms.

pub mod keymap;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod win;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub use keymap::Hid;
use tablex_proto::{InputEvent, MouseButton};

#[derive(Debug, thiserror::Error)]
pub enum InputError {
    #[error("permissão de Acessibilidade não concedida")]
    PermissionDenied,
    #[error("not implemented on this platform")]
    Unsupported,
    #[error("{0}")]
    Os(String),
}

/// Modifier swaps applied on the controlled side so shortcuts feel native.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModifierRemap {
    /// Windows Ctrl ⇄ macOS Command (Ctrl+C copies on the Mac).
    pub swap_ctrl_cmd: bool,
    /// Windows Alt ⇄ macOS Option position swap.
    pub swap_alt_option: bool,
}

/// What the local machine's input devices did, in OS-neutral form.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LocalInput {
    Key {
        hid: Hid,
        down: bool,
    },
    /// Pointer position in logical points, global desktop coordinates with
    /// the origin at the top-left of the primary screen (the same space as
    /// `tablex_render::ViewerWindow::frame`).
    MouseMove {
        x: f32,
        y: f32,
    },
    /// Mouse motion (logical points) while the mouse is captured (see
    /// [`GrabSwitch::set_mouse`]): the local cursor stays put.
    MouseDelta {
        dx: f32,
        dy: f32,
    },
    Button {
        button: MouseButton,
        down: bool,
    },
    /// `dy > 0` scrolls up (content moves down), `dx > 0` scrolls right.
    /// `precise`: pixels (trackpad); otherwise wheel lines.
    Scroll {
        dx: f32,
        dy: f32,
        precise: bool,
    },
    /// The switch hotkey (Ctrl+Alt+Shift+F12) was pressed. Never forwarded.
    Hotkey,
}

/// Shared switches. Keys: while set, the grabber swallows every key locally
/// (including Win, Alt+Tab, Cmd+Tab, Cmd+Space) and hands it to the sink.
/// Mouse: while set, mouse motion, buttons and wheel are swallowed too and
/// motion arrives as [`LocalInput::MouseDelta`] (the remote cursor is on a
/// remote screen that is not shown here, e.g. the Mac's own screen).
#[derive(Clone, Default)]
pub struct GrabSwitch {
    keys: Arc<AtomicBool>,
    mouse: Arc<AtomicBool>,
    /// Input forwarding on, and the native ids of the windows that show the
    /// remote screen: while one of them is in front, keys go remote even
    /// if the UI has not caught up yet (checked at each key).
    enabled: Arc<AtomicBool>,
    targets: Arc<std::sync::RwLock<Vec<u64>>>,
}

impl GrabSwitch {
    pub fn set(&self, grabbing: bool) {
        self.keys.store(grabbing, Ordering::Relaxed);
    }
    pub fn get(&self) -> bool {
        self.keys.load(Ordering::Relaxed)
    }
    pub fn set_targets(&self, enabled: bool, targets: Vec<u64>) {
        self.enabled.store(enabled, Ordering::Relaxed);
        if let Ok(mut t) = self.targets.write() {
            if *t != targets {
                *t = targets;
            }
        }
    }
    /// Keys go remote: the UI says so, or the window in front (`foreground`,
    /// native id) shows the remote screen.
    pub fn wants_keys(&self, foreground: u64) -> bool {
        self.get()
            || (foreground != 0
                && self.enabled.load(Ordering::Relaxed)
                && self.targets.read().is_ok_and(|t| t.contains(&foreground)))
    }
    pub fn set_mouse(&self, captured: bool) {
        self.mouse.store(captured, Ordering::Relaxed);
    }
    pub fn mouse(&self) -> bool {
        self.mouse.load(Ordering::Relaxed)
    }
}

/// Moves the local cursor (logical points, global coordinates).
pub fn warp_cursor(x: f32, y: f32) {
    #[cfg(target_os = "macos")]
    macos::warp(x, y);
    #[cfg(target_os = "windows")]
    win::warp(x, y);
    let _ = (x, y);
}

pub type Sink = Box<dyn FnMut(LocalInput) + Send>;

/// Counters for diagnostics (logged by the app; never which keys).
pub mod stats {
    use std::sync::atomic::{AtomicU64, Ordering};

    /// Keys the hook swallowed and handed to the sink (sent to the remote).
    pub static KEYS_GRABBED: AtomicU64 = AtomicU64::new(0);
    /// Keys the hook let through to this machine (not grabbing).
    pub static KEYS_PASSED: AtomicU64 = AtomicU64::new(0);
    /// Keys with no HID mapping.
    pub static KEYS_UNMAPPED: AtomicU64 = AtomicU64::new(0);
    /// Injected keys whose OS event could not be created/mapped.
    pub static INJECT_FAILED: AtomicU64 = AtomicU64::new(0);

    /// Millis since the epoch of the last key event the hook/tap saw (0: never).
    pub static LAST_HOOK_CALL: AtomicU64 = AtomicU64::new(0);

    /// Called by the hook/tap on every keyboard event.
    pub fn hook_called() {
        let ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.as_millis() as u64);
        LAST_HOOK_CALL.store(ms.max(1), Ordering::Relaxed);
    }

    pub fn bump(c: &AtomicU64) {
        c.fetch_add(1, Ordering::Relaxed);
    }

    /// (grabbed, passed, unmapped, inject_failed)
    pub fn snapshot() -> (u64, u64, u64, u64) {
        (
            KEYS_GRABBED.load(Ordering::Relaxed),
            KEYS_PASSED.load(Ordering::Relaxed),
            KEYS_UNMAPPED.load(Ordering::Relaxed),
            INJECT_FAILED.load(Ordering::Relaxed),
        )
    }
}

/// The keyboard hook (Windows) or event tap (macOS) has seen at least one
/// key event since the process started. False before any key is pressed.
pub fn hook_alive() -> bool {
    stats::LAST_HOOK_CALL.load(Ordering::Relaxed) != 0
}

/// macOS: the app holding Secure Keyboard Entry (see
/// [`secure_input_enabled`]), if it can be found.
pub fn secure_input_app() -> Option<String> {
    #[cfg(target_os = "macos")]
    return macos::secure_input_app();
    #[allow(unreachable_code)]
    None
}

/// macOS: another app turned on Secure Keyboard Entry (password fields,
/// Terminal option…), which can block synthetic key events. Always false
/// elsewhere.
pub fn secure_input_enabled() -> bool {
    #[cfg(target_os = "macos")]
    return macos::secure_input();
    #[allow(unreachable_code)]
    false
}

/// Global hook on the controlling machine. Keyboard events are swallowed
/// only while the [`GrabSwitch`] is on; mouse events are observed, never
/// swallowed (the local cursor over the viewer *is* the remote cursor).
/// Events injected by this process (when it is also being controlled) are
/// ignored, so the two directions never loop.
pub trait InputGrabber: Send {
    fn start(&mut self, grab: GrabSwitch, sink: Sink) -> Result<(), InputError>;
    fn stop(&mut self);
}

/// Display rectangle in the injector's native coordinates (macOS: global
/// points; Windows: physical pixels of the virtual desktop).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

pub type DisplayResolver = Box<dyn Fn(u32) -> Option<DisplayRect> + Send>;

pub trait InputInjector: Send {
    fn inject(&mut self, event: InputEvent) -> Result<(), InputError>;
    fn set_remap(&mut self, remap: ModifierRemap);
}

/// Can this process inject/grab input? (macOS: Accessibility permission.)
pub fn has_permission() -> bool {
    #[cfg(target_os = "macos")]
    return macos::trusted(false);
    #[allow(unreachable_code)]
    true
}

/// Shows the OS prompt for the permission (macOS) and returns the state.
pub fn request_permission() -> bool {
    #[cfg(target_os = "macos")]
    return macos::trusted(true);
    #[allow(unreachable_code)]
    true
}

pub fn grabber() -> Result<Box<dyn InputGrabber>, InputError> {
    #[cfg(target_os = "macos")]
    return Ok(Box::new(macos::EventTapGrabber::default()));
    #[cfg(target_os = "windows")]
    return Ok(Box::new(win::HookGrabber::default()));
    #[allow(unreachable_code)]
    Err(InputError::Unsupported)
}

pub fn injector(displays: DisplayResolver) -> Result<Box<dyn InputInjector>, InputError> {
    #[cfg(target_os = "macos")]
    return Ok(Box::new(macos::CgEventInjector::new(displays)));
    #[cfg(target_os = "windows")]
    return Ok(Box::new(win::SendInputInjector::new(displays)));
    #[allow(unreachable_code)]
    {
        let _ = displays;
        Err(InputError::Unsupported)
    }
}

/// Keys and buttons currently held on the injected side, so they can all be
/// released when control moves away (no stuck Ctrl or mouse button).
#[derive(Default)]
pub struct Held {
    keys: Vec<Hid>,
    buttons: Vec<MouseButton>,
}

impl Held {
    pub fn key(&mut self, hid: Hid, down: bool) {
        self.keys.retain(|k| *k != hid);
        if down {
            self.keys.push(hid);
        }
    }
    pub fn button(&mut self, button: MouseButton, down: bool) {
        self.buttons.retain(|b| *b != button);
        if down {
            self.buttons.push(button);
        }
    }
    pub fn is_down(&self, button: MouseButton) -> bool {
        self.buttons.contains(&button)
    }
    pub fn key_down(&self, hid: Hid) -> bool {
        self.keys.contains(&hid)
    }
    /// Everything held, to be released (keys last-pressed first).
    pub fn take(&mut self) -> (Vec<Hid>, Vec<MouseButton>) {
        let mut keys = std::mem::take(&mut self.keys);
        keys.reverse();
        (keys, std::mem::take(&mut self.buttons))
    }
}

/// Detects the switch hotkey from the physical key stream.
#[derive(Default)]
pub struct HotkeyDetector {
    held: Held,
}

impl HotkeyDetector {
    /// Feeds a key; returns true when it completes the hotkey (that key
    /// event must then be swallowed and not forwarded).
    pub fn feed(&mut self, hid: Hid, down: bool) -> bool {
        use keymap::usage::*;
        let either = |a, b| self.held.key_down(Hid::key(a)) || self.held.key_down(Hid::key(b));
        let hit = down
            && hid == Hid::key(F12)
            && either(LEFT_CTRL, RIGHT_CTRL)
            && either(LEFT_ALT, RIGHT_ALT)
            && either(LEFT_SHIFT, RIGHT_SHIFT);
        if hid.is_modifier() {
            self.held.key(hid, down);
        }
        hit
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keymap::usage::*;

    #[test]
    fn keys_follow_the_window_in_front() {
        let g = GrabSwitch::default();
        assert!(!g.wants_keys(42));
        g.set_targets(true, vec![42, 7]);
        assert!(g.wants_keys(42));
        assert!(!g.wants_keys(9));
        assert!(!g.wants_keys(0));
        g.set_targets(false, vec![42]);
        assert!(!g.wants_keys(42));
        g.set(true);
        assert!(g.wants_keys(9));
    }

    #[test]
    fn hotkey() {
        let mut h = HotkeyDetector::default();
        assert!(!h.feed(Hid::key(F12), true));
        for m in [LEFT_CTRL, RIGHT_ALT, LEFT_SHIFT] {
            assert!(!h.feed(Hid::key(m), true));
        }
        assert!(h.feed(Hid::key(F12), true));
        h.feed(Hid::key(RIGHT_ALT), false);
        assert!(!h.feed(Hid::key(F12), true));
    }

    #[test]
    fn held_releases_everything() {
        let mut held = Held::default();
        held.key(Hid::key(LEFT_CTRL), true);
        held.key(Hid::key(0x06), true);
        held.key(Hid::key(0x06), true); // auto-repeat: still once
        held.button(MouseButton::Left, true);
        let (keys, buttons) = held.take();
        assert_eq!(keys, vec![Hid::key(0x06), Hid::key(LEFT_CTRL)]);
        assert_eq!(buttons, vec![MouseButton::Left]);
        assert_eq!(held.take().0.len(), 0);
    }
}
