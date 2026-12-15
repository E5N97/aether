//! Loss- and reorder-tolerant frame reassembly. No jitter buffer: the moment a frame is
//! complete it is delivered, and every older incomplete frame is discarded (newest wins).
//!
//! This is the reference implementation; the Swift client mirrors it (and will hand shards
//! to VideoToolbox as a multi-block `CMBlockBuffer` to avoid the final concat).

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
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ReassemblyStats {
    pub datagrams: u64,
    pub malformed: u64,
    pub late: u64,
    pub duplicate: u64,
    pub inconsistent: u64,
    pub parity_ignored: u64,
    pub delivered: u64,
    pub dropped_incomplete: u64,
}

struct Partial {
    frame_id: u32,
    flags: Flags,
    capture_ts_us: u64,
    encode_ts_us: u64,
    data_shards: u16,
    received: u16,
    shards: Vec<Option<Box<[u8]>>>,
}

pub struct Reassembler {
    stream_id: u16,
    max_in_flight: usize,
    partials: Vec<Partial>,
    last_delivered: Option<u32>,
    stats: ReassemblyStats,
}

impl Reassembler {
    /// `max_in_flight`: how many incomplete frames to track at once (4 ≈ 33 ms at 120 fps).
    pub fn new(stream_id: u16, max_in_flight: usize) -> Self {
        assert!(max_in_flight >= 1);
        Reassembler { stream_id, max_in_flight, partials: Vec::new(), last_delivered: None, stats: Default::default() }
    }

    pub fn stats(&self) -> ReassemblyStats {
        self.stats
    }

    /// Feed one datagram. Returns a frame when one becomes complete.
    pub fn push(&mut self, datagram: &[u8]) -> Result<Option<ReassembledFrame>, HeaderError> {
        self.stats.datagrams += 1;
        let (h, payload) = VideoHeader::parse(datagram).inspect_err(|_| self.stats.malformed += 1)?;
        if h.stream_id != self.stream_id {
            self.stats.inconsistent += 1;
            return Ok(None);
        }
        if let Some(last) = self.last_delivered {
            if !frame_newer(h.frame_id, last) {
                self.stats.late += 1;
                return Ok(None);
            }
        }
        if h.is_parity() {
            // TODO(M1): Reed–Solomon recovery. Until then parity is counted and ignored.
            self.stats.parity_ignored += 1;
            return Ok(None);
        }

        let idx = match self.partials.iter().position(|p| p.frame_id == h.frame_id) {
            Some(i) => i,
            None => {
                if self.partials.len() == self.max_in_flight {
                    let oldest = (0..self.partials.len())
                        .min_by(|&a, &b| {
                            if frame_newer(self.partials[a].frame_id, self.partials[b].frame_id) {
                                std::cmp::Ordering::Greater
                            } else {
                                std::cmp::Ordering::Less
                            }
                        })
                        .unwrap();
                    // Don't let a stale straggler evict newer work.
                    if frame_newer(self.partials[oldest].frame_id, h.frame_id) {
                        self.stats.late += 1;
                        return Ok(None);
                    }
                    self.partials.swap_remove(oldest);
                    self.stats.dropped_incomplete += 1;
                }
                self.partials.push(Partial {
                    frame_id: h.frame_id,
                    flags: h.flags,
                    capture_ts_us: h.capture_ts_us,
                    encode_ts_us: h.encode_ts_us,
                    data_shards: h.data_shards,
                    received: 0,
                    shards: vec![None; h.data_shards as usize],
                });
                self.partials.len() - 1
            }
        };

        let p = &mut self.partials[idx];
        if p.data_shards != h.data_shards {
            self.stats.inconsistent += 1;
            return Ok(None);
        }
        let slot = &mut p.shards[h.shard_index as usize];
        if slot.is_some() {
            self.stats.duplicate += 1;
            return Ok(None);
        }
        *slot = Some(payload.into());
        p.received += 1;
        if p.received < p.data_shards {
            return Ok(None);
        }

        // Complete: deliver it and discard everything older.
        let done = self.partials.swap_remove(idx);
        let before = self.partials.len();
        self.partials.retain(|q| frame_newer(q.frame_id, done.frame_id));
        self.stats.dropped_incomplete += (before - self.partials.len()) as u64;

        let frames_skipped = match self.last_delivered {
            Some(last) => done.frame_id.wrapping_sub(last).wrapping_sub(1),
            None => 0,
        };
        self.last_delivered = Some(done.frame_id);
        self.stats.delivered += 1;

        let len = done.shards.iter().map(|s| s.as_ref().unwrap().len()).sum();
        let mut data = Vec::with_capacity(len);
        for s in &done.shards {
            data.extend_from_slice(s.as_ref().unwrap());
        }
        Ok(Some(ReassembledFrame {
            stream_id: self.stream_id,
            frame_id: done.frame_id,
            flags: done.flags,
            capture_ts_us: done.capture_ts_us,
            encode_ts_us: done.encode_ts_us,
            data,
            frames_skipped,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packetize::{FrameMeta, Packetizer};
    use crate::Codec;

    fn frame_bytes(id: u32, len: usize) -> Vec<u8> {
        (0..len).map(|i| (i as u32 ^ id) as u8).collect()
    }

    fn datagrams(id: u32, len: usize) -> Vec<Vec<u8>> {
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
        Packetizer::new(232).packetize(&meta, &frame_bytes(id, len), |d| out.push(d.to_vec()));
        out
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
        // the lost shard of frame 1 arrives late: ignored, never delivered out of order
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
        // frame 6 finishes first; frame 5 then becomes late and is dropped.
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
}
