//! Annex-B bitstream helpers shared by every backend. The wire format is
//! Annex-B (start codes); keyframes carry their parameter sets in-band so a
//! viewer can join at any keyframe.

use tablex_proto::VideoCodec;

/// Iterates NAL units (without start codes).
pub fn nal_units(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(starts.len());
    for (k, &s) in starts.iter().enumerate() {
        let mut end = starts.get(k + 1).map_or(data.len(), |&n| n - 3);
        // Trailing zero belongs to a 4-byte start code of the next NAL.
        while end > s && data[end - 1] == 0 {
            end -= 1;
        }
        if end > s {
            out.push(&data[s..end]);
        }
    }
    out.into_iter()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NalKind {
    Vps,
    Sps,
    Pps,
    Keyframe,
    Other,
}

pub fn nal_kind(codec: VideoCodec, nal: &[u8]) -> NalKind {
    let Some(&b) = nal.first() else {
        return NalKind::Other;
    };
    match codec {
        VideoCodec::H264 => match b & 0x1f {
            7 => NalKind::Sps,
            8 => NalKind::Pps,
            5 => NalKind::Keyframe,
            _ => NalKind::Other,
        },
        VideoCodec::Hevc => match (b >> 1) & 0x3f {
            32 => NalKind::Vps,
            33 => NalKind::Sps,
            34 => NalKind::Pps,
            16..=21 => NalKind::Keyframe, // BLA/IDR/CRA
            _ => NalKind::Other,
        },
    }
}

/// Makes sure every keyframe carries its parameter sets (VPS/SPS/PPS), so a
/// viewer can start at any keyframe even when the encoder only emits them
/// once (or only in its media type).
#[derive(Default)]
pub struct ParamSets {
    annexb: Vec<u8>,
}

impl ParamSets {
    /// Seeds the cache from an Annex-B sequence header (e.g. Media
    /// Foundation's `MF_MT_MPEG_SEQUENCE_HEADER`).
    pub fn set(&mut self, codec: VideoCodec, header: &[u8]) {
        let mut out = Vec::new();
        for nal in nal_units(header) {
            if matches!(
                nal_kind(codec, nal),
                NalKind::Vps | NalKind::Sps | NalKind::Pps
            ) {
                push_nal(&mut out, nal);
            }
        }
        if !out.is_empty() {
            self.annexb = out;
        }
    }

    /// Returns `frame`, with the cached parameter sets prepended if it is a
    /// keyframe without them; remembers them when it has them.
    pub fn fix_keyframe(&mut self, codec: VideoCodec, frame: Vec<u8>) -> Vec<u8> {
        let has_sps = nal_units(&frame).any(|n| nal_kind(codec, n) == NalKind::Sps);
        if has_sps {
            self.set(codec, &frame);
            return frame;
        }
        let is_key = nal_units(&frame).any(|n| nal_kind(codec, n) == NalKind::Keyframe);
        if !is_key || self.annexb.is_empty() {
            return frame;
        }
        let mut out = Vec::with_capacity(self.annexb.len() + frame.len());
        out.extend_from_slice(&self.annexb);
        out.extend_from_slice(&frame);
        out
    }
}

pub fn push_nal(out: &mut Vec<u8>, nal: &[u8]) {
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(nal);
}

/// Converts length-prefixed (AVCC/HVCC, 4-byte lengths) NALs to Annex-B.
pub fn avcc_to_annexb(avcc: &[u8], out: &mut Vec<u8>) -> bool {
    let mut i = 0;
    while i + 4 <= avcc.len() {
        let len = u32::from_be_bytes(avcc[i..i + 4].try_into().unwrap()) as usize;
        i += 4;
        if i + len > avcc.len() {
            return false;
        }
        push_nal(out, &avcc[i..i + len]);
        i += len;
    }
    i == avcc.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_3_and_4_byte_start_codes() {
        let data = [
            0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 9, 9,
        ];
        let nals: Vec<_> = nal_units(&data).collect();
        assert_eq!(
            nals,
            vec![&[0x67, 1, 2][..], &[0x68, 3][..], &[0x65, 9, 9][..]]
        );
        let kinds: Vec<_> = nals.iter().map(|n| nal_kind(VideoCodec::H264, n)).collect();
        assert_eq!(kinds, vec![NalKind::Sps, NalKind::Pps, NalKind::Keyframe]);
    }

    #[test]
    fn hevc_kinds() {
        assert_eq!(nal_kind(VideoCodec::Hevc, &[0x40, 1]), NalKind::Vps);
        assert_eq!(nal_kind(VideoCodec::Hevc, &[0x42, 1]), NalKind::Sps);
        assert_eq!(nal_kind(VideoCodec::Hevc, &[0x44, 1]), NalKind::Pps);
        assert_eq!(nal_kind(VideoCodec::Hevc, &[0x26, 1]), NalKind::Keyframe); // IDR_W_RADL
        assert_eq!(nal_kind(VideoCodec::Hevc, &[0x02, 1]), NalKind::Other); // TRAIL_R
    }

    #[test]
    fn avcc_roundtrip() {
        let avcc = [0, 0, 0, 2, 0x65, 1, 0, 0, 0, 1, 0x41];
        let mut out = vec![];
        assert!(avcc_to_annexb(&avcc, &mut out));
        let nals: Vec<_> = nal_units(&out).collect();
        assert_eq!(nals, vec![&[0x65, 1][..], &[0x41][..]]);
        assert!(!avcc_to_annexb(&[0, 0, 0, 9, 1], &mut vec![]));
    }

    #[test]
    fn keyframes_get_parameter_sets() {
        let mut ps = ParamSets::default();
        // SPS, PPS, IDR then a bare IDR later.
        let first = [
            0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2, 0, 0, 0, 1, 0x65, 3,
        ]
        .to_vec();
        assert_eq!(ps.fix_keyframe(VideoCodec::H264, first.clone()), first);
        let bare = [0, 0, 0, 1, 0x65, 9].to_vec();
        let fixed = ps.fix_keyframe(VideoCodec::H264, bare);
        let kinds: Vec<_> = nal_units(&fixed)
            .map(|n| nal_kind(VideoCodec::H264, n))
            .collect();
        assert_eq!(kinds, [NalKind::Sps, NalKind::Pps, NalKind::Keyframe]);
        // P-frames are untouched.
        let p = [0, 0, 0, 1, 0x41, 7].to_vec();
        assert_eq!(ps.fix_keyframe(VideoCodec::H264, p.clone()), p);
    }
}
