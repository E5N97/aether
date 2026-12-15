//! Split one encoded access unit into self-contained datagrams.
//!
//! All shards of a frame have the same capacity; only the last data shard may be shorter.
//! FEC parity (Reed–Solomon over equal-sized shards) is added in M1; until then
//! `parity_shards == 0`.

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
    scratch: Vec<u8>,
}

impl Packetizer {
    /// `max_datagram` must come from the live connection (`quinn::Connection::max_datagram_size`),
    /// never a constant — the Tailscale path MTU leaves roughly 1200 bytes.
    pub fn new(max_datagram: usize) -> Self {
        assert!(max_datagram > HEADER_LEN, "datagram too small for header");
        Packetizer { max_datagram, scratch: Vec::with_capacity(max_datagram) }
    }

    pub fn set_max_datagram(&mut self, max_datagram: usize) {
        assert!(max_datagram > HEADER_LEN);
        self.max_datagram = max_datagram;
    }

    #[inline]
    pub fn shard_capacity(&self) -> usize {
        (self.max_datagram - HEADER_LEN).min(u16::MAX as usize)
    }

    /// Emits each datagram through `emit` (which should hand it straight to the socket).
    /// The scratch buffer is reused, so no allocation happens on the steady-state path.
    /// Returns the number of data shards.
    pub fn packetize(&mut self, meta: &FrameMeta, frame: &[u8], mut emit: impl FnMut(&[u8])) -> u16 {
        let cap = self.shard_capacity();
        let n = frame.len().div_ceil(cap).max(1);
        let data_shards = u16::try_from(n).expect("frame too large for one datagram block");
        let flags = Flags { keyframe: meta.keyframe, fec: false, codec: meta.codec, hdr: meta.hdr };

        for i in 0..n {
            let chunk = &frame[(i * cap).min(frame.len())..((i + 1) * cap).min(frame.len())];
            let h = VideoHeader {
                flags,
                stream_id: meta.stream_id,
                frame_id: meta.frame_id,
                shard_index: i as u16,
                data_shards,
                parity_shards: 0,
                payload_len: chunk.len() as u16,
                capture_ts_us: meta.capture_ts_us,
                encode_ts_us: meta.encode_ts_us,
            };
            self.scratch.clear();
            self.scratch.resize(HEADER_LEN, 0);
            h.write(&mut self.scratch);
            self.scratch.extend_from_slice(chunk);
            emit(&self.scratch);
        }
        data_shards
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
        let n = p.packetize(&meta(7), &frame, |d| out.push(d.to_vec()));
        assert_eq!(n as usize, 5000usize.div_ceil(1200 - HEADER_LEN));
        assert!(out.iter().all(|d| d.len() <= 1200));
        let joined: Vec<u8> = out.iter().flat_map(|d| d[HEADER_LEN..].to_vec()).collect();
        assert_eq!(joined, frame);
    }

    #[test]
    fn empty_frame_is_one_shard() {
        let mut p = Packetizer::new(1200);
        let mut count = 0;
        assert_eq!(p.packetize(&meta(1), &[], |_| count += 1), 1);
        assert_eq!(count, 1);
    }
}
