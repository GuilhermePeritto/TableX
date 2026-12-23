//! macOS: system audio through ScreenCaptureKit (macOS 13+). Uses the
//! Screen Recording permission the app already has; TableX's own sounds are
//! excluded. A 2×2 px, 1 fps video stream is required by the API: it gets an
//! output of its own that drops the frames, so no frame goes unhandled.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use block2::RcBlock;
use dispatch2::{DispatchQoS, DispatchQueue, DispatchRetained, GlobalQueueIdentifier};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
use objc2_core_audio_types::{AudioBuffer, AudioBufferList, AudioStreamBasicDescription};
use objc2_core_media::{
    CMAudioFormatDescriptionGetStreamBasicDescription, CMBlockBuffer, CMSampleBuffer, CMTime,
    CMTimeFlags,
};
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCShareableContent, SCStream, SCStreamConfiguration,
    SCStreamDelegate, SCStreamOutput, SCStreamOutputType,
};

use crate::{AudioError, PcmChunk, SystemAudioCapture};

const RATE: u32 = 48_000;
const CHANNELS: u16 = 2;
/// kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment
const ASSURE_16_BYTE_ALIGNMENT: u32 = 1 << 0;
/// kAudioFormatLinearPCM ('lpcm') and its flags.
const LINEAR_PCM: u32 = 0x6c70636d;
const FLAG_FLOAT: u32 = 1 << 0;
const FLAG_NON_INTERLEAVED: u32 = 1 << 5;

/// What the capture has seen since it started: the audio format, and the
/// buffers it had to drop (the first of each reason). Logged once each and
/// read by the self-test through [`notes`].
struct Diagnostics {
    format: Option<String>,
    reasons: Vec<(&'static str, String)>,
}

static DIAGNOSTICS: Mutex<Diagnostics> = Mutex::new(Diagnostics {
    format: None,
    reasons: Vec::new(),
});
static DROPPED: AtomicU64 = AtomicU64::new(0);

fn reset_diagnostics() {
    let mut d = DIAGNOSTICS.lock().unwrap();
    d.format = None;
    d.reasons.clear();
    DROPPED.store(0, Ordering::Relaxed);
}

/// The format seen and why buffers were dropped, in Portuguese (self-test).
pub fn notes() -> String {
    let d = DIAGNOSTICS.lock().unwrap();
    let mut out = format!(
        "formato: {}",
        d.format
            .as_deref()
            .unwrap_or("nenhum buffer de áudio recebido")
    );
    let dropped = DROPPED.load(Ordering::Relaxed);
    if dropped > 0 {
        let reasons: Vec<&str> = d.reasons.iter().map(|(_, r)| r.as_str()).collect();
        out.push_str(&format!(
            "; {dropped} buffers descartados ({})",
            reasons.join("; ")
        ));
    }
    out
}

fn note_format(asbd: &AudioStreamBasicDescription) {
    let mut d = DIAGNOSTICS.lock().unwrap();
    if d.format.is_none() {
        let text = describe(asbd);
        tracing::info!("audio capture format: {text}");
        d.format = Some(text);
    }
}

/// Counts a dropped buffer; the first of each `kind` is logged and kept.
fn note_drop(kind: &'static str, detail: String) {
    DROPPED.fetch_add(1, Ordering::Relaxed);
    let mut d = DIAGNOSTICS.lock().unwrap();
    if !d.reasons.iter().any(|(k, _)| *k == kind) {
        tracing::warn!("audio capture: buffer dropped: {detail}");
        d.reasons.push((kind, detail));
    }
}

fn describe(a: &AudioStreamBasicDescription) -> String {
    let kind = if a.mFormatID != LINEAR_PCM {
        format!("codificado (0x{:08x})", a.mFormatID)
    } else if a.mFormatFlags & FLAG_FLOAT != 0 {
        "float".into()
    } else {
        "inteiro".into()
    };
    let layout = if a.mFormatFlags & FLAG_NON_INTERLEAVED != 0 {
        "não intercalado"
    } else {
        "intercalado"
    };
    format!(
        "{:.0} Hz, {} canais, {} bits {kind}, {layout}",
        a.mSampleRate, a.mChannelsPerFrame, a.mBitsPerChannel
    )
}

type SharedSink = Arc<Mutex<Box<dyn FnMut(PcmChunk) + Send>>>;

pub struct ScreenAudio {
    /// Set while started: where the sound goes, also after a restart.
    sink: Option<SharedSink>,
    /// The last restart failed (logged once).
    failing: bool,
    /// Restarts in a row that brought no sound.
    silent_restarts: u32,
    stream: Option<Retained<SCStream>>,
    _output: Option<Retained<AudioOutput>>,
    _queue: Option<DispatchRetained<DispatchQueue>>,
}

// SCStream and its output are thread-safe; they are only owned here.
unsafe impl Send for ScreenAudio {}

impl ScreenAudio {
    pub fn new() -> Self {
        Self {
            sink: None,
            failing: false,
            silent_restarts: 0,
            stream: None,
            _output: None,
            _queue: None,
        }
    }
}

/// How long without a single buffer (silence is delivered too) means the
/// stream is dead. macOS says nothing when its sound service restarts, e.g.
/// after installing the TableX microphone. Longer after each useless restart.
fn silence_limit(silent_restarts: u32) -> Duration {
    Duration::from_secs(3 << silent_restarts.min(4))
}

fn err(e: &NSError) -> AudioError {
    AudioError::Os(e.localizedDescription().to_string())
}

fn main_display() -> Result<Retained<SCDisplay>, AudioError> {
    let (tx, rx) = mpsc::channel();
    let block = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            let result = if let Some(content) = unsafe { content.as_ref() } {
                let main = unsafe { objc2_core_graphics_main() };
                let displays = unsafe { content.displays() };
                displays
                    .iter()
                    .find(|d| unsafe { d.displayID() } == main)
                    .or_else(|| displays.iter().next())
                    .ok_or(AudioError::NoDevice)
            } else if let Some(e) = unsafe { error.as_ref() } {
                Err(err(e))
            } else {
                Err(AudioError::Os("no shareable content".into()))
            };
            let _ = tx.send(result);
        },
    );
    unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&block) };
    rx.recv_timeout(Duration::from_secs(10))
        .map_err(|_| AudioError::Os("timed out listing shareable content".into()))?
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGMainDisplayID() -> u32;
}

