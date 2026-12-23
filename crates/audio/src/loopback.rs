//! Windows: WASAPI loopback of the default output device (what the
//! speakers play), through cpal: an input stream opened on an output device
//! is a loopback stream.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::{AudioError, DEFAULT_CHECK, PcmChunk, SystemAudioCapture};

#[derive(Default)]
pub struct Loopback {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Loopback {
    pub fn new() -> Self {
        Self::default()
    }
}

fn now_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_micros() as u64)
}

type SharedSink = Arc<Mutex<Box<dyn FnMut(PcmChunk) + Send>>>;

/// A running loopback stream of one output device.
struct Opened {
    _stream: cpal::Stream,
    name: String,
    failed: Arc<AtomicBool>,
}

/// Opens the current default output as a loopback.
fn open(on_chunk: &SharedSink) -> Result<Opened, AudioError> {
    let device = cpal::default_host()
        .default_output_device()
        .ok_or(AudioError::NoDevice)?;
    let supported = device
        .default_output_config()
        .map_err(|e| AudioError::Os(e.to_string()))?;
    if supported.sample_format() != cpal::SampleFormat::F32 {
        return Err(AudioError::Os(format!(
            "formato {:?} não suportado",
            supported.sample_format()
        )));
    }
    let config: cpal::StreamConfig = supported.into();
    let (rate, channels) = (config.sample_rate.0, config.channels);
    let failed = Arc::new(AtomicBool::new(false));
    let (sink, on_error) = (on_chunk.clone(), failed.clone());
    let stream = device
        .build_input_stream(
            &config,
            move |data: &[f32], _| {
                if let Ok(mut sink) = sink.lock() {
                    sink(PcmChunk {
                        channels,
                        rate,
                        samples: data.to_vec(),
                        capture_us: now_us(),
                    });
                }
            },
            move |e| {
                tracing::warn!("audio loopback: {e}");
                on_error.store(true, Ordering::Relaxed);
            },
            None,
        )
        .map_err(|e| AudioError::Os(e.to_string()))?;
    stream.play().map_err(|e| AudioError::Os(e.to_string()))?;
    let name = device.name().unwrap_or_default();
    tracing::info!("audio capture (loopback): {name} · {rate} Hz · {channels} ch");
    Ok(Opened {
        _stream: stream,
        name,
        failed,
    })
}

impl SystemAudioCapture for Loopback {
    fn start(&mut self, on_chunk: Box<dyn FnMut(PcmChunk) + Send>) -> Result<(), AudioError> {
        self.stop();
        let on_chunk: SharedSink = Arc::new(Mutex::new(on_chunk));
        let stop = Arc::new(AtomicBool::new(false));
        self.stop = stop.clone();
        let (tx, rx) = std::sync::mpsc::channel::<Result<(), AudioError>>();
        let thread = std::thread::Builder::new()
            .name("tablex-audio-loopback".into())
            .spawn(move || {
                let mut opened = match open(&on_chunk) {
                    Ok(o) => {
                        let _ = tx.send(Ok(()));
                        Some(o)
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        return;
                    }
                };
                let mut checked = std::time::Instant::now();
                while !stop.load(Ordering::Relaxed) {
                    std::thread::park_timeout(Duration::from_millis(200));
                    if checked.elapsed() < DEFAULT_CHECK {
                        continue;
                    }
                    checked = std::time::Instant::now();
                    // Follow the default output (headset plugged in, another
                    // one picked), and reopen a device that failed.
                    let now = cpal::default_host()
                        .default_output_device()
                        .and_then(|d| d.name().ok());
                    let stale = opened.as_ref().is_none_or(|o| {
                        o.failed.load(Ordering::Relaxed)
                            || now.as_ref().is_some_and(|n| *n != o.name)
                    });
                    if stale && now.is_some() {
                        drop(opened.take());
                        opened = open(&on_chunk)
                            .map_err(|e| tracing::warn!("audio loopback: {e}"))
                            .ok();
                    }
                }
            })
            .map_err(|e| AudioError::Os(e.to_string()))?;
        rx.recv_timeout(Duration::from_secs(5))
            .map_err(|_| AudioError::Os("a captura de áudio não abriu".into()))??;
        self.thread = Some(thread);
        Ok(())
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            t.thread().unpark();
            let _ = t.join();
        }
    }
}

impl Drop for Loopback {
    fn drop(&mut self) {
        self.stop();
    }
}
