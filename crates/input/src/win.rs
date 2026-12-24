//! Windows: low-level keyboard/mouse hooks (grabber) and SendInput (injector).
//! No permission is needed; Ctrl+Alt+Del and the secure desktop (UAC prompts,
//! lock screen) are out of reach of any user-mode app.

use std::sync::Mutex;

use ::windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, POINT, WPARAM};
use ::windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
use ::windows::Win32::System::LibraryLoader::GetModuleHandleW;
use ::windows::Win32::System::Threading::GetCurrentThreadId;
use ::windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use ::windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MAPVK_VK_TO_VSC, MOUSE_EVENT_FLAGS,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN,
    MOUSEEVENTF_XUP, MOUSEINPUT, MapVirtualKeyW, SendInput, VIRTUAL_KEY,
};
use ::windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetCursorPos, GetMessageW, GetSystemMetrics, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT,
    LLKHF_EXTENDED, LLKHF_INJECTED, LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, PostThreadMessageW,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SetCursorPos,
    SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_QUIT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_XBUTTONDOWN,
    WM_XBUTTONUP,
};

use super::*;
use crate::keymap::{self, WinKey};

const WHEEL_DELTA: f32 = 120.0;

// ------------------------------------------------------------------ grabber

struct HookState {
    grab: GrabSwitch,
    sink: Sink,
    router: KeyRouter,
    /// The press of AltGr's fake Left Ctrl was left to this machine.
    fake_ctrl_local: bool,
}

/// Hook procedures get no context pointer: the (single) grabber lives here.
static HOOK: Mutex<Option<HookState>> = Mutex::new(None);

#[derive(Default)]
pub struct HookGrabber {
    thread: Option<(u32, std::thread::JoinHandle<()>)>,
}

/// Physical pixels → logical points of the monitor under the point (the
/// space `ViewerWindow::frame` uses).
fn logical(pt: POINT) -> (f32, f32) {
    let s = scale_at(pt);
    (pt.x as f32 / s, pt.y as f32 / s)
}

fn scale_at(pt: POINT) -> f32 {
    unsafe {
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        dx.max(96) as f32 / 96.0
    }
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let next = || unsafe { CallNextHookEx(None, code, wparam, lparam) };
    if code != HC_ACTION as i32 {
        return next();
    }
    stats::hook_called();
    let kb = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
    if kb.flags.0 & LLKHF_INJECTED.0 != 0 {
        return next(); // ours (other direction) or another tool's
    }
    let Ok(mut guard) = HOOK.lock() else {
        return next();
    };
    let Some(st) = guard.as_mut() else {
        return next();
    };
    let foreground =
        unsafe { ::windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() }.0 as u64;
    let grabbing = st.grab.wants_keys(foreground);
    // AltGr sends a fake Left Ctrl (scancode 0x21D) before Right Alt: the
    // remote's own AltGr handling must not see an extra Ctrl.
    let down = wparam.0 as u32 == WM_KEYDOWN || wparam.0 as u32 == WM_SYSKEYDOWN;
    if kb.scanCode & 0x200 != 0 {
        // Its release stays on the side of its press, like any other key.
        let local = if down {
            st.fake_ctrl_local || !grabbing // repeats follow the press
        } else {
            std::mem::take(&mut st.fake_ctrl_local) || !grabbing
        };
        if down {
            st.fake_ctrl_local = local;
        }
        return if local { next() } else { LRESULT(1) };
    }
    let extended = kb.flags.0 & LLKHF_EXTENDED.0 != 0;
    let Some(hid) = keymap::from_windows(kb.scanCode as u16, extended, kb.vkCode as u16) else {
        stats::bump(&stats::KEYS_UNMAPPED);
        return if grabbing { LRESULT(1) } else { next() };
    };
    match st
        .router
        .route(hid, down, grabbing, std::time::Instant::now())
    {
        Route::Hotkey => {
            (st.sink)(LocalInput::Hotkey);
            LRESULT(1)
        }
        Route::GameHotkey => {
            (st.sink)(LocalInput::GameHotkey);
            LRESULT(1)
        }
        Route::Remote => {
            stats::bump(&stats::KEYS_GRABBED);
            (st.sink)(LocalInput::Key { hid, down });
            LRESULT(1) // swallowed: Win key, Alt+Tab, etc. go remote only
        }
        Route::Local => {
            stats::bump(&stats::KEYS_PASSED);
            drop(guard);
            next()
        }
        Route::Drop => LRESULT(1),
    }
}

