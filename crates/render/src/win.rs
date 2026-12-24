//! Windows viewer: a plain Win32 window with a DXGI flip-model swap chain,
//! `ALLOW_TEARING` and a frame latency of 1. Decoded NV12 textures are
//! converted, scaled and letterboxed straight into the back buffer by the GPU
//! video processor (same shared device as the decoder: no copies), then
//! presented immediately without waiting for vsync.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once};

use tablex_capture::{NativeSurface, VideoConverter, d3d};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D11::{D3D11_TEXTURE2D_DESC, ID3D11Texture2D};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{GetCurrentProcessId, WaitForSingleObjectEx};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, Interface, w};

use super::*;

fn os(e: windows::core::Error) -> RenderError {
    RenderError::Os(e.to_string())
}

/// State shared by the window procedure, the window handle and the presenter.
struct Shared {
    open: AtomicBool,
    fullscreen: AtomicBool,
    /// Client size in pixels, `w << 32 | h`.
    size: AtomicU64,
    resized: AtomicBool,
    /// Window style and rect saved while fullscreen.
    saved: Mutex<Option<(i32, RECT)>>,
    controls: Arc<ViewControls>,
    /// Remote cursor shape (HCURSOR value, 0 = default arrow).
    cursor: Mutex<isize>,
}

impl Drop for Shared {
    fn drop(&mut self) {
        let c = *self.cursor.get_mut().unwrap();
        if c != 0 {
            unsafe {
                let _ = DestroyCursor(HCURSOR(c as *mut _));
            }
        }
    }
}

/// RGBA → HCURSOR (32-bit colour with alpha).
fn make_cursor(c: &Cursor) -> Option<HCURSOR> {
    if c.width == 0 || c.height == 0 || c.rgba.len() != (c.width * c.height * 4) as usize {
        return None;
    }
    unsafe {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: c.width as i32,
                biHeight: -(c.height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let color = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        let dst = std::slice::from_raw_parts_mut(bits as *mut u8, c.rgba.len());
        for (d, s) in dst.chunks_exact_mut(4).zip(c.rgba.chunks_exact(4)) {
            d.copy_from_slice(&[s[2], s[1], s[0], s[3]]); // BGRA
        }
        // With an alpha channel the AND mask is ignored, but must exist.
        let mask = CreateBitmap(c.width as i32, c.height as i32, 1, 1, None);
        let icon = ICONINFO {
            fIcon: false.into(),
            xHotspot: c.hot_x,
            yHotspot: c.hot_y,
            hbmMask: mask,
            hbmColor: color,
        };
        let cursor = CreateIconIndirect(&icon).ok();
        let _ = DeleteObject(HGDIOBJ(color.0));
        let _ = DeleteObject(HGDIOBJ(mask.0));
        cursor.map(|h| HCURSOR(h.0))
    }
}

const CLASS: windows::core::PCWSTR = w!("TableXViewer");

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        let shared = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Shared;
        match msg {
            WM_SIZE if !shared.is_null() => {
                let (w, h) = (
                    (lparam.0 & 0xFFFF) as u64,
                    ((lparam.0 >> 16) & 0xFFFF) as u64,
                );
                (*shared).size.store((w << 32) | h, Ordering::Relaxed);
                (*shared).resized.store(true, Ordering::Relaxed);
                (*shared).controls.invalidate();
                LRESULT(0)
            }
            // Remote cursor shape over the video (client area only).
            WM_SETCURSOR if !shared.is_null() && (lparam.0 & 0xFFFF) as u32 == HTCLIENT => {
                let c = *(*shared).cursor.lock().unwrap();
                if c == 0 {
                    DefWindowProcW(hwnd, msg, wparam, lparam)
                } else {
                    SetCursor(Some(HCURSOR(c as *mut _)));
                    LRESULT(1)
                }
            }
            WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP
                if VIEWER_KEYS.get().is_some_and(|take| {
                    let bits = lparam.0 as u32;
                    take(
                        (bits >> 16 & 0xFF) as u16,
                        bits & (1 << 24) != 0,
                        wparam.0 as u16,
                        msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN,
                    )
                }) =>
            {
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT if !shared.is_null() => {
                let _ = ValidateRect(Some(hwnd), None);
                (*shared).controls.invalidate();
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY if !shared.is_null() => {
                (*shared).open.store(false, Ordering::Relaxed);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Arc::from_raw(shared));
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

fn register_class() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&class);
    });
}