unsafe fn objc2_core_graphics_main() -> u32 {
    unsafe { CGMainDisplayID() }
}

impl ScreenAudio {
    fn open(&mut self, sink: SharedSink) -> Result<(), AudioError> {
        let display = main_display()?;
        let config = unsafe { SCStreamConfiguration::new() };
        unsafe {
            config.setCapturesAudio(true);
            config.setExcludesCurrentProcessAudio(true);
            config.setSampleRate(RATE as isize);
            config.setChannelCount(CHANNELS as isize);
            // Video is mandatory: make it as cheap as possible.
            config.setWidth(2);
            config.setHeight(2);
            config.setMinimumFrameInterval(CMTime {
                value: 1,
                timescale: 1,
                flags: CMTimeFlags::Valid,
                epoch: 0,
            });
            config.setShowsCursor(false);
            config.setQueueDepth(3);
        }
        let filter = unsafe {
            SCContentFilter::initWithDisplay_excludingWindows(
                SCContentFilter::alloc(),
                &display,
                &NSArray::new(),
            )
        };
        let output = AudioOutput::new(sink);
        let stream = unsafe {
            SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &filter,
                &config,
                Some(ProtocolObject::from_ref(&*output)),
            )
        };
        let target = DispatchQueue::global_queue(GlobalQueueIdentifier::QualityOfService(
            DispatchQoS::UserInteractive,
        ));
        let queue = DispatchQueue::new_with_target("tablex.audio", None, Some(&target));
        unsafe {
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(
                    ProtocolObject::from_ref(&*output),
                    SCStreamOutputType::Audio,
                    Some(&queue),
                )
                .map_err(|e| err(&e))?;
            // The (mandatory) video, dropped in `did_output`.
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(
                    ProtocolObject::from_ref(&*output),
                    SCStreamOutputType::Screen,
                    Some(&queue),
                )
                .map_err(|e| err(&e))?;
        }
        let (tx, rx) = mpsc::channel();
        let done = RcBlock::new(move |error: *mut NSError| {
            let _ = tx.send(unsafe { error.as_ref() }.map(err));
        });
        unsafe { stream.startCaptureWithCompletionHandler(Some(&done)) };
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(None) => {}
            Ok(Some(e)) => return Err(e),
            Err(_) => return Err(AudioError::Os("timed out starting audio capture".into())),
        }
        tracing::info!("audio capture (ScreenCaptureKit): {RATE} Hz · {CHANNELS} ch");
        self.stream = Some(stream);
        self._output = Some(output);
        self._queue = Some(queue);
        Ok(())
    }

    fn close(&mut self) {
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

impl SystemAudioCapture for ScreenAudio {
    fn start(&mut self, on_chunk: Box<dyn FnMut(PcmChunk) + Send>) -> Result<(), AudioError> {
        self.stop();
        reset_diagnostics();
        let sink: SharedSink = Arc::new(Mutex::new(on_chunk));
        self.open(sink.clone())?;
        self.sink = Some(sink);
        Ok(())
    }

    fn stop(&mut self) {
        self.sink = None;
        self.close();
    }

    fn recover(&mut self) {
        let Some(sink) = self.sink.clone() else {
            return;
        };
        let running = self
            ._output
            .as_ref()
            .is_some_and(|o| !o.ivars().stopped.load(Ordering::Relaxed));
        if running && let Some(o) = &self._output {
            let heard = *o.ivars().heard.lock().unwrap();
            if heard.is_some() {
                self.silent_restarts = 0;
            }
            let quiet = heard.unwrap_or(o.ivars().opened).elapsed();
            if quiet < silence_limit(self.silent_restarts) {
                return;
            }
            self.silent_restarts += 1;
            tracing::warn!("audio capture went quiet; opening it again");
        }
        self.close();
        match self.open(sink) {
            Ok(()) => self.failing = false,
            Err(e) if !std::mem::replace(&mut self.failing, true) => {
                tracing::warn!("audio capture could not restart: {e}");
            }
            Err(_) => {}
        }
    }
}

impl Drop for ScreenAudio {
    fn drop(&mut self) {
        self.stop();
    }
}

pub struct OutputIvars {
    on_chunk: SharedSink,
    stopped: AtomicBool,
    opened: Instant,
    /// When the last buffer arrived.
    heard: Mutex<Option<Instant>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "TableXAudioOutput"]
    #[ivars = OutputIvars]
    pub struct AudioOutput;

    unsafe impl NSObjectProtocol for AudioOutput {}

    unsafe impl SCStreamOutput for AudioOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        unsafe fn did_output(
            &self,
            _stream: &SCStream,
            sample: &CMSampleBuffer,
            kind: SCStreamOutputType,
        ) {
            // Screen frames only keep the stream going: dropped.
            if kind == SCStreamOutputType::Audio {
                *self.ivars().heard.lock().unwrap() = Some(Instant::now());
                self.handle(sample);
            }
        }
    }

    unsafe impl SCStreamDelegate for AudioOutput {
        #[unsafe(method(stream:didStopWithError:))]
        unsafe fn did_stop(&self, _stream: &SCStream, error: &NSError) {
            tracing::warn!("audio capture stopped: {}", error.localizedDescription());
            self.ivars().stopped.store(true, Ordering::Relaxed);
        }
    }
);

