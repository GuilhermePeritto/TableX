//! macOS: CGEventTap grabber and CGEventPost injector. Both need the
//! Accessibility permission (System Settings → Privacy & Security).

use std::ffi::c_void;
use std::ptr;
use std::sync::mpsc;
use std::time::Instant;

use objc2::encode::{Encoding, RefEncode};
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_foundation::NSPoint;

use super::*;
use crate::keymap::{self, MacKey};

// ------------------------------------------------------------------ FFI

type CFTypeRef = *const c_void;
type CGEventRef = *mut c_void;
type CGEventTapProxy = *mut c_void;
type CFMachPortRef = *mut c_void;
type CFRunLoopRef = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGPoint {
    x: f64,
    y: f64,
}

type TapCallback = extern "C" fn(CGEventTapProxy, u32, CGEventRef, *mut c_void) -> CGEventRef;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        mask: u64,
        callback: TapCallback,
        refcon: *mut c_void,
    ) -> CFMachPortRef;
    fn CGEventTapEnable(tap: CFMachPortRef, enable: bool);
    fn CGEventSetType(event: CGEventRef, kind: u32);
    fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
    fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
    fn CGEventGetDoubleValueField(event: CGEventRef, field: u32) -> f64;
    fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
    fn CGWarpMouseCursorPosition(point: CGPoint) -> i32;
    fn CGAssociateMouseAndMouseCursorPosition(connected: u8) -> i32;
    fn CGEventGetFlags(event: CGEventRef) -> u64;
    fn CGEventSetFlags(event: CGEventRef, flags: u64);
    fn CGEventCreate(source: *mut c_void) -> CGEventRef;
    fn CGEventSourceCreate(state: i32) -> *mut c_void;
    fn CGEventCreateKeyboardEvent(source: *mut c_void, key: u16, down: bool) -> CGEventRef;
    fn CGEventCreateMouseEvent(
        source: *mut c_void,
        kind: u32,
        point: CGPoint,
        button: u32,
    ) -> CGEventRef;
    fn CGEventCreateScrollWheelEvent2(
        source: *mut c_void,
        units: u32,
        count: u32,
        w1: i32,
        w2: i32,
        w3: i32,
    ) -> CGEventRef;
    fn CGEventPost(tap: u32, event: CGEventRef);
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: CFTypeRef);
    fn CFMachPortCreateRunLoopSource(
        alloc: *const c_void,
        port: CFMachPortRef,
        order: isize,
    ) -> *mut c_void;
    fn CFRunLoopGetCurrent() -> CFRunLoopRef;
    fn CFRunLoopAddSource(rl: CFRunLoopRef, source: *mut c_void, mode: CFTypeRef);
    fn CFRunLoopRun();
    fn CFRunLoopStop(rl: CFRunLoopRef);
    fn CFDictionaryCreate(
        alloc: *const c_void,
        keys: *const CFTypeRef,
        values: *const CFTypeRef,
        count: isize,
        key_cb: *const c_void,
        value_cb: *const c_void,
    ) -> CFTypeRef;
    static kCFRunLoopCommonModes: CFTypeRef;
    static kCFBooleanTrue: CFTypeRef;
    static kCFBooleanFalse: CFTypeRef;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
}

// NSEvent (media keys, double-click interval).
#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrustedWithOptions(options: CFTypeRef) -> bool;
    static kAXTrustedCheckOptionPrompt: CFTypeRef;
}

// Event types.
const LEFT_DOWN: u32 = 1;
const LEFT_UP: u32 = 2;
const RIGHT_DOWN: u32 = 3;
const RIGHT_UP: u32 = 4;
const MOUSE_MOVED: u32 = 5;
const LEFT_DRAGGED: u32 = 6;
const RIGHT_DRAGGED: u32 = 7;
const KEY_DOWN: u32 = 10;
const KEY_UP: u32 = 11;
const FLAGS_CHANGED: u32 = 12;
const SYSTEM_DEFINED: u32 = 14;
const SCROLL: u32 = 22;
const OTHER_DOWN: u32 = 25;
const OTHER_UP: u32 = 26;
const OTHER_DRAGGED: u32 = 27;
const TAP_DISABLED_TIMEOUT: u32 = 0xFFFF_FFFE;
const TAP_DISABLED_USER: u32 = 0xFFFF_FFFF;

