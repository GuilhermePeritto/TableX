//! Fixed binary header for video/audio shards sent as datagrams.
//!
//! Encoded frames are split into shards that fit one datagram; parity shards
//! (FEC) let the receiver rebuild a frame without waiting for retransmission.

use crate::ProtoError;

/// Header size in bytes.
pub const HEADER_LEN: usize = 26;

pub mod flags {
    pub const KEYFRAME: u8 = 1 << 0;
    pub const AUDIO: u8 = 1 << 1;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShardHeader {
    pub stream_id: u8,
    pub flags: u8,
    pub frame_id: u32,
    pub shard_index: u16,
    pub data_shards: u16,
    pub parity_shards: u16,
    /// Large frames are split into FEC blocks of at most 255 shards each.
    pub block_index: u8,
    pub block_count: u8,
    /// Length of the whole encoded frame, to strip padding from the last shard.
    pub frame_len: u32,
    /// Capture timestamp in the sender's clock, microseconds (truncated to 48 bits).
    pub capture_us: u64,
    /// Capture → sent on the sender, in units of 10 µs (saturated).
    pub encode_us: u16,
}

impl ShardHeader {
    pub fn write(&self, out: &mut [u8; HEADER_LEN]) {
        out[0] = self.stream_id;
        out[1] = self.flags;
        out[2..6].copy_from_slice(&self.frame_id.to_le_bytes());
        out[6..8].copy_from_slice(&self.shard_index.to_le_bytes());
        out[8..10].copy_from_slice(&self.data_shards.to_le_bytes());
        out[10..12].copy_from_slice(&self.parity_shards.to_le_bytes());
        out[12..16].copy_from_slice(&self.frame_len.to_le_bytes());
        out[16..22].copy_from_slice(&self.capture_us.to_le_bytes()[..6]);
        out[22] = self.block_index;
        out[23] = self.block_count;
        out[24..26].copy_from_slice(&self.encode_us.to_le_bytes());
    }

    pub fn read(buf: &[u8]) -> Result<Self, ProtoError> {
        if buf.len() < HEADER_LEN {
            return Err(ProtoError::Truncated(buf.len()));
        }
        let u16_at = |i: usize| u16::from_le_bytes([buf[i], buf[i + 1]]);
        let u32_at = |i: usize| u32::from_le_bytes(buf[i..i + 4].try_into().unwrap());
        let mut ts = [0u8; 8];
        ts[..6].copy_from_slice(&buf[16..22]);
        Ok(Self {
            stream_id: buf[0],
            flags: buf[1],
            frame_id: u32_at(2),
            shard_index: u16_at(6),
            data_shards: u16_at(8),
            parity_shards: u16_at(10),
            block_index: buf[22],
            block_count: buf[23],
            frame_len: u32_at(12),
            capture_us: u64::from_le_bytes(ts),
            encode_us: u16_at(24),
        })
    }

    pub fn is_keyframe(&self) -> bool {
        self.flags & flags::KEYFRAME != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_roundtrip() {
        let h = ShardHeader {
            stream_id: 2,
            flags: flags::KEYFRAME,
            frame_id: 123_456,
            shard_index: 9,
            data_shards: 40,
            parity_shards: 8,
            block_index: 1,
            block_count: 3,
            frame_len: 51_234,
            capture_us: 0x0000_ABCD_EF01_2345,
            encode_us: 0xBEEF,
        };
        let mut buf = [0u8; HEADER_LEN];
        h.write(&mut buf);
        assert_eq!(ShardHeader::read(&buf).unwrap(), h);
        assert!(ShardHeader::read(&buf[..10]).is_err());
        assert!(ShardHeader::read(&buf[..HEADER_LEN - 1]).is_err());
    }
}
