//! Metal presenter on a CAMetalLayer with display sync disabled. The decoded
//! NV12 IOSurface is wrapped as two Metal textures (no copy) and converted to
//! RGB in a fragment shader.

use std::cell::Cell;
use std::ptr::{self, NonNull};
use std::sync::Arc;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationPresentationOptions, NSBackingStoreType, NSColor, NSScreen, NSView,
    NSWindow, NSWindowStyleMask,
};
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_video::{
    CVMetalTexture, CVMetalTextureCache, CVMetalTextureGetTexture, CVPixelBuffer,
    CVPixelBufferGetHeightOfPlane, CVPixelBufferGetWidthOfPlane,
};
use objc2_foundation::NSString;
use objc2_metal::{
    MTLClearColor, MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue,
    MTLCreateSystemDefaultDevice, MTLDevice, MTLDrawable, MTLLibrary, MTLLoadAction,
    MTLPixelFormat, MTLPrimitiveType, MTLRenderCommandEncoder, MTLRenderPassDescriptor,
    MTLRenderPipelineDescriptor, MTLRenderPipelineState, MTLStoreAction, MTLViewport,
};
use objc2_quartz_core::{CAMetalDrawable, CAMetalLayer};

use super::*;
use tablex_capture::NativeSurface;

const SHADER: &str = r#"
#include <metal_stdlib>
using namespace metal;
struct V { float4 pos [[position]]; float2 uv; };
// region = (u0, v0, du, dv): the visible part of the texture (zoom).
vertex V vs(uint id [[vertex_id]], constant float4 &region [[buffer(0)]]) {
    float2 p = float2((id << 1) & 2, id & 2);
    V o;
    o.pos = float4(p * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    o.uv = region.xy + p * region.zw;
    return o;
}
fragment float4 fs(V in [[stage_in]],
                   texture2d<float> luma [[texture(0)]],
                   texture2d<float> chroma [[texture(1)]]) {
    constexpr sampler s(filter::linear, address::clamp_to_edge);
    // BT.709, video range.
    float y = (luma.sample(s, in.uv).r - 16.0 / 255.0) * (255.0 / 219.0);
    float2 c = (chroma.sample(s, in.uv).rg - 128.0 / 255.0) * (255.0 / 224.0);
    float3 rgb = float3(y + 1.5748 * c.y,
                        y - 0.1873 * c.x - 0.4681 * c.y,
                        y + 1.8556 * c.x);
    return float4(saturate(rgb), 1.0);
}
"#;

fn err(e: impl std::fmt::Display) -> RenderError {
    RenderError::Os(e.to_string())
}

// ------------------------------------------------------------------ window

struct Window {
    window: Retained<NSWindow>,
    controls: Arc<ViewControls>,
    /// Frame and style before entering fullscreen.
    saved: Cell<Option<(CGRect, NSWindowStyleMask)>>,
    mtm: MainThreadMarker,
    /// Remote cursor shape, and whether it is currently applied.
    cursor: std::cell::RefCell<Option<Retained<objc2_app_kit::NSCursor>>>,
    cursor_applied: Cell<bool>,
}

/// RGBA → NSCursor (sized in points, so Retina images stay sharp).
fn make_cursor(c: &Cursor) -> Option<Retained<objc2_app_kit::NSCursor>> {
    use objc2::AnyThread;
    use objc2_app_kit::{NSBitmapImageRep, NSCursor, NSDeviceRGBColorSpace, NSImage};
    use objc2_foundation::{NSPoint, NSSize};
    if c.width == 0 || c.height == 0 || c.rgba.len() != (c.width * c.height * 4) as usize {
        return None;
    }
    unsafe {
        let rep = NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            ptr::null_mut(),
            c.width as isize,
            c.height as isize,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            (c.width * 4) as isize,
            32,
        )?;
        let data = rep.bitmapData();
        if data.is_null() {
            return None;
        }
        // NSBitmapImageRep expects premultiplied alpha.
        let dst = std::slice::from_raw_parts_mut(data, c.rgba.len());
        for (d, s) in dst.chunks_exact_mut(4).zip(c.rgba.chunks_exact(4)) {
            let a = s[3] as u32;
            d[0] = (s[0] as u32 * a / 255) as u8;
            d[1] = (s[1] as u32 * a / 255) as u8;
            d[2] = (s[2] as u32 * a / 255) as u8;
            d[3] = s[3];
        }
        let scale = c.scale.max(1.0) as f64;
        let size = NSSize::new(c.width as f64 / scale, c.height as f64 / scale);
        let image = NSImage::initWithSize(NSImage::alloc(), size);
        image.addRepresentation(&rep);
        let hot = NSPoint::new(c.hot_x as f64 / scale, c.hot_y as f64 / scale);
        Some(NSCursor::initWithImage_hotSpot(
            NSCursor::alloc(),
            &image,
            hot,
        ))
    }
}

