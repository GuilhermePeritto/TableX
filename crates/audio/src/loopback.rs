//! Windows: WASAPI loopback of the default output device (what the
//! speakers play), through cpal: an input stream opened on an output device
//! is a loopback stream.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::{AudioError, PcmChunk, SystemAudioCapture};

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

impl SystemAudioCapture for Loopback {
    fn start(&mut self, mut on_chunk: Box<dyn FnMut(PcmChunk) + Send>) -> Result<(), AudioError> {
        self.stop();
        let stop = Arc::new(AtomicBool::new(false));
        self.stop = stop.clone();
        let (tx, rx) = std::sync::mpsc::channel::<Result<(), AudioError>>();
        let thread = std::thread::Builder::new()
            .name("tablex-audio-loopback".into())
            .spawn(move || {
                let opened = (|| {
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
                    let stream = device
                        .build_input_stream(
                            &config,
                            move |data: &[f32], _| {
                                on_chunk(PcmChunk {
                                    channels,
                                    rate,
                                    samples: data.to_vec(),
                                    capture_us: now_us(),
                                })
                            },
                            |e| tracing::warn!("audio loopback: {e}"),
                            None,
                        )
                        .map_err(|e| AudioError::Os(e.to_string()))?;
                    stream.play().map_err(|e| AudioError::Os(e.to_string()))?;
                    tracing::info!(
                        "audio capture (loopback): {} · {rate} Hz · {channels} ch",
                        device.name().unwrap_or_default()
                    );
                    Ok(stream)
                })();
                match opened {
                    Ok(stream) => {
                        let _ = tx.send(Ok(()));
                        while !stop.load(Ordering::Relaxed) {
                            std::thread::park_timeout(Duration::from_millis(200));
                        }
                        drop(stream);
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e));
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
