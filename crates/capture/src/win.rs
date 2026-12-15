//! Windows capture: DXGI Desktop Duplication → BGRA→NV12 conversion and
//! scaling on the GPU (D3D11 video processor) → NV12 texture for the encoder.
//! No CPU copies anywhere.
//!
//! Every Windows media component (capture, encoder, decoder, presenter) uses
//! the one D3D11 device from [`d3d`], so textures move between them without
//! copies or cross-device synchronisation.

use std::mem::ManuallyDrop;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ::windows::Win32::Foundation::{HMODULE, RECT};
use ::windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use ::windows::Win32::Graphics::Direct3D11::*;
use ::windows::Win32::Graphics::Dxgi::Common::*;
use ::windows::Win32::Graphics::Dxgi::*;
use ::windows::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, HMONITOR,
};
use ::windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use ::windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
};
use ::windows::core::{Interface, PCWSTR};
use tablex_proto::clock::now_us;

use super::*;

fn os(e: ::windows::core::Error) -> CaptureError {
    CaptureError::Os(e.to_string())
}

// ------------------------------------------------------------ shared device

/// The process-wide D3D11 device (on the adapter that drives the desktop).
pub struct D3d {
    pub adapter: IDXGIAdapter1,
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub video_device: ID3D11VideoDevice,
    pub video_context: ID3D11VideoContext,
}

// D3D11 devices are free-threaded and the immediate context is made
// thread-safe with `SetMultithreadProtected`.
unsafe impl Send for D3d {}
unsafe impl Sync for D3d {}

static DEVICE: OnceLock<Result<D3d, String>> = OnceLock::new();

pub fn d3d() -> Result<&'static D3d, CaptureError> {
    DEVICE
        .get_or_init(|| create_device().map_err(|e| format!("D3D11: {e}")))
        .as_ref()
        .map_err(|e| CaptureError::Os(e.clone()))
}

/// Name of the adapter that drives the desktop (for the self-test report).
pub fn gpu_name() -> Option<String> {
    let desc = unsafe { d3d().ok()?.adapter.GetDesc1().ok()? };
    let len = desc
        .Description
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(desc.Description.len());
    Some(String::from_utf16_lossy(&desc.Description[..len]))
}

fn create_device() -> ::windows::core::Result<D3d> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        // The adapter that owns the primary output (duplication must run there).
        let mut adapter = factory.EnumAdapters1(0)?;
        let mut i = 0;
        'outer: while let Ok(a) = factory.EnumAdapters1(i) {
            let mut j = 0;
            while let Ok(o) = a.EnumOutputs(j) {
                let d = o.GetDesc()?;
                if d.AttachedToDesktop.as_bool()
                    && d.DesktopCoordinates.left == 0
                    && d.DesktopCoordinates.top == 0
                {
                    adapter = a;
                    break 'outer;
                }
                j += 1;
            }
            i += 1;
        }
        let mut device = None;
        let mut context = None;
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
        let device = device.unwrap();
        let context = context.unwrap();
        let mt: ID3D11Multithread = context.cast()?;
        let _ = mt.SetMultithreadProtected(true);
        let video_device: ID3D11VideoDevice = device.cast()?;
        let video_context: ID3D11VideoContext = context.cast()?;
        Ok(D3d {
            adapter,
            device,
            context,
            video_device,
            video_context,
        })
    }
}

/// QueryPerformanceCounter ticks → `now_us()` clock.
pub fn qpc_to_now_us(qpc: i64) -> u64 {
    let (mut now, mut freq) = (0i64, 0i64);
    unsafe {
        let _ = QueryPerformanceCounter(&mut now);
        let _ = QueryPerformanceFrequency(&mut freq);
    }
    let age_us = ((now - qpc).max(0) as i128 * 1_000_000 / freq.max(1) as i128) as u64;
    now_us().saturating_sub(age_us)
}

// ------------------------------------------------------------ video processor

/// Colour conversion + scaling on the GPU's fixed-function video engine
/// (RGB↔NV12, any size to any size, crop and letterbox).
pub struct VideoConverter {
    input_space: DXGI_COLOR_SPACE_TYPE,
    output_space: DXGI_COLOR_SPACE_TYPE,
    rotation: D3D11_VIDEO_PROCESSOR_ROTATION,
    processor: Option<(
        ID3D11VideoProcessorEnumerator,
        ID3D11VideoProcessor,
        [u32; 4],
    )>,
}