/// Window size that shows a `w`×`h` remote screen at up to 85% of the work area.
fn initial_rect(w: u32, h: u32) -> RECT {
    let mut work = RECT::default();
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut work as *mut _ as *mut _),
            Default::default(),
        );
    }
    let (ww, wh) = (
        (work.right - work.left) as f64,
        (work.bottom - work.top) as f64,
    );
    let s = (ww * 0.85 / w as f64).min(wh * 0.85 / h as f64).min(1.0);
    let (cw, ch) = ((w as f64 * s) as i32, (h as f64 * s) as i32);
    let mut r = RECT {
        left: work.left + (ww as i32 - cw) / 2,
        top: work.top + (wh as i32 - ch) / 2,
        right: 0,
        bottom: 0,
    };
    r.right = r.left + cw;
    r.bottom = r.top + ch;
    unsafe {
        let _ = AdjustWindowRectEx(&mut r, WS_OVERLAPPEDWINDOW, false, WS_EX_APPWINDOW);
    }
    r
}

pub fn open(
    title: &str,
    width: u32,
    height: u32,
    controls: Arc<ViewControls>,
) -> Result<Viewer, RenderError> {
    let d3d = d3d().map_err(|e| RenderError::Os(e.to_string()))?;
    register_class();
    let shared = Arc::new(Shared {
        open: AtomicBool::new(true),
        fullscreen: AtomicBool::new(false),
        size: AtomicU64::new(0),
        resized: AtomicBool::new(false),
        saved: Mutex::new(None),
        cursor: Mutex::new(0),
        controls: controls.clone(),
    });
    unsafe {
        let r = initial_rect(width, height);
        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW,
            CLASS,
            &HSTRING::from(title),
            WS_OVERLAPPEDWINDOW,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            None,
            None,
            Some(GetModuleHandleW(None).map_err(os)?.into()),
            None,
        )
        .map_err(os)?;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Arc::into_raw(shared.clone()) as isize);
        // Dark title bar, matching the rest of the app.
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as *const _,
            std::mem::size_of::<i32>() as u32,
        );
        let mut client = RECT::default();
        let _ = GetClientRect(hwnd, &mut client);
        shared.size.store(
            ((client.right as u64) << 32) | client.bottom as u64,
            Ordering::Relaxed,
        );

        let factory: IDXGIFactory2 = d3d.adapter.GetParent().map_err(os)?;
        let mut tearing = 0i32;
        let tearing = factory.cast::<IDXGIFactory5>().is_ok_and(|f5| {
            f5.CheckFeatureSupport(
                DXGI_FEATURE_PRESENT_ALLOW_TEARING,
                &mut tearing as *mut _ as *mut _,
                std::mem::size_of::<i32>() as u32,
            )
            .is_ok()
                && tearing != 0
        });
        let mut flags = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32;
        if tearing {
            flags |= DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32;
        }
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: 0,
            Height: 0,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_NONE,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: flags,
            ..Default::default()
        };
        let swapchain = factory
            .CreateSwapChainForHwnd(&d3d.device, hwnd, &desc, None, None)
            .map_err(os)?;
        let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);
        let sc2: IDXGISwapChain2 = swapchain.cast().map_err(os)?;
        sc2.SetMaximumFrameLatency(1).map_err(os)?;
        let waitable = sc2.GetFrameLatencyWaitableObject();

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);

        let presenter = D3dPresenter {
            swapchain: sc2,
            waitable,
            tearing,
            flags,
            shared: shared.clone(),
            converter: VideoConverter::nv12_to_rgb(),
            last: None,
        };
        let window = Win32Viewer {
            hwnd: hwnd.0 as isize,
            shared,
        };
        Ok(Viewer {
            window: Box::new(window),
            presenter: Box::new(presenter),
            controls,
        })
    }
}

// ------------------------------------------------------------ presenter

