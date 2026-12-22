//! Loss- and reorder-tolerant frame reassembly with Reed–Solomon recovery. No jitter buffer:
//! a frame is delivered the instant it is recoverable, and every older incomplete frame is
//! discarded (newest wins).
//!
//! This is the reference implementation; the Swift client mirrors it.

use crate::fec::{self, Layout};
use crate::frame_newer;
use crate::header::{Flags, HeaderError, VideoHeader};

#[derive(Debug)]
pub struct ReassembledFrame {
    pub stream_id: u16,
    pub frame_id: u32,
    pub flags: Flags,
    pub capture_ts_us: u64,
    pub encode_ts_us: u64,
    pub data: Vec<u8>,
    /// Frames between the previously delivered frame and this one that were never delivered.
    /// Non-zero on a non-keyframe means references may be broken → request a keyframe / RFI.
    pub frames_skipped: u32,
    /// Data shards rebuilt from parity for this frame.
    pub recovered_shards: u16,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ReassemblyStats {
    pub datagrams: u64,
    pub malformed: u64,
    pub late: u64,
    /// Parity for a frame that had already completed from data shards (healthy, not loss).
    pub parity_unused: u64,
    pub duplicate: u64,
    pub inconsistent: u64,
    pub delivered: u64,
    pub recovered_frames: u64,
    pub dropped_incomplete: u64,
}

struct Partial {
    frame_id: u32,
    flags: Flags,
    capture_ts_us: u64,
    encode_ts_us: u64,
    layout: Layout,
    shard_size: usize,
    shards: Vec<Option<Vec<u8>>>,
    have: Vec<u16>, // per block
    need: Vec<u16>, // per block = data shards in block
    blocks_ready: usize,
}

impl Partial {
    fn new(h: &VideoHeader) -> Self {
        let layout = Layout::new(h.data_shards as usize, h.parity_shards as usize);
        let need: Vec<u16> = (0..layout.blocks).map(|b| layout.block_shape(b).0 as u16).collect();
        Partial {
            frame_id: h.frame_id,
            flags: h.flags,
            capture_ts_us: h.capture_ts_us,
            encode_ts_us: h.encode_ts_us,
            layout,
            shard_size: 0,
            shards: vec![None; layout.data + layout.parity],
            have: vec![0; layout.blocks],
            blocks_ready: need.iter().filter(|&&n| n == 0).count(),
            need,
        }
    }
}

pub struct Reassembler {
    stream_id: u16,
    max_in_flight: usize,
    partials: Vec<Partial>,
    last_delivered: Option<u32>,
    fec: fec::Codec,
    stats: ReassemblyStats,
}

impl Reassembler {
    /// `max_in_flight`: how many incomplete frames to track at once (4 ≈ 33 ms at 120 fps).
    pub fn new(stream_id: u16, max_in_flight: usize) -> Self {
        assert!(max_in_flight >= 1);
        Reassembler {
            stream_id,
            max_in_flight,
            partials: Vec::new(),
            last_delivered: None,
            fec: Default::default(),
            stats: Default::default(),
        }
    }

    pub fn stats(&self) -> ReassemblyStats {
        self.stats
    }

    /// The newest frame that has begun to arrive and is not complete.
    pub fn newest_pending(&self) -> Option<u32> {
        self.partials.iter().map(|p| p.frame_id).reduce(|a, b| if frame_newer(b, a) { b } else { a })
    }

    /// Forget delivery history (e.g. after a keyframe request or stream restart).
    pub fn reset(&mut self) {
        self.partials.clear();
        self.last_delivered = None;
    }