/// See [`crate::viewer_key`].
pub fn viewer_key(scan: u16, extended: bool, vk: u16, down: bool) -> bool {
    static TOLD: std::sync::Once = std::sync::Once::new();
    let Ok(mut guard) = HOOK.lock() else {
        return false;
    };
    let Some(st) = guard.as_mut() else {
        return false;
    };
    let foreground =
        unsafe { ::windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() }.0 as u64;
    if !st.grab.wants_keys(foreground) {
        return false;
    }
    let Some(hid) = keymap::from_windows(scan, extended, vk) else {
        stats::bump(&stats::KEYS_UNMAPPED);
        return false;
    };
    match st.router.route(hid, down, true, std::time::Instant::now()) {
        Route::Hotkey => (st.sink)(LocalInput::Hotkey),
        Route::GameHotkey => (st.sink)(LocalInput::GameHotkey),
        Route::Remote => {
            TOLD.call_once(|| {
                tracing::warn!("the keyboard hook missed a key; taking keys from the window");
            });
            stats::bump(&stats::KEYS_GRABBED);
            (st.sink)(LocalInput::Key { hid, down });
        }
        Route::Local => return false,
        Route::Drop => {}
    }
    true
}

/// Windows does not call a process's keyboard hook while one of its own
/// windows is focused if the process is registered for raw keyboard input,
/// and winit registers it at startup (the mouse hook is not affected: mouse
/// works, no key arrives). TableX has no use for raw input.
fn stop_raw_keyboard() {
    use ::windows::Win32::UI::Input::{RAWINPUTDEVICE, RIDEV_REMOVE, RegisterRawInputDevices};
    let keyboard = RAWINPUTDEVICE {
        usUsagePage: 0x01, // generic desktop
        usUsage: 0x06,     // keyboard
        dwFlags: RIDEV_REMOVE,
        hwndTarget: Default::default(), // required to be null
    };
    let size = std::mem::size_of::<RAWINPUTDEVICE>() as u32;
    if let Err(e) = unsafe { RegisterRawInputDevices(&[keyboard], size) } {
        tracing::warn!("raw keyboard input still on: {e}");
    }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let next = || unsafe { CallNextHookEx(None, code, wparam, lparam) };
    if code != HC_ACTION as i32 {
        return next();
    }
    let m = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
    if m.flags & LLMHF_INJECTED != 0 {
        return next();
    }
    let mut swallow = false;
    if let Ok(mut guard) = HOOK.lock() {
        if let Some(st) = guard.as_mut() {
            let captured = st.grab.mouse();
            swallow = captured;
            let (x, y) = logical(m.pt);
            let msg = wparam.0 as u32;
            let hi = (m.mouseData >> 16) as u16;
            if msg == WM_MOUSEMOVE && captured {
                // The cursor stays where it is (the move is swallowed): the
                // motion is the distance from it, in logical points.
                let mut at = POINT::default();
                let _ = unsafe { GetCursorPos(&mut at) };
                // One scale for both ends: the point may fall on a monitor
                // with another one.
                let s = scale_at(at);
                (st.sink)(LocalInput::MouseDelta {
                    dx: (m.pt.x - at.x) as f32 / s,
                    dy: (m.pt.y - at.y) as f32 / s,
                });
            } else if msg != WM_MOUSEWHEEL && msg != WM_MOUSEHWHEEL && !captured {
                (st.sink)(LocalInput::MouseMove { x, y });
            }
            let button = match msg {
                WM_LBUTTONDOWN => Some((MouseButton::Left, true)),
                WM_LBUTTONUP => Some((MouseButton::Left, false)),
                WM_RBUTTONDOWN => Some((MouseButton::Right, true)),
                WM_RBUTTONUP => Some((MouseButton::Right, false)),
                WM_MBUTTONDOWN => Some((MouseButton::Middle, true)),
                WM_MBUTTONUP => Some((MouseButton::Middle, false)),
                WM_XBUTTONDOWN | WM_XBUTTONUP => Some((
                    if hi == 1 {
                        MouseButton::Back
                    } else {
                        MouseButton::Forward
                    },
                    msg == WM_XBUTTONDOWN,
                )),
                _ => None,
            };
            if let Some((button, down)) = button {
                (st.sink)(LocalInput::Button { button, down });
            }
            let delta = hi as i16 as f32 / WHEEL_DELTA;
            match msg {
                WM_MOUSEWHEEL => (st.sink)(LocalInput::Scroll {
                    dx: 0.0,
                    dy: delta,
                    precise: false,
                }),
                WM_MOUSEHWHEEL => (st.sink)(LocalInput::Scroll {
                    dx: delta,
                    dy: 0.0,
                    precise: false,
                }),
                _ => {}
            }
        }
    }
    if swallow { LRESULT(1) } else { next() }
}

