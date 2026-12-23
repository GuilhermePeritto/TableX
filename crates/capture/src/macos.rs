//! ScreenCaptureKit capturer.
//!
//! Frames arrive as IOSurface-backed NV12 (`420v`) pixel buffers, already
//! scaled on the GPU, and go to the encoder without touching the CPU. Idle
//! frames (nothing changed on screen) are dropped here.

use crate::virtual_display::Mode;
use std::sync::Mutex;
use std::sync::mpsc;
use std::time::Duration;

use block2::RcBlock;
use dispatch2::{DispatchQoS, DispatchQueue, DispatchRetained, GlobalQueueIdentifier};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::{
    CGDisplayCopyDisplayMode, CGDisplayMode, CGGetActiveDisplayList, CGMainDisplayID,
};
use objc2_core_media::{CMClock, CMSampleBuffer, CMTime, CMTimeFlags};
use objc2_core_video::{CVPixelBuffer, CVPixelBufferGetHeight, CVPixelBufferGetWidth};
use objc2_foundation::{
    NSArray, NSDictionary, NSError, NSNumber, NSObject, NSObjectProtocol, NSString,
};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCFrameStatus, SCShareableContent, SCStream, SCStreamConfiguration,
    SCStreamDelegate, SCStreamFrameInfoStatus, SCStreamOutput, SCStreamOutputType,
};

use super::*;

/// `kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange`: native input of the
/// hardware encoder, so no conversion happens anywhere.
const PIXEL_FORMAT_NV12: u32 = u32::from_be_bytes(*b"420v");

pub struct ScreenCaptureKit {
    stream: Option<Retained<SCStream>>,
    // Keeps the output object and queue alive while the stream runs.
    _output: Option<Retained<StreamOutput>>,
    _queue: Option<DispatchRetained<DispatchQueue>>,
}

// SCStream and its output are thread-safe; they are only owned here.
unsafe impl Send for ScreenCaptureKit {}

impl ScreenCaptureKit {
    pub fn new() -> Result<Self, CaptureError> {
        Ok(Self {
            stream: None,
            _output: None,
            _queue: None,
        })
    }
}

fn os_err(e: &NSError) -> CaptureError {
    let msg = e.localizedDescription().to_string();
    // SCStreamErrorUserDeclined = -3801
    if e.code() == -3801 {
        CaptureError::PermissionDenied
    } else {
        CaptureError::Os(msg)
    }
}

/// Lists displays through CoreGraphics (no permission prompt needed).
pub(crate) fn display_rect(id: u32) -> Option<[f64; 4]> {
    let r = objc2_core_graphics::CGDisplayBounds(id);
    (r.size.width > 0.0).then_some([r.origin.x, r.origin.y, r.size.width, r.size.height])
}

/// Pixels and refresh rate of a display: what macOS says; for a screen of
/// ours, how it was created; else its size on the desktop. `None`: it has no
/// size at all (being connected or removed right now) and cannot be shared.
fn display_mode(told: Option<Mode>, ours: Option<Mode>, rect: Option<[f64; 4]>) -> Option<Mode> {
    told.filter(|m| m.0 > 0 && m.1 > 0)
        .or(ours)
        .or(rect.map(|[_, _, w, h]| (w as usize, h as usize, 60.0)))
        .filter(|m| m.0 > 0 && m.1 > 0)
}

fn list_displays() -> Vec<DisplayInfo> {
    let mut ids = [0u32; 16];
    let mut count = 0u32;
    let err = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    if err.0 != 0 {
        return vec![];
    }
    let main = CGMainDisplayID();
    ids[..count as usize]
        .iter()
        .filter_map(|&id| {
            let mode = CGDisplayCopyDisplayMode(id);
            let told = mode.as_deref().map(|m| {
                let hz = CGDisplayMode::refresh_rate(Some(m));
                (
                    CGDisplayMode::pixel_width(Some(m)),
                    CGDisplayMode::pixel_height(Some(m)),
                    if hz > 0.0 { hz } else { 60.0 },
                )
            });
            let (w, h, hz) =
                display_mode(told, crate::virtual_display::own_mode(id), display_rect(id))?;
            let virt = crate::virtual_display::is_ours(id);
            let [x, y, bw, _] = display_rect(id).unwrap_or([0.0, 0.0, w as f64, 0.0]);
            Some(DisplayInfo {
                id,
                name: if id == main {
                    "Principal".into()
                } else if virt {
                    format!("Tela extra {id}")
                } else {
                    format!("Monitor {id}")
                },
                width: w as u32,
                height: h as u32,
                refresh_hz: hz as f32,
                primary: id == main,
                x: x as i32,
                y: y as i32,
                scale: if bw > 0.0 {
                    (w as f64 / bw) as f32
                } else {
                    1.0
                },
                virtual_display: virt,
            })
        })
        .collect()
}

