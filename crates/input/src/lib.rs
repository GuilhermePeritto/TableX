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
    /// The game mode hotkey (Ctrl+Alt+Shift+F11) was pressed while keys go
    /// to the remote. Never forwarded.
    GameHotkey,
}

/// Shared switches. Keys: while set, the grabber swallows every key locally
/// (including Win, Alt+Tab, Cmd+Tab, Cmd+Space) and hands it to the sink.
/// Mouse: while set, mouse motion, buttons and wheel are swallowed too and
/// motion arrives as [`LocalInput::MouseDelta`] (game mode, or the remote
/// cursor is on a remote screen that is not shown here, e.g. the Mac's own).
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

/// A key message that reached a window showing the remote screen. The keyboard
/// hook swallows those keys, so one arriving there was missed by it: it goes
/// remote from here instead of being lost. `true` when it was taken. Windows
/// only (scan code, extended flag, virtual key).
pub fn viewer_key(scan: u16, extended: bool, vk: u16, down: bool) -> bool {
    #[cfg(target_os = "windows")]
    return win::viewer_key(scan, extended, vk, down);
    #[allow(unreachable_code)]
    {
        let _ = (scan, extended, vk, down);
        false
    }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hotkey {
    /// Ctrl+Alt+Shift+F12.
    Switch,
    /// Ctrl+Alt+Shift+F11.
    Game,
}

/// Detects the hotkeys from the physical key stream.
#[derive(Default)]
pub struct HotkeyDetector {
    held: Held,
}

impl HotkeyDetector {
    /// Feeds a key; returns the hotkey it completes (that key event must
    /// then be swallowed and not forwarded).
    pub fn feed(&mut self, hid: Hid, down: bool) -> Option<Hotkey> {
        use keymap::usage::*;
        let either = |a, b| self.held.key_down(Hid::key(a)) || self.held.key_down(Hid::key(b));
        let key = match hid {
            h if h == Hid::key(F12) => Some(Hotkey::Switch),
            h if h == Hid::key(F11) => Some(Hotkey::Game),
            _ => None,
        };
        let hit = down
            && either(LEFT_CTRL, RIGHT_CTRL)
            && either(LEFT_ALT, RIGHT_ALT)
            && either(LEFT_SHIFT, RIGHT_SHIFT);
        if hid.is_modifier() {
            self.held.key(hid, down);
        }
        key.filter(|_| hit)
    }
}

/// Where a physical key event goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// The switch hotkey: swallowed, never forwarded.
    Hotkey,
    /// The game mode hotkey: swallowed, never forwarded.
    GameHotkey,
    /// Swallowed here and sent to the other machine.
    Remote,
    /// Left to this machine.
    Local,
    /// Swallowed and not sent anywhere.
    Drop,
}

/// A key that repeats sends its next press within this time (the longest
/// repeat delay macOS and Windows offer is ~2 s). Later than that, its
/// release was missed (e.g. Win+L: the lock screen gets it) and the press is
/// a new one.
const REPEAT_WINDOW: std::time::Duration = std::time::Duration::from_millis(2500);

/// Decides where each key goes, keeping press and release on the same side:
/// when the hotkey switches screens, its Ctrl+Alt+Shift are still held, and
/// a release swallowed (or sent to the wrong machine) would leave them stuck.
#[derive(Default)]
pub struct KeyRouter {
    hotkey: HotkeyDetector,
    /// Last press or repeat of the game mode hotkey: holding it is one press.
    game: Option<std::time::Instant>,
    /// Keys whose press went to this machine / to the remote, and when they
    /// last pressed or repeated.
    local: Vec<(Hid, std::time::Instant)>,
    remote: Vec<(Hid, std::time::Instant)>,
}

