//! Playback of the remote's audio on an output device, behind a small jitter
//! buffer: for the system sound ~20 ms of headroom, never more than ~60 ms;
//! for the microphone 15 ms and 40 ms (the oldest audio is dropped instead of
//! letting the delay grow).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use tablex_proto::audio::{AudioPacket, RATE};

use crate::{AudioError, DEFAULT_CHECK, DeviceHealth, Resampler};

const TARGET_MS: usize = 20;
const MAX_MS: usize = 60;
/// Jitter buffer of the microphone played into the "TableX" device.
pub const MIC_TARGET_MS: usize = 15;
pub const MIC_MAX_MS: usize = 40;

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
    fn new(rate: u32, channels: usize, target_ms: usize, max_ms: usize) -> Self {
        let per_ms = rate as usize * channels / 1000;
        Self {
            samples: VecDeque::with_capacity(per_ms * max_ms * 2),
            priming: true,
            target: per_ms * target_ms,
            max: per_ms * max_ms.max(target_ms),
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
        // A device that asks for more than the target at once (Bluetooth,
        // large driver buffers) would underrun on every call.
        if out.len() > self.target {
            self.target = out.len();
            self.max = self.max.max(out.len() * 2);
        }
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
    health: Arc<DeviceHealth>,
    resampler: Mutex<Option<(u8, Resampler)>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    scratch: Mutex<(Vec<f32>, Vec<f32>)>,
}

impl Player {
    /// Opens the default output device.
    pub fn start() -> Result<Self, AudioError> {
        Self::start_with(None, TARGET_MS, MAX_MS)
    }

    /// Opens the output device called `device_name` (e.g. "TableX", the
    /// microphone driver's output).
    pub fn start_on(device_name: &str) -> Result<Self, AudioError> {
        Self::start_with(Some(device_name), TARGET_MS, MAX_MS)
    }

    /// Opens `device` (the default output when `None`) with a jitter buffer
    /// of `target_ms`, never holding more than `max_ms`.
    /// The cpal stream lives on its own thread (it is not `Send` on every
    /// platform).
    pub fn start_with(
        device: Option<&str>,
        target_ms: usize,
        max_ms: usize,
    ) -> Result<Self, AudioError> {
        let device_name = device.map(str::to_string);
        let (tx, rx) = std::sync::mpsc::channel::<
            Result<(u32, usize, String, Arc<Mutex<Buffer>>), AudioError>,
        >();
        let health = Arc::new(DeviceHealth::default());
        let health2 = health.clone();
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
                    let buffer =
                        Arc::new(Mutex::new(Buffer::new(rate, channels, target_ms, max_ms)));
                    let b = buffer.clone();
                    let (called, failed) = (health2.clone(), health2.clone());
                    let stream = device
                        .build_output_stream(
                            &config,
                            move |out: &mut [f32], _| {
                                called.called();
                                if let Ok(mut b) = b.lock() {
                                    b.fill(out);
                                } else {
                                    out.fill(0.0);
                                }
                            },
                            move |e| {
                                tracing::warn!("audio output: {e}");
                                failed.fail();
                            },
                            None,
                        )
                        .map_err(|e| AudioError::Os(e.to_string()))?;
                    stream.play().map_err(|e| AudioError::Os(e.to_string()))?;
                    health2.called(); // opening may have taken seconds
                    let name = device.name().unwrap_or_default();
                    tracing::info!("audio output: {name} · {rate} Hz · {channels} ch");
                    Ok((stream, rate, channels, name, buffer))
                })();
                match opened {
                    Ok((stream, rate, channels, name, buffer)) => {
                        let _ = tx.send(Ok((rate, channels, name.clone(), buffer)));
                        let mut checked = std::time::Instant::now();
                        while !stop2.load(Ordering::Relaxed) {
                            std::thread::park_timeout(Duration::from_millis(200));
                            // Playing on the default output: follow it when
                            // the person plugs in or picks another one.
                            if device_name.is_none() && checked.elapsed() >= DEFAULT_CHECK {
                                checked = std::time::Instant::now();
                                let now = cpal::default_host()
                                    .default_output_device()
                                    .and_then(|d| d.name().ok());
                                if now.is_some_and(|n| n != name) {
                                    health2.fail();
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
        let (rate, channels, device, buffer) = rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| AudioError::Os("a saída de áudio não abriu".into()))??;
        Ok(Self {
            buffer,
            rate,
            channels,
            device,
            health,
            resampler: Mutex::new(None),
            stop,
            thread: Some(thread),
            scratch: Mutex::new((Vec::new(), Vec::new())),
        })
    }

    /// A player without a device: packets only fill its buffer (tests).
    #[cfg(test)]
    fn buffered(rate: u32, channels: usize, target_ms: usize, max_ms: usize) -> Self {
        Self {
            buffer: Arc::new(Mutex::new(Buffer::new(rate, channels, target_ms, max_ms))),
            rate,
            channels,
            device: String::new(),
            health: Arc::default(),
            resampler: Mutex::new(None),
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
            scratch: Mutex::new((Vec::new(), Vec::new())),
        }
    }

    /// Name of the output device it plays on.
    pub fn device_name(&self) -> String {
        self.device.clone()
    }

    /// The device still plays and, for the default output, is still the
    /// default one. When false, drop this player and open another.
    pub fn healthy(&self) -> bool {
        self.health.ok()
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
    use tablex_proto::audio::FRAME;

    #[test]
    fn jitter_buffer_primes_drops_and_underruns() {
        // 1 kHz mono: 1 sample per ms.
        let mut b = Buffer::new(1000, 1, TARGET_MS, MAX_MS);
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

    /// A device that asks for 32 ms at once, more than the 20 ms target.
    #[test]
    fn large_device_buffers_play_without_gaps() {
        let mut b = Buffer::new(1000, 1, TARGET_MS, MAX_MS);
        let mut out = [0.0f32; 32];
        let mut silent = 0;
        for i in 0..100 {
            b.push(&[1.0; 32]);
            b.fill(&mut out);
            if i > 2 && out[0] == 0.0 {
                silent += 1;
            }
        }
        assert_eq!((silent, b.underruns), (0, 0));
        // Even more than the 60 ms cap.
        let mut out = [0.0f32; 80];
        b.fill(&mut out);
        for _ in 0..4 {
            b.push(&[1.0; 80]);
            b.fill(&mut out);
        }
        assert_eq!(out[0], 1.0);
    }

    #[test]
    fn mic_buffer_stays_under_40ms_trimming_to_15ms() {
        let p = Player::buffered(48_000, 2, MIC_TARGET_MS, MIC_MAX_MS);
        for seq in 0..10 {
            p.push(&AudioPacket {
                seq,
                capture_us: 0,
                channels: 1,
                kind: tablex_proto::audio::Kind::Mic,
                samples: vec![1000; FRAME],
            });
        }
        // 10 packets = 50 ms: the 9th goes over the 40 ms cap and the
        // buffer drops back to the 15 ms target; the 10th adds 5 ms, so
        // it ends at ~20 ms, never above 40.
        let (level, _) = p.level();
        assert!(level <= 40.0, "{level} ms");
        assert!((level - 20.0).abs() < 1.0, "{level} ms");
    }

    #[test]
    #[ignore = "opens the real output device"]
    fn opens_default_output() {
        let p = Player::start().expect("output");
        p.push(&AudioPacket {
            seq: 0,
            capture_us: 0,
            channels: 2,
            kind: tablex_proto::audio::Kind::System,
            samples: vec![0; 480],
        });
        assert!(p.level().0 > 0.0);
    }
}