impl AudioOutput {
    fn new(on_chunk: SharedSink) -> Retained<Self> {
        let this = Self::alloc().set_ivars(OutputIvars {
            on_chunk,
            stopped: AtomicBool::new(false),
            opened: Instant::now(),
            heard: Mutex::new(None),
        });
        unsafe { msg_send![super(this), init] }
    }

    fn handle(&self, sample: &CMSampleBuffer) {
        let (samples, rate) = match unsafe { interleaved_f32(sample) } {
            Ok(audio) => audio,
            Err((kind, detail)) => return note_drop(kind, detail),
        };
        let capture_us = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_micros() as u64);
        if let Ok(mut cb) = self.ivars().on_chunk.lock() {
            cb(PcmChunk {
                channels: CHANNELS,
                rate,
                samples,
                capture_us,
            });
        }
    }
}

/// Why a buffer was dropped: a short kind (one log per kind) and the detail.
type Dropped = (&'static str, String);

/// The sample buffer's audio as interleaved f32 stereo, with its rate.
/// ScreenCaptureKit delivers float32, usually one buffer per channel
/// (non-interleaved); anything else is dropped with the reason.
unsafe fn interleaved_f32(sample: &CMSampleBuffer) -> Result<(Vec<f32>, u32), Dropped> {
    // Copied while the format description is alive (the pointer is into it).
    let asbd = unsafe { sample.format_description() }.and_then(|desc| {
        let p = unsafe { CMAudioFormatDescriptionGetStreamBasicDescription(&desc) };
        (!p.is_null()).then(|| unsafe { *p })
    });
    let Some(asbd) = asbd else {
        return Err(("format", "buffer sem descrição de formato de áudio".into()));
    };
    note_format(&asbd);
    if asbd.mFormatID != LINEAR_PCM
        || asbd.mFormatFlags & FLAG_FLOAT == 0
        || asbd.mBitsPerChannel != 32
    {
        return Err((
            "not_f32",
            format!("formato não é float32: {}", describe(&asbd)),
        ));
    }
    let rate = if asbd.mSampleRate >= 1.0 {
        asbd.mSampleRate.round() as u32
    } else {
        RATE
    };
    // Ask for the list's size first: macOS 26 refused a fixed 256-byte list
    // for every buffer (kCMSampleBufferError_ArrayTooSmall, -12737), which
    // is why sessions sent no sound at all.
    let mut needed = 0usize;
    let status = unsafe {
        sample.audio_buffer_list_with_retained_block_buffer(
            &mut needed,
            std::ptr::null_mut(),
            0,
            None,
            None,
            ASSURE_16_BYTE_ALIGNMENT,
            std::ptr::null_mut(),
        )
    };
    if status != 0 || needed < std::mem::size_of::<AudioBufferList>() {
        return Err((
            "buffer_list_size",
            format!("tamanho do AudioBufferList indisponível (OSStatus {status}, {needed} bytes)"),
        ));
    }
    // u64 storage keeps the list 8-byte aligned.
    let mut storage = vec![0u64; needed.div_ceil(8)];
    let list = storage.as_mut_ptr().cast::<AudioBufferList>();
    let mut block: *mut CMBlockBuffer = std::ptr::null_mut();
    let status = unsafe {
        sample.audio_buffer_list_with_retained_block_buffer(
            std::ptr::null_mut(),
            list,
            needed,
            None,
            None,
            ASSURE_16_BYTE_ALIGNMENT,
            &mut block,
        )
    };
    if status != 0 {
        return Err((
            "buffer_list",
            format!("AudioBufferList indisponível (OSStatus {status}, {needed} bytes)"),
        ));
    }
    // Releases the retained block buffer once the samples are copied.
    let Some(block) = std::ptr::NonNull::new(block) else {
        return Err(("no_block", "buffer sem bloco de dados".into()));
    };
    let _block = unsafe { objc2_core_foundation::CFRetained::from_raw(block) };
    let count = unsafe { (*list).mNumberBuffers } as usize;
    let room = (needed - std::mem::offset_of!(AudioBufferList, mBuffers))
        / std::mem::size_of::<AudioBuffer>();
    let buffers: &[AudioBuffer] =
        unsafe { std::slice::from_raw_parts((*list).mBuffers.as_ptr(), count.min(room)) };
    let slice = |b: &AudioBuffer| -> &[f32] {
        if b.mData.is_null() {
            return &[];
        }
        unsafe {
            std::slice::from_raw_parts(
                b.mData.cast::<f32>(),
                b.mDataByteSize as usize / std::mem::size_of::<f32>(),
            )
        }
    };
    let samples = match buffers {
        // Non-interleaved: one channel per buffer.
        [l, r, ..] if l.mNumberChannels == 1 => {
            let (l, r) = (slice(l), slice(r));
            let mut out = Vec::with_capacity(l.len() * 2);
            for (a, b) in l.iter().zip(r) {
                out.push(*a);
                out.push(*b);
            }
            out
        }
        [mono] if mono.mNumberChannels == 1 => slice(mono).iter().flat_map(|s| [*s, *s]).collect(),
        // Interleaved stereo in one buffer.
        [both] if both.mNumberChannels == 2 => slice(both).to_vec(),
        _ => {
            let channels: Vec<u32> = buffers.iter().map(|b| b.mNumberChannels).collect();
            return Err((
                "layout",
                format!("disposição inesperada: {count} buffers, canais por buffer {channels:?}"),
            ));
        }
    };
    if samples.is_empty() {
        return Err(("empty", "buffer sem amostras".into()));
    }
    Ok((samples, rate))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dead_capture_is_retried_less_and_less() {
        let secs: Vec<u64> = (0..7).map(|n| silence_limit(n).as_secs()).collect();
        assert_eq!(secs, [3, 6, 12, 24, 48, 48, 48]);
    }

    /// The sound service restarted: the stream goes quiet without an error.
    #[test]
    #[ignore = "needs Screen Recording permission (makes no sound)"]
    fn a_capture_gone_quiet_comes_back() {
        let count = Arc::new(AtomicU64::new(0));
        let c2 = count.clone();
        let mut cap = ScreenAudio::new();
        cap.start(Box::new(move |_| {
            c2.fetch_add(1, Ordering::Relaxed);
        }))
        .expect("start");
        std::thread::sleep(Duration::from_secs(1));
        assert!(count.load(Ordering::Relaxed) > 0, "silence is delivered");
        // Stopped behind its back, as good as dead.
        unsafe {
            cap.stream
                .as_ref()
                .unwrap()
                .stopCaptureWithCompletionHandler(None)
        };
        std::thread::sleep(Duration::from_secs(4));
        cap.recover();
        count.store(0, Ordering::Relaxed);
        std::thread::sleep(Duration::from_secs(1));
        assert!(count.load(Ordering::Relaxed) > 0, "still quiet");
    }

    #[test]
    #[ignore = "needs Screen Recording permission and something playing"]
    fn captures_system_audio() {
        let (tx, rx) = mpsc::channel::<usize>();
        let mut cap = ScreenAudio::new();
        cap.start(Box::new(move |c| {
            let _ = tx.send(c.samples.len());
        }))
        .expect("start");
        let _ = std::process::Command::new("afplay")
            .arg("/System/Library/Sounds/Ping.aiff")
            .spawn();
        let mut total = 0;
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            if let Ok(n) = rx.recv_timeout(Duration::from_millis(100)) {
                total += n;
            }
        }
        cap.stop();
        println!("captured {total} samples");
        assert!(total > 0);
    }
}
