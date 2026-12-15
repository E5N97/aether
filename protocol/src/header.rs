//! Video datagram header v1 — 32 bytes, big-endian. Layout is normative; see PROJECT.md §8.2.

pub const PROTOCOL_VERSION: u8 = 1;
pub const HEADER_LEN: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Codec {
    H264 = 0,
    Hevc = 1,
    Av1 = 2,
}

impl Codec {
    fn from_bits(b: u8) -> Option<Self> {
        match b {
            0 => Some(Codec::H264),
            1 => Some(Codec::Hevc),
            2 => Some(Codec::Av1),
            _ => None,
        }
    }
}

/// Header flags byte: bit0 keyframe · bit1 FEC · bits2-3 codec · bit4 HDR · bits5-7 reserved (0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Flags {
    pub keyframe: bool,
    pub fec: bool,
    pub codec: Codec,
    pub hdr: bool,
}

impl Flags {
    pub fn to_byte(self) -> u8 {
        (self.keyframe as u8)
            | (self.fec as u8) << 1
            | (self.codec as u8) << 2
            | (self.hdr as u8) << 4
    }

    pub fn from_byte(b: u8) -> Result<Self, HeaderError> {
        if b & 0b1110_0000 != 0 {
            return Err(HeaderError::ReservedFlags);
        }
        Ok(Flags {
            keyframe: b & 1 != 0,
            fec: b & 2 != 0,
            codec: Codec::from_bits((b >> 2) & 0b11).ok_or(HeaderError::UnknownCodec)?,
            hdr: b & 0x10 != 0,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoHeader {
    pub flags: Flags,
    pub stream_id: u16,
    pub frame_id: u32,
    /// `< data_shards` → data shard; otherwise parity shard.
    pub shard_index: u16,
    pub data_shards: u16,
    pub parity_shards: u16,
    /// Bytes of payload that follow the header in this datagram.
    pub payload_len: u16,
    pub capture_ts_us: u64,
    pub encode_ts_us: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderError {
    TooShort,
    BadVersion(u8),
    ReservedFlags,
    UnknownCodec,
    NoDataShards,
    ShardIndexOutOfRange,
    PayloadLenMismatch,
}

impl VideoHeader {
    #[inline]
    pub fn is_parity(&self) -> bool {
        self.shard_index >= self.data_shards
    }

    #[inline]
    pub fn total_shards(&self) -> u32 {
        self.data_shards as u32 + self.parity_shards as u32
    }

    /// Write the header into the first [`HEADER_LEN`] bytes of `out`.
    pub fn write(&self, out: &mut [u8]) {
        let o = &mut out[..HEADER_LEN];
        o[0] = PROTOCOL_VERSION;
        o[1] = self.flags.to_byte();
        o[2..4].copy_from_slice(&self.stream_id.to_be_bytes());
        o[4..8].copy_from_slice(&self.frame_id.to_be_bytes());
        o[8..10].copy_from_slice(&self.shard_index.to_be_bytes());
        o[10..12].copy_from_slice(&self.data_shards.to_be_bytes());
        o[12..14].copy_from_slice(&self.parity_shards.to_be_bytes());
        o[14..16].copy_from_slice(&self.payload_len.to_be_bytes());
        o[16..24].copy_from_slice(&self.capture_ts_us.to_be_bytes());
        o[24..32].copy_from_slice(&self.encode_ts_us.to_be_bytes());
    }

    /// Parse a full datagram; returns the header and its payload slice.
    pub fn parse(datagram: &[u8]) -> Result<(VideoHeader, &[u8]), HeaderError> {
        if datagram.len() < HEADER_LEN {
            return Err(HeaderError::TooShort);
        }
        let d = datagram;
        if d[0] != PROTOCOL_VERSION {
            return Err(HeaderError::BadVersion(d[0]));
        }
        let u16_at = |i: usize| u16::from_be_bytes([d[i], d[i + 1]]);
        let u64_at = |i: usize| u64::from_be_bytes(d[i..i + 8].try_into().unwrap());
        let h = VideoHeader {
            flags: Flags::from_byte(d[1])?,
            stream_id: u16_at(2),
            frame_id: u32::from_be_bytes(d[4..8].try_into().unwrap()),
            shard_index: u16_at(8),
            data_shards: u16_at(10),
            parity_shards: u16_at(12),
            payload_len: u16_at(14),
            capture_ts_us: u64_at(16),
            encode_ts_us: u64_at(24),
        };
        if h.data_shards == 0 {
            return Err(HeaderError::NoDataShards);
        }
        if h.shard_index as u32 >= h.total_shards() {
            return Err(HeaderError::ShardIndexOutOfRange);
        }
        let payload = &d[HEADER_LEN..];
        if payload.len() != h.payload_len as usize {
            return Err(HeaderError::PayloadLenMismatch);
        }
        Ok((h, payload))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Golden vector shared with the Swift client (protocol/testdata/header_v1.hex).
    pub(crate) fn golden() -> (VideoHeader, &'static str) {
        let h = VideoHeader {
            flags: Flags { keyframe: true, fec: true, codec: Codec::Hevc, hdr: false },
            stream_id: 0x0102,
            frame_id: 0xDEADBEEF,
            shard_index: 3,
            data_shards: 10,
            parity_shards: 2,
            payload_len: 4,
            capture_ts_us: 0x0011_2233_4455_6677,
            encode_ts_us: 0x0011_2233_4455_7788,
        };
        (h, include_str!("../testdata/header_v1.hex"))
    }

    fn unhex(s: &str) -> Vec<u8> {
        let s: String = s.split_whitespace().collect();
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn golden_vector_roundtrip() {
        let (h, hex) = golden();
        let bytes = unhex(hex);
        let mut buf = vec![0u8; HEADER_LEN];
        h.write(&mut buf);
        buf.extend_from_slice(&[0xCA, 0xFE, 0xBA, 0xBE]);
        assert_eq!(buf, bytes, "encoder drifted from golden vector");
        let (parsed, payload) = VideoHeader::parse(&bytes).unwrap();
        assert_eq!(parsed, h);
        assert_eq!(payload, &[0xCA, 0xFE, 0xBA, 0xBE]);
    }

    #[test]
    fn rejects_malformed() {
        let (h, _) = golden();
        let mut buf = vec![0u8; HEADER_LEN + 4];
        h.write(&mut buf);
        assert_eq!(VideoHeader::parse(&buf[..10]), Err(HeaderError::TooShort));
        assert_eq!(VideoHeader::parse(&buf[..HEADER_LEN + 3]), Err(HeaderError::PayloadLenMismatch));

        let mut b = buf.clone();
        b[0] = 2;
        assert_eq!(VideoHeader::parse(&b), Err(HeaderError::BadVersion(2)));
        let mut b = buf.clone();
        b[1] |= 0x80;
        assert_eq!(VideoHeader::parse(&b), Err(HeaderError::ReservedFlags));
        let mut b = buf.clone();
        b[1] |= 0b1100;
        assert_eq!(VideoHeader::parse(&b), Err(HeaderError::UnknownCodec));
        let mut b = buf.clone();
        b[8..10].copy_from_slice(&12u16.to_be_bytes());
        assert_eq!(VideoHeader::parse(&b), Err(HeaderError::ShardIndexOutOfRange));
        let mut b = buf.clone();
        b[10..12].copy_from_slice(&0u16.to_be_bytes());
        assert_eq!(VideoHeader::parse(&b), Err(HeaderError::NoDataShards));
    }

    #[test]
    fn flags_roundtrip_all_valid() {
        for b in 0u8..32 {
            if (b >> 2) & 0b11 == 3 {
                continue;
            }
            assert_eq!(Flags::from_byte(b).unwrap().to_byte(), b);
        }
    }
}