// Event fields.
const F_CLICK_STATE: u32 = 1;
const F_BUTTON_NUMBER: u32 = 3;
const F_KEYCODE: u32 = 9;
const F_MOUSE_DELTA_X: u32 = 4;
const F_MOUSE_DELTA_Y: u32 = 5;
const F_SCROLL_LINES_Y: u32 = 11;
const F_SCROLL_LINES_X: u32 = 12;
const F_USER_DATA: u32 = 42;
const F_SCROLL_CONTINUOUS: u32 = 88;
const F_SCROLL_FIXED_Y: u32 = 93;
const F_SCROLL_FIXED_X: u32 = 94;
const F_SCROLL_POINTS_Y: u32 = 96;
const F_SCROLL_POINTS_X: u32 = 97;

// Flags.
const FLAG_CAPS: u64 = 0x1_0000;
const FLAG_SHIFT: u64 = 0x2_0000;
const FLAG_CTRL: u64 = 0x4_0000;
const FLAG_ALT: u64 = 0x8_0000;
const FLAG_CMD: u64 = 0x10_0000;

/// Marks events we post, so our own tap (both directions at once) skips them.
const MAGIC: i64 = 0x7AB1_E0C5;

/// (macOS keycode, device-dependent flag bit, device-independent flag).
const MODIFIERS: [(u16, u64, u64); 8] = [
    (0x3B, 0x0001, FLAG_CTRL),  // left control
    (0x38, 0x0002, FLAG_SHIFT), // left shift
    (0x3C, 0x0004, FLAG_SHIFT), // right shift
    (0x37, 0x0008, FLAG_CMD),   // left command
    (0x36, 0x0010, FLAG_CMD),   // right command
    (0x3A, 0x0020, FLAG_ALT),   // left option
    (0x3D, 0x0040, FLAG_ALT),   // right option
    (0x3E, 0x2000, FLAG_CTRL),  // right control
];

/// Opaque `CGEvent` with the encoding AppKit's methods declare.
#[repr(C)]
struct OpaqueCGEvent([u8; 0]);
unsafe impl RefEncode for OpaqueCGEvent {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("__CGEvent", &[]));
}

pub fn trusted(prompt: bool) -> bool {
    unsafe {
        let keys = [kAXTrustedCheckOptionPrompt];
        let values = [if prompt {
            kCFBooleanTrue
        } else {
            kCFBooleanFalse
        }];
        let dict = CFDictionaryCreate(
            ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            1,
            &raw const kCFTypeDictionaryKeyCallBacks,
            &raw const kCFTypeDictionaryValueCallBacks,
        );
        let ok = AXIsProcessTrustedWithOptions(dict);
        CFRelease(dict);
        ok
    }
}

// ------------------------------------------------------------------ grabber

struct TapState {
    grab: GrabSwitch,
    sink: Sink,
    router: KeyRouter,
    port: CFMachPortRef,
    /// Mouse capture currently applied (cursor detached from the mouse).
    mouse_captured: bool,
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn IsSecureEventInputEnabled() -> u8;
}

pub fn secure_input() -> bool {
    unsafe { IsSecureEventInputEnabled() != 0 }
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGSessionCopyCurrentDictionary() -> *mut AnyObject;
}

/// Name of the app holding Secure Keyboard Entry, if known.
pub fn secure_input_app() -> Option<String> {
    use objc2_foundation::NSString;
    unsafe {
        let dict = CGSessionCopyCurrentDictionary();
        if dict.is_null() {
            return None;
        }
        let key = NSString::from_str("kCGSSessionSecureInputPID");
        let pid: *mut AnyObject = msg_send![dict, objectForKey: &*key];
        let name = if pid.is_null() {
            None
        } else {
            let pid: i32 = msg_send![pid, intValue];
            let app: *mut AnyObject = msg_send![
                class!(NSRunningApplication),
                runningApplicationWithProcessIdentifier: pid
            ];
            if app.is_null() {
                None
            } else {
                let n: *mut NSString = msg_send![app, localizedName];
                n.as_ref().map(|n| n.to_string())
            }
        };
        let _: () = msg_send![dict, release];
        name
    }
}

