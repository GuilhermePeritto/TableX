//! The pointer image of this machine, so the controlling side can draw its
//! own (zero-latency) cursor with the right shape: text I-beam, hand, resize…

/// Straight RGBA8 cursor image.
#[derive(Debug, Clone, PartialEq)]
pub struct CursorImage {
    pub width: u32,
    pub height: u32,
    pub hot_x: u32,
    pub hot_y: u32,
    /// Pixels per point.
    pub scale: f32,
    pub rgba: Vec<u8>,
}

/// Polls the system cursor; reports only changes.
#[derive(Default)]
pub struct CursorWatcher {
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    last_key: u64,
    last: Option<CursorImage>,
}

impl CursorWatcher {
    /// `Some` when the shape changed since the last call.
    pub fn poll(&mut self) -> Option<CursorImage> {
        #[cfg(target_os = "windows")]
        {
            // Cheap check first: the cursor handle.
            let key = win::current_handle();
            if key == self.last_key {
                return None;
            }
            self.last_key = key;
        }
        let img = current()?;
        if self.last.as_ref() == Some(&img) {
            return None;
        }
        self.last = Some(img.clone());
        Some(img)
    }
}

fn current() -> Option<CursorImage> {
    #[cfg(target_os = "macos")]
    return mac::current();
    #[cfg(target_os = "windows")]
    return win::current();
    #[allow(unreachable_code)]
    None
}