/// Moves the cursor to a logical point (global, top-left origin).
pub fn warp(x: f32, y: f32) {
    use ::windows::Win32::Foundation::{LPARAM as LP, RECT};
    use ::windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
    unsafe extern "system" fn collect(
        m: HMONITOR,
        _: HDC,
        r: *mut RECT,
        list: LP,
    ) -> ::windows::core::BOOL {
        unsafe { (*(list.0 as *mut Vec<(HMONITOR, RECT)>)).push((m, *r)) };
        true.into()
    }
    let mut monitors: Vec<(HMONITOR, RECT)> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(collect),
            LP(&mut monitors as *mut _ as isize),
        );
    }
    // Logical point → pixels, with the scale of the monitor it falls on.
    let mut best = None;
    for (m, r) in &monitors {
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = unsafe { GetDpiForMonitor(*m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) };
        let s = dx.max(96) as f32 / 96.0;
        let (l, t, rr, b) = (
            r.left as f32 / s,
            r.top as f32 / s,
            r.right as f32 / s,
            r.bottom as f32 / s,
        );
        if x >= l && x < rr && y >= t && y < b {
            best = Some(s);
            break;
        }
    }
    let s = best.unwrap_or(1.0);
    let _ = unsafe { SetCursorPos((x * s).round() as i32, (y * s).round() as i32) };
}

impl InputGrabber for HookGrabber {
    fn start(&mut self, grab: GrabSwitch, sink: Sink) -> Result<(), InputError> {
        self.stop();
        stop_raw_keyboard();
        *HOOK.lock().unwrap() = Some(HookState {
            grab,
            sink,
            router: KeyRouter::default(),
            fake_ctrl_local: false,
        });
        let (tx, rx) = std::sync::mpsc::channel::<Result<u32, InputError>>();
        let thread = std::thread::Builder::new()
            .name("tablex-input-hook".into())
            .spawn(move || unsafe {
                let module = GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0));
                let hooks: Result<(HHOOK, HHOOK), _> = (|| {
                    let k = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), module, 0)?;
                    let m = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), module, 0)?;
                    Ok::<_, ::windows::core::Error>((k, m))
                })();
                let (k, m) = match hooks {
                    Ok(h) => h,
                    Err(e) => {
                        let _ = tx.send(Err(InputError::Os(e.to_string())));
                        return;
                    }
                };
                let _ = tx.send(Ok(GetCurrentThreadId()));
                // LL hooks run inside this thread's message loop.
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {}
                let _ = UnhookWindowsHookEx(k);
                let _ = UnhookWindowsHookEx(m);
            })
            .map_err(|e| InputError::Os(e.to_string()))?;
        let tid = rx
            .recv()
            .map_err(|_| InputError::Os("input thread died".into()))??;
        self.thread = Some((tid, thread));
        Ok(())
    }

    fn stop(&mut self) {
        if let Some((tid, t)) = self.thread.take() {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
            let _ = t.join();
        }
        if let Ok(mut h) = HOOK.lock() {
            *h = None;
        }
    }
}

