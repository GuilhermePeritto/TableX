//! Extra screens for this desktop, shown on the controller's monitors
//! ("use my monitors as extra screens of yours").
//!
//! macOS: the `CGVirtualDisplay` classes of CoreGraphics (private API, the
//! one display-emulation apps use). They are looked up at run time; if they
//! are missing, [`VirtualDisplay::create`] fails and the session falls back
//! to showing the existing screens. Other systems: unsupported (Windows
//! would need an Indirect Display Driver).

use tablex_proto::{Side, VirtualSpec};

use crate::CaptureError;

/// One extra screen; removed when dropped (macOS moves its windows back).
pub struct VirtualDisplay {
    pub id: u32,
    #[cfg(target_os = "macos")]
    _display: mac::Handle,
}

impl std::fmt::Debug for VirtualDisplay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VirtualDisplay")
            .field("id", &self.id)
            .finish()
    }
}

/// Mode for a monitor: (width, height) in points and whether it is HiDPI.
/// macOS HiDPI is always 2x: monitors at ≥175% get a Retina screen, the
/// rest a 1x screen with the monitor's own pixels (crisp, if small at 150%).
pub fn mode_for(spec: &VirtualSpec) -> (u32, u32, bool) {
    if spec.scale >= 1.75 {
        (spec.width / 2, spec.height / 2, true)
    } else {
        (spec.width, spec.height, false)
    }
}

/// Top-left origins (points) that put screens of these sizes, in order, on
/// `side` of the main screen `main = [x, y, w, h]`, touching it.
pub fn layout(main: [f64; 4], sizes: &[(f64, f64)], side: Side) -> Vec<(f64, f64)> {
    let [mx, my, mw, _] = main;
    let total: f64 = sizes.iter().map(|s| s.0).sum();
    let mut x = match side {
        Side::Left => mx - total,
        Side::Right => mx + mw,
        Side::Above => mx + (mw - total) / 2.0,
    };
    sizes
        .iter()
        .map(|&(w, h)| {
            let y = match side {
                // Tops aligned with the main screen.
                Side::Left | Side::Right => my,
                Side::Above => my - h,
            };
            let origin = (x, y);
            x += w;
            origin
        })
        .collect()
}

/// Pixel width, pixel height, Hz.
#[cfg(target_os = "macos")]
pub(crate) type Mode = (usize, usize, f64);

/// Pixels and refresh rate of a screen this process created. macOS often
/// refuses to tell the mode of a screen created mid-run to the process that
/// created it, and "0×0" makes the other computer refuse the session.
#[cfg(target_os = "macos")]
pub(crate) fn own_mode(id: u32) -> Option<Mode> {
    let list = mac::OURS.lock().unwrap();
    list.iter().find(|o| o.0 == id).map(|o| o.1)
}

/// Whether a display was created by this process.
pub fn is_ours(id: u32) -> bool {
    #[cfg(target_os = "macos")]
    return own_mode(id).is_some();
    #[allow(unreachable_code)]
    {
        let _ = id;
        false
    }
}

impl VirtualDisplay {
    /// Creates a screen matching `spec` and waits until macOS lists it.
    pub fn create(spec: &VirtualSpec, serial: u32) -> Result<Self, CaptureError> {
        #[cfg(target_os = "macos")]
        {
            let (id, handle) = mac::create(spec, serial)?;
            return Ok(Self {
                id,
                _display: handle,
            });
        }
        #[allow(unreachable_code)]
        {
            let _ = (spec, serial);
            Err(CaptureError::Unsupported)
        }
    }

