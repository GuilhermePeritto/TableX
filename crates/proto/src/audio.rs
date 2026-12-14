//! Audio datagrams: raw 16-bit PCM at 48 kHz in 5 ms frames. On a LAN the
//! ~1.5 Mbit/s of stereo PCM is negligible and needs no codec (no added
//! latency, no C library). A lost datagram is 5 ms of silence.
//!
//! Layout: `[TAG][seq u16][capture_us 6 B][channels u8][rate u8][i16 LE…]`.
//! Video shards start with their stream index (a small number), so the tag
//! byte tells the two apart.

/// First byte of every audio datagram.
pub const TAG: u8 = 0xA0;
pub const HEADER_LEN: usize = 11;
pub const RATE: u32 = 48_000;
/// Samples per channel in one datagram (5 ms).
pub const FRAME: usize = 240;

#[derive(Debug, Clone, PartialEq)]
pub struct AudioPacket {
    pub seq: u16,
    pub capture_us: u64,
    pub channels: u8,
    /// Interleaved.
    pub samples: Vec<i16>,
}

impl AudioPacket {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_LEN + self.samples.len() * 2);
        out.push(TAG);
        out.extend_from_slice(&self.seq.to_le_bytes());
        out.extend_from_slice(&self.capture_us.to_le_bytes()[..6]);
        out.push(self.channels);
        out.push(0); // 0 = 48 kHz
        for s in &self.samples {
            out.extend_from_slice(&s.to_le_bytes());
        }
        out
    }

    pub fn decode(buf: &[u8]) -> Option<Self> {
        if buf.len() < HEADER_LEN || buf[0] != TAG || buf[10] != 0 {
            return None;
        }
        let channels = buf[9];
        if channels == 0 || channels > 8 {
            return None;
        }
        let mut ts = [0u8; 8];
        ts[..6].copy_from_slice(&buf[3..9]);
        let samples = buf[HEADER_LEN..]
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect();
        Some(Self {
            seq: u16::from_le_bytes([buf[1], buf[2]]),
            capture_us: u64::from_le_bytes(ts),
            channels,
            samples,
        })
    }
}

pub fn is_audio(datagram: &[u8]) -> bool {
    datagram.first() == Some(&TAG)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let p = AudioPacket {
            seq: 513,
            capture_us: 0x0000_1234_5678_9ABC,
            channels: 2,
            samples: (0..FRAME as i16 * 2).map(|i| i * 3 - 200).collect(),
        };
        let bytes = p.encode();
        assert_eq!(bytes.len(), HEADER_LEN + FRAME * 2 * 2);
        assert!(bytes.len() <= 1200, "fits one datagram");
        assert!(is_audio(&bytes));
        assert_eq!(AudioPacket::decode(&bytes), Some(p));
        assert_eq!(AudioPacket::decode(&bytes[..5]), None);
        assert_eq!(AudioPacket::decode(&[0u8; 20]), None);
    }
}
