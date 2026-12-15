//! Audio datagram v1 — 16-byte header, big-endian, followed by interleaved PCM.
//!
//! Audio rides the same QUIC connection as video, as DATAGRAM frames. A receiver tells the two
//! apart by the first byte alone:
//!
//! * a video datagram starts with [`crate::PROTOCOL_VERSION`] (currently `1`);
//! * an audio datagram starts with [`AUDIO_MAGIC`] (`0xA5`).
//!
//! Video header versions count up from 1, so they can never reach `0xA5`; a future video version
//! must skip that value. [`is_audio`] is the demux test. Video parsing of an audio datagram fails
//! with `BadVersion`, so older clients that do not know audio simply count and drop it.
//!
//! ```text
//! offset size field
//!  0     1    magic        0xA5
//!  1     1    format       0 = PCM signed 16-bit little-endian, interleaved
//!  2     1    channels     2
//!  3     1    reserved     0
//!  4     4    seq          u32, +1 per frame, wraps
//!  8     8    capture_us   u64, host clock (µs) of the first sample in the frame
//! 16     n    payload      frames × channels × 2 bytes (5 ms @ 48 kHz stereo = 960 B)
//! ```
//!
//! The sample rate and frame duration are announced once on the control stream with
//! `AudioConfig` (48000 Hz, 2 channels, 5 ms). The frame count follows from the payload length.

pub const AUDIO_MAGIC: u8 = 0xA5;
pub const AUDIO_HEADER_LEN: usize = 16;
pub const AUDIO_FORMAT_PCM_S16LE: u8 = 0;

/// The stream the host sends: 48 kHz stereo s16, 5 ms frames.
pub const AUDIO_SAMPLE_RATE: u32 = 48_000;
pub const AUDIO_CHANNELS: u8 = 2;
pub const AUDIO_FRAME_MS: u32 = 5;
pub const AUDIO_FRAME_SAMPLES: usize = (AUDIO_SAMPLE_RATE / 1000 * AUDIO_FRAME_MS) as usize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioHeader {
    pub format: u8,
    pub channels: u8,
    pub seq: u32,
    pub capture_us: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioError {
    TooShort,
    NotAudio,
    UnknownFormat(u8),
    BadChannels,
    /// Payload is not a whole number of sample frames.
    Misaligned,
}

/// Is this datagram audio (as opposed to video)?
#[inline]
pub fn is_audio(datagram: &[u8]) -> bool {
    datagram.first() == Some(&AUDIO_MAGIC)
}

impl AudioHeader {
    pub fn write(&self, out: &mut [u8]) {
        let o = &mut out[..AUDIO_HEADER_LEN];
        o[0] = AUDIO_MAGIC;
        o[1] = self.format;
        o[2] = self.channels;
        o[3] = 0;
        o[4..8].copy_from_slice(&self.seq.to_be_bytes());
        o[8..16].copy_from_slice(&self.capture_us.to_be_bytes());
    }

    /// Build a whole datagram from interleaved samples.
    pub fn datagram(&self, pcm: &[i16]) -> Vec<u8> {
        let mut out = vec![0u8; AUDIO_HEADER_LEN + pcm.len() * 2];
        self.write(&mut out);
        for (d, s) in out[AUDIO_HEADER_LEN..].chunks_exact_mut(2).zip(pcm) {
            d.copy_from_slice(&s.to_le_bytes());
        }
        out
    }

    /// Parse a datagram; returns the header and its raw little-endian payload.
    pub fn parse(d: &[u8]) -> Result<(AudioHeader, &[u8]), AudioError> {
        if d.len() < AUDIO_HEADER_LEN {
            return Err(AudioError::TooShort);
        }
        if d[0] != AUDIO_MAGIC {
            return Err(AudioError::NotAudio);
        }
        if d[1] != AUDIO_FORMAT_PCM_S16LE {
            return Err(AudioError::UnknownFormat(d[1]));
        }
        if d[2] == 0 {
            return Err(AudioError::BadChannels);
        }
        let h = AudioHeader {
            format: d[1],
            channels: d[2],
            seq: u32::from_be_bytes(d[4..8].try_into().unwrap()),
            capture_us: u64::from_be_bytes(d[8..16].try_into().unwrap()),
        };
        let payload = &d[AUDIO_HEADER_LEN..];
        if payload.len() % (2 * h.channels as usize) != 0 {
            return Err(AudioError::Misaligned);
        }
        Ok((h, payload))
    }
}

/// Decode a little-endian s16 payload into `out` (cleared first).
pub fn decode_pcm(payload: &[u8], out: &mut Vec<i16>) {
    out.clear();
    out.extend(payload.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::header::{Codec, Flags, VideoHeader, HEADER_LEN, PROTOCOL_VERSION};

    #[test]
    fn roundtrip() {
        let h = AudioHeader { format: 0, channels: 2, seq: 0xDEAD_BEEF, capture_us: 0x0011_2233_4455_6677 };
        let pcm: Vec<i16> = (0..AUDIO_FRAME_SAMPLES as i16 * 2).map(|i| i.wrapping_mul(123).wrapping_sub(7000)).collect();
        let d = h.datagram(&pcm);
        assert_eq!(d.len(), AUDIO_HEADER_LEN + 960);
        assert_eq!(&d[..16], &[0xA5, 0, 2, 0, 0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77]);
        assert!(is_audio(&d));
        let (p, payload) = AudioHeader::parse(&d).unwrap();
        assert_eq!(p, h);
        let mut out = Vec::new();
        decode_pcm(payload, &mut out);
        assert_eq!(out, pcm);
    }

    #[test]
    fn unambiguous_with_video() {
        // Every valid video datagram starts with the protocol version, never the audio magic.
        assert_ne!(PROTOCOL_VERSION, AUDIO_MAGIC);
        let v = VideoHeader {
            flags: Flags { keyframe: true, fec: false, codec: Codec::Hevc, hdr: false },
            stream_id: 0xA5A5,
            frame_id: 0xA5A5_A5A5,
            shard_index: 0,
            data_shards: 1,
            parity_shards: 0,
            payload_len: 4,
            capture_ts_us: u64::MAX,
            encode_ts_us: u64::MAX,
        };
        let mut buf = vec![0xA5u8; HEADER_LEN + 4];
        v.write(&mut buf);
        assert!(!is_audio(&buf));
        assert_eq!(AudioHeader::parse(&buf), Err(AudioError::NotAudio));
        // And the video parser rejects audio.
        let a = AudioHeader { format: 0, channels: 2, seq: 1, capture_us: 2 }.datagram(&[0; 480]);
        assert!(VideoHeader::parse(&a).is_err());
    }

    #[test]
    fn rejects_malformed() {
        let d = AudioHeader { format: 0, channels: 2, seq: 1, capture_us: 2 }.datagram(&[1, 2, 3, 4]);
        assert_eq!(AudioHeader::parse(&d[..10]), Err(AudioError::TooShort));
        assert_eq!(AudioHeader::parse(&d[..d.len() - 1]), Err(AudioError::Misaligned));
        let mut b = d.clone();
        b[1] = 9;
        assert_eq!(AudioHeader::parse(&b), Err(AudioError::UnknownFormat(9)));
        let mut b = d.clone();
        b[2] = 0;
        assert_eq!(AudioHeader::parse(&b), Err(AudioError::BadChannels));
        assert!(!is_audio(&[]));
    }
}