unsafe impl Send for VideoConverter {}

impl VideoConverter {
    /// Desktop (sRGB) → NV12 BT.709 limited range, for the encoder.
    pub fn rgb_to_nv12() -> Self {
        Self::new(
            DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
        )
    }

    /// Decoded NV12 BT.709 → swap-chain RGB.
    pub fn nv12_to_rgb() -> Self {
        Self::new(
            DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
            DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
        )
    }

    fn new(input_space: DXGI_COLOR_SPACE_TYPE, output_space: DXGI_COLOR_SPACE_TYPE) -> Self {
        Self {
            input_space,
            output_space,
            rotation: D3D11_VIDEO_PROCESSOR_ROTATION_IDENTITY,
            processor: None,
        }
    }

    /// Clockwise rotation applied to the input (rotated monitors).
    pub fn set_rotation(&mut self, rotation: D3D11_VIDEO_PROCESSOR_ROTATION) {
        self.rotation = rotation;
    }

    /// Draws `src` of `input` (array slice `slice`) into `dst` of `output`;
    /// the rest of `output` is filled with black.
    #[allow(clippy::too_many_arguments)]
    pub fn blit(
        &mut self,
        d3d: &D3d,
        input: &ID3D11Texture2D,
        slice: u32,
        src: RECT,
        output: &ID3D11Texture2D,
        dst: RECT,
    ) -> ::windows::core::Result<()> {
        unsafe {
            let mut in_desc = D3D11_TEXTURE2D_DESC::default();
            input.GetDesc(&mut in_desc);
            let mut out_desc = D3D11_TEXTURE2D_DESC::default();
            output.GetDesc(&mut out_desc);
            let key = [
                in_desc.Width,
                in_desc.Height,
                out_desc.Width,
                out_desc.Height,
            ];
            let vc = &d3d.video_context;
            if self.processor.as_ref().map(|p| p.2) != Some(key) {
                let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                    InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                    InputFrameRate: DXGI_RATIONAL {
                        Numerator: 60,
                        Denominator: 1,
                    },
                    InputWidth: in_desc.Width,
                    InputHeight: in_desc.Height,
                    OutputFrameRate: DXGI_RATIONAL {
                        Numerator: 60,
                        Denominator: 1,
                    },
                    OutputWidth: out_desc.Width,
                    OutputHeight: out_desc.Height,
                    Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
                };
                let enumerator = d3d.video_device.CreateVideoProcessorEnumerator(&content)?;
                let processor = d3d.video_device.CreateVideoProcessor(&enumerator, 0)?;
                vc.VideoProcessorSetStreamFrameFormat(
                    &processor,
                    0,
                    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                );
                vc.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
                if let Ok(vc1) = vc.cast::<ID3D11VideoContext1>() {
                    vc1.VideoProcessorSetStreamColorSpace1(&processor, 0, self.input_space);
                    vc1.VideoProcessorSetOutputColorSpace1(&processor, self.output_space);
                }
                let black = D3D11_VIDEO_COLOR {
                    Anonymous: D3D11_VIDEO_COLOR_0 {
                        RGBA: D3D11_VIDEO_COLOR_RGBA {
                            R: 0.0,
                            G: 0.0,
                            B: 0.0,
                            A: 1.0,
                        },
                    },
                };
                vc.VideoProcessorSetOutputBackgroundColor(&processor, false, &black);
                self.processor = Some((enumerator, processor, key));
            }
            let (enumerator, processor, _) = self.processor.as_ref().unwrap();

            let in_view_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV {
                        MipSlice: 0,
                        ArraySlice: slice,
                    },
                },
            };
            let mut in_view = None;
            d3d.video_device.CreateVideoProcessorInputView(
                input,
                enumerator,
                &in_view_desc,
                Some(&mut in_view),
            )?;
            let out_view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                },
            };
            let mut out_view = None;
            d3d.video_device.CreateVideoProcessorOutputView(
                output,
                enumerator,
                &out_view_desc,
                Some(&mut out_view),
            )?;

            vc.VideoProcessorSetStreamRotation(
                processor,
                0,
                self.rotation != D3D11_VIDEO_PROCESSOR_ROTATION_IDENTITY,
                self.rotation,
            );
            vc.VideoProcessorSetStreamSourceRect(processor, 0, true, Some(&src));
            vc.VideoProcessorSetStreamDestRect(processor, 0, true, Some(&dst));
            vc.VideoProcessorSetOutputTargetRect(processor, false, None);
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(in_view),
                ..Default::default()
            };
            let result = vc.VideoProcessorBlt(
                processor,
                out_view.as_ref().unwrap(),
                0,
                std::slice::from_ref(&stream),
            );
            ManuallyDrop::drop(&mut stream.pInputSurface);
            result
        }
    }
}