/// Premultiplied → straight alpha.
#[allow(dead_code)]
fn unpremultiply(rgba: &mut [u8]) {
    for p in rgba.chunks_exact_mut(4) {
        let a = p[3] as u32;
        if a != 0 && a != 255 {
            for c in &mut p[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::c_void;

    use objc2::rc::autoreleasepool;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::{NSPoint, NSSize};

    use super::*;

    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {}

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
        fn CGColorSpaceRelease(cs: *mut c_void);
        fn CGBitmapContextCreate(
            data: *mut c_void,
            w: usize,
            h: usize,
            bpc: usize,
            bpr: usize,
            cs: *mut c_void,
            info: u32,
        ) -> *mut c_void;
        fn CGContextDrawImage(ctx: *mut c_void, rect: CGRect, image: *mut c_void);
        fn CGContextRelease(ctx: *mut c_void);
        fn CGImageGetWidth(image: *mut c_void) -> usize;
        fn CGImageGetHeight(image: *mut c_void) -> usize;
    }

    #[repr(C)]
    struct CGRect {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    }

    /// Opaque `CGImage` with the encoding AppKit declares.
    #[repr(C)]
    struct OpaqueCGImage([u8; 0]);
    unsafe impl objc2::encode::RefEncode for OpaqueCGImage {
        const ENCODING_REF: objc2::encode::Encoding =
            objc2::encode::Encoding::Pointer(&objc2::encode::Encoding::Struct("CGImage", &[]));
    }

    /// kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big (RGBA in memory).
    const RGBA_PREMULTIPLIED: u32 = 1 | (4 << 12);

    pub fn current() -> Option<CursorImage> {
        autoreleasepool(|_| unsafe {
            let cursor: *mut AnyObject = msg_send![class!(NSCursor), currentSystemCursor];
            if cursor.is_null() {
                return None;
            }
            let image: *mut AnyObject = msg_send![cursor, image];
            let hot: NSPoint = msg_send![cursor, hotSpot];
            if image.is_null() {
                return None;
            }
            let size: NSSize = msg_send![image, size];
            let cg: *mut OpaqueCGImage = msg_send![
                image,
                CGImageForProposedRect: std::ptr::null_mut::<objc2_foundation::NSRect>(),
                context: std::ptr::null_mut::<AnyObject>(),
                hints: std::ptr::null_mut::<AnyObject>()
            ];
            if cg.is_null() || size.width <= 0.0 {
                return None;
            }
            let cg = cg as *mut c_void;
            let (w, h) = (CGImageGetWidth(cg), CGImageGetHeight(cg));
            if w == 0 || h == 0 || w > 256 || h > 256 {
                return None;
            }
            let mut rgba = vec![0u8; w * h * 4];
            let cs = CGColorSpaceCreateDeviceRGB();
            let ctx = CGBitmapContextCreate(
                rgba.as_mut_ptr() as *mut c_void,
                w,
                h,
                8,
                w * 4,
                cs,
                RGBA_PREMULTIPLIED,
            );
            CGColorSpaceRelease(cs);
            if ctx.is_null() {
                return None;
            }
            CGContextDrawImage(
                ctx,
                CGRect {
                    x: 0.0,
                    y: 0.0,
                    w: w as f64,
                    h: h as f64,
                },
                cg,
            );
            CGContextRelease(ctx);
            unpremultiply(&mut rgba);
            let scale = (w as f64 / size.width) as f32;
            Some(CursorImage {
                width: w as u32,
                height: h as u32,
                hot_x: (hot.x * scale as f64) as u32,
                hot_y: (hot.y * scale as f64) as u32,
                scale,
                rgba,
            })
        })
    }
}

#[cfg(target_os = "windows")]
mod win {
    use ::windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
        DeleteObject, GetDIBits, GetObjectW, HBITMAP, HGDIOBJ,
    };
    use ::windows::Win32::UI::HiDpi::GetDpiForSystem;
    use ::windows::Win32::UI::WindowsAndMessaging::{
        CURSOR_SHOWING, CURSORINFO, GetCursorInfo, GetIconInfo, ICONINFO,
    };

    use super::*;

    pub fn current_handle() -> u64 {
        let mut info = CURSORINFO {
            cbSize: std::mem::size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        unsafe {
            if GetCursorInfo(&mut info).is_err() || info.flags.0 & CURSOR_SHOWING.0 == 0 {
                return 0;
            }
        }
        info.hCursor.0 as u64
    }

    /// 32-bit top-down BGRA pixels of a bitmap.
    fn pixels(bitmap: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
        unsafe {
            let mut bm = BITMAP::default();
            if GetObjectW(
                HGDIOBJ(bitmap.0),
                std::mem::size_of::<BITMAP>() as i32,
                Some(&mut bm as *mut _ as *mut _),
            ) == 0
            {
                return None;
            }
            let (w, h) = (bm.bmWidth as u32, bm.bmHeight as u32);
            if w == 0 || h == 0 || w > 256 || h > 512 {
                return None;
            }
            let mut info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut buf = vec![0u8; (w * h * 4) as usize];
            let dc = CreateCompatibleDC(None);
            let lines = GetDIBits(
                dc,
                bitmap,
                0,
                h,
                Some(buf.as_mut_ptr() as *mut _),
                &mut info,
                DIB_RGB_COLORS,
            );
            let _ = DeleteDC(dc);
            (lines != 0).then_some((w, h, buf))
        }
    }

    pub fn current() -> Option<CursorImage> {
        let mut info = CURSORINFO {
            cbSize: std::mem::size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        unsafe {
            GetCursorInfo(&mut info).ok()?;
            if info.flags.0 & CURSOR_SHOWING.0 == 0 {
                return None;
            }
            let mut icon = ICONINFO::default();
            GetIconInfo(info.hCursor.into(), &mut icon).ok()?;
            let mask = pixels(icon.hbmMask);
            let color = (!icon.hbmColor.is_invalid())
                .then(|| pixels(icon.hbmColor))
                .flatten();
            let _ = DeleteObject(HGDIOBJ(icon.hbmMask.0));
            if !icon.hbmColor.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(icon.hbmColor.0));
            }
            let (mw, mh, mask) = mask?;
            let (w, h, rgba) = match color {
                // Colour cursor: BGRA, alpha from the bitmap or the AND mask.
                Some((w, h, bgra)) => {
                    let has_alpha = bgra.chunks_exact(4).any(|p| p[3] != 0);
                    let mut out = Vec::with_capacity(bgra.len());
                    for (i, p) in bgra.chunks_exact(4).enumerate() {
                        let a = if has_alpha {
                            p[3]
                        } else if mask.get(i * 4).copied().unwrap_or(0) == 0 {
                            255
                        } else {
                            0
                        };
                        out.extend_from_slice(&[p[2], p[1], p[0], a]);
                    }
                    (w, h, out)
                }
                // Monochrome: AND mask on top, XOR mask below.
                None => {
                    let h = mh / 2;
                    let half = (mw * h * 4) as usize;
                    let mut out = Vec::with_capacity(half);
                    for i in 0..(mw * h) as usize {
                        let and = mask[i * 4] != 0;
                        let xor = mask[half + i * 4] != 0;
                        out.extend_from_slice(&match (and, xor) {
                            (false, false) => [0, 0, 0, 255],
                            (false, true) => [255, 255, 255, 255],
                            (true, false) => [0, 0, 0, 0],
                            // "Invert screen": draw black, it reads on any background.
                            (true, true) => [0, 0, 0, 255],
                        });
                    }
                    (mw, h, out)
                }
            };
            let scale = GetDpiForSystem().max(96) as f32 / 96.0;
            Some(CursorImage {
                width: w,
                height: h,
                hot_x: icon.xHotspot,
                hot_y: icon.yHotspot,
                scale,
                rgba,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpremultiplies() {
        let mut p = [64, 32, 0, 128, 10, 10, 10, 0, 1, 2, 3, 255];
        unpremultiply(&mut p);
        assert_eq!(p, [128, 64, 0, 128, 10, 10, 10, 0, 1, 2, 3, 255]);
    }

    /// The system cursor can be read off the main thread (the sharing side
    /// polls it from a background thread).
    #[cfg(target_os = "macos")]
    #[test]
    fn reads_the_system_cursor_off_main_thread() {
        let img = std::thread::spawn(current).join().unwrap();
        if let Some(img) = img {
            assert_eq!(img.rgba.len(), (img.width * img.height * 4) as usize);
            assert!(img.scale >= 1.0);
        }
    }
}
