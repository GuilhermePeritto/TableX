//! Sample-rate conversion and 5 ms framing for the wire.

use tablex_proto::audio::{AudioPacket, FRAME, Kind, RATE};

/// Linear-interpolation resampler for interleaved audio. Good enough for
/// 44.1 ⇄ 48 kHz monitoring audio, and cheap; keeps state across calls so
/// chunk boundaries do not click.
pub struct Resampler {
    from: u32,
    to: u32,
    channels: usize,
    /// Position of the next output sample, in input frames, relative to
    /// the first frame of the next input chunk (may be negative: between
    /// `last` and the new chunk).
    pos: f64,
    last: Vec<f32>,
}

impl Resampler {
    pub fn new(from: u32, to: u32, channels: usize) -> Self {
        Self {
            from,
            to,
            channels: channels.max(1),
            pos: 0.0,
            last: vec![0.0; channels.max(1)],
        }
    }

    pub fn is_identity(&self) -> bool {
        self.from == self.to
    }

    /// Appends the converted samples of `input` (interleaved) to `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let ch = self.channels;
        if self.is_identity() {
            out.extend_from_slice(input);
            return;
        }
        let frames = input.len() / ch;
        if frames == 0 {
            return;
        }
        let step = self.from as f64 / self.to as f64;
        let at = |i: isize, c: usize| -> f32 {
            if i < 0 {
                self.last[c]
            } else {
                input[i as usize * ch + c]
            }
        };
        // Interpolate between frame floor(pos) and floor(pos)+1, where
        // frame -1 is the last frame of the previous chunk.
        while self.pos + 1.0 < frames as f64 {
            let i = self.pos.floor();
            let t = (self.pos - i) as f32;
            let i = i as isize;
            for c in 0..ch {
                let a = at(i, c);
                let b = at(i + 1, c);
                out.push(a + (b - a) * t);
            }
            self.pos += step;
        }
        self.pos -= frames as f64;
        self.last
            .copy_from_slice(&input[(frames - 1) * ch..frames * ch]);
    }
}

/// Turns captured chunks (any rate/size) into 5 ms 48 kHz i16 packets.
pub struct Framer {
    kind: Kind,
    channels: u8,
    resampler: Option<Resampler>,
    pending: Vec<f32>,
    scratch: Vec<f32>,
    seq: u16,
}

impl Framer {
    /// System sound packets.
    pub fn new() -> Self {
        Self::with_kind(Kind::System)
    }

    /// Packets of the given kind (microphone: feed it mono chunks).
    pub fn with_kind(kind: Kind) -> Self {
        Self {
            kind,
            channels: 0,
            resampler: None,
            pending: Vec::new(),
            scratch: Vec::new(),
            seq: 0,
        }
    }

    /// Feeds interleaved samples; calls `emit` for each complete packet.
    pub fn push(
        &mut self,
        channels: u16,
        rate: u32,
        samples: &[f32],
        capture_us: u64,
        mut emit: impl FnMut(AudioPacket),
    ) {
        // Downmix anything beyond stereo (multichannel outputs on Windows).
        let out_ch = channels.clamp(1, 2) as usize;
        let ch = channels.max(1) as usize;
        if self.channels as usize != out_ch
            || self
                .resampler
                .as_ref()
                .is_none_or(|r| r.from != rate || r.channels != out_ch)
        {
            self.channels = out_ch as u8;
            self.resampler = Some(Resampler::new(rate, RATE, out_ch));
            self.pending.clear();
        }
        self.scratch.clear();
        if ch == out_ch {
            self.scratch.extend_from_slice(samples);
        } else {
            for f in samples.chunks_exact(ch) {
                self.scratch.extend_from_slice(&f[..out_ch]);
            }
        }
        let resampler = self.resampler.as_mut().unwrap();
        resampler.process(&self.scratch, &mut self.pending);
        let per_packet = FRAME * out_ch;
        let mut used = 0;
        while self.pending.len() - used >= per_packet {
            let samples = self.pending[used..used + per_packet]
                .iter()
                .map(|s| (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)
                .collect();
            emit(AudioPacket {
                seq: self.seq,
                capture_us,
                channels: out_ch as u8,
                kind: self.kind,
                samples,
            });
            self.seq = self.seq.wrapping_add(1);
            used += per_packet;
        }
        self.pending.drain(..used);
    }
}

impl Default for Framer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_passes_through() {
        let mut r = Resampler::new(48_000, 48_000, 2);
        let mut out = Vec::new();
        r.process(&[0.1, 0.2, 0.3, 0.4], &mut out);
        assert_eq!(out, vec![0.1, 0.2, 0.3, 0.4]);
    }

    #[test]
    fn resampling_keeps_the_rate_ratio_across_chunks() {
        let mut r = Resampler::new(44_100, 48_000, 1);
        let mut out = Vec::new();
        for _ in 0..100 {
            r.process(&vec![0.5; 441], &mut out);
        }
        // 44 100 input frames → ~48 000 output frames.
        assert!((out.len() as i64 - 48_000).abs() <= 2, "{}", out.len());
        assert!(out.iter().all(|s| (s - 0.5).abs() < 1e-6));
    }

    #[test]
    fn frames_into_5ms_packets() {
        let mut f = Framer::new();
        let mut packets = Vec::new();
        // 12 ms of stereo at 48 kHz in odd-sized chunks.
        for _ in 0..4 {
            f.push(2, 48_000, &vec![0.25; 144 * 2], 7, |p| packets.push(p));
        }
        assert_eq!(packets.len(), 2); // 576 frames → two full 240-frame packets
        assert!(packets.iter().all(|p| p.samples.len() == FRAME * 2));
        assert_eq!(packets[1].seq, 1);
        assert_eq!(packets[0].samples[0], (0.25 * i16::MAX as f32) as i16);
    }

    #[test]
    fn downmixes_multichannel_to_stereo() {
        let mut f = Framer::new();
        let mut packets = Vec::new();
        f.push(6, 48_000, &vec![0.1; FRAME * 6], 0, |p| packets.push(p));
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].channels, 2);
    }

    #[test]
    fn mic_framer_makes_mono_mic_packets() {
        let mut f = Framer::with_kind(Kind::Mic);
        let mut packets = Vec::new();
        f.push(1, 48_000, &vec![0.1; FRAME], 0, |p| packets.push(p));
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].channels, 1);
        assert_eq!(packets[0].kind, Kind::Mic);
        assert_eq!(packets[0].samples.len(), FRAME);
    }
}