    /// Places the screens on `side` of the main screen, in order.
    pub fn arrange(displays: &[VirtualDisplay], side: Side) -> Result<(), CaptureError> {
        #[cfg(target_os = "macos")]
        return mac::arrange(displays, side);
        #[allow(unreachable_code)]
        {
            let _ = (displays, side);
            Err(CaptureError::Unsupported)
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::{CStr, c_void};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use dispatch2::{DispatchQoS, DispatchQueue, GlobalQueueIdentifier};
    use objc2::rc::{Allocated, Retained};
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2::{msg_send, sel};
    use objc2_foundation::{NSArray, NSSize, NSString};

    use super::*;

    /// Screens alive in this process: id and mode.
    pub static OURS: Mutex<Vec<(u32, Mode)>> = Mutex::new(Vec::new());

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGGetActiveDisplayList(max: u32, ids: *mut u32, count: *mut u32) -> i32;
        fn CGMainDisplayID() -> u32;
        fn CGBeginDisplayConfiguration(config: *mut *mut c_void) -> i32;
        fn CGConfigureDisplayOrigin(config: *mut c_void, display: u32, x: i32, y: i32) -> i32;
        fn CGCompleteDisplayConfiguration(config: *mut c_void, option: u32) -> i32;
        fn CGCancelDisplayConfiguration(config: *mut c_void) -> i32;
    }
    /// kCGConfigureForSession: until logout (and undone when we drop them).
    const CONFIGURE_FOR_SESSION: u32 = 1;

    /// The `CGVirtualDisplay` object; releasing it removes the screen.
    pub struct Handle {
        object: Retained<AnyObject>,
        id: u32,
    }
    // Only retained and released; CoreGraphics objects are thread-safe for that.
    unsafe impl Send for Handle {}
    unsafe impl Sync for Handle {}

    impl Drop for Handle {
        fn drop(&mut self) {
            OURS.lock().unwrap().retain(|o| o.0 != self.id);
            let _ = &self.object; // released right after this
        }
    }

    fn class(name: &CStr) -> Result<&'static AnyClass, CaptureError> {
        AnyClass::get(name).ok_or(CaptureError::Unsupported)
    }

