//! Test source (TABLEX_SYNTHETIC): a very quiet 440 Hz tone in 10 ms
//! chunks, to exercise the audio path without any permission. Stereo for the
//! system sound, mono for the microphone.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::{AudioError, PcmChunk, SystemAudioCapture};

pub struct Synthetic {
    channels: u16,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Default for Synthetic {
    fn default() -> Self {
        Self::with_channels(2)
    }
}

impl Synthetic {
    pub fn mono() -> Self {
        Self::with_channels(1)
    }

    fn with_channels(channels: u16) -> Self {
        Self {
            channels,
            stop: Arc::default(),
            thread: None,
        }
    }
}

impl SystemAudioCapture for Synthetic {
    fn start(&mut self, mut on_chunk: Box<dyn FnMut(PcmChunk) + Send>) -> Result<(), AudioError> {
        self.stop();
        let stop = Arc::new(AtomicBool::new(false));
        self.stop = stop.clone();
        let channels = self.channels;
        self.thread = Some(
            std::thread::Builder::new()
                .name("tablex-audio-synthetic".into())
                .spawn(move || {
                    let mut phase = 0.0f32;
                    let step = 440.0 * std::f32::consts::TAU / 48_000.0;
                    // Paced by the clock (sleep overshoots), like a device.
                    let start = std::time::Instant::now();
                    let mut produced = 0u64;
                    while !stop.load(Ordering::Relaxed) {
                        let due = (start.elapsed().as_secs_f64() * 48_000.0) as u64;
                        let frames = due.saturating_sub(produced);
                        produced += frames;
                        let mut samples = Vec::with_capacity(frames as usize * channels as usize);
                        for _ in 0..frames {
                            let s = phase.sin() * 0.001;
                            phase = (phase + step) % std::f32::consts::TAU;
                            samples.extend(std::iter::repeat_n(s, channels as usize));
                        }
                        on_chunk(PcmChunk {
                            channels,
                            rate: 48_000,
                            samples,
                            capture_us: 0,
                        });
                        std::thread::sleep(Duration::from_millis(10));
                    }
                })
                .map_err(|e| AudioError::Os(e.to_string()))?,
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

impl Drop for Synthetic {
    fn drop(&mut self) {
        self.stop();
    }
}