pub fn full_rect(w: u32, h: u32) -> RECT {
    RECT {
        left: 0,
        top: 0,
        right: w as i32,
        bottom: h as i32,
    }
}

/// Ring of NV12 textures the converter writes into and the encoder reads.
struct Nv12Pool {
    textures: Vec<ID3D11Texture2D>,
    next: usize,
}

impl Nv12Pool {
    fn new(d3d: &D3d, width: u32, height: u32, count: usize) -> Result<Self, CaptureError> {
        let mut desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut textures = Vec::with_capacity(count);
        for _ in 0..count {
            let mut t = None;
            let made = unsafe { d3d.device.CreateTexture2D(&desc, None, Some(&mut t)) };
            if made.is_err() && desc.BindFlags != D3D11_BIND_RENDER_TARGET.0 as u32 {
                // Some drivers reject VIDEO_ENCODER binding; encoders accept render targets too.
                desc.BindFlags = D3D11_BIND_RENDER_TARGET.0 as u32;
                unsafe { d3d.device.CreateTexture2D(&desc, None, Some(&mut t)) }.map_err(os)?;
            } else {
                made.map_err(os)?;
            }
            textures.push(t.unwrap());
        }
        Ok(Self { textures, next: 0 })
    }

    fn next(&mut self) -> ID3D11Texture2D {
        let t = self.textures[self.next].clone();
        self.next = (self.next + 1) % self.textures.len();
        t
    }
}

fn raise_thread_priority() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
    }
}

// ------------------------------------------------------------ outputs

struct Output {
    output: IDXGIOutput1,
    desc: DXGI_OUTPUT_DESC,
    same_adapter: bool,
}

pub(crate) fn display_rect(id: u32) -> Option<[f64; 4]> {
    let list = outputs().ok()?;
    let r = list.get(id as usize)?.desc.DesktopCoordinates;
    Some([
        r.left as f64,
        r.top as f64,
        (r.right - r.left) as f64,
        (r.bottom - r.top) as f64,
    ])
}

/// Pixels per point of a monitor (1.5 at 150%).
fn monitor_scale(monitor: HMONITOR) -> f32 {
    let (mut x, mut y) = (96u32, 96u32);
    unsafe {
        let _ = ::windows::Win32::UI::HiDpi::GetDpiForMonitor(
            monitor,
            ::windows::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI,
            &mut x,
            &mut y,
        );
    }
    x.max(96) as f32 / 96.0
}

fn outputs() -> Result<Vec<Output>, CaptureError> {
    let d3d = d3d()?;
    let mut list = Vec::new();
    unsafe {
        let ours = d3d.adapter.GetDesc1().map_err(os)?.AdapterLuid;
        let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(os)?;
        let mut i = 0;
        while let Ok(adapter) = factory.EnumAdapters1(i) {
            let luid = adapter.GetDesc1().map_err(os)?.AdapterLuid;
            let mut j = 0;
            while let Ok(o) = adapter.EnumOutputs(j) {
                let desc = o.GetDesc().map_err(os)?;
                if desc.AttachedToDesktop.as_bool() {
                    list.push(Output {
                        output: o.cast().map_err(os)?,
                        desc,
                        same_adapter: luid.LowPart == ours.LowPart
                            && luid.HighPart == ours.HighPart,
                    });
                }
                j += 1;
            }
            i += 1;
        }
    }
    Ok(list)
}

fn refresh_hz(device_name: &[u16; 32]) -> f32 {
    let mut mode = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    let ok = unsafe {
        EnumDisplaySettingsW(
            PCWSTR(device_name.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut mode,
        )
    };
    if ok.as_bool() && mode.dmDisplayFrequency > 1 {
        mode.dmDisplayFrequency as f32
    } else {
        60.0
    }
}

// ------------------------------------------------------------ duplication

/// `DuplicateOutput1` (works with HDR desktops and per-monitor-DPI-aware
/// processes, asks for 8-bit BGRA) with a fallback for older Windows.
fn duplicate(
    output: &IDXGIOutput1,
    device: &ID3D11Device,
) -> ::windows::core::Result<IDXGIOutputDuplication> {
    unsafe {
        if let Ok(o5) = output.cast::<IDXGIOutput5>() {
            if let Ok(d) = o5.DuplicateOutput1(device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM]) {
                return Ok(d);
            }
        }
        output.DuplicateOutput(device)
    }
}