struct D3dPresenter {
    swapchain: IDXGISwapChain2,
    waitable: HANDLE,
    tearing: bool,
    flags: u32,
    shared: Arc<Shared>,
    converter: VideoConverter,
    last: Option<DecodedFrame>,
}

// The swap chain is used only from the decode thread; the device is shared
// and multithread-protected.
unsafe impl Send for D3dPresenter {}

impl D3dPresenter {
    fn draw(&mut self) -> Result<(), RenderError> {
        let Some(frame) = &self.last else {
            return Ok(());
        };
        let NativeSurface::D3D11 {
            texture,
            subresource,
            ..
        } = &frame.native
        else {
            return Err(RenderError::Os("expected a D3D11 frame".into()));
        };
        if !self.shared.open.load(Ordering::Relaxed) {
            return Ok(());
        }
        let d3d = d3d().map_err(|e| RenderError::Os(e.to_string()))?;
        unsafe {
            // Never queue frames: wait (briefly) until the swap chain can take one.
            let _ = WaitForSingleObjectEx(self.waitable, 16, true);
            let size = self.shared.size.load(Ordering::Relaxed);
            let (w, h) = ((size >> 32) as u32, (size & 0xFFFF_FFFF) as u32);
            if w == 0 || h == 0 {
                return Ok(()); // minimised
            }
            if self.shared.resized.swap(false, Ordering::Relaxed) {
                // Video-processor output views on the old back buffers are
                // released lazily by the runtime: flush so none survives
                // (ResizeBuffers fails while any reference remains). The
                // shared context is never bound to the back buffer otherwise,
                // so no ClearState (it would disturb the other threads).
                d3d.context.Flush();
                if let Err(e) = self.swapchain.ResizeBuffers(
                    0,
                    w,
                    h,
                    DXGI_FORMAT_UNKNOWN,
                    DXGI_SWAP_CHAIN_FLAG(self.flags as i32),
                ) {
                    // Retry on the next frame; keep drawing at the old size.
                    self.shared.resized.store(true, Ordering::Relaxed);
                    return Err(os(e));
                }
            }
            let back: ID3D11Texture2D = self.swapchain.GetBuffer(0).map_err(os)?;
            let mut bd = D3D11_TEXTURE2D_DESC::default();
            back.GetDesc(&mut bd);
            let (fw, fh) = (frame.width as f64, frame.height as f64);
            let (vp, uv) = fit(
                (fw, fh),
                (bd.Width as f64, bd.Height as f64),
                self.shared.controls.zoom() as f64,
            );
            let src = RECT {
                left: (uv[0] as f64 * fw) as i32,
                top: (uv[1] as f64 * fh) as i32,
                right: ((uv[0] + uv[2]) as f64 * fw) as i32,
                bottom: ((uv[1] + uv[3]) as f64 * fh) as i32,
            };
            let dst = RECT {
                left: vp[0] as i32,
                top: vp[1] as i32,
                right: (vp[0] + vp[2]) as i32,
                bottom: (vp[1] + vp[3]) as i32,
            };
            self.converter
                .blit(d3d, texture, *subresource, src, &back, dst)
                .map_err(os)?;
            drop(back);
            let present_flags = if self.tearing {
                DXGI_PRESENT_ALLOW_TEARING
            } else {
                DXGI_PRESENT(0)
            };
            self.swapchain.Present(0, present_flags).ok().map_err(os)?;
        }
        Ok(())
    }
}

impl Presenter for D3dPresenter {
    fn present(&mut self, frame: DecodedFrame) -> Result<(), RenderError> {
        // Dropping the previous frame returns its texture to the decoder pool.
        self.last = Some(frame);
        self.draw()
    }

    fn redraw(&mut self) -> Result<(), RenderError> {
        self.draw()
    }
}

impl Drop for D3dPresenter {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.waitable);
        }
    }
}

// ------------------------------------------------------------ window handle

struct Win32Viewer {
    hwnd: isize,
    shared: Arc<Shared>,
}