/// Moves the cursor (global points, top-left origin, like CGEvent locations).
pub fn warp(x: f32, y: f32) {
    unsafe {
        CGWarpMouseCursorPosition(CGPoint {
            x: x as f64,
            y: y as f64,
        });
        // Without this the cursor freezes for ~0.25 s after a warp.
        CGAssociateMouseAndMouseCursorPosition(1);
    }
}

#[derive(Default)]
pub struct EventTapGrabber {
    /// The tap thread's run loop (stopped from any thread).
    run_loop: Option<usize>,
    thread: Option<std::thread::JoinHandle<()>>,
}

fn mask(types: &[u32]) -> u64 {
    types.iter().fold(0, |m, t| m | (1u64 << t))
}

/// NX_SYSDEFINED media key: (NX key type, down).
fn media_key(event: CGEventRef) -> Option<(u16, bool)> {
    unsafe {
        let ns: *mut AnyObject =
            msg_send![class!(NSEvent), eventWithCGEvent: event as *mut OpaqueCGEvent];
        if ns.is_null() {
            return None;
        }
        let subtype: i16 = msg_send![ns, subtype];
        if subtype != 8 {
            return None;
        }
        let data1: isize = msg_send![ns, data1];
        let key = ((data1 as u64 & 0xFFFF_0000) >> 16) as u16;
        let state = (data1 as u64 & 0xFF00) >> 8;
        Some((key, state == 0x0A))
    }
}