/// The duplicated image is in the panel's native orientation; rotate it back
/// so the remote side sees the desktop upright.
/// NOTE: mapping still to be confirmed on a physically rotated monitor.
fn rotation_for(mode: DXGI_MODE_ROTATION) -> D3D11_VIDEO_PROCESSOR_ROTATION {
    match mode {
        DXGI_MODE_ROTATION_ROTATE90 => D3D11_VIDEO_PROCESSOR_ROTATION_270,
        DXGI_MODE_ROTATION_ROTATE180 => D3D11_VIDEO_PROCESSOR_ROTATION_180,
        DXGI_MODE_ROTATION_ROTATE270 => D3D11_VIDEO_PROCESSOR_ROTATION_90,
        _ => D3D11_VIDEO_PROCESSOR_ROTATION_IDENTITY,
    }
}

/// Copy of the desktop image, for drivers that cannot read the duplicated
/// surface directly with the video processor.
fn copy_target(d3d: &D3d, like: &ID3D11Texture2D) -> Option<ID3D11Texture2D> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { like.GetDesc(&mut desc) };
    desc.Usage = D3D11_USAGE_DEFAULT;
    desc.BindFlags = (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32;
    desc.CPUAccessFlags = 0;
    desc.MiscFlags = 0;
    let mut t = None;
    unsafe { d3d.device.CreateTexture2D(&desc, None, Some(&mut t)) }.ok()?;
    t
}

struct SendBox<T>(T);
unsafe impl<T> Send for SendBox<T> {}

pub struct DesktopDuplication {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl DesktopDuplication {
    pub fn new() -> Result<Self, CaptureError> {
        d3d()?;
        Ok(Self {
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
        })
    }
}

impl ScreenCapturer for DesktopDuplication {
    fn displays(&self) -> Result<Vec<DisplayInfo>, CaptureError> {
        Ok(outputs()?
            .iter()
            .enumerate()
            .map(|(i, o)| {
                let r = o.desc.DesktopCoordinates;
                let scale = monitor_scale(o.desc.Monitor);
                DisplayInfo {
                    id: i as u32,
                    name: format!("Monitor {}", i + 1),
                    width: (r.right - r.left) as u32,
                    height: (r.bottom - r.top) as u32,
                    refresh_hz: refresh_hz(&o.desc.DeviceName),
                    primary: r.left == 0 && r.top == 0,
                    x: (r.left as f32 / scale).round() as i32,
                    y: (r.top as f32 / scale).round() as i32,
                    scale,
                    virtual_display: false,
                }
            })
            .collect())
    }