pub fn raise_window(title: &str, activate: bool) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, SetFocus, VK_MENU,
    };
    unsafe {
        let Ok(hwnd) = FindWindowW(None, &HSTRING::from(title)) else {
            return false;
        };
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != GetCurrentProcessId() {
            return false;
        }
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        if activate && GetForegroundWindow() != hwnd {
            if !SetForegroundWindow(hwnd).as_bool() {
                // A background app may not take the foreground; a key event
                // from this process lifts that restriction (what winit does).
                let alt = |flags| INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VK_MENU,
                            dwFlags: flags,
                            ..Default::default()
                        },
                    },
                };
                SendInput(
                    &[alt(Default::default()), alt(KEYEVENTF_KEYUP)],
                    std::mem::size_of::<INPUT>() as i32,
                );
                let _ = SetForegroundWindow(hwnd);
            }
            let _ = SetFocus(Some(hwnd));
        }
        true
    }
}

pub fn foreground_id() -> u64 {
    unsafe { GetForegroundWindow() }.0 as u64
}

pub fn foreground_title() -> Option<String> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return None;
        }
        let mut buf = [0u16; 256];
        let n = GetWindowTextW(hwnd, &mut buf);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let ours = pid == GetCurrentProcessId();
        Some(format!(
            "{}{}",
            String::from_utf16_lossy(&buf[..n.max(0) as usize]),
            if ours { " (TableX)" } else { "" }
        ))
    }
}

pub fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn collect(
        monitor: HMONITOR,
        _dc: HDC,
        _rect: *mut RECT,
        list: LPARAM,
    ) -> windows::core::BOOL {
        unsafe { (*(list.0 as *mut Vec<HMONITOR>)).push(monitor) };
        true.into()
    }
    let mut handles: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(collect),
            LPARAM(&mut handles as *mut _ as isize),
        );
    }
    handles
        .into_iter()
        .filter_map(|m| unsafe {
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if !GetMonitorInfoW(m, &mut info as *mut _ as *mut MONITORINFO).as_bool() {
                return None;
            }
            let r = info.monitorInfo.rcMonitor;
            let (mut dx, mut dy) = (96u32, 96u32);
            let _ = windows::Win32::UI::HiDpi::GetDpiForMonitor(
                m,
                windows::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI,
                &mut dx,
                &mut dy,
            );
            let scale = dx.max(96) as f32 / 96.0;
            let mut mode = DEVMODEW {
                dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            let hz = if EnumDisplaySettingsW(
                windows::core::PCWSTR(info.szDevice.as_ptr()),
                ENUM_CURRENT_SETTINGS,
                &mut mode,
            )
            .as_bool()
                && mode.dmDisplayFrequency > 1
            {
                mode.dmDisplayFrequency as f32
            } else {
                60.0
            };
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            Some(Monitor {
                id: String::from_utf16_lossy(
                    &info.szDevice[..info.szDevice.iter().position(|&c| c == 0).unwrap_or(32)],
                ),
                power: Power::Unknown,
                rect: Rect {
                    x: r.left as f32 / scale,
                    y: r.top as f32 / scale,
                    w: w as f32 / scale,
                    h: h as f32 / scale,
                },
                width: w as u32,
                height: h as u32,
                scale,
                refresh_hz: hz,
                primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
                native: [r.left, r.top, w, h],
            })
        })
        .collect()
}

/// The built-in panel of a laptop. It never speaks DDC/CI, and Windows drops
/// it from the desktop when it is off (lid closed), so listed means on.
fn is_internal(id: &str) -> bool {
    use windows::Win32::Devices::Display::{
        DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
        DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS,
        QueryDisplayConfig,
    };
    unsafe {
        let (mut np, mut nm) = (0u32, 0u32);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm).is_err() {
            return false;
        }
        let mut paths = vec![Default::default(); np as usize];
        let mut modes = vec![Default::default(); nm as usize];
        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut np,
            paths.as_mut_ptr(),
            &mut nm,
            modes.as_mut_ptr(),
            None,
        )
        .is_err()
        {
            return false;
        }
        paths.iter().take(np as usize).any(|p| {
            let mut name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                    adapterId: p.sourceInfo.adapterId,
                    id: p.sourceInfo.id,
                },
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo(&mut name.header) != 0 {
                return false;
            }
            let n = &name.viewGdiDeviceName;
            let len = n.iter().position(|&c| c == 0).unwrap_or(n.len());
            String::from_utf16_lossy(&n[..len]) == id
                && [
                    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL,
                    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS,
                    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED,
                    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED,
                ]
                .contains(&p.targetInfo.outputTechnology)
        })
    }
}