    /// Feed one datagram. Returns a frame when one becomes complete or recoverable.
    pub fn push(&mut self, datagram: &[u8]) -> Result<Option<ReassembledFrame>, HeaderError> {
        self.stats.datagrams += 1;
        let (h, payload) = VideoHeader::parse(datagram).inspect_err(|_| self.stats.malformed += 1)?;
        if h.stream_id != self.stream_id {
            self.stats.inconsistent += 1;
            return Ok(None);
        }
        if let Some(last) = self.last_delivered {
            if !frame_newer(h.frame_id, last) {
                if h.is_parity() && h.frame_id == last {
                    self.stats.parity_unused += 1; // frame already complete from data alone
                } else {
                    self.stats.late += 1;
                }
                return Ok(None);
            }
        }

        let idx = match self.partials.iter().position(|p| p.frame_id == h.frame_id) {
            Some(i) => i,
            None => {
                if self.partials.len() == self.max_in_flight {
                    let oldest = (0..self.partials.len())
                        .reduce(|a, b| if frame_newer(self.partials[a].frame_id, self.partials[b].frame_id) { b } else { a })
                        .unwrap();
                    // Don't let a stale straggler evict newer work.
                    if frame_newer(self.partials[oldest].frame_id, h.frame_id) {
                        self.stats.late += 1;
                        return Ok(None);
                    }
                    self.partials.swap_remove(oldest);
                    self.stats.dropped_incomplete += 1;
                }
                self.partials.push(Partial::new(&h));
                self.partials.len() - 1
            }
        };

        let p = &mut self.partials[idx];
        if p.layout.data != h.data_shards as usize || p.layout.parity != h.parity_shards as usize {
            self.stats.inconsistent += 1;
            return Ok(None);
        }
        let si = h.shard_index as usize;
        if p.shards[si].is_some() {
            self.stats.duplicate += 1;
            return Ok(None);
        }
        p.shard_size = p.shard_size.max(payload.len());
        p.shards[si] = Some(payload.to_vec());
        let b = p.layout.block_of(si);
        p.have[b] += 1;
        if p.have[b] == p.need[b] {
            p.blocks_ready += 1;
        }
        if p.blocks_ready < p.layout.blocks {
            return Ok(None);
        }

        // Recoverable: deliver it and discard everything older.
        let mut done = self.partials.swap_remove(idx);
        let before = self.partials.len();
        self.partials.retain(|q| frame_newer(q.frame_id, done.frame_id));
        self.stats.dropped_incomplete += (before - self.partials.len()) as u64;

        let k = done.layout.data;
        let missing = done.shards[..k].iter().filter(|s| s.is_none()).count() as u16;
        if missing > 0 {
            // Parity shards are always full size, so shard_size is known here.
            for s in done.shards.iter_mut().flatten() {
                s.resize(done.shard_size, 0);
            }
            if !self.fec.reconstruct(done.layout, &mut done.shards) {
                self.stats.dropped_incomplete += 1;
                return Ok(None);
            }
            self.stats.recovered_frames += 1;
        }

        let mut data = Vec::with_capacity(k * done.shard_size);
        for s in &done.shards[..k] {
            data.extend_from_slice(s.as_ref().unwrap());
        }
        if done.flags.fec {
            if data.len() < 4 {
                self.stats.malformed += 1;
                return Ok(None);
            }
            let len = u32::from_be_bytes(data[..4].try_into().unwrap()) as usize;
            if len > data.len() - 4 {
                self.stats.malformed += 1;
                return Ok(None);
            }
            data.drain(..4);
            data.truncate(len);
        }

        let frames_skipped = match self.last_delivered {
            Some(last) => done.frame_id.wrapping_sub(last).wrapping_sub(1),
            None => 0,
        };
        self.last_delivered = Some(done.frame_id);
        self.stats.delivered += 1;

        Ok(Some(ReassembledFrame {
            stream_id: self.stream_id,
            frame_id: done.frame_id,
            flags: done.flags,
            capture_ts_us: done.capture_ts_us,
            encode_ts_us: done.encode_ts_us,
            data,
            frames_skipped,
            recovered_shards: missing,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packetize::{FrameMeta, Packetizer};
    use crate::Codec;

    fn frame_bytes(id: u32, len: usize) -> Vec<u8> {
        (0..len).map(|i| (i as u32 ^ id.wrapping_mul(31)) as u8).collect()
    }

    fn datagrams_fec(id: u32, len: usize, fec: u8, mtu: usize) -> Vec<Vec<u8>> {
        let meta = FrameMeta {
            stream_id: 1,
            frame_id: id,
            keyframe: false,
            codec: Codec::H264,
            hdr: false,
            capture_ts_us: id as u64,
            encode_ts_us: id as u64 + 1,
        };
        let mut out = Vec::new();
        Packetizer::new(mtu).with_fec(fec).packetize(&meta, &frame_bytes(id, len), |d| out.push(d.to_vec()));
        out
    }

    fn datagrams(id: u32, len: usize) -> Vec<Vec<u8>> {
        datagrams_fec(id, len, 0, 232)
    }

    fn feed(r: &mut Reassembler, ds: &[Vec<u8>]) -> Vec<ReassembledFrame> {
        ds.iter().filter_map(|d| r.push(d).unwrap()).collect()
    }

    #[test]
    fn in_order_and_reordered() {
        let mut r = Reassembler::new(1, 4);
        let mut ds = datagrams(0, 1000);
        assert_eq!(feed(&mut r, &ds)[0].data, frame_bytes(0, 1000));
        ds = datagrams(1, 1000);
        ds.reverse();
        let out = feed(&mut r, &ds);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].data, frame_bytes(1, 1000));
        assert_eq!(out[0].frames_skipped, 0);
    }

    #[test]
    fn newer_frame_wins_over_incomplete_older() {
        let mut r = Reassembler::new(1, 4);
        let mut f1 = datagrams(1, 1000);
        f1.pop(); // frame 1 loses a shard
        assert!(feed(&mut r, &f1).is_empty());
        let out = feed(&mut r, &datagrams(2, 1000));
        assert_eq!(out[0].frame_id, 2);
        assert_eq!(r.stats().dropped_incomplete, 1);
        let late = datagrams(1, 1000).pop().unwrap();
        assert!(r.push(&late).unwrap().is_none());
        assert_eq!(r.stats().late, 1);
    }

    #[test]
    fn reports_skipped_frames() {
        let mut r = Reassembler::new(1, 4);
        feed(&mut r, &datagrams(10, 300));
        let out = feed(&mut r, &datagrams(13, 300));
        assert_eq!(out[0].frames_skipped, 2);
    }

    #[test]
    fn interleaved_frames_and_duplicates() {
        let mut r = Reassembler::new(1, 4);
        let a = datagrams(5, 900);
        let b = datagrams(6, 900);
        let mut out = Vec::new();
        for (x, y) in a.iter().zip(b.iter()) {
            out.extend(r.push(y).unwrap());
            out.extend(r.push(x).unwrap());
            let _ = r.push(y).unwrap(); // duplicate (or late once frame 6 is delivered)
        }
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].frame_id, 6);
        assert!(r.stats().duplicate > 0);
    }

