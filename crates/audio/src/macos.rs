//! macOS: system audio through ScreenCaptureKit (macOS 13+). Uses the
//! Screen Recording permission the app already has; TableX's own sounds are
//! excluded. A 2×2 px, 1 fps video stream is required by the API and ignored.

use std::sync::Mutex;
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use block2::RcBlock;
use dispatch2::{DispatchQoS, DispatchQueue, DispatchRetained, GlobalQueueIdentifier};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
use objc2_core_audio_types::{AudioBuffer, AudioBufferList};
use objc2_core_media::{CMBlockBuffer, CMSampleBuffer, CMTime, CMTimeFlags};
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

pub struct ScreenAudio {
    stream: Option<Retained<SCStream>>,
    _output: Option<Retained<AudioOutput>>,
    _queue: Option<DispatchRetained<DispatchQueue>>,
}

// SCStream and its output are thread-safe; they are only owned here.
unsafe impl Send for ScreenAudio {}

impl ScreenAudio {
    pub fn new() -> Self {
        Self {
            stream: None,
            _output: None,
            _queue: None,
        }
    }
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

impl SystemAudioCapture for ScreenAudio {
    fn start(&mut self, on_chunk: Box<dyn FnMut(PcmChunk) + Send>) -> Result<(), AudioError> {
        self.stop();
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
        let output = AudioOutput::new(on_chunk);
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

impl Drop for ScreenAudio {
    fn drop(&mut self) {
        self.stop();
    }
}

pub struct OutputIvars {
    on_chunk: Mutex<Box<dyn FnMut(PcmChunk) + Send>>,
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
            if kind == SCStreamOutputType::Audio {
                self.handle(sample);
            }
        }
    }

    unsafe impl SCStreamDelegate for AudioOutput {
        #[unsafe(method(stream:didStopWithError:))]
        unsafe fn did_stop(&self, _stream: &SCStream, error: &NSError) {
            tracing::warn!("audio capture stopped: {}", error.localizedDescription());
        }
    }
);

impl AudioOutput {
    fn new(on_chunk: Box<dyn FnMut(PcmChunk) + Send>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(OutputIvars {
            on_chunk: Mutex::new(on_chunk),
        });
        unsafe { msg_send![super(this), init] }
    }

    fn handle(&self, sample: &CMSampleBuffer) {
        let Some(samples) = (unsafe { interleaved_f32(sample) }) else {
            return;
        };
        let capture_us = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_micros() as u64);
        if let Ok(mut cb) = self.ivars().on_chunk.lock() {
            cb(PcmChunk {
                channels: CHANNELS,
                rate: RATE,
                samples,
                capture_us,
            });
        }
    }
}

/// The sample buffer's audio as interleaved f32 stereo. ScreenCaptureKit
/// delivers float32, usually one buffer per channel (non-interleaved).
unsafe fn interleaved_f32(sample: &CMSampleBuffer) -> Option<Vec<f32>> {
    // Room for up to 8 AudioBuffers after the list header.
    let mut storage = [0u64; 32];
    let list = storage.as_mut_ptr().cast::<AudioBufferList>();
    let size = std::mem::size_of_val(&storage);
    let mut block: *mut CMBlockBuffer = std::ptr::null_mut();
    let status = unsafe {
        sample.audio_buffer_list_with_retained_block_buffer(
            std::ptr::null_mut(),
            list,
            size,
            None,
            None,
            ASSURE_16_BYTE_ALIGNMENT,
            &mut block,
        )
    };
    if status != 0 {
        return None;
    }
    // Releases the retained block buffer once the samples are copied.
    let _block =
        unsafe { objc2_core_foundation::CFRetained::from_raw(std::ptr::NonNull::new(block)?) };
    let count = unsafe { (*list).mNumberBuffers } as usize;
    let buffers: &[AudioBuffer] =
        unsafe { std::slice::from_raw_parts((*list).mBuffers.as_ptr(), count.min(8)) };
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
    match buffers {
        // Non-interleaved: one channel per buffer.
        [l, r, ..] if l.mNumberChannels == 1 => {
            let (l, r) = (slice(l), slice(r));
            let mut out = Vec::with_capacity(l.len() * 2);
            for (a, b) in l.iter().zip(r) {
                out.push(*a);
                out.push(*b);
            }
            Some(out)
        }
        [mono] if mono.mNumberChannels == 1 => {
            Some(slice(mono).iter().flat_map(|s| [*s, *s]).collect())
        }
        // Interleaved stereo in one buffer.
        [both] if both.mNumberChannels == 2 => Some(slice(both).to_vec()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