    fn start(
        &mut self,
        params: &StreamParams,
        mut on_frame: Box<dyn FnMut(GpuFrame) + Send>,
    ) -> Result<(), CaptureError> {
        self.stop();
        let d3d = d3d()?;
        let list = outputs()?;
        let out = list
            .into_iter()
            .nth(params.display_id as usize)
            .ok_or(CaptureError::NoSuchDisplay(params.display_id))?;
        if !out.same_adapter {
            return Err(CaptureError::Os(
                "este monitor está ligado a outra GPU (ainda não suportado)".into(),
            ));
        }
        // Created here so errors (unsupported, secure desktop…) surface immediately.
        let dup = duplicate(&out.output, &d3d.device).map_err(os)?;
        let mut pool = Nv12Pool::new(d3d, params.width, params.height, 6)?;
        let (width, height, display_id) = (params.width, params.height, params.display_id);
        let stop = Arc::new(AtomicBool::new(false));
        self.stop = stop.clone();
        let state = SendBox((out.output, dup));
        self.thread = Some(
            std::thread::Builder::new()
                .name("tablex-capture".into())
                .spawn(move || {
                    let SendBox((output, mut dup)) = state;
                    raise_thread_priority();
                    let mut conv = VideoConverter::rgb_to_nv12();
                    // Set when the driver refuses the duplicated surface as video input.
                    let mut copy: Option<ID3D11Texture2D> = None;
                    let mut copy_mode = false;
                    while !stop.load(Ordering::Relaxed) {
                        conv.set_rotation(rotation_for(unsafe { dup.GetDesc() }.Rotation));
                        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
                        let mut resource = None;
                        match unsafe { dup.AcquireNextFrame(100, &mut info, &mut resource) } {
                            Ok(()) => {}
                            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => continue,
                            Err(e) => {
                                // Mode change, UAC/secure desktop, fullscreen app switch…
                                tracing_like(&format!("duplication lost ({e}), reopening"));
                                drop(dup);
                                loop {
                                    if stop.load(Ordering::Relaxed) {
                                        return;
                                    }
                                    std::thread::sleep(Duration::from_millis(200));
                                    if let Ok(d) = duplicate(&output, &d3d.device) {
                                        dup = d;
                                        break;
                                    }
                                }
                                continue;
                            }
                        }
                        // Pointer-only updates carry no new image.
                        if info.LastPresentTime == 0 {
                            let _ = unsafe { dup.ReleaseFrame() };
                            continue;
                        }
                        let capture_us = qpc_to_now_us(info.LastPresentTime);
                        let target = pool.next();
                        let converted = resource
                            .and_then(|r| r.cast::<ID3D11Texture2D>().ok())
                            .map(|tex| {
                                let mut desc = D3D11_TEXTURE2D_DESC::default();
                                unsafe { tex.GetDesc(&mut desc) };
                                let src = full_rect(desc.Width, desc.Height);
                                let dst = full_rect(width, height);
                                if !copy_mode {
                                    let direct = conv.blit(d3d, &tex, 0, src, &target, dst);
                                    if direct.is_ok() {
                                        return direct;
                                    }
                                    tracing_like("video processor rejects the desktop surface; copying it first");
                                    copy_mode = true;
                                }
                                let fresh = copy.as_ref().is_none_or(|c| {
                                    let mut cd = D3D11_TEXTURE2D_DESC::default();
                                    unsafe { c.GetDesc(&mut cd) };
                                    cd.Width != desc.Width || cd.Height != desc.Height
                                });
                                if fresh {
                                    copy = copy_target(d3d, &tex);
                                }
                                let Some(c) = &copy else {
                                    return Err(::windows::core::Error::from(::windows::Win32::Foundation::E_OUTOFMEMORY));
                                };
                                unsafe { d3d.context.CopyResource(c, &tex) };
                                conv.blit(d3d, c, 0, src, &target, dst)
                            });
                        unsafe {
                            d3d.context.Flush();
                            let _ = dup.ReleaseFrame();
                        }
                        match converted {
                            Some(Ok(())) => on_frame(GpuFrame {
                                display_id,
                                width,
                                height,
                                capture_us,
                                native: NativeSurface::D3D11 {
                                    texture: target,
                                    subresource: 0,
                                    keepalive: None,
                                },
                            }),
                            Some(Err(e)) => tracing_like(&format!("convert: {e}")),
                            None => {}
                        }
                    }
                })
                .map_err(|e| CaptureError::Os(e.to_string()))?,
        );
        Ok(())
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for DesktopDuplication {
    fn drop(&mut self) {
        ScreenCapturer::stop(self);
    }
}

/// This crate has no logger dependency; errors go to stderr.
fn tracing_like(msg: &str) {
    eprintln!("[tablex-capture] {msg}");
}

// ------------------------------------------------------------ test pattern

/// Synthetic "desktop": static background with text-like rows and a moving
/// block, rendered on the GPU and sent through the same converter as real
/// captures (for `tablex bench` and tests without a real display).
pub struct TestPattern {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl TestPattern {
    pub fn new() -> Self {
        Self {
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
        }
    }
}

const PATTERN_W: u32 = 1920;
const PATTERN_H: u32 = 1080;
const BLOCK: u32 = 160;

fn bgra_texture(
    d3d: &D3d,
    w: u32,
    h: u32,
    init: Option<&[u8]>,
) -> Result<ID3D11Texture2D, CaptureError> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let data = init.map(|d| D3D11_SUBRESOURCE_DATA {
        pSysMem: d.as_ptr().cast(),
        SysMemPitch: w * 4,
        SysMemSlicePitch: 0,
    });
    let mut t = None;
    unsafe {
        d3d.device
            .CreateTexture2D(&desc, data.as_ref().map(|d| d as *const _), Some(&mut t))
    }
    .map_err(os)?;
    Ok(t.unwrap())
}

fn background() -> Vec<u8> {
    let (w, h) = (PATTERN_W as usize, PATTERN_H as usize);
    let mut px = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) * 4;
            let text =
                (y % 28) < 12 && (x % 9) < 6 && ((x / 9 + y / 28) % 7 != 0) && x > 80 && x < 1400;
            let (r, g, b) = if text {
                (30, 30, 40)
            } else {
                (230, 232, 240 - (y * 40 / h) as u8)
            };
            px[i..i + 4].copy_from_slice(&[b, g, r, 255]);
        }
    }
    px
}