impl Drop for HookGrabber {
    fn drop(&mut self) {
        self.stop();
    }
}

// ------------------------------------------------------------------ injector

pub struct SendInputInjector {
    displays: DisplayResolver,
    remap: ModifierRemap,
    held: Held,
    /// Sub-notch wheel remainders (trackpads send fractions).
    wheel_rest: (f32, f32),
}

impl SendInputInjector {
    pub fn new(displays: DisplayResolver) -> Self {
        Self {
            displays,
            remap: ModifierRemap::default(),
            held: Held::default(),
            wheel_rest: (0.0, 0.0),
        }
    }

    fn send(input: INPUT) {
        unsafe {
            SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        }
    }

    fn keyboard(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) {
        Self::send(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }

    fn mouse(dx: i32, dy: i32, data: i32, flags: MOUSE_EVENT_FLAGS) {
        Self::send(INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: data as u32,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }

    fn key(&mut self, hid: Hid, down: bool) {
        self.held.key(hid, down);
        let up = if down {
            KEYBD_EVENT_FLAGS(0)
        } else {
            KEYEVENTF_KEYUP
        };
        match keymap::to_windows(hid) {
            Some(WinKey::Scan(code)) => {
                let ext = if code & 0xFF00 == 0xE000 {
                    KEYEVENTF_EXTENDEDKEY
                } else {
                    KEYBD_EVENT_FLAGS(0)
                };
                Self::keyboard(0, code & 0xFF, KEYEVENTF_SCANCODE | ext | up);
            }
            Some(WinKey::Vk(vk)) => {
                let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
                // Media keys are extended keys; Pause is not.
                let ext = if vk == 0x13 {
                    KEYBD_EVENT_FLAGS(0)
                } else {
                    KEYEVENTF_EXTENDEDKEY
                };
                Self::keyboard(vk, scan, ext | up);
            }
            None => stats::bump(&stats::INJECT_FAILED),
        }
    }

    fn move_to(&mut self, display: u32, x: f32, y: f32) {
        let Some(r) = (self.displays)(display) else {
            return;
        };
        let px = r.x + x.clamp(0.0, 1.0) as f64 * (r.w - 1.0);
        let py = r.y + y.clamp(0.0, 1.0) as f64 * (r.h - 1.0);
        let (vx, vy, vw, vh) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN) as f64,
                GetSystemMetrics(SM_YVIRTUALSCREEN) as f64,
                GetSystemMetrics(SM_CXVIRTUALSCREEN).max(2) as f64,
                GetSystemMetrics(SM_CYVIRTUALSCREEN).max(2) as f64,
            )
        };
        // Absolute coordinates are 0..=65535 across the virtual desktop.
        let nx = ((px - vx) * 65535.0 / (vw - 1.0)).round() as i32;
        let ny = ((py - vy) * 65535.0 / (vh - 1.0)).round() as i32;
        Self::mouse(
            nx,
            ny,
            0,
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        );
    }

    fn button(&mut self, button: MouseButton, down: bool) {
        self.held.button(button, down);
        let (flags, data) = match (button, down) {
            (MouseButton::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
            (MouseButton::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
            (MouseButton::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
            (MouseButton::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
            (MouseButton::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
            (MouseButton::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
            (MouseButton::Back, d) => (
                if d {
                    MOUSEEVENTF_XDOWN
                } else {
                    MOUSEEVENTF_XUP
                },
                1,
            ),
            (MouseButton::Forward, d) => (
                if d {
                    MOUSEEVENTF_XDOWN
                } else {
                    MOUSEEVENTF_XUP
                },
                2,
            ),
        };
        Self::mouse(0, 0, data, flags);
    }

    fn scroll(&mut self, dx: f32, dy: f32, precise: bool) {
        // Pixels (trackpad) → wheel units: ~40 px per notch feels native.
        let per = if precise {
            WHEEL_DELTA / 40.0
        } else {
            WHEEL_DELTA
        };
        let x = self.wheel_rest.0 + dx * per;
        let y = self.wheel_rest.1 + dy * per;
        let (ix, iy) = (x.trunc(), y.trunc());
        self.wheel_rest = (x - ix, y - iy);
        if iy != 0.0 {
            Self::mouse(0, 0, iy as i32, MOUSEEVENTF_WHEEL);
        }
        if ix != 0.0 {
            Self::mouse(0, 0, ix as i32, MOUSEEVENTF_HWHEEL);
        }
    }
}

impl Drop for SendInputInjector {
    fn drop(&mut self) {
        let _ = self.inject(InputEvent::ReleaseAll);
    }
}

impl InputInjector for SendInputInjector {
    fn inject(&mut self, event: InputEvent) -> Result<(), InputError> {
        match event {
            InputEvent::Key { page, usage, down } => {
                let hid = keymap::remap(
                    Hid { page, usage },
                    self.remap.swap_ctrl_cmd,
                    self.remap.swap_alt_option,
                );
                self.key(hid, down);
            }
            InputEvent::MouseAbs { display_id, x, y } => self.move_to(display_id, x, y),
            InputEvent::MouseRel { dx, dy } => Self::mouse(dx, dy, 0, MOUSEEVENTF_MOVE),
            InputEvent::Button { button, down } => self.button(button, down),
            InputEvent::Scroll { dx, dy, precise } => self.scroll(dx, dy, precise),
            InputEvent::ReleaseAll => {
                let (keys, buttons) = self.held.take();
                for k in keys {
                    self.key(k, false);
                }
                for b in buttons {
                    self.button(b, false);
                }
                self.held = Held::default();
            }
        }
        Ok(())
    }

    fn set_remap(&mut self, remap: ModifierRemap) {
        self.remap = remap;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::windows::Win32::UI::Input::{
        GetRegisteredRawInputDevices, RAWINPUTDEVICE, RIDEV_REMOVE, RegisterRawInputDevices,
    };

    fn raw_keyboard_registered() -> bool {
        let size = std::mem::size_of::<RAWINPUTDEVICE>() as u32;
        let mut list = [RAWINPUTDEVICE::default(); 16];
        let mut count = list.len() as u32;
        let n = unsafe { GetRegisteredRawInputDevices(Some(list.as_mut_ptr()), &mut count, size) };
        list.iter()
            .take(n.min(16) as usize)
            .any(|d| d.usUsagePage == 1 && d.usUsage == 6 && d.dwFlags.0 & RIDEV_REMOVE.0 == 0)
    }

    /// What winit does at startup must be undone, or no key reaches the hook.
    #[test]
    fn raw_keyboard_input_is_turned_off() {
        let keyboard = RAWINPUTDEVICE {
            usUsagePage: 1,
            usUsage: 6,
            ..Default::default()
        };
        let size = std::mem::size_of::<RAWINPUTDEVICE>() as u32;
        unsafe { RegisterRawInputDevices(&[keyboard], size) }.unwrap();
        assert!(raw_keyboard_registered());
        stop_raw_keyboard();
        assert!(!raw_keyboard_registered());
    }
}