    #[test]
    fn wraparound() {
        let mut r = Reassembler::new(1, 4);
        assert_eq!(feed(&mut r, &datagrams(u32::MAX, 500))[0].frame_id, u32::MAX);
        let out = feed(&mut r, &datagrams(0, 500));
        assert_eq!(out[0].frame_id, 0);
        assert_eq!(out[0].frames_skipped, 0);
    }

    #[test]
    fn bounded_in_flight() {
        let mut r = Reassembler::new(1, 2);
        for id in 0..10 {
            let mut d = datagrams(id, 1000);
            d.pop();
            feed(&mut r, &d);
        }
        assert_eq!(r.stats().dropped_incomplete, 8);
        assert_eq!(feed(&mut r, &datagrams(10, 1000)).len(), 1);
    }

    #[test]
    fn wrong_stream_ignored() {
        let mut r = Reassembler::new(2, 4);
        assert!(feed(&mut r, &datagrams(0, 100)).is_empty());
        assert_eq!(r.stats().inconsistent, 1);
    }

    #[test]
    fn fec_recovers_loss_and_delivers_early() {
        let mut r = Reassembler::new(1, 4);
        let len = 50_000;
        let mut ds = datagrams_fec(3, len, 10, 1200);
        // drop 2 data shards anywhere; parity covers it
        ds.remove(7);
        ds.remove(20);
        let out = feed(&mut r, &ds);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].data, frame_bytes(3, len));
        assert_eq!(out[0].recovered_shards, 2);
        assert_eq!(r.stats().recovered_frames, 1);
    }

    #[test]
    fn fec_large_keyframe_multiblock() {
        let mut r = Reassembler::new(1, 4);
        let len = 600_000; // > 253 shards → several RS blocks
        let ds: Vec<_> = datagrams_fec(9, len, 15, 1200).into_iter().enumerate()
            .filter(|(i, _)| i % 17 != 0) // ~6% uniform loss
            .map(|(_, d)| d).collect();
        let out = feed(&mut r, &ds);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].data, frame_bytes(9, len));
    }

    #[test]
    fn fec_no_loss_needs_no_parity() {
        let mut r = Reassembler::new(1, 4);
        let ds = datagrams_fec(4, 10_000, 20, 1200);
        let (h, _) = VideoHeader::parse(&ds[0]).unwrap();
        let data_only = &ds[..h.data_shards as usize];
        let out = feed(&mut r, data_only);
        assert_eq!(out[0].data, frame_bytes(4, 10_000));
        assert_eq!(out[0].recovered_shards, 0);
    }
}