extern "C" fn tap_callback(
    _proxy: CGEventTapProxy,
    kind: u32,
    event: CGEventRef,
    refcon: *mut c_void,
) -> CGEventRef {
    let st = unsafe { &mut *(refcon as *mut TapState) };
    if kind == TAP_DISABLED_TIMEOUT || kind == TAP_DISABLED_USER {
        unsafe { CGEventTapEnable(st.port, true) };
        return event;
    }
    if unsafe { CGEventGetIntegerValueField(event, F_USER_DATA) } == MAGIC {
        return event; // injected by us for the other direction
    }
    if matches!(kind, KEY_DOWN | KEY_UP | FLAGS_CHANGED) {
        stats::hook_called();
    }
    let grabbing = st.grab.get();
    let captured = st.grab.mouse();
    if captured != st.mouse_captured {
        st.mouse_captured = captured;
        // Detached: the hardware moves no cursor, only deltas arrive.
        unsafe { CGAssociateMouseAndMouseCursorPosition(u8::from(!captured)) };
    }
    let key = |hid: Option<Hid>, down: bool, st: &mut TapState| -> CGEventRef {
        let Some(hid) = hid else {
            stats::bump(&stats::KEYS_UNMAPPED);
            return if grabbing { ptr::null_mut() } else { event };
        };
        match st.router.route(hid, down, grabbing, Instant::now()) {
            Route::Hotkey => {
                (st.sink)(LocalInput::Hotkey);
                ptr::null_mut()
            }
            Route::GameHotkey => {
                (st.sink)(LocalInput::GameHotkey);
                ptr::null_mut()
            }
            Route::Remote => {
                stats::bump(&stats::KEYS_GRABBED);
                (st.sink)(LocalInput::Key { hid, down });
                ptr::null_mut() // swallowed: the local machine never sees it
            }
            Route::Local => {
                stats::bump(&stats::KEYS_PASSED);
                event
            }
            Route::Drop => ptr::null_mut(),
        }
    };
    unsafe {
        match kind {
            KEY_DOWN | KEY_UP => {
                let code = CGEventGetIntegerValueField(event, F_KEYCODE) as u16;
                key(keymap::from_mac(code), kind == KEY_DOWN, st)
            }
            FLAGS_CHANGED => {
                let code = CGEventGetIntegerValueField(event, F_KEYCODE) as u16;
                let flags = CGEventGetFlags(event);
                let down = match code {
                    0x39 => flags & FLAG_CAPS != 0,
                    _ => match MODIFIERS.iter().find(|m| m.0 == code) {
                        Some(m) => flags & m.1 != 0,
                        None => return event, // Fn and friends stay local
                    },
                };
                if code == 0x39 && grabbing {
                    // Caps Lock toggles: send a full press.
                    let hid = keymap::from_mac(code);
                    key(hid, true, st);
                    return key(hid, false, st);
                }
                key(keymap::from_mac(code), down, st)
            }
            SYSTEM_DEFINED => match media_key(event) {
                Some((nx, down)) => match keymap::from_mac_media(nx) {
                    Some(hid) => key(Some(hid), down, st),
                    None => event,
                },
                None => event,
            },
            MOUSE_MOVED | LEFT_DRAGGED | RIGHT_DRAGGED | OTHER_DRAGGED if captured => {
                (st.sink)(LocalInput::MouseDelta {
                    dx: CGEventGetDoubleValueField(event, F_MOUSE_DELTA_X) as f32,
                    dy: CGEventGetDoubleValueField(event, F_MOUSE_DELTA_Y) as f32,
                });
                ptr::null_mut()
            }
            MOUSE_MOVED | LEFT_DRAGGED | RIGHT_DRAGGED | OTHER_DRAGGED => {
                let p = CGEventGetLocation(event);
                (st.sink)(LocalInput::MouseMove {
                    x: p.x as f32,
                    y: p.y as f32,
                });
                event
            }
            LEFT_DOWN | LEFT_UP | RIGHT_DOWN | RIGHT_UP | OTHER_DOWN | OTHER_UP => {
                if !captured {
                    let p = CGEventGetLocation(event);
                    (st.sink)(LocalInput::MouseMove {
                        x: p.x as f32,
                        y: p.y as f32,
                    });
                }
                let button = match kind {
                    LEFT_DOWN | LEFT_UP => MouseButton::Left,
                    RIGHT_DOWN | RIGHT_UP => MouseButton::Right,
                    _ => match CGEventGetIntegerValueField(event, F_BUTTON_NUMBER) {
                        3 => MouseButton::Back,
                        4 => MouseButton::Forward,
                        _ => MouseButton::Middle,
                    },
                };
                let down = matches!(kind, LEFT_DOWN | RIGHT_DOWN | OTHER_DOWN);
                (st.sink)(LocalInput::Button { button, down });
                if captured { ptr::null_mut() } else { event }
            }
            SCROLL => {
                let precise = CGEventGetIntegerValueField(event, F_SCROLL_CONTINUOUS) != 0;
                let (dy, dx) = if precise {
                    (
                        CGEventGetDoubleValueField(event, F_SCROLL_POINTS_Y),
                        CGEventGetDoubleValueField(event, F_SCROLL_POINTS_X),
                    )
                } else {
                    let fy = CGEventGetDoubleValueField(event, F_SCROLL_FIXED_Y);
                    let fx = CGEventGetDoubleValueField(event, F_SCROLL_FIXED_X);
                    if fy != 0.0 || fx != 0.0 {
                        (fy, fx)
                    } else {
                        (
                            CGEventGetIntegerValueField(event, F_SCROLL_LINES_Y) as f64,
                            CGEventGetIntegerValueField(event, F_SCROLL_LINES_X) as f64,
                        )
                    }
                };
                // macOS: positive axis 2 = left; on the wire dx > 0 = right.
                (st.sink)(LocalInput::Scroll {
                    dx: -dx as f32,
                    dy: dy as f32,
                    precise,
                });
                if captured { ptr::null_mut() } else { event }
            }
            _ => event,
        }
    }
}