pub fn raise_window(title: &str, activate: bool) -> bool {
    use objc2::runtime::{AnyObject, Bool};
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let app = NSApplication::sharedApplication(mtm);
    let Some(window) = app
        .windows()
        .iter()
        .find(|w| w.title().to_string() == title)
    else {
        return false;
    };
    unsafe {
        // NSStatusWindowLevel: above other apps' floating windows.
        let _: () = objc2::msg_send![&window, setLevel: 25isize];
        // CanJoinAllSpaces | FullScreenAuxiliary: shown on the current
        // Space, even over an app in full screen.
        let behavior: usize = (1 << 0) | (1 << 8);
        let _: () = objc2::msg_send![&window, setCollectionBehavior: behavior];
        window.orderFrontRegardless();
        if activate {
            let _: () = objc2::msg_send![&app, activateIgnoringOtherApps: Bool::YES];
            let _: () =
                objc2::msg_send![&window, makeKeyAndOrderFront: std::ptr::null::<AnyObject>()];
        }
    }
    true
}

pub fn frontmost_app() -> Option<String> {
    use objc2::runtime::AnyObject;
    unsafe {
        let ws: *mut AnyObject = objc2::msg_send![objc2::class!(NSWorkspace), sharedWorkspace];
        let app: *mut AnyObject = objc2::msg_send![ws, frontmostApplication];
        if app.is_null() {
            return None;
        }
        let name: *mut NSString = objc2::msg_send![app, localizedName];
        name.as_ref().map(|n| n.to_string())
    }
}

pub fn monitors() -> Vec<Monitor> {
    let Some(mtm) = MainThreadMarker::new() else {
        return vec![];
    };
    let h = primary_screen_height(mtm);
    NSScreen::screens(mtm)
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let f = s.frame();
            let scale = s.backingScaleFactor() as f32;
            let hz: isize = unsafe { objc2::msg_send![&s, maximumFramesPerSecond] };
            Monitor {
                id: screen_id(&s, i),
                power: Power::On,
                rect: Rect {
                    x: f.origin.x as f32,
                    y: (h - f.origin.y - f.size.height) as f32,
                    w: f.size.width as f32,
                    h: f.size.height as f32,
                },
                width: (f.size.width * scale as f64).round() as u32,
                height: (f.size.height * scale as f64).round() as u32,
                scale,
                refresh_hz: if hz > 0 { hz as f32 } else { 60.0 },
                primary: i == 0,
                native: [
                    f.origin.x as i32,
                    f.origin.y as i32,
                    f.size.width as i32,
                    f.size.height as i32,
                ],
            }
        })
        .collect()
}

/// CGDirectDisplayID of the screen (stable while it stays connected).
fn screen_id(s: &NSScreen, index: usize) -> String {
    let desc = s.deviceDescription();
    let key = NSString::from_str("NSScreenNumber");
    let number: Option<Retained<objc2::runtime::AnyObject>> =
        unsafe { objc2::msg_send![&desc, objectForKey: &*key] };
    match number {
        Some(n) => {
            let id: u32 = unsafe { objc2::msg_send![&n, unsignedIntValue] };
            format!("display{id}")
        }
        None => format!("screen{index}"),
    }
}

fn primary_screen_height(mtm: MainThreadMarker) -> f64 {
    NSScreen::screens(mtm)
        .firstObject()
        .map_or(0.0, |s| s.frame().size.height)
}

impl ViewerWindow for Window {
    fn is_open(&self) -> bool {
        // Minimized windows and hidden apps (Cmd-H) are not visible but
        // still open: only a closed window ends the session.
        self.window.isVisible()
            || self.window.isMiniaturized()
            || NSApplication::sharedApplication(self.mtm).isHidden()
    }