/// DDC/CI "power mode" (VCP 0xD6): 1 = on, 2..=5 = standby/suspend/off.
/// Monitors that do not speak DDC/CI answer nothing: that is `Unknown`, not
/// `Off`.
pub fn monitor_power(id: &str) -> Power {
    use windows::Win32::Devices::Display::{
        DestroyPhysicalMonitors, GetNumberOfPhysicalMonitorsFromHMONITOR,
        GetPhysicalMonitorsFromHMONITOR, GetVCPFeatureAndVCPFeatureReply, PHYSICAL_MONITOR,
    };
    if is_internal(id) {
        return Power::On;
    }
    unsafe extern "system" fn collect(
        monitor: HMONITOR,
        _dc: HDC,
        _rect: *mut RECT,
        list: LPARAM,
    ) -> windows::core::BOOL {
        unsafe { (*(list.0 as *mut Vec<HMONITOR>)).push(monitor) };
        true.into()
    }
    let mut handles: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(collect),
            LPARAM(&mut handles as *mut _ as isize),
        );
    }
    for m in handles {
        unsafe {
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if !GetMonitorInfoW(m, &mut info as *mut _ as *mut MONITORINFO).as_bool() {
                continue;
            }
            let len = info.szDevice.iter().position(|&c| c == 0).unwrap_or(32);
            if String::from_utf16_lossy(&info.szDevice[..len]) != id {
                continue;
            }
            let mut count = 0u32;
            if GetNumberOfPhysicalMonitorsFromHMONITOR(m, &mut count).is_err() || count == 0 {
                return Power::Unknown;
            }
            let mut physical = vec![PHYSICAL_MONITOR::default(); count as usize];
            if GetPhysicalMonitorsFromHMONITOR(m, &mut physical).is_err() {
                return Power::Unknown;
            }
            let (mut current, mut max) = (0u32, 0u32);
            let mut read = |code: u8| {
                GetVCPFeatureAndVCPFeatureReply(
                    physical[0].hPhysicalMonitor,
                    code,
                    None,
                    &mut current,
                    Some(&mut max),
                ) != 0
            };
            // A single failed read is common: silence only counts repeated.
            let mut power = Power::Unknown;
            for attempt in 0..3 {
                if attempt > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                if read(0xD6) {
                    power = power_from_vcp(true, current);
                    break;
                }
                // Brightness: some monitors have no power mode to report, but
                // an answer still means it has power.
                if read(0x10) {
                    power = Power::On;
                    break;
                }
            }
            let _ = DestroyPhysicalMonitors(&physical);
            return power;
        }
    }
    Power::Unknown
}

impl Win32Viewer {
    fn hwnd(&self) -> HWND {
        HWND(self.hwnd as *mut _)
    }
}

impl ViewerWindow for Win32Viewer {
    fn is_open(&self) -> bool {
        self.shared.open.load(Ordering::Relaxed)
    }