/// Fetches the SCDisplay for a display id. A screen just created (extra
/// screens) can take a moment to show up in ScreenCaptureKit.
fn find_display(display_id: u32) -> Result<Retained<SCDisplay>, CaptureError> {
    let mut tries = 0;
    loop {
        match find_display_once(display_id) {
            Err(CaptureError::NoSuchDisplay(_)) if tries < 15 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(100));
            }
            other => return other,
        }
    }
}

fn find_display_once(display_id: u32) -> Result<Retained<SCDisplay>, CaptureError> {
    let (tx, rx) = mpsc::channel();
    let block = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            let result = if let Some(content) = unsafe { content.as_ref() } {
                let displays = unsafe { content.displays() };
                displays
                    .iter()
                    .find(|d| unsafe { d.displayID() } == display_id)
                    .ok_or(CaptureError::NoSuchDisplay(display_id))
            } else if let Some(e) = unsafe { error.as_ref() } {
                Err(os_err(e))
            } else {
                Err(CaptureError::Os("no shareable content".into()))
            };
            let _ = tx.send(result);
        },
    );
    unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&block) };
    rx.recv_timeout(Duration::from_secs(10))
        .map_err(|_| CaptureError::Os("timed out listing shareable content".into()))?
}

impl ScreenCapturer for ScreenCaptureKit {
    fn displays(&self) -> Result<Vec<DisplayInfo>, CaptureError> {
        Ok(list_displays())
    }

    fn start(
        &mut self,
        params: &StreamParams,
        on_frame: Box<dyn FnMut(GpuFrame) + Send>,
    ) -> Result<(), CaptureError> {
        self.stop();
        let display = find_display(params.display_id)?;

        let config = unsafe { SCStreamConfiguration::new() };
        unsafe {
            config.setWidth(params.width as usize);
            config.setHeight(params.height as usize);
            config.setPixelFormat(PIXEL_FORMAT_NV12);
            config.setMinimumFrameInterval(CMTime {
                value: 1,
                timescale: params.fps.max(1) as i32,
                flags: CMTimeFlags::Valid,
                epoch: 0,
            });
            // Smallest queue SCK allows: a frame never waits behind another.
            config.setQueueDepth(3);
            // The viewer draws the cursor locally (zero-latency mouse).
            config.setShowsCursor(false);
            config.setScalesToFit(true);
        }

        let filter = unsafe {
            SCContentFilter::initWithDisplay_excludingWindows(
                SCContentFilter::alloc(),
                &display,
                &NSArray::new(),
            )
        };

        let output = StreamOutput::new(params.display_id, on_frame);
        let stream = unsafe {
            SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &filter,
                &config,
                Some(ProtocolObject::from_ref(&*output)),
            )
        };

        // Serial queue at user-interactive QoS: frames are handled in order,
        // on a thread the scheduler favours.
        let target = DispatchQueue::global_queue(GlobalQueueIdentifier::QualityOfService(
            DispatchQoS::UserInteractive,
        ));
        let queue = DispatchQueue::new_with_target("tablex.capture", None, Some(&target));
        unsafe {
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(
                    ProtocolObject::from_ref(&*output),
                    SCStreamOutputType::Screen,
                    Some(&queue),
                )
                .map_err(|e| os_err(&e))?;
        }

        let (tx, rx) = mpsc::channel();
        let done = RcBlock::new(move |error: *mut NSError| {
            let _ = tx.send(unsafe { error.as_ref() }.map(os_err));
        });
        unsafe { stream.startCaptureWithCompletionHandler(Some(&done)) };
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(None) => {}
            Ok(Some(e)) => return Err(e),
            Err(_) => return Err(CaptureError::Os("timed out starting capture".into())),
        }

        self.stream = Some(stream);
        self._output = Some(output);
        self._queue = Some(queue);
        Ok(())
    }

    fn health(&self) -> Health {
        use std::sync::atomic::Ordering::Relaxed;
        match &self._output {
            Some(o) if o.ivars().stopped_by_user.load(Relaxed) => Health::StoppedByUser,
            Some(o) if o.ivars().interrupted.load(Relaxed) => Health::Interrupted,
            _ => Health::Running,
        }
    }

    fn stop(&mut self) {
        if let Some(stream) = self.stream.take() {
            let (tx, rx) = mpsc::channel::<()>();
            let done = RcBlock::new(move |_: *mut NSError| {
                let _ = tx.send(());
            });
            unsafe { stream.stopCaptureWithCompletionHandler(Some(&done)) };
            let _ = rx.recv_timeout(Duration::from_secs(2));
        }
        self._output = None;
        self._queue = None;
    }
}

impl Drop for ScreenCaptureKit {
    fn drop(&mut self) {
        self.stop();
    }
}