    fn active() -> Vec<u32> {
        let mut ids = [0u32; 32];
        let mut n = 0;
        unsafe {
            if CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut n) != 0 {
                return vec![];
            }
        }
        ids[..n as usize].to_vec()
    }

    pub fn create(spec: &VirtualSpec, serial: u32) -> Result<(u32, Handle), CaptureError> {
        if spec.width < 640 || spec.height < 480 || spec.width > 8192 || spec.height > 8192 {
            return Err(CaptureError::Os(format!(
                "tamanho de tela inválido: {}×{}",
                spec.width, spec.height
            )));
        }
        let descriptor_class = class(c"CGVirtualDisplayDescriptor")?;
        let display_class = class(c"CGVirtualDisplay")?;
        let settings_class = class(c"CGVirtualDisplaySettings")?;
        let mode_class = class(c"CGVirtualDisplayMode")?;
        let (w, h, hidpi) = mode_for(spec);
        let hz = if spec.refresh_hz >= 30.0 {
            spec.refresh_hz.min(240.0) as f64
        } else {
            60.0
        };
        unsafe {
            let descriptor: Retained<AnyObject> = msg_send![descriptor_class, new];
            let queue = DispatchQueue::global_queue(GlobalQueueIdentifier::QualityOfService(
                DispatchQoS::Default,
            ));
            let queue_obj = &*queue as *const DispatchQueue as *mut AnyObject;
            let has_queue: Bool = msg_send![&descriptor, respondsToSelector: sel!(setQueue:)];
            if has_queue.as_bool() {
                let _: () = msg_send![&descriptor, setQueue: queue_obj];
            } else {
                let _: () = msg_send![&descriptor, setDispatchQueue: queue_obj];
            }
            let name = NSString::from_str("TableX");
            let _: () = msg_send![&descriptor, setName: &*name];
            let _: () = msg_send![&descriptor, setMaxPixelsWide: spec.width];
            let _: () = msg_send![&descriptor, setMaxPixelsHigh: spec.height];
            // Physical size: ~92 points per inch, like a typical desktop monitor.
            let mm = |points: u32| points as f64 * 25.4 / 92.0;
            let size = NSSize::new(mm(w), mm(h));
            let _: () = msg_send![&descriptor, setSizeInMillimeters: size];
            let _: () = msg_send![&descriptor, setVendorID: 0x7AB1u32];
            let _: () = msg_send![&descriptor, setProductID: 0x0E01u32];
            let _: () = msg_send![&descriptor, setSerialNum: serial];

            let alloc: Allocated<AnyObject> = msg_send![display_class, alloc];
            let display: Option<Retained<AnyObject>> =
                msg_send![alloc, initWithDescriptor: &*descriptor];
            let display =
                display.ok_or_else(|| CaptureError::Os("o macOS recusou a tela extra".into()))?;

            let alloc: Allocated<AnyObject> = msg_send![mode_class, alloc];
            let mode: Option<Retained<AnyObject>> =
                msg_send![alloc, initWithWidth: w, height: h, refreshRate: hz];
            let mode = mode.ok_or(CaptureError::Unsupported)?;
            let settings: Retained<AnyObject> = msg_send![settings_class, new];
            let _: () = msg_send![&settings, setHiDPI: hidpi as u32];
            let modes = NSArray::from_retained_slice(&[mode]);
            let _: () = msg_send![&settings, setModes: &*modes];
            let ok: Bool = msg_send![&display, applySettings: &*settings];
            if !ok.as_bool() {
                return Err(CaptureError::Os(
                    "o macOS recusou o modo da tela extra".into(),
                ));
            }
            let id: u32 = msg_send![&display, displayID];
            if id == 0 {
                return Err(CaptureError::Os("tela extra sem identificador".into()));
            }
            let px = if hidpi { 2 } else { 1 };
            let mode = ((w * px) as usize, (h * px) as usize, hz);
            OURS.lock().unwrap().push((id, mode));
            let handle = Handle {
                object: display,
                id,
            };
            // The screen shows up asynchronously.
            let deadline = Instant::now() + Duration::from_secs(3);
            while !active().contains(&id) {
                if Instant::now() > deadline {
                    return Err(CaptureError::Os("a tela extra não apareceu".into()));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok((id, handle))
        }
    }

    pub fn arrange(displays: &[VirtualDisplay], side: Side) -> Result<(), CaptureError> {
        let main = crate::display_rect(unsafe { CGMainDisplayID() })
            .ok_or_else(|| CaptureError::Os("tela principal não encontrada".into()))?;
        let sizes: Vec<(f64, f64)> = displays
            .iter()
            .map(|d| crate::display_rect(d.id).map_or((1920.0, 1080.0), |r| (r[2], r[3])))
            .collect();
        let origins = layout(main, &sizes, side);
        unsafe {
            let mut config = std::ptr::null_mut();
            if CGBeginDisplayConfiguration(&mut config) != 0 {
                return Err(CaptureError::Os(
                    "configuração de telas indisponível".into(),
                ));
            }
            for (d, (x, y)) in displays.iter().zip(origins) {
                if CGConfigureDisplayOrigin(config, d.id, x.round() as i32, y.round() as i32) != 0 {
                    CGCancelDisplayConfiguration(config);
                    return Err(CaptureError::Os(
                        "não foi possível posicionar a tela".into(),
                    ));
                }
            }
            if CGCompleteDisplayConfiguration(config, CONFIGURE_FOR_SESSION) != 0 {
                return Err(CaptureError::Os(
                    "não foi possível posicionar as telas".into(),
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retina_only_for_high_scale_monitors() {
        let spec = |w, h, scale| VirtualSpec {
            width: w,
            height: h,
            refresh_hz: 60.0,
            scale,
        };
        assert_eq!(mode_for(&spec(3840, 2160, 2.0)), (1920, 1080, true));
        assert_eq!(mode_for(&spec(1920, 1080, 1.0)), (1920, 1080, false));
        assert_eq!(mode_for(&spec(2560, 1440, 1.5)), (2560, 1440, false));
    }

    #[test]
    fn screens_touch_the_main_one() {
        let main = [0.0, 0.0, 1512.0, 982.0];
        let sizes = [(1920.0, 1080.0), (2560.0, 1440.0)];
        // Left: the last one touches the main screen's left edge.
        let left = layout(main, &sizes, Side::Left);
        assert_eq!(left[0].0, -4480.0);
        assert_eq!(left[1].0 + 2560.0, 0.0);
        // Right: the first one starts at the main screen's right edge.
        let right = layout(main, &sizes, Side::Right);
        assert_eq!(right[0].0, 1512.0);
        assert_eq!(right[1].0, 1512.0 + 1920.0);
        // Tops aligned with the main screen.
        assert_eq!(right[0].1, 0.0);
        assert_eq!(left[0].1, 0.0);
        // Above: the bottoms touch the main screen's top.
        let above = layout(main, &sizes, Side::Above);
        assert_eq!(above[0].1, -1080.0);
        assert_eq!(above[1].1, -1440.0);
    }

    /// Adds a real screen for a moment: run by hand.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn creates_and_removes_a_screen() {
        let spec = VirtualSpec {
            width: 1920,
            height: 1080,
            refresh_hz: 60.0,
            scale: 1.0,
        };
        let d = VirtualDisplay::create(&spec, 4242).expect("create");
        let id = d.id;
        assert!(is_ours(id));
        let r = crate::display_rect(id).expect("listed");
        assert_eq!((r[2], r[3]), (1920.0, 1080.0));
        VirtualDisplay::arrange(std::slice::from_ref(&d), Side::Right).expect("arrange");
        drop(d);
        assert!(!is_ours(id));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while crate::display_rect(id).is_some() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(crate::display_rect(id).is_none(), "screen still there");
    }
}
