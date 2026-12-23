//! The controller's microphone: the default input device through cpal (or the
//! synthetic tone with `TABLEX_SYNTHETIC`), delivered as mono [`PcmChunk`]s
//! for a [`crate::Framer`] of microphone packets.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::synthetic::Synthetic;
use crate::{AudioError, DEFAULT_CHECK, DeviceHealth, PcmChunk, SystemAudioCapture};

pub struct MicCapture {
    device: String,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    synthetic: Option<Synthetic>,
    health: Arc<DeviceHealth>,
}

fn now_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_micros() as u64)
}

/// Averages interleaved frames of `channels` into `out` (mono).
fn downmix(samples: &[f32], channels: usize, out: &mut Vec<f32>) {
    out.clear();
    if channels <= 1 {
        out.extend_from_slice(samples);
        return;
    }
    out.extend(
        samples
            .chunks_exact(channels)
            .map(|f| f.iter().sum::<f32>() / channels as f32),
    );
}

impl MicCapture {
    /// Opens the default input device. Fails with [`AudioError::NoDevice`]
    /// when the computer has no microphone; any other error means the device
    /// is there but did not open (e.g. Windows privacy settings block it).
    pub fn start(mut on_chunk: Box<dyn FnMut(PcmChunk) + Send>) -> Result<Self, AudioError> {
        if std::env::var_os("TABLEX_SYNTHETIC").is_some() {
            let mut synthetic = Synthetic::mono();
            synthetic.start(on_chunk)?;
            return Ok(Self {
                device: "sintético".into(),
                stop: Arc::default(),
                thread: None,
                synthetic: Some(synthetic),
                health: Arc::default(),
            });
        }
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let (tx, rx) = std::sync::mpsc::channel::<Result<String, AudioError>>();
        let health = Arc::new(DeviceHealth::default());
        let health2 = health.clone();
        let thread = std::thread::Builder::new()
            .name("tablex-mic".into())
            .spawn(move || {
                let opened = (|| {
                    let device = cpal::default_host()
                        .default_input_device()
                        .ok_or(AudioError::NoDevice)?;
                    let supported = device
                        .default_input_config()
                        .map_err(|e| AudioError::Os(e.to_string()))?;
                    if supported.sample_format() != cpal::SampleFormat::F32 {
                        return Err(AudioError::Os(format!(
                            "formato de entrada {:?} não suportado",
                            supported.sample_format()
                        )));
                    }
                    let config: cpal::StreamConfig = supported.into();
                    let (rate, channels) = (config.sample_rate.0, config.channels as usize);
                    let mut mono = Vec::new();
                    let (called, failed) = (health2.clone(), health2.clone());
                    let stream = device
                        .build_input_stream(
                            &config,
                            move |data: &[f32], _| {
                                called.called();
                                downmix(data, channels, &mut mono);
                                on_chunk(PcmChunk {
                                    channels: 1,
                                    rate,
                                    samples: std::mem::take(&mut mono),
                                    capture_us: now_us(),
                                });
                            },
                            move |e| {
                                tracing::warn!("microphone: {e}");
                                failed.fail();
                            },
                            None,
                        )
                        .map_err(|e| AudioError::Os(e.to_string()))?;
                    stream.play().map_err(|e| AudioError::Os(e.to_string()))?;
                    health2.called(); // opening may have taken seconds
                    let name = device.name().unwrap_or_default();
                    tracing::info!("microphone: {name} · {rate} Hz · {channels} ch");
                    Ok((stream, name))
                })();
                match opened {
                    Ok((stream, name)) => {
                        let _ = tx.send(Ok(name.clone()));
                        let mut checked = std::time::Instant::now();
                        while !stop2.load(Ordering::Relaxed) {
                            std::thread::park_timeout(Duration::from_millis(200));
                            if checked.elapsed() >= DEFAULT_CHECK {
                                checked = std::time::Instant::now();
                                let now = cpal::default_host()
                                    .default_input_device()
                                    .and_then(|d| d.name().ok());
                                if now.is_some_and(|n| n != name) {
                                    health2.fail(); // another microphone was picked
                                }
                            }
                        }
                        drop(stream);
                    }
                    Err(e) => {
                        let _ = tx.send(Err(e));
                    }
                }
            })
            .map_err(|e| AudioError::Os(e.to_string()))?;
        let device = rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| AudioError::Os("o microfone não abriu".into()))??;
        Ok(Self {
            device,
            stop,
            thread: Some(thread),
            synthetic: None,
            health,
        })
    }

    /// Name of the input device.
    pub fn device_name(&self) -> &str {
        &self.device
    }

    /// Still delivering, and still the default input. When false, stop this
    /// capture and start another.
    pub fn healthy(&self) -> bool {
        self.synthetic.is_some() || self.health.ok()
    }

    pub fn stop(&mut self) {
        if let Some(mut s) = self.synthetic.take() {
            s.stop();
        }
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            t.thread().unpark();
            let _ = t.join();
        }
    }
}

impl Drop for MicCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downmix_averages_channels() {
        let mut out = Vec::new();
        downmix(&[0.2, 0.4, -1.0, 1.0], 2, &mut out);
        assert_eq!(out, vec![0.3, 0.0]);
        downmix(&[0.5, 0.25], 1, &mut out);
        assert_eq!(out, vec![0.5, 0.25]);
    }
}
