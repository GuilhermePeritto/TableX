//! Splits encoded frames into datagram-sized shards with Reed-Solomon parity,
//! and rebuilds them on the other side without ever waiting for a
//! retransmission. A frame that cannot be rebuilt is reported as lost so the
//! viewer can ask for a keyframe.

use std::collections::{BTreeMap, HashMap};

use bytes::{BufMut, Bytes, BytesMut};
use reed_solomon_erasure::galois_8::ReedSolomon;
use tablex_proto::video::{HEADER_LEN, ShardHeader};

/// Data shards per FEC block (data + parity must stay ≤ 255 in GF(2^8)).
///
/// Kept small on purpose: building the code for a block size costs its cube
/// (0.5 ms for 64 shards, 15 ms for 200) the first time each size appears,
/// i.e. exactly when the screen starts changing a lot, and encoding costs its
/// square. Blocks are interleaved on the wire, so a burst of losses is still
/// spread over all of them.
const MAX_DATA_PER_BLOCK: usize = 64;
/// With one parity shard, losing two datagrams of a small frame (most are)
/// would already cost a keyframe.
const MIN_PARITY: usize = 2;

#[derive(Default)]
struct CodecCache(HashMap<(usize, usize), ReedSolomon>);

impl CodecCache {
    fn get(&mut self, data: usize, parity: usize) -> &ReedSolomon {
        self.0
            .entry((data, parity))
            .or_insert_with(|| ReedSolomon::new(data, parity).expect("valid shard counts"))
    }
}

pub struct Sharder {
    /// Payload bytes per shard (datagram size minus header).
    shard_size: usize,
    /// Parity shards as a percentage of data shards.
    fec_percent: usize,
    codecs: CodecCache,
}

pub struct FrameMeta {
    pub stream_id: u8,
    pub flags: u8,
    pub frame_id: u32,
    pub capture_us: u64,
    /// Capture → sent on the sender, in units of 10 µs (saturated).
    pub encode_us: u16,
}

impl Sharder {
    pub fn new(max_datagram: usize, fec_percent: usize) -> Self {
        assert!(max_datagram > HEADER_LEN + 64, "datagram too small");
        Self {
            shard_size: max_datagram - HEADER_LEN,
            fec_percent,
            codecs: CodecCache::default(),
        }
    }

    pub fn set_fec_percent(&mut self, percent: usize) {
        self.fec_percent = percent;
    }

    /// Returns the datagrams for one frame, data shards first in each block.
    pub fn shard(&mut self, meta: &FrameMeta, frame: &[u8]) -> Vec<Bytes> {
        let total_data = frame.len().div_ceil(self.shard_size).max(1);
        // Larger blocks only when a frame would not fit in 255 of them.
        let per_block = MAX_DATA_PER_BLOCK.max(total_data.div_ceil(255)).min(200);
        let block_count = total_data.div_ceil(per_block);
        assert!(
            block_count <= u8::MAX as usize,
            "frame too large: {} bytes",
            frame.len()
        );
        let block_bytes = per_block * self.shard_size;
        let min_parity = if self.fec_percent == 0 { 1 } else { MIN_PARITY };
        let mut blocks: Vec<std::vec::IntoIter<Bytes>> = Vec::with_capacity(block_count);

        for (block_index, chunk) in frame.chunks(block_bytes).enumerate().chain(
            // An empty frame still produces one (empty) block.
            (frame.is_empty()).then_some((0, &frame[..0])),
        ) {
            let data = chunk.len().div_ceil(self.shard_size).max(1);
            let parity = (data * self.fec_percent).div_ceil(100).max(min_parity);
            let mut shards: Vec<Vec<u8>> = (0..data + parity)
                .map(|i| {
                    let mut s = vec![0u8; self.shard_size];
                    if i < data {
                        let start = i * self.shard_size;
                        let end = (start + self.shard_size).min(chunk.len());
                        s[..end - start].copy_from_slice(&chunk[start..end]);
                    }
                    s
                })
                .collect();
            self.codecs
                .get(data, parity)
                .encode(&mut shards)
                .expect("encode");

            let mut block = Vec::with_capacity(data + parity);
            for (i, payload) in shards.into_iter().enumerate() {
                let header = ShardHeader {
                    stream_id: meta.stream_id,
                    flags: meta.flags,
                    frame_id: meta.frame_id,
                    shard_index: i as u16,
                    data_shards: data as u16,
                    parity_shards: parity as u16,
                    block_index: block_index as u8,
                    block_count: block_count as u8,
                    frame_len: frame.len() as u32,
                    capture_us: meta.capture_us,
                    encode_us: meta.encode_us,
                };
                let mut buf = BytesMut::with_capacity(HEADER_LEN + payload.len());
                let mut h = [0u8; HEADER_LEN];
                header.write(&mut h);
                buf.put_slice(&h);
                buf.put_slice(&payload);
                block.push(buf.freeze());
            }
            blocks.push(block.into_iter());
        }
        // One shard of each block in turn.
        let mut out = Vec::with_capacity(blocks.iter().map(|b| b.len()).sum());
        loop {
            let before = out.len();
            out.extend(blocks.iter_mut().filter_map(Iterator::next));
            if out.len() == before {
                return out;
            }
        }
    }
}