impl KeyRouter {
    pub fn route(
        &mut self,
        hid: Hid,
        down: bool,
        grabbing: bool,
        now: std::time::Instant,
    ) -> Route {
        fn take(list: &mut Vec<(Hid, std::time::Instant)>, hid: Hid) -> Option<std::time::Instant> {
            let i = list.iter().position(|(h, _)| *h == hid)?;
            Some(list.swap_remove(i).1)
        }
        match self.hotkey.feed(hid, down) {
            Some(Hotkey::Switch) => return Route::Hotkey,
            Some(Hotkey::Game) if grabbing => {
                let held = self
                    .game
                    .replace(now)
                    .is_some_and(|t| now.saturating_duration_since(t) < REPEAT_WINDOW);
                return if held { Route::Drop } else { Route::GameHotkey };
            }
            _ => {}
        }
        if hid == Hid::key(keymap::usage::F11) && !down && self.game.take().is_some() {
            return Route::Drop; // its press was not sent either
        }
        let by_focus = if grabbing {
            Route::Remote
        } else {
            Route::Local
        };
        if hid == Hid::key(keymap::usage::CAPS_LOCK) {
            return by_focus; // a toggle, not a held key
        }
        let (local, remote) = (take(&mut self.local, hid), take(&mut self.remote, hid));
        if !down {
            return match (local, remote) {
                (Some(_), _) => Route::Local,
                (None, Some(_)) => Route::Remote,
                (None, None) => by_focus,
            };
        }
        let repeats = |since: Option<std::time::Instant>| {
            since.is_some_and(|t| now.saturating_duration_since(t) < REPEAT_WINDOW)
        };
        if repeats(local) {
            self.local.push((hid, now));
            return Route::Local;
        }
        if repeats(remote) && !grabbing {
            // Still held after its screen was left: nobody gets the repeats.
            self.remote.push((hid, now));
            return Route::Drop;
        }
        if grabbing {
            self.remote.push((hid, now));
        } else {
            self.local.push((hid, now));
        }
        by_focus
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keymap::usage::*;
    use std::time::{Duration, Instant};

    #[test]
    fn game_hotkey_fires_once_per_press_and_only_for_the_remote() {
        let t = Instant::now();
        let f11 = Hid::key(F11);
        let mut r = KeyRouter::default();
        for m in [LEFT_CTRL, LEFT_ALT, LEFT_SHIFT] {
            r.route(Hid::key(m), true, true, t);
        }
        assert_eq!(r.route(f11, true, true, t), Route::GameHotkey);
        let later = t + Duration::from_millis(500);
        assert_eq!(r.route(f11, true, true, later), Route::Drop, "repeat");
        assert_eq!(r.route(f11, false, true, later), Route::Drop);
        assert_eq!(r.route(f11, true, true, later), Route::GameHotkey);
        assert_eq!(r.route(f11, false, true, later), Route::Drop);
        // This computer in use: an ordinary key.
        assert_eq!(r.route(f11, true, false, later), Route::Local);
    }

    /// Ctrl+Alt+Shift+F12 on this desktop brings the remote screen back: the
    /// modifiers are released after the switch, and must be released *here*.
    #[test]
    fn hotkey_modifiers_do_not_stick_when_going_remote() {
        let (mut r, t) = (KeyRouter::default(), Instant::now());
        for m in [LEFT_CTRL, LEFT_ALT, LEFT_SHIFT] {
            assert_eq!(r.route(Hid::key(m), true, false, t), Route::Local);
        }
        assert_eq!(r.route(Hid::key(F12), true, false, t), Route::Hotkey);
        for m in [LEFT_CTRL, LEFT_ALT, LEFT_SHIFT] {
            assert_eq!(r.route(Hid::key(m), false, true, t), Route::Local);
        }
        // The next press belongs to the remote.
        assert_eq!(r.route(Hid::key(LEFT_CTRL), true, true, t), Route::Remote);
    }

    #[test]
    fn hotkey_modifiers_do_not_leak_when_coming_back() {
        let (mut r, t) = (KeyRouter::default(), Instant::now());
        let ctrl = Hid::key(LEFT_CTRL);
        assert_eq!(r.route(ctrl, true, true, t), Route::Remote);
        // Focus is local now; the key is still held and repeating.
        assert_eq!(r.route(ctrl, true, false, t), Route::Drop);
        assert_eq!(r.route(ctrl, false, false, t), Route::Remote);
        assert_eq!(r.route(ctrl, true, false, t), Route::Local);
    }

    #[test]
    fn a_missed_release_does_not_keep_the_key_on_the_wrong_side() {
        let (mut r, t) = (KeyRouter::default(), Instant::now());
        let l = Hid::key(0x0F);
        // Win+L: the lock screen gets the release of L.
        assert_eq!(r.route(l, true, false, t), Route::Local);
        let later = t + Duration::from_secs(10);
        assert_eq!(r.route(l, true, true, later), Route::Remote);
        assert_eq!(r.route(l, false, true, later), Route::Remote);
        // Same the other way round: never lost for this machine.
        assert_eq!(r.route(l, true, true, later), Route::Remote);
        let later = later + Duration::from_secs(10);
        assert_eq!(r.route(l, true, false, later), Route::Local);
    }

    #[test]
    fn repeats_follow_the_first_press() {
        let (mut r, t) = (KeyRouter::default(), Instant::now());
        let a = Hid::key(0x04);
        for i in 0..100 {
            let at = t + Duration::from_millis(500 + i * 30);
            assert_eq!(r.route(a, true, i > 50, at), Route::Local);
        }
    }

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
        assert_eq!(h.feed(Hid::key(F12), true), None);
        for m in [LEFT_CTRL, RIGHT_ALT, LEFT_SHIFT] {
            assert_eq!(h.feed(Hid::key(m), true), None);
        }
        assert_eq!(h.feed(Hid::key(F12), true), Some(Hotkey::Switch));
        assert_eq!(h.feed(Hid::key(F11), true), Some(Hotkey::Game));
        h.feed(Hid::key(RIGHT_ALT), false);
        assert_eq!(h.feed(Hid::key(F12), true), None);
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
