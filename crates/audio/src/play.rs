//! Playback of the remote's audio on the default output device, behind a
//! small jitter buffer: ~20 ms of headroom, never more than ~60 ms (the
//! oldest audio is dropped instead of letting the delay grow).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use tablex_proto::audio::{AudioPacket, RATE};

use crate::{AudioError, Resampler};

const TARGET_MS: usize = 20;
const MAX_MS: usize = 60;

struct Buffer {
    samples: VecDeque<f32>,
    /// Waiting to reach the target level before playing (after a start or
    /// an underrun), so playback does not stutter on every late packet.
    priming: bool,
    target: usize,
    max: usize,
    underruns: u64,
}

impl Buffer {
    fn new(rate: u32, channels: usize) -> Self {
        let per_ms = rate as usize * channels / 1000;
        Self {
            samples: VecDeque::with_capacity(per_ms * MAX_MS * 2),
            priming: true,
            target: per_ms * TARGET_MS,
            max: per_ms * MAX_MS,
            underruns: 0,
        }
    }

    fn push(&mut self, samples: &[f32]) {
        self.samples.extend(samples);
        if self.samples.len() > self.max {
            // Too much queued up (sender burst, clock drift): drop the
            // oldest down to the target, keeping latency bounded.
            let excess = self.samples.len() - self.target;
            self.samples.drain(..excess);
        }
    }

    fn fill(&mut self, out: &mut [f32]) {
        if self.priming && self.samples.len() >= self.target {
            self.priming = false;
        }
        if self.priming || self.samples.len() < out.len() {
            if !self.priming {
                self.underruns += 1;
                self.priming = true;
            }
            out.fill(0.0);
            return;
        }
        let n = out.len();
        for (o, s) in out.iter_mut().zip(self.samples.drain(..n)) {
            *o = s;
        }
    }
}

pub struct Player {
    buffer: Arc<Mutex<Buffer>>,
    rate: u32,
    channels: usize,
    device: String,
    resampler: Mutex<Option<(u8, Resampler)>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    scratch: Mutex<(Vec<f32>, Vec<f32>)>,
}

impl Player {
    /// Opens the default output device.
    pub fn start() -> Result<Self, AudioError> {
        Self::open(None)
    }

    /// Opens the output device called `device_name` (e.g. "TableX", the
    /// microphone driver's output).
    pub fn start_on(device_name: &str) -> Result<Self, AudioError> {
        Self::open(Some(device_name.to_string()))
    }