pub struct OutputIvars {
    display_id: u32,
    on_frame: Mutex<Box<dyn FnMut(GpuFrame) + Send>>,
    interrupted: std::sync::atomic::AtomicBool,
    stopped_by_user: std::sync::atomic::AtomicBool,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "TableXStreamOutput"]
    #[ivars = OutputIvars]
    pub struct StreamOutput;

    unsafe impl NSObjectProtocol for StreamOutput {}

    unsafe impl SCStreamOutput for StreamOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        unsafe fn did_output(
            &self,
            _stream: &SCStream,
            sample: &CMSampleBuffer,
            kind: SCStreamOutputType,
        ) {
            if kind == SCStreamOutputType::Screen {
                self.handle_frame(sample);
            }
        }
    }

    unsafe impl SCStreamDelegate for StreamOutput {
        #[unsafe(method(stream:didStopWithError:))]
        unsafe fn did_stop(&self, _stream: &SCStream, error: &NSError) {
            self.stopped(error);
        }
    }
);

/// SCStreamErrorUserStopped: "stop sharing" in the menu bar.
const USER_STOPPED: isize = -3817;

impl StreamOutput {
    fn stopped(&self, error: &NSError) {
        tracing::warn!(
            "screen capture of display {} stopped: {} ({})",
            self.ivars().display_id,
            error.localizedDescription(),
            error.code()
        );
        let flag = if error.code() == USER_STOPPED {
            &self.ivars().stopped_by_user
        } else {
            &self.ivars().interrupted
        };
        flag.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    fn new(display_id: u32, on_frame: Box<dyn FnMut(GpuFrame) + Send>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(OutputIvars {
            display_id,
            on_frame: Mutex::new(on_frame),
            interrupted: Default::default(),
            stopped_by_user: Default::default(),
        });
        unsafe { msg_send![super(this), init] }
    }

    fn handle_frame(&self, sample: &CMSampleBuffer) {
        if frame_status(sample) != Some(SCFrameStatus::Complete) {
            return; // idle / blank / suspended: nothing new to send
        }
        let Some(image) = (unsafe { sample.image_buffer() }) else {
            return;
        };
        // CVImageBuffer and CVPixelBuffer are the same CF type.
        let pixel_buffer: CFRetained<CVPixelBuffer> = image;
        let width = CVPixelBufferGetWidth(&pixel_buffer) as u32;
        let height = CVPixelBufferGetHeight(&pixel_buffer) as u32;

        let frame = GpuFrame {
            display_id: self.ivars().display_id,
            width,
            height,
            capture_us: capture_time_us(sample),
            native: NativeSurface::PixelBuffer(pixel_buffer),
        };
        if let Ok(mut cb) = self.ivars().on_frame.lock() {
            cb(frame);
        }
    }
}

fn frame_status(sample: &CMSampleBuffer) -> Option<SCFrameStatus> {
    let array = unsafe { sample.sample_attachments_array(false) }?;
    // CFArray<CFDictionary> is toll-free bridged to NSArray<NSDictionary>.
    let array: &NSArray<NSDictionary<NSString, NSNumber>> = unsafe {
        &*(CFRetained::as_ptr(&array).as_ptr() as *const NSArray<NSDictionary<NSString, NSNumber>>)
    };
    let attachments = array.firstObject()?;
    let status = attachments.objectForKey(unsafe { SCStreamFrameInfoStatus })?;
    Some(SCFrameStatus(status.integerValue()))
}

/// When the compositor produced the frame, on `tablex_proto::clock`. Uses the
/// sample's host-clock timestamp so capture delivery delay is measured too.
fn capture_time_us(sample: &CMSampleBuffer) -> u64 {
    let now = tablex_proto::clock::now_us();
    let pts = unsafe { sample.presentation_time_stamp() };
    if !pts.flags.contains(CMTimeFlags::Valid) {
        return now;
    }
    let host_now = unsafe { CMClock::host_time_clock().time() };
    let age = unsafe { host_now.seconds() - pts.seconds() };
    if !(0.0..1.0).contains(&age) {
        return now;
    }
    now.saturating_sub((age * 1e6) as u64)
}

// ------------------------------------------------------------ test pattern

/// Synthetic desktop-like source (static texture + moving block), used by
/// `tablex bench --synthetic` to test the pipeline without screen permission.
pub struct TestPattern {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl TestPattern {
    pub fn new() -> Self {
        Self {
            stop: Default::default(),
            thread: None,
        }
    }
}

impl ScreenCapturer for TestPattern {
    fn displays(&self) -> Result<Vec<DisplayInfo>, CaptureError> {
        Ok(vec![DisplayInfo {
            id: 0,
            name: "Padrão de teste".into(),
            width: 1920,
            height: 1080,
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
        use objc2_core_foundation::{CFDictionary, CFString, CFType};
        use objc2_core_video::{
            CVPixelBufferCreate, CVPixelBufferGetBaseAddressOfPlane,
            CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferLockBaseAddress,
            CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
            kCVPixelBufferIOSurfacePropertiesKey,
        };
        use std::sync::atomic::Ordering;

        self.stop();
        self.stop.store(false, Ordering::Relaxed);
        let stop = self.stop.clone();
        let (w, h) = (params.width as usize, params.height as usize);
        let interval = Duration::from_secs_f64(1.0 / params.fps.max(1) as f64);
        let display_id = params.display_id;

        self.thread = Some(std::thread::spawn(move || {
            let empty = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
            let attrs = unsafe {
                CFDictionary::<CFString, CFType>::from_slices(
                    &[
                        kCVPixelBufferIOSurfacePropertiesKey,
                        objc2_core_video::kCVPixelBufferMetalCompatibilityKey,
                    ],
                    &[
                        empty.as_ref(),
                        objc2_core_foundation::CFBoolean::new(true).as_ref(),
                    ],
                )
            };
            // A small ring of IOSurfaces reused like ScreenCaptureKit does
            // (a fresh IOSurface per frame costs the encoder a mapping).
            let mut ring: Vec<CFRetained<CVPixelBuffer>> = Vec::new();
            for _ in 0..4 {
                let mut pb: *mut CVPixelBuffer = std::ptr::null_mut();
                let status = unsafe {
                    CVPixelBufferCreate(
                        None,
                        w,
                        h,
                        PIXEL_FORMAT_NV12,
                        Some(attrs.as_opaque()),
                        std::ptr::NonNull::from(&mut pb),
                    )
                };
                if status != 0 || pb.is_null() {
                    tracing::error!("CVPixelBufferCreate failed ({status})");
                    return;
                }
                ring.push(unsafe { CFRetained::from_raw(std::ptr::NonNull::new_unchecked(pb)) });
            }
            let mut n = 0usize;
            let mut next = std::time::Instant::now();
            while !stop.load(Ordering::Relaxed) {
                let pb = ring[n % ring.len()].clone();
                unsafe { CVPixelBufferLockBaseAddress(&pb, CVPixelBufferLockFlags(0)) };
                let y = CVPixelBufferGetBaseAddressOfPlane(&pb, 0) as *mut u8;
                let y_stride = CVPixelBufferGetBytesPerRowOfPlane(&pb, 0);
                let uv = CVPixelBufferGetBaseAddressOfPlane(&pb, 1) as *mut u8;
                let uv_stride = CVPixelBufferGetBytesPerRowOfPlane(&pb, 1);
                let (bx, by) = ((n * 7) % (w - 200), (n * 3) % (h - 200));
                for row in 0..h {
                    let line = unsafe { std::slice::from_raw_parts_mut(y.add(row * y_stride), w) };
                    for (col, px) in line.iter_mut().enumerate() {
                        let in_block = col >= bx && col < bx + 200 && row >= by && row < by + 200;
                        *px = if in_block {
                            235
                        } else {
                            // "Text-like" static texture: thin horizontal strokes.
                            let stroke = (row % 18 < 2) && ((col / 9 + row / 18) % 5 != 0);
                            if stroke {
                                40
                            } else {
                                200 - ((col + row) % 64) as u8
                            }
                        };
                    }
                }
                for row in 0..h / 2 {
                    let line =
                        unsafe { std::slice::from_raw_parts_mut(uv.add(row * uv_stride), w) };
                    line.fill(128);
                }
                unsafe { CVPixelBufferUnlockBaseAddress(&pb, CVPixelBufferLockFlags(0)) };

                on_frame(GpuFrame {
                    display_id,
                    width: w as u32,
                    height: h as u32,
                    capture_us: tablex_proto::clock::now_us(),
                    native: NativeSurface::PixelBuffer(pb),
                });
                n += 1;
                next += interval;
                if let Some(wait) = next.checked_duration_since(std::time::Instant::now()) {
                    std::thread::sleep(wait);
                }
            }
        }));
        Ok(())
    }

    fn stop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shared_display_never_has_size_zero() {
        let rect = Some([-1920.0, 0.0, 1920.0, 1080.0]);
        let ours = Some((3840, 2160, 75.0));
        let told = Some((2560, 1440, 60.0));
        assert_eq!(display_mode(told, ours, rect), told);
        // The second session of a run: macOS tells nothing about our screen.
        assert_eq!(display_mode(None, ours, rect), ours);
        assert_eq!(display_mode(Some((0, 0, 60.0)), ours, rect), ours);
        assert_eq!(display_mode(None, None, rect), Some((1920, 1080, 60.0)));
        assert_eq!(display_mode(None, None, None), None);
    }
}