impl InputGrabber for EventTapGrabber {
    fn start(&mut self, grab: GrabSwitch, sink: Sink) -> Result<(), InputError> {
        self.stop();
        if !trusted(false) {
            return Err(InputError::PermissionDenied);
        }
        let (tx, rx) = mpsc::channel::<Result<usize, InputError>>();
        let thread = std::thread::Builder::new()
            .name("tablex-input-tap".into())
            .spawn(move || unsafe {
                let state = Box::into_raw(Box::new(TapState {
                    grab,
                    sink,
                    router: KeyRouter::default(),
                    port: ptr::null_mut(),
                    mouse_captured: false,
                }));
                let events = mask(&[
                    KEY_DOWN,
                    KEY_UP,
                    FLAGS_CHANGED,
                    SYSTEM_DEFINED,
                    MOUSE_MOVED,
                    LEFT_DRAGGED,
                    RIGHT_DRAGGED,
                    OTHER_DRAGGED,
                    LEFT_DOWN,
                    LEFT_UP,
                    RIGHT_DOWN,
                    RIGHT_UP,
                    OTHER_DOWN,
                    OTHER_UP,
                    SCROLL,
                ]);
                // HID level: ahead of the Dock and WindowServer shortcuts,
                // so Cmd+Tab, Cmd+Space, Mission Control go to the remote.
                let port = CGEventTapCreate(0, 0, 0, events, tap_callback, state as *mut c_void);
                if port.is_null() {
                    drop(Box::from_raw(state));
                    let _ = tx.send(Err(InputError::PermissionDenied));
                    return;
                }
                (*state).port = port;
                let source = CFMachPortCreateRunLoopSource(ptr::null(), port, 0);
                let rl = CFRunLoopGetCurrent();
                CFRunLoopAddSource(rl, source, kCFRunLoopCommonModes);
                CGEventTapEnable(port, true);
                let _ = tx.send(Ok(rl as usize));
                CFRunLoopRun();
                CGEventTapEnable(port, false);
                CFRelease(source);
                CFRelease(port);
                drop(Box::from_raw(state));
            })
            .map_err(|e| InputError::Os(e.to_string()))?;
        let rl = rx
            .recv()
            .map_err(|_| InputError::Os("input thread died".into()))??;
        self.run_loop = Some(rl);
        self.thread = Some(thread);
        Ok(())
    }

    fn stop(&mut self) {
        if let Some(rl) = self.run_loop.take() {
            unsafe { CFRunLoopStop(rl as CFRunLoopRef) };
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        // Never leave the cursor detached from the mouse.
        unsafe { CGAssociateMouseAndMouseCursorPosition(1) };
    }
}

impl Drop for EventTapGrabber {
    fn drop(&mut self) {
        self.stop();
    }
}

// ------------------------------------------------------------------ injector

/// Media keys are NX_SYSDEFINED events, built through NSEvent. The returned
/// event is autoreleased (owned by its NSEvent).
fn media_event(nx: u16, down: bool) -> CGEventRef {
    let state: isize = if down { 0x0A } else { 0x0B };
    let data1 = ((nx as isize) << 16) | (state << 8);
    unsafe {
        let ev: *mut AnyObject = msg_send![
            class!(NSEvent),
            otherEventWithType: SYSTEM_DEFINED as usize,
            location: NSPoint::new(0.0, 0.0),
            modifierFlags: (state << 8) as usize,
            timestamp: 0.0f64,
            windowNumber: 0isize,
            context: ptr::null_mut::<AnyObject>(),
            subtype: 8i16,
            data1: data1,
            data2: -1isize
        ];
        if ev.is_null() {
            return ptr::null_mut();
        }
        let cg: *mut OpaqueCGEvent = msg_send![ev, CGEvent];
        cg as CGEventRef
    }
}

pub struct CgEventInjector {
    source: usize,
    displays: DisplayResolver,
    remap: ModifierRemap,
    held: Held,
    /// Device-dependent modifier bits currently down + Caps Lock state.
    modifiers: u64,
    caps: bool,
    pos: CGPoint,
    /// Display the pointer was last put on: relative motion stays inside it.
    bounds: Option<DisplayRect>,
    /// (button, time, position, count) of the last click, for double-clicks.
    last_click: Option<(MouseButton, Instant, CGPoint, i64)>,
    double_click: f64,
    /// Sub-pixel scroll remainders.
    scroll_rest: (f64, f64),
}

// The CGEventSource is only used from the injector's thread.
unsafe impl Send for CgEventInjector {}

impl CgEventInjector {
    pub fn new(displays: DisplayResolver) -> Self {
        let double_click: f64 = unsafe { msg_send![class!(NSEvent), doubleClickInterval] };
        Self {
            // kCGEventSourceStateHIDSystemState: behaves like real hardware.
            source: unsafe { CGEventSourceCreate(1) } as usize,
            displays,
            remap: ModifierRemap::default(),
            held: Held::default(),
            modifiers: 0,
            caps: false,
            pos: CGPoint::default(),
            bounds: None,
            last_click: None,
            double_click,
            scroll_rest: (0.0, 0.0),
        }
    }