    fn is_active(&self) -> bool {
        self.window.isVisible()
            && !self.window.isMiniaturized()
            && NSApplication::sharedApplication(self.mtm).isActive()
    }

    fn is_fullscreen(&self) -> bool {
        let saved = self.saved.get();
        saved.is_some()
    }

    fn set_fullscreen(&self, fullscreen: bool) {
        let app = NSApplication::sharedApplication(self.mtm);
        match (fullscreen, self.saved.get()) {
            (true, None) => {
                let Some(screen) = self.window.screen() else {
                    return;
                };
                self.saved
                    .set(Some((self.window.frame(), self.window.styleMask())));
                // Our own borderless fullscreen (not a macOS Space) so the
                // floating toolbar stays on top, exactly like on Windows.
                self.window.setStyleMask(NSWindowStyleMask::Borderless);
                self.window.setFrame_display(screen.frame(), true);
                app.setPresentationOptions(
                    NSApplicationPresentationOptions::AutoHideDock
                        | NSApplicationPresentationOptions::AutoHideMenuBar,
                );
            }
            (false, Some((frame, style))) => {
                self.saved.set(None);
                self.window.setStyleMask(style);
                self.window.setFrame_display(frame, true);
                app.setPresentationOptions(NSApplicationPresentationOptions::Default);
            }
            _ => {}
        }
        self.window.makeKeyAndOrderFront(None);
        self.controls.invalidate();
    }

    fn frame(&self) -> Option<Rect> {
        let content = self.window.contentRectForFrameRect(self.window.frame());
        let h = primary_screen_height(self.mtm);
        Some(Rect {
            x: content.origin.x as f32,
            y: (h - content.origin.y - content.size.height) as f32,
            w: content.size.width as f32,
            h: content.size.height as f32,
        })
    }

    fn cursor(&self) -> Option<(f32, f32)> {
        let p = objc2_app_kit::NSEvent::mouseLocation();
        let h = primary_screen_height(self.mtm);
        Some((p.x as f32, (h - p.y) as f32))
    }

    fn set_cursor(&self, cursor: Option<&Cursor>) {
        *self.cursor.borrow_mut() = cursor.and_then(make_cursor);
        self.cursor_applied.set(false);
        self.refresh_cursor();
    }

    fn refresh_cursor(&self) {
        let inside = match (self.cursor(), self.frame()) {
            (Some((x, y)), Some(f)) => {
                self.is_active() && x >= f.x && x < f.x + f.w && y >= f.y && y < f.y + f.h
            }
            _ => false,
        };
        match &*self.cursor.borrow() {
            Some(c) if inside => {
                c.set();
                self.cursor_applied.set(true);
            }
            _ if self.cursor_applied.get() => {
                objc2_app_kit::NSCursor::arrowCursor().set();
                self.cursor_applied.set(false);
            }
            _ => {}
        }
    }

    fn place_on(&self, monitor: &Monitor) {
        if self.saved.get().is_some() {
            return; // full screen: leave it where it is
        }
        let [x, y, w, h] = monitor.native.map(f64::from);
        let size = self.window.frame().size;
        let (fw, fh) = (size.width.min(w * 0.9), size.height.min(h * 0.9));
        let frame = CGRect::new(
            CGPoint::new(x + (w - fw) / 2.0, y + (h - fh) / 2.0),
            CGSize::new(fw, fh),
        );
        self.window.setFrame_display(frame, true);
    }

    fn set_minimized(&self, minimized: bool) {
        if minimized {
            self.window.miniaturize(None);
        } else {
            self.window.deminiaturize(None);
        }
    }

    fn has_focus(&self) -> bool {
        self.window.isKeyWindow() && NSApplication::sharedApplication(self.mtm).isActive()
    }

    fn focus(&self) {
        NSApplication::sharedApplication(self.mtm).activate();
        self.window.makeKeyAndOrderFront(None);
    }

    fn close(&self) {
        if self.is_fullscreen() {
            self.set_fullscreen(false);
        }
        self.window.close();
    }
}