impl ScreenCapturer for TestPattern {
    fn displays(&self) -> Result<Vec<DisplayInfo>, CaptureError> {
        Ok(vec![DisplayInfo {
            id: 0,
            name: "Test pattern".into(),
            width: PATTERN_W,
            height: PATTERN_H,
            refresh_hz: 60.0,
            primary: true,
            x: 0,
            y: 0,
            scale: 1.0,
            virtual_display: false,
        }])
    }

    fn start(
        &mut self,
        params: &StreamParams,
        mut on_frame: Box<dyn FnMut(GpuFrame) + Send>,
    ) -> Result<(), CaptureError> {
        self.stop();
        let d3d = d3d()?;
        let bg = bgra_texture(d3d, PATTERN_W, PATTERN_H, Some(&background()))?;
        let work = bgra_texture(d3d, PATTERN_W, PATTERN_H, None)?;
        let mut pool = Nv12Pool::new(d3d, params.width, params.height, 6)?;
        let block: Vec<u8> = [0xE0u8, 0x4D, 0x7C, 0xFF].repeat((BLOCK * BLOCK) as usize);
        let (width, height, display_id) = (params.width, params.height, params.display_id);
        let interval = Duration::from_secs_f64(1.0 / params.fps.max(1) as f64);
        let stop = Arc::new(AtomicBool::new(false));
        self.stop = stop.clone();
        let textures = SendBox((bg, work));
        self.thread = Some(
            std::thread::Builder::new()
                .name("tablex-test-pattern".into())
                .spawn(move || {
                    let SendBox((bg, work)) = textures;
                    raise_thread_priority();
                    let mut conv = VideoConverter::rgb_to_nv12();
                    let start = Instant::now();
                    let mut n = 0u32;
                    while !stop.load(Ordering::Relaxed) {
                        let t = n as f32 / 60.0;
                        let x = ((t * 1.3).sin() * 0.5 + 0.5) * (PATTERN_W - BLOCK) as f32;
                        let y = ((t * 0.9).cos() * 0.5 + 0.5) * (PATTERN_H - BLOCK) as f32;
                        let bx = D3D11_BOX {
                            left: x as u32,
                            top: y as u32,
                            front: 0,
                            right: x as u32 + BLOCK,
                            bottom: y as u32 + BLOCK,
                            back: 1,
                        };
                        let capture_us = now_us();
                        let target = pool.next();
                        let result = unsafe {
                            d3d.context.CopyResource(&work, &bg);
                            d3d.context.UpdateSubresource(
                                &work,
                                0,
                                Some(&bx),
                                block.as_ptr().cast(),
                                BLOCK * 4,
                                0,
                            );
                            let r = conv.blit(
                                d3d,
                                &work,
                                0,
                                full_rect(PATTERN_W, PATTERN_H),
                                &target,
                                full_rect(width, height),
                            );
                            d3d.context.Flush();
                            r
                        };
                        match result {
                            Ok(()) => on_frame(GpuFrame {
                                display_id,
                                width,
                                height,
                                capture_us,
                                native: NativeSurface::D3D11 {
                                    texture: target,
                                    subresource: 0,
                                    keepalive: None,
                                },
                            }),
                            Err(e) => tracing_like(&format!("test pattern: {e}")),
                        }
                        n += 1;
                        let next = start + interval * n;
                        if let Some(wait) = next.checked_duration_since(Instant::now()) {
                            std::thread::sleep(wait);
                        }
                    }
                })
                .map_err(|e| CaptureError::Os(e.to_string()))?,
        );
        Ok(())
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for TestPattern {
    fn drop(&mut self) {
        ScreenCapturer::stop(self);
    }
}