    fn src(&self) -> *mut c_void {
        self.source as *mut c_void
    }

    fn flags(&self) -> u64 {
        let mut f = self.modifiers;
        for (_, bit, flag) in MODIFIERS {
            if self.modifiers & bit != 0 {
                f |= flag;
            }
        }
        if self.caps {
            f |= FLAG_CAPS;
        }
        f
    }

    fn post(&self, event: CGEventRef) {
        if event.is_null() {
            return;
        }
        unsafe {
            CGEventSetIntegerValueField(event, F_USER_DATA, MAGIC);
            CGEventPost(0, event);
            CFRelease(event);
        }
    }

    fn key(&mut self, hid: Hid, down: bool) {
        self.held.key(hid, down);
        match keymap::to_mac(hid) {
            Some(MacKey::Key(code)) => unsafe {
                let ev = CGEventCreateKeyboardEvent(self.src(), code, down);
                if ev.is_null() {
                    stats::bump(&stats::INJECT_FAILED);
                    return;
                }
                if let Some(m) = MODIFIERS.iter().find(|m| m.0 == code) {
                    if down {
                        self.modifiers |= m.1;
                    } else {
                        self.modifiers &= !m.1;
                    }
                    CGEventSetType(ev, FLAGS_CHANGED);
                } else if code == 0x39 {
                    if down {
                        self.caps = !self.caps;
                    }
                    CGEventSetType(ev, FLAGS_CHANGED);
                }
                CGEventSetFlags(ev, self.flags());
                self.post(ev);
            },
            Some(MacKey::Media(nx)) => self.media(nx, down),
            None => stats::bump(&stats::INJECT_FAILED),
        }
    }

    fn media(&self, nx: u16, down: bool) {
        let cg = media_event(nx, down);
        if !cg.is_null() {
            unsafe {
                CGEventSetIntegerValueField(cg, F_USER_DATA, MAGIC);
                CGEventPost(0, cg);
            }
        }
    }

    /// Moves the pointer to `pos`. `dx`/`dy`: how far the mouse moved. macOS
    /// does not work it out for posted events, and games turn the camera by
    /// it, not by the position.
    fn motion(&mut self, pos: CGPoint, dx: i64, dy: i64) {
        self.pos = pos;
        let (kind, button) = if self.held.is_down(MouseButton::Left) {
            (LEFT_DRAGGED, 0)
        } else if self.held.is_down(MouseButton::Right) {
            (RIGHT_DRAGGED, 1)
        } else if self.held.is_down(MouseButton::Middle) {
            (OTHER_DRAGGED, 2)
        } else {
            (MOUSE_MOVED, 0)
        };
        unsafe {
            let ev = CGEventCreateMouseEvent(self.src(), kind, self.pos, button);
            if ev.is_null() {
                return;
            }
            CGEventSetIntegerValueField(ev, F_MOUSE_DELTA_X, dx);
            CGEventSetIntegerValueField(ev, F_MOUSE_DELTA_Y, dy);
            CGEventSetFlags(ev, self.flags());
            self.post(ev);
        }
    }

    fn move_to(&mut self, display: u32, x: f32, y: f32) {
        let Some(r) = (self.displays)(display) else {
            return;
        };
        self.bounds = Some(r);
        let to = CGPoint {
            x: r.x + (x.clamp(0.0, 1.0) as f64) * (r.w - 1.0),
            y: r.y + (y.clamp(0.0, 1.0) as f64) * (r.h - 1.0),
        };
        // Rounding the ends, not the difference: slow moves add up right.
        let dx = to.x.round() - self.pos.x.round();
        let dy = to.y.round() - self.pos.y.round();
        self.motion(to, dx as i64, dy as i64);
    }

