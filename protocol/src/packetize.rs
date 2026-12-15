//! Split one encoded access unit into self-contained datagrams, optionally with FEC parity.
//!
//! All shards of a frame share one logical size (`shard_capacity`); only the last data shard
//! may be shorter on the wire. With FEC the data stream is `u32 BE len ‖ frame` (see `fec`).

use crate::fec::{self, Layout};
use crate::header::{Codec, Flags, VideoHeader, HEADER_LEN};

#[derive(Clone, Copy, Debug)]
pub struct FrameMeta {
    pub stream_id: u16,
    pub frame_id: u32,
    pub keyframe: bool,
    pub codec: Codec,
    pub hdr: bool,
    pub capture_ts_us: u64,
    pub encode_ts_us: u64,
}

pub struct Packetizer {
    max_datagram: usize,
    fec_percent: u8,
    fec_min_parity: usize,
    fec: fec::Codec,
    scratch: Vec<u8>,
    shards: Vec<Vec<u8>>,
}

impl Packetizer {
    /// `max_datagram` must come from the live connection (`quinn::Connection::max_datagram_size`),
    /// never a constant — the Tailscale path leaves roughly 1200 bytes.
    pub fn new(max_datagram: usize) -> Self {
        assert!(max_datagram > HEADER_LEN, "datagram too small for header");
        Packetizer { max_datagram, fec_percent: 0, fec_min_parity: 0, fec: Default::default(), scratch: Vec::new(), shards: Vec::new() }
    }

    pub fn with_fec(mut self, percent: u8) -> Self {
        self.fec_percent = percent;
        self
    }

    pub fn set_fec_percent(&mut self, percent: u8) {
        self.fec_percent = percent;
    }

    /// Minimum parity shards per frame when FEC is on (see `fec::parity_for`).
    pub fn with_fec_min_parity(mut self, n: usize) -> Self {
        self.fec_min_parity = n;
        self
    }

    pub fn set_fec_min_parity(&mut self, n: usize) {
        self.fec_min_parity = n;
    }

    pub fn set_max_datagram(&mut self, max_datagram: usize) {
        assert!(max_datagram > HEADER_LEN);
        self.max_datagram = max_datagram;
    }

    #[inline]
    pub fn shard_capacity(&self) -> usize {
        (self.max_datagram - HEADER_LEN).min(u16::MAX as usize)
    }

    /// Emits each datagram through `emit` (which should hand it straight to the socket),
    /// data shards first so the receiver can finish without parity in the common case.
    /// Returns `(data_shards, parity_shards)`.
    pub fn packetize(&mut self, meta: &FrameMeta, frame: &[u8], mut emit: impl FnMut(&[u8])) -> (u16, u16) {
        let cap = self.shard_capacity();
        let use_fec = self.fec_percent > 0;
        let prefix = if use_fec { 4 } else { 0 };
        let logical_len = frame.len() + prefix;
        let k = logical_len.div_ceil(cap).max(1);
        let m = fec::parity_for(k, self.fec_percent, self.fec_min_parity);
        let data_shards = u16::try_from(k).expect("frame too large");
        let parity_shards = u16::try_from(m).expect("too many parity shards");
        assert!(k + m <= u16::MAX as usize);
        let flags = Flags { keyframe: meta.keyframe, fec: use_fec, codec: meta.codec, hdr: meta.hdr };

        // Byte `i` of the logical data stream.
        let len_be = (frame.len() as u32).to_be_bytes();
        let chunk = |i: usize, out: &mut Vec<u8>| {
            let start = i * cap;
            let end = ((i + 1) * cap).min(logical_len);
            for pos in start..end.min(prefix) {
                out.push(len_be[pos]);
            }
            let fs = start.max(prefix) - prefix;
            let fe = end.max(prefix) - prefix;
            if fe > fs {
                out.extend_from_slice(&frame[fs..fe]);
            }
        };

        let mut header = VideoHeader {
            flags,
            stream_id: meta.stream_id,
            frame_id: meta.frame_id,
            shard_index: 0,
            data_shards,
            parity_shards,
            payload_len: 0,
            capture_ts_us: meta.capture_ts_us,
            encode_ts_us: meta.encode_ts_us,
        };

        if m > 0 {
            // Build padded shards, compute parity, then send everything.
            self.shards.resize_with(k + m, Vec::new);
            for (i, s) in self.shards.iter_mut().enumerate() {
                s.clear();
                if i < k {
                    chunk(i, s);
                }
                s.resize(cap, 0);
            }
            self.fec.encode(Layout::new(k, m), &mut self.shards);
        }

        for i in 0..k + m {
            self.scratch.clear();
            self.scratch.resize(HEADER_LEN, 0);
            if m > 0 {
                let real = if i < k { (((i + 1) * cap).min(logical_len)) - i * cap } else { cap };
                self.scratch.extend_from_slice(&self.shards[i][..real]);
            } else {
                chunk(i, &mut self.scratch);
            }
            header.shard_index = i as u16;
            header.payload_len = (self.scratch.len() - HEADER_LEN) as u16;
            header.write(&mut self.scratch);
            emit(&self.scratch);
        }
        (data_shards, parity_shards)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn meta(frame_id: u32) -> FrameMeta {
        FrameMeta {
            stream_id: 1,
            frame_id,
            keyframe: frame_id == 0,
            codec: Codec::H264,
            hdr: false,
            capture_ts_us: 1_000 + frame_id as u64,
            encode_ts_us: 2_000 + frame_id as u64,
        }
    }

    #[test]
    fn splits_and_respects_mtu() {
        let mut p = Packetizer::new(1200);
        let frame: Vec<u8> = (0..5000u32).map(|i| i as u8).collect();
        let mut out = Vec::new();
        let (n, m) = p.packetize(&meta(7), &frame, |d| out.push(d.to_vec()));
        assert_eq!((n as usize, m), (5000usize.div_ceil(1200 - HEADER_LEN), 0));
        assert!(out.iter().all(|d| d.len() <= 1200));
        let joined: Vec<u8> = out.iter().flat_map(|d| d[HEADER_LEN..].to_vec()).collect();
        assert_eq!(joined, frame);
    }

    #[test]
    fn fec_adds_parity_and_prefix() {
        let mut p = Packetizer::new(1200).with_fec(10);
        let frame = vec![7u8; 20_000];
        let mut out = Vec::new();
        let (k, m) = p.packetize(&meta(1), &frame, |d| out.push(d.to_vec()));
        assert_eq!(out.len(), (k + m) as usize);
        assert!(m >= 2);
        assert!(out.iter().all(|d| d.len() <= 1200));
        assert_eq!(&out[0][HEADER_LEN..HEADER_LEN + 4], &20_000u32.to_be_bytes());
    }

    #[test]
    fn empty_frame_is_one_shard() {
        let mut p = Packetizer::new(1200);
        let mut count = 0;
        assert_eq!(p.packetize(&meta(1), &[], |_| count += 1), (1, 0));
        assert_eq!(count, 1);
    }
}
