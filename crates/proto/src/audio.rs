//! Audio datagrams: raw 16-bit PCM at 48 kHz in 5 ms frames. On a LAN the
//! ~1.5 Mbit/s of stereo PCM is negligible and needs no codec (no added
//! latency, no C library). A lost datagram is 5 ms of silence.
//!
//! Layout: `[TAG][seq u16][capture_us 6 B][channels u8][rate u8][i16 LE…]`.
//! Video shards start with their stream index (a small number), so the tag
//! byte tells the two apart. The tag also says which sound it is: the shared
//! machine's system sound ([`TAG`]) or the controller's microphone
//! ([`MIC_TAG`], mono, same 5 ms frames).

/// First byte of a system sound datagram.
pub const TAG: u8 = 0xA0;
/// First byte of a microphone datagram.
pub const MIC_TAG: u8 = 0xA1;
pub const HEADER_LEN: usize = 11;
pub const RATE: u32 = 48_000;
/// Samples per channel in one datagram (5 ms).
pub const FRAME: usize = 240;

/// Which sound a packet carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// What the shared machine plays (to the controller's speakers).
    System,
    /// The controller's microphone (to the shared Mac's "TableX" device).
    Mic,
}

impl Kind {
    fn tag(self) -> u8 {
        match self {
            Kind::System => TAG,
            Kind::Mic => MIC_TAG,
        }
    }

    fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            TAG => Some(Kind::System),
            MIC_TAG => Some(Kind::Mic),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AudioPacket {
    pub seq: u16,
    pub capture_us: u64,
    pub channels: u8,
    pub kind: Kind,
    /// Interleaved.
    pub samples: Vec<i16>,
}

impl AudioPacket {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_LEN + self.samples.len() * 2);
        out.push(self.kind.tag());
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
        if buf.len() < HEADER_LEN || buf[10] != 0 {
            return None;
        }
        let kind = Kind::from_tag(buf[0])?;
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
            kind,
            samples,
        })
    }
}

/// System sound or microphone.
pub fn is_audio(datagram: &[u8]) -> bool {
    datagram
        .first()
        .is_some_and(|&t| Kind::from_tag(t).is_some())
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
            kind: Kind::System,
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

    #[test]
    fn mic_packet_roundtrip() {
        let p = AudioPacket {
            seq: 7,
            capture_us: 42,
            channels: 1,
            kind: Kind::Mic,
            samples: (0..FRAME as i16).map(|i| i * 5 - 300).collect(),
        };
        let bytes = p.encode();
        assert_eq!(bytes[0], 0xA1);
        assert_eq!(bytes.len(), HEADER_LEN + FRAME * 2);
        assert!(is_audio(&bytes));
        assert_eq!(AudioPacket::decode(&bytes), Some(p));
    }

    #[test]
    fn system_and_mic_are_distinct() {
        let mut p = AudioPacket {
            seq: 1,
            capture_us: 0,
            channels: 2,
            kind: Kind::System,
            samples: vec![0; FRAME * 2],
        };
        let system = p.encode();
        p.kind = Kind::Mic;
        let mic = p.encode();
        assert_ne!(system[0], mic[0]);
        assert_eq!(AudioPacket::decode(&system).unwrap().kind, Kind::System);
        assert_eq!(AudioPacket::decode(&mic).unwrap().kind, Kind::Mic);
        assert!(is_audio(&system) && is_audio(&mic));
        assert!(!is_audio(&[0x00, 1, 2]));
    }
}