    /// The cpal stream lives on its own thread (it is not `Send` on every
    /// platform).
    fn open(device_name: Option<String>) -> Result<Self, AudioError> {
        let (tx, rx) = std::sync::mpsc::channel::<
            Result<(u32, usize, String, Arc<Mutex<Buffer>>), AudioError>,
        >();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let thread = std::thread::Builder::new()
            .name("tablex-audio-out".into())
            .spawn(move || {
                let opened = (|| {
                    let host = cpal::default_host();
                    let device = match &device_name {
                        None => host.default_output_device(),
                        Some(name) => host
                            .output_devices()
                            .map_err(|e| AudioError::Os(e.to_string()))?
                            .find(|d| d.name().is_ok_and(|n| n == *name)),
                    }
                    .ok_or(AudioError::NoDevice)?;
                    let supported = device
                        .default_output_config()
                        .map_err(|e| AudioError::Os(e.to_string()))?;
                    if supported.sample_format() != cpal::SampleFormat::F32 {
                        return Err(AudioError::Os(format!(
                            "formato de saída {:?} não suportado",
                            supported.sample_format()
                        )));
                    }
                    let config: cpal::StreamConfig = supported.into();
                    let rate = config.sample_rate.0;
                    let channels = config.channels as usize;
                    let buffer = Arc::new(Mutex::new(Buffer::new(rate, channels)));
                    let b = buffer.clone();
                    let stream = device
                        .build_output_stream(
                            &config,
                            move |out: &mut [f32], _| {
                                if let Ok(mut b) = b.lock() {
                                    b.fill(out);
                                } else {
                                    out.fill(0.0);
                                }
                            },
                            |e| tracing::warn!("audio output: {e}"),
                            None,
                        )
                        .map_err(|e| AudioError::Os(e.to_string()))?;
                    stream.play().map_err(|e| AudioError::Os(e.to_string()))?;
                    let name = device.name().unwrap_or_default();
                    tracing::info!("audio output: {name} · {rate} Hz · {channels} ch");
                    Ok((stream, rate, channels, name, buffer))
                })();
                match opened {
                    Ok((stream, rate, channels, name, buffer)) => {
                        let _ = tx.send(Ok((rate, channels, name, buffer)));
                        while !stop2.load(Ordering::Relaxed) {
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
        let (rate, channels, device, buffer) = rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| AudioError::Os("a saída de áudio não abriu".into()))??;
        Ok(Self {
            buffer,
            rate,
            channels,
            device,
            resampler: Mutex::new(None),
            stop,
            thread: Some(thread),
            scratch: Mutex::new((Vec::new(), Vec::new())),
        })
    }

    /// Name of the output device it plays on.
    pub fn device_name(&self) -> String {
        self.device.clone()
    }

    /// Queues one received packet.
    pub fn push(&self, packet: &AudioPacket) {
        let src_ch = packet.channels.max(1) as usize;
        let mut scratch = self.scratch.lock().unwrap();
        let (mapped, resampled) = &mut *scratch;
        mapped.clear();
        // Map the packet's channels onto the device's: mono is copied to
        // every channel; stereo goes to the first two, the rest silent.
        for frame in packet.samples.chunks_exact(src_ch) {
            for c in 0..self.channels {
                let s = if src_ch == 1 {
                    frame[0]
                } else if c < src_ch {
                    frame[c]
                } else {
                    0
                };
                mapped.push(s as f32 / i16::MAX as f32);
            }
        }
        resampled.clear();
        let mut r = self.resampler.lock().unwrap();
        if r.as_ref().is_none_or(|(ch, _)| *ch != packet.channels) {
            *r = Some((
                packet.channels,
                Resampler::new(RATE, self.rate, self.channels),
            ));
        }
        r.as_mut().unwrap().1.process(mapped, resampled);
        self.buffer.lock().unwrap().push(resampled);
    }

    /// Queued audio, in ms, and underruns so far (for the logs).
    pub fn level(&self) -> (f32, u64) {
        let b = self.buffer.lock().unwrap();
        let per_ms = (self.rate as usize * self.channels) as f32 / 1000.0;
        (b.samples.len() as f32 / per_ms, b.underruns)
    }

    /// Drops what is queued (audio turned off).
    pub fn clear(&self) {
        let mut b = self.buffer.lock().unwrap();
        b.samples.clear();
        b.priming = true;
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            t.thread().unpark();
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jitter_buffer_primes_drops_and_underruns() {
        // 1 kHz mono: 1 sample per ms.
        let mut b = Buffer::new(1000, 1);
        let mut out = [9.0f32; 5];
        b.push(&[1.0; 10]);
        b.fill(&mut out);
        assert_eq!(out, [0.0; 5], "still priming below 20 ms");
        b.push(&[1.0; 15]);
        b.fill(&mut out);
        assert_eq!(out, [1.0; 5]);
        assert_eq!(b.samples.len(), 20);
        // Over 60 ms: back down to the target.
        b.push(&[2.0; 50]);
        assert_eq!(b.samples.len(), 20);
        assert_eq!(b.samples.back(), Some(&2.0));
        // Underrun: silence and priming again.
        let mut big = [9.0f32; 30];
        b.fill(&mut big);
        assert_eq!(big, [0.0; 30]);
        assert_eq!(b.underruns, 1);
    }

    #[test]
    #[ignore = "opens the real output device"]
    fn opens_default_output() {
        let p = Player::start().expect("output");
        p.push(&AudioPacket {
            seq: 0,
            capture_us: 0,
            channels: 2,
            samples: vec![0; 480],
        });
        assert!(p.level().0 > 0.0);
    }
}