pub fn open(
    title: &str,
    width: u32,
    height: u32,
    controls: Arc<ViewControls>,
) -> Result<Viewer, RenderError> {
    let mtm = MainThreadMarker::new().ok_or(RenderError::NotMainThread)?;

    let device = MTLCreateSystemDefaultDevice().ok_or_else(|| err("no Metal device"))?;
    let layer = CAMetalLayer::new();
    layer.setDevice(Some(&device));
    layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
    layer.setFramebufferOnly(true);
    // Present immediately instead of waiting for vblank (tearing allowed).
    layer.setDisplaySyncEnabled(false);
    layer.setMaximumDrawableCount(2);
    layer.setAllowsNextDrawableTimeout(false);

    // Window at half the remote size in points (≈ native pixels on Retina).
    let size = CGSize::new((width / 2).max(640) as f64, (height / 2).max(360) as f64);
    let rect = CGRect::new(CGPoint::new(0.0, 0.0), size);
    let style = NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Resizable
        | NSWindowStyleMask::Miniaturizable;
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            rect,
            style,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&NSString::from_str(title));
    window.setBackgroundColor(Some(&NSColor::blackColor()));
    let view = NSView::initWithFrame(NSView::alloc(mtm), rect);
    view.setWantsLayer(true);
    view.setLayer(Some(&layer));
    layer.setContentsScale(window.backingScaleFactor());
    window.setContentView(Some(&view));
    window.center();
    window.makeKeyAndOrderFront(None);

    let presenter = MetalPresenter::new(device, layer, controls.clone())?;
    let window = Window {
        window,
        controls: controls.clone(),
        saved: Cell::new(None),
        mtm,
        cursor: Default::default(),
        cursor_applied: Cell::new(false),
    };
    // Our cursor stays put while the mouse moves inside the window.
    window.window.disableCursorRects();
    Ok(Viewer {
        window: Box::new(window),
        presenter: Box::new(presenter),
        controls,
    })
}

// --------------------------------------------------------------- presenter

pub struct MetalPresenter {
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    pipeline: Retained<ProtocolObject<dyn MTLRenderPipelineState>>,
    cache: CFRetained<CVMetalTextureCache>,
    layer: Retained<CAMetalLayer>,
    controls: Arc<ViewControls>,
    last: Option<(CFRetained<CVPixelBuffer>, u32, u32)>,
    /// Keeps the textures of recent frames alive while the GPU uses them.
    in_flight: Vec<[CFRetained<CVMetalTexture>; 2]>,
}

// Metal objects and CAMetalLayer drawables may be used from any thread; the
// presenter is only used from the decode thread.
unsafe impl Send for MetalPresenter {}

impl MetalPresenter {
    fn new(
        device: Retained<ProtocolObject<dyn MTLDevice>>,
        layer: Retained<CAMetalLayer>,
        controls: Arc<ViewControls>,
    ) -> Result<Self, RenderError> {
        let library = device
            .newLibraryWithSource_options_error(&NSString::from_str(SHADER), None)
            .map_err(|e| err(e.localizedDescription()))?;
        let vs = library
            .newFunctionWithName(&NSString::from_str("vs"))
            .ok_or_else(|| err("vs"))?;
        let fs = library
            .newFunctionWithName(&NSString::from_str("fs"))
            .ok_or_else(|| err("fs"))?;
        let desc = MTLRenderPipelineDescriptor::new();
        desc.setVertexFunction(Some(&vs));
        desc.setFragmentFunction(Some(&fs));
        unsafe { desc.colorAttachments().objectAtIndexedSubscript(0) }
            .setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        let pipeline = device
            .newRenderPipelineStateWithDescriptor_error(&desc)
            .map_err(|e| err(e.localizedDescription()))?;
        let queue = device
            .newCommandQueue()
            .ok_or_else(|| err("no command queue"))?;

        let mut cache: *mut CVMetalTextureCache = ptr::null_mut();
        let status = unsafe {
            CVMetalTextureCache::create(None, None, &device, None, NonNull::from(&mut cache))
        };
        if status != 0 || cache.is_null() {
            return Err(err(format!("CVMetalTextureCacheCreate failed ({status})")));
        }
        let cache = unsafe { CFRetained::from_raw(NonNull::new_unchecked(cache)) };
        Ok(Self {
            device,
            queue,
            pipeline,
            cache,
            layer,
            controls,
            last: None,
            in_flight: Vec::new(),
        })
    }