    /// Motion without a position. Starts from where the pointer really is: a
    /// game that holds it puts it back in the middle all the time.
    fn move_by(&mut self, dx: i32, dy: i32) {
        let mut to = unsafe {
            let ev = CGEventCreate(ptr::null_mut());
            if ev.is_null() {
                self.pos
            } else {
                let at = CGEventGetLocation(ev);
                CFRelease(ev);
                at
            }
        };
        to.x += dx as f64;
        to.y += dy as f64;
        // At the edge the pointer stops, but the motion is still reported.
        if let Some(r) = self.bounds {
            to.x = to.x.max(r.x).min(r.x + r.w - 1.0);
            to.y = to.y.max(r.y).min(r.y + r.h - 1.0);
        }
        self.motion(to, dx as i64, dy as i64);
    }

    fn button(&mut self, button: MouseButton, down: bool) {
        self.held.button(button, down);
        let clicks = if down {
            let now = Instant::now();
            let count = match self.last_click {
                Some((b, t, p, n))
                    if b == button
                        && now.duration_since(t).as_secs_f64() < self.double_click
                        && (p.x - self.pos.x).abs() < 5.0
                        && (p.y - self.pos.y).abs() < 5.0 =>
                {
                    n + 1
                }
                _ => 1,
            };
            self.last_click = Some((button, now, self.pos, count));
            count
        } else {
            self.last_click.map_or(1, |c| c.3)
        };
        let (kind, number) = match (button, down) {
            (MouseButton::Left, true) => (LEFT_DOWN, 0),
            (MouseButton::Left, false) => (LEFT_UP, 0),
            (MouseButton::Right, true) => (RIGHT_DOWN, 1),
            (MouseButton::Right, false) => (RIGHT_UP, 1),
            (MouseButton::Middle, d) => (if d { OTHER_DOWN } else { OTHER_UP }, 2),
            (MouseButton::Back, d) => (if d { OTHER_DOWN } else { OTHER_UP }, 3),
            (MouseButton::Forward, d) => (if d { OTHER_DOWN } else { OTHER_UP }, 4),
        };
        unsafe {
            let ev = CGEventCreateMouseEvent(self.src(), kind, self.pos, number);
            if ev.is_null() {
                return;
            }
            CGEventSetIntegerValueField(ev, F_BUTTON_NUMBER, number as i64);
            CGEventSetIntegerValueField(ev, F_CLICK_STATE, clicks);
            CGEventSetFlags(ev, self.flags());
            self.post(ev);
        }
    }

    fn scroll(&mut self, dx: f32, dy: f32, precise: bool) {
        let (units, scale) = if precise { (0, 1.0) } else { (1, 1.0) };
        let y = self.scroll_rest.1 + dy as f64 * scale;
        let x = self.scroll_rest.0 - dx as f64 * scale; // wire dx>0 = right
        let (iy, ix) = (y.trunc(), x.trunc());
        self.scroll_rest = (x - ix, y - iy);
        if iy == 0.0 && ix == 0.0 {
            return;
        }
        unsafe {
            let ev = CGEventCreateScrollWheelEvent2(self.src(), units, 2, iy as i32, ix as i32, 0);
            if !ev.is_null() {
                CGEventSetFlags(ev, self.flags());
                self.post(ev);
            }
        }
    }
}

impl Drop for CgEventInjector {
    fn drop(&mut self) {
        let _ = self.inject(InputEvent::ReleaseAll);
        if self.source != 0 {
            unsafe { CFRelease(self.source as CFTypeRef) };
        }
    }
}

impl InputInjector for CgEventInjector {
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
            InputEvent::MouseRel { dx, dy } => self.move_by(dx, dy),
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

    /// Builds media key events and reads them back through the grabber's
    /// decoder (exercises the Objective-C message encodings; posts nothing).
    #[test]
    fn media_key_events_round_trip() {
        for (nx, down) in [(0u16, true), (16, false), (7, true)] {
            let ev = media_event(nx, down);
            assert!(!ev.is_null());
            assert_eq!(media_key(ev), Some((nx, down)));
        }
    }

    #[test]
    fn injector_builds() {
        let inj = CgEventInjector::new(Box::new(|_| None));
        assert!(inj.double_click > 0.0);
        assert!(inj.source != 0);
    }
}