struct Block {
    shards: Vec<Option<Vec<u8>>>,
    data: usize,
    received: usize,
    done: bool,
}

struct PartialFrame {
    header: ShardHeader,
    blocks: Vec<Option<Block>>,
    complete_blocks: usize,
    shard_size: usize,
    /// When its first shard arrived (`now_us` clock).
    first_us: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Frame {
    pub stream_id: u8,
    pub frame_id: u32,
    pub keyframe: bool,
    pub capture_us: u64,
    /// Capture → sent on the sender, in units of 10 µs.
    pub encode_us: u16,
    pub data: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Output {
    Frame(Frame),
    /// One or more frames older than the one just completed were lost: the
    /// decoder's reference chain is broken until the next keyframe.
    Lost {
        frames: u32,
    },
}

/// `a` comes after `b` in frame order (wrap-around aware: ids are only
/// compared within ±2^31 of each other).
fn newer(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}

/// Rebuilds frames for one stream. Frames are delivered strictly in order and
/// as soon as they are complete; an older incomplete frame is abandoned the
/// moment a newer one completes (no waiting).
#[derive(Default)]
pub struct Reassembler {
    pending: BTreeMap<u32, PartialFrame>,
    last_delivered: Option<u32>,
    codecs: CodecCache,
}

impl Reassembler {
    pub fn push(&mut self, datagram: &[u8]) -> Vec<Output> {
        self.push_at(datagram, tablex_proto::clock::now_us())
    }

    /// [`Reassembler::push`] with an explicit arrival time (tests).
    pub fn push_at(&mut self, datagram: &[u8], now_us: u64) -> Vec<Output> {
        let Ok(h) = ShardHeader::read(datagram) else {
            return vec![];
        };
        let payload = &datagram[HEADER_LEN..];
        if self
            .last_delivered
            .is_some_and(|last| !newer(h.frame_id, last))
        {
            return vec![]; // late shard of a frame already delivered or abandoned
        }
        let total = h.data_shards as usize + h.parity_shards as usize;
        // Every block has parity: a header without it is not ours (and
        // Reed-Solomon has no code for it).
        if h.data_shards == 0
            || h.parity_shards == 0
            || total > 255
            || h.shard_index as usize >= total
            || h.block_index >= h.block_count
            || payload.is_empty()
        {
            return vec![];
        }

        let frame = self
            .pending
            .entry(h.frame_id)
            .or_insert_with(|| PartialFrame {
                header: h,
                blocks: (0..h.block_count).map(|_| None).collect(),
                complete_blocks: 0,
                shard_size: payload.len(),
                first_us: now_us,
            });
        if payload.len() != frame.shard_size || h.block_count != frame.header.block_count {
            return vec![];
        }
        let block = frame.blocks[h.block_index as usize].get_or_insert_with(|| Block {
            shards: vec![None; total],
            data: h.data_shards as usize,
            received: 0,
            done: false,
        });
        if block.done
            || block.shards.len() != total
            || block.shards[h.shard_index as usize].is_some()
        {
            return vec![];
        }
        block.shards[h.shard_index as usize] = Some(payload.to_vec());
        block.received += 1;
        if block.received < block.data {
            return vec![];
        }
        let parity = total - block.data;
        // Usual case, nothing lost: no code needed.
        let complete = block.shards[..block.data].iter().all(Option::is_some);
        if !complete
            && self
                .codecs
                .get(block.data, parity)
                .reconstruct_data(&mut block.shards)
                .is_err()
        {
            return vec![];
        }
        block.done = true;
        frame.complete_blocks += 1;
        if frame.complete_blocks < frame.blocks.len() {
            return vec![];
        }

        let frame = self.pending.remove(&h.frame_id).expect("present");
        // `frame_len` comes from the remote: never trust it for allocation.
        let available: usize = frame
            .blocks
            .iter()
            .flatten()
            .map(|b| {
                b.shards
                    .iter()
                    .take(b.data)
                    .flatten()
                    .map(|s| s.len())
                    .sum::<usize>()
            })
            .sum();
        let mut data = Vec::with_capacity(available.min(frame.header.frame_len as usize));
        for block in frame.blocks.into_iter().flatten() {
            for shard in block.shards.into_iter().take(block.data).flatten() {
                data.extend_from_slice(&shard);
            }
        }
        data.truncate(frame.header.frame_len as usize);

        let mut out = vec![];
        let expected = self
            .last_delivered
            .map_or(h.frame_id, |l| l.wrapping_add(1));
        // Abandon everything older than the frame just completed.
        self.pending.retain(|&id, _| newer(id, h.frame_id));
        if h.frame_id != expected && !h.is_keyframe() {
            out.push(Output::Lost {
                frames: h.frame_id.wrapping_sub(expected),
            });
        }
        self.last_delivered = Some(h.frame_id);
        out.push(Output::Frame(Frame {
            stream_id: h.stream_id,
            frame_id: h.frame_id,
            keyframe: h.is_keyframe(),
            capture_us: h.capture_us,
            encode_us: h.encode_us,
            data,
        }));
        out
    }

    /// Gives up on frames still incomplete `max_age_us` after their first
    /// shard arrived. Without this, losing the *last* frame before the screen
    /// goes static would never be noticed (only a newer frame reveals a gap).
    pub fn expire(&mut self, now_us: u64, max_age_us: u64) -> Option<Output> {
        let stale = self
            .pending
            .iter()
            .filter(|(_, f)| now_us.saturating_sub(f.first_us) > max_age_us)
            .map(|(&id, _)| id)
            .reduce(|a, b| if newer(b, a) { b } else { a })?;
        let expected = self.last_delivered.map_or_else(
            || {
                let ids = self.pending.keys().copied();
                ids.reduce(|a, b| if newer(a, b) { b } else { a })
                    .expect("not empty")
            },
            |l| l.wrapping_add(1),
        );
        self.pending.retain(|&id, _| newer(id, stale));
        self.last_delivered = Some(stale);
        Some(Output::Lost {
            frames: stale.wrapping_sub(expected).wrapping_add(1),
        })
    }

    /// Frames currently waiting for shards.
    pub fn pending(&self) -> usize {
        self.pending.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tablex_proto::video::flags;

    fn frame(len: usize, seed: u8) -> Vec<u8> {
        (0..len)
            .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
            .collect()
    }

    fn meta(id: u32, key: bool) -> FrameMeta {
        FrameMeta {
            stream_id: 1,
            flags: if key { flags::KEYFRAME } else { 0 },
            frame_id: id,
            capture_us: 99,
            encode_us: 123,
        }
    }

    fn frames(out: Vec<Output>) -> Vec<Frame> {
        out.into_iter()
            .filter_map(|o| {
                if let Output::Frame(f) = o {
                    Some(f)
                } else {
                    None
                }
            })
            .collect()
    }

    #[test]
    fn roundtrip_without_loss() {
        let mut s = Sharder::new(1200, 20);
        let mut r = Reassembler::default();
        for (id, len) in [(0, 0), (1, 10), (2, 1176), (3, 5000), (4, 600_000)] {
            let data = frame(len, id as u8);
            let got: Vec<_> = s
                .shard(&meta(id, id == 0), &data)
                .iter()
                .flat_map(|d| r.push(d))
                .collect();
            let got = frames(got);
            assert_eq!(got.len(), 1, "frame {id}");
            assert_eq!(got[0].data, data);
            assert_eq!(got[0].keyframe, id == 0);
            assert_eq!((got[0].capture_us, got[0].encode_us), (99, 123));
        }
        assert_eq!(r.pending(), 0);
    }

    #[test]
    fn recovers_from_loss_within_parity() {
        let mut s = Sharder::new(1200, 20);
        let mut r = Reassembler::default();
        let data = frame(300_000, 7); // 2 blocks
        let shards = s.shard(&meta(0, true), &data);
        // Drop every 7th shard (~14% < 20% parity) and deliver in reverse order.
        let kept: Vec<_> = shards
            .iter()
            .enumerate()
            .filter(|(i, _)| i % 7 != 3)
            .map(|(_, d)| d)
            .collect();
        let got = frames(kept.iter().rev().flat_map(|d| r.push(d)).collect());
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].data, data);
    }

    /// Wi-Fi loses datagrams in bursts, not one here and there.
    #[test]
    fn recovers_from_a_burst() {
        let data = frame(600_000, 7);
        let shards = Sharder::new(1200, 20).shard(&meta(0, true), &data);
        for start in (0..shards.len() - 80).step_by(37) {
            let mut r = Reassembler::default();
            let kept = shards[..start].iter().chain(&shards[start + 80..]);
            let got = frames(kept.flat_map(|d| r.push(d)).collect());
            assert_eq!(got.len(), 1, "burst at {start}");
            assert_eq!(got[0].data, data);
        }
        // A small frame, two datagrams lost.
        let data = frame(4_000, 7);
        let shards = Sharder::new(1200, 20).shard(&meta(0, true), &data);
        let mut r = Reassembler::default();
        let got = frames(shards[2..].iter().flat_map(|d| r.push(d)).collect());
        assert_eq!(got[0].data, data);
    }

    /// Large blocks stall the video for ~15 ms at each new frame size.
    #[test]
    fn blocks_stay_small() {
        for len in [100, 90_000, 234_000, 3_000_000] {
            for d in Sharder::new(1200, 20).shard(&meta(0, true), &frame(len, 1)) {
                assert!(ShardHeader::read(&d).unwrap().data_shards <= 64);
            }
        }
        // Absurdly large, but it must not panic (abort) either.
        let huge = Sharder::new(1200, 20).shard(&meta(0, true), &vec![0; 30_000_000]);
        assert!(!huge.is_empty());
    }

    #[test]
    fn reports_unrecoverable_loss_and_skips_old_frame() {
        let mut s = Sharder::new(1200, 10);
        let mut r = Reassembler::default();
        let f0 = s.shard(&meta(0, true), &frame(20_000, 0));
        let f1 = s.shard(&meta(1, false), &frame(20_000, 1));
        let f2 = s.shard(&meta(2, false), &frame(20_000, 2));
        for d in &f0 {
            r.push(d);
        }
        // Frame 1 loses half its shards; frame 2 arrives intact.
        for d in f1.iter().step_by(2) {
            assert!(frames(r.push(d)).is_empty());
        }
        let out: Vec<_> = f2.iter().flat_map(|d| r.push(d)).collect();
        assert_eq!(out[0], Output::Lost { frames: 1 });
        assert!(matches!(&out[1], Output::Frame(f) if f.frame_id == 2));
        // Remaining shards of frame 1 arriving late are ignored.
        for d in f1.iter().skip(1).step_by(2) {
            assert!(r.push(d).is_empty());
        }
        assert_eq!(r.pending(), 0);
    }

    #[test]
    fn expires_a_stuck_last_frame() {
        let mut s = Sharder::new(1200, 0);
        let mut r = Reassembler::default();
        let frame = vec![7u8; 5000];
        let d = s.shard(&meta(0, true), &frame);
        for x in &d {
            r.push_at(x, 0);
        }
        // Frame 1 loses a shard and nothing follows (static screen).
        let d = s.shard(&meta(1, false), &frame);
        r.push_at(&d[0], 1_000);
        assert_eq!(r.expire(10_000, 40_000), None);
        assert_eq!(r.expire(50_000, 40_000), Some(Output::Lost { frames: 1 }));
        assert_eq!(r.pending(), 0);
        // Late shards of the abandoned frame are ignored.
        assert!(r.push_at(&d[1], 60_000).is_empty());
    }

    #[test]
    fn ignores_garbage() {
        let mut r = Reassembler::default();
        assert!(r.push(&[1, 2, 3]).is_empty());
        assert!(r.push(&[0u8; 100]).is_empty());
    }

    /// Corrupted or hostile shards never panic (the release build aborts on
    /// panic: it would take the whole app down).
    #[test]
    fn mutated_shards_never_panic() {
        let mut rng = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let mut s = Sharder::new(200, 20);
        let mut r = Reassembler::default();
        for id in 0..400u32 {
            for d in s.shard(&meta(id, id % 10 == 0), &frame(900, id as u8)) {
                let mut d = d.to_vec();
                for _ in 0..next() % 3 {
                    let i = (next() % HEADER_LEN as u64) as usize;
                    d[i] = next() as u8;
                }
                d.truncate(d.len() - (next() % 4 == 0) as usize * (next() % 150) as usize);
                r.push_at(&d, id as u64 * 1_000);
            }
            r.expire(id as u64 * 1_000, 40_000);
        }
    }

    #[test]
    fn shard_without_parity_is_ignored() {
        let mut s = Sharder::new(1200, 20);
        let mut d = s.shard(&meta(1, true), &frame(100, 1)).remove(0).to_vec();
        d[10..12].copy_from_slice(&0u16.to_le_bytes());
        assert!(Reassembler::default().push(&d).is_empty());
    }

    #[test]
    fn frame_ids_wrap_around() {
        let mut s = Sharder::new(1200, 0);
        let mut r = Reassembler::default();
        for id in [u32::MAX - 1, u32::MAX, 0, 1] {
            let got: Vec<_> = s
                .shard(&meta(id, id == u32::MAX - 1), &frame(3000, id as u8))
                .iter()
                .flat_map(|d| r.push(d))
                .collect();
            assert!(
                matches!(&got[..], [Output::Frame(f)] if f.frame_id == id),
                "frame {id}: {} outputs",
                got.len()
            );
        }
    }

    #[test]
    fn huge_frame_len_does_not_allocate() {
        let mut s = Sharder::new(1200, 0);
        let mut d = s.shard(&meta(1, true), &frame(100, 1)).remove(0).to_vec();
        // Forge frame_len (header bytes 12..16) = u32::MAX.
        d[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        let len = d.len();
        let out = Reassembler::default().push(&d);
        // Delivered with what actually arrived; no 4 GB allocation.
        assert!(matches!(&out[..], [Output::Frame(f)] if f.data.len() <= len));
    }
}