    fn plane(
        &self,
        pb: &CVPixelBuffer,
        plane: usize,
        format: MTLPixelFormat,
    ) -> Result<CFRetained<CVMetalTexture>, RenderError> {
        let w = CVPixelBufferGetWidthOfPlane(pb, plane);
        let h = CVPixelBufferGetHeightOfPlane(pb, plane);
        let mut tex: *mut CVMetalTexture = ptr::null_mut();
        let status = unsafe {
            CVMetalTextureCache::create_texture_from_image(
                None,
                &self.cache,
                pb,
                None,
                format,
                w,
                h,
                plane,
                NonNull::from(&mut tex),
            )
        };
        if status != 0 || tex.is_null() {
            return Err(err(format!(
                "CVMetalTextureCacheCreateTextureFromImage failed ({status})"
            )));
        }
        Ok(unsafe { CFRetained::from_raw(NonNull::new_unchecked(tex)) })
    }

    fn draw(&mut self, pb: &CVPixelBuffer, fw: u32, fh: u32) -> Result<(), RenderError> {
        let luma = self.plane(pb, 0, MTLPixelFormat::R8Unorm)?;
        let chroma = self.plane(pb, 1, MTLPixelFormat::RG8Unorm)?;

        // Match the drawable to the layer's current pixel size.
        let bounds = self.layer.bounds();
        let scale = self.layer.contentsScale();
        let (dw, dh) = (
            (bounds.size.width * scale).max(1.0),
            (bounds.size.height * scale).max(1.0),
        );
        if self.layer.drawableSize() != CGSize::new(dw, dh) {
            self.layer.setDrawableSize(CGSize::new(dw, dh));
        }
        let Some(drawable) = self.layer.nextDrawable() else {
            return Ok(());
        };

        let (vp, region) = fit(
            (fw as f64, fh as f64),
            (dw, dh),
            self.controls.zoom() as f64,
        );
        let viewport = MTLViewport {
            originX: vp[0],
            originY: vp[1],
            width: vp[2],
            height: vp[3],
            znear: 0.0,
            zfar: 1.0,
        };

        let pass = MTLRenderPassDescriptor::new();
        let att = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
        att.setTexture(Some(&drawable.texture()));
        att.setLoadAction(MTLLoadAction::Clear);
        att.setClearColor(MTLClearColor {
            red: 0.0,
            green: 0.0,
            blue: 0.0,
            alpha: 1.0,
        });
        att.setStoreAction(MTLStoreAction::Store);

        let cmd = self
            .queue
            .commandBuffer()
            .ok_or_else(|| err("no command buffer"))?;
        let enc = cmd
            .renderCommandEncoderWithDescriptor(&pass)
            .ok_or_else(|| err("no encoder"))?;
        enc.setRenderPipelineState(&self.pipeline);
        enc.setViewport(viewport);
        unsafe {
            enc.setVertexBytes_length_atIndex(
                NonNull::new_unchecked(region.as_ptr() as *mut std::ffi::c_void),
                std::mem::size_of_val(&region),
                0,
            );
            enc.setFragmentTexture_atIndex(CVMetalTextureGetTexture(&luma).as_deref(), 0);
            enc.setFragmentTexture_atIndex(CVMetalTextureGetTexture(&chroma).as_deref(), 1);
            enc.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 3);
        }
        enc.endEncoding();
        let drawable: Retained<ProtocolObject<dyn MTLDrawable>> =
            ProtocolObject::from_retained(drawable);
        cmd.presentDrawable(&drawable);
        cmd.commit();

        self.in_flight.push([luma, chroma]);
        if self.in_flight.len() > 3 {
            self.in_flight.remove(0);
        }
        let _ = &self.device;
        Ok(())
    }
}

impl Presenter for MetalPresenter {
    fn present(&mut self, frame: DecodedFrame) -> Result<(), RenderError> {
        let NativeSurface::PixelBuffer(pb) = frame.native else {
            return Err(err("Metal presenter needs a CVPixelBuffer"));
        };
        self.controls.take_dirty();
        self.draw(&pb, frame.width, frame.height)?;
        self.last = Some((pb, frame.width, frame.height));
        Ok(())
    }

    fn redraw(&mut self) -> Result<(), RenderError> {
        if let Some((pb, w, h)) = self.last.clone() {
            self.draw(&pb, w, h)?;
        }
        Ok(())
    }
}