    fn is_active(&self) -> bool {
        if !self.is_open() {
            return false;
        }
        unsafe {
            if IsIconic(self.hwnd()).as_bool() || !IsWindowVisible(self.hwnd()).as_bool() {
                return false;
            }
            // Our process is in front (the viewer or its floating toolbars).
            let mut pid = 0u32;
            GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid));
            pid == GetCurrentProcessId()
        }
    }

    fn is_fullscreen(&self) -> bool {
        self.shared.fullscreen.load(Ordering::Relaxed)
    }

    /// Borderless window covering its monitor (lets DWM flip the swap chain
    /// straight to the display: lowest latency, no exclusive mode needed).
    fn set_fullscreen(&self, fullscreen: bool) {
        if !self.is_open() || fullscreen == self.is_fullscreen() {
            return;
        }
        let hwnd = self.hwnd();
        unsafe {
            if fullscreen {
                let style = GetWindowLongW(hwnd, GWL_STYLE);
                let mut rect = RECT::default();
                let _ = GetWindowRect(hwnd, &mut rect);
                *self.shared.saved.lock().unwrap() = Some((style, rect));
                let mut info = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                let _ =
                    GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info);
                let m = info.rcMonitor;
                SetWindowLongW(
                    hwnd,
                    GWL_STYLE,
                    (style & !(WS_OVERLAPPEDWINDOW.0 as i32)) | WS_POPUP.0 as i32,
                );
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOP),
                    m.left,
                    m.top,
                    m.right - m.left,
                    m.bottom - m.top,
                    SWP_FRAMECHANGED | SWP_NOOWNERZORDER,
                );
            } else if let Some((style, r)) = self.shared.saved.lock().unwrap().take() {
                SetWindowLongW(hwnd, GWL_STYLE, style);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_FRAMECHANGED | SWP_NOOWNERZORDER | SWP_NOZORDER,
                );
            }
        }
        self.shared.fullscreen.store(fullscreen, Ordering::Relaxed);
        self.shared.controls.invalidate();
    }

    fn frame(&self) -> Option<Rect> {
        if !self.is_open() {
            return None;
        }
        unsafe {
            let hwnd = self.hwnd();
            let mut r = RECT::default();
            GetClientRect(hwnd, &mut r).ok()?;
            let mut origin = POINT::default();
            let _ = ClientToScreen(hwnd, &mut origin);
            // egui positions windows in logical points.
            let scale = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
            Some(Rect {
                x: origin.x as f32 / scale,
                y: origin.y as f32 / scale,
                w: r.right as f32 / scale,
                h: r.bottom as f32 / scale,
            })
        }
    }

    fn cursor(&self) -> Option<(f32, f32)> {
        unsafe {
            let mut p = POINT::default();
            GetCursorPos(&mut p).ok()?;
            let scale = GetDpiForWindow(self.hwnd()).max(96) as f32 / 96.0;
            Some((p.x as f32 / scale, p.y as f32 / scale))
        }
    }

    fn set_cursor(&self, cursor: Option<&Cursor>) {
        let new = cursor.and_then(make_cursor).map_or(0, |h| h.0 as isize);
        let old = std::mem::replace(&mut *self.shared.cursor.lock().unwrap(), new);
        // While the mouse is captured no move arrives, so no WM_SETCURSOR.
        unsafe {
            let mut p = POINT::default();
            if new != 0 && GetCursorPos(&mut p).is_ok() && WindowFromPoint(p) == self.hwnd() {
                SetCursor(Some(HCURSOR(new as *mut _)));
            }
        }
        if old != 0 {
            unsafe {
                let _ = DestroyCursor(HCURSOR(old as *mut _));
            }
        }
    }

    /// Applied by WM_SETCURSOR on every mouse move.
    fn refresh_cursor(&self) {}

    fn place_on(&self, monitor: &Monitor) {
        if self.is_fullscreen() {
            return;
        }
        let [x, y, w, h] = monitor.native;
        unsafe {
            let hwnd = self.hwnd();
            let mut r = RECT::default();
            let _ = GetWindowRect(hwnd, &mut r);
            let fw = (r.right - r.left).min(w * 9 / 10);
            let fh = (r.bottom - r.top).min(h * 9 / 10);
            let _ = SetWindowPos(
                hwnd,
                None,
                x + (w - fw) / 2,
                y + (h - fh) / 2,
                fw,
                fh,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    fn set_minimized(&self, minimized: bool) {
        if self.is_open() {
            unsafe {
                let _ = ShowWindow(
                    self.hwnd(),
                    if minimized { SW_MINIMIZE } else { SW_RESTORE },
                );
            }
        }
    }

    fn has_focus(&self) -> bool {
        self.is_open() && unsafe { GetForegroundWindow() } == self.hwnd()
    }

    fn native_id(&self) -> u64 {
        if self.is_open() {
            self.hwnd().0 as u64
        } else {
            0
        }
    }

    fn focus(&self) {
        unsafe {
            let _ = SetForegroundWindow(self.hwnd());
        }
    }

    fn close(&self) {
        if self.is_open() {
            unsafe {
                let _ = DestroyWindow(self.hwnd());
            }
        }
    }
}
