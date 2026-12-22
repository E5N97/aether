//! Packetize + FEC + send as QUIC datagrams, sized from the live path MTU every frame.

use crate::EncodedFrame;
use aether_protocol::{FrameMeta, Packetizer};
use bytes::Bytes;
use quinn::{Connection, SendDatagramError};

/// Sends 5 ms PCM frames as audio datagrams ([`aether_protocol::audio`]). Cheap enough to call
/// straight from the capture thread: one ~1 KB datagram per call, never blocks.
pub struct AudioSender {
    conn: Connection,
    seq: u32,
    buf: Vec<u8>,
    pub dropped: u64,
}

impl AudioSender {
    pub fn new(conn: Connection) -> Self {
        AudioSender { conn, seq: 0, buf: Vec::new(), dropped: 0 }
    }

    /// `pcm`: interleaved stereo s16 at 48 kHz. `capture_us`: host clock of its first sample.
    pub fn send(&mut self, capture_us: u64, pcm: &[i16]) -> Result<(), SendDatagramError> {
        use aether_protocol::audio::{AudioHeader, AUDIO_CHANNELS, AUDIO_FORMAT_PCM_S16LE, AUDIO_HEADER_LEN};
        let h = AudioHeader { format: AUDIO_FORMAT_PCM_S16LE, channels: AUDIO_CHANNELS, seq: self.seq, capture_us };
        self.seq = self.seq.wrapping_add(1);
        self.buf.clear();
        self.buf.resize(AUDIO_HEADER_LEN, 0);
        h.write(&mut self.buf);
        for s in pcm {
            self.buf.extend_from_slice(&s.to_le_bytes());
        }
        match self.conn.send_datagram(Bytes::copy_from_slice(&self.buf)) {
            Err(SendDatagramError::TooLarge) => {
                self.dropped += 1;
                Ok(())
            }
            r => r,
        }
    }
}

pub struct VideoSender {
    conn: Connection,
    packetizer: Packetizer,
    stream_id: u16,
    next_frame_id: u32,
    pub datagrams_dropped: u64,
    /// The last frame's datagrams, for [`VideoSender::repeat_last`].
    last: Vec<Bytes>,
}

impl VideoSender {
    pub fn new(conn: Connection, stream_id: u16, fec_percent: u8, fec_min_parity: usize) -> anyhow::Result<Self> {
        let mtu = conn.max_datagram_size().ok_or_else(|| anyhow::anyhow!("peer does not support QUIC datagrams"))?;
        Ok(VideoSender { conn, packetizer: Packetizer::new(mtu).with_fec(fec_percent).with_fec_min_parity(fec_min_parity), stream_id, next_frame_id: 0, datagrams_dropped: 0, last: Vec::new() })
    }

    pub fn set_fec_percent(&mut self, p: u8) {
        self.packetizer.set_fec_percent(p);
    }

    /// The id the next frame sent will carry.
    pub fn next_frame_id(&self) -> u32 {
        self.next_frame_id
    }

    /// Video handed to quinn and not yet sent (waiting for the congestion window or pacing).
    pub fn queued_bytes(&self) -> u64 {
        crate::transport::SOCKET_BUFFER.saturating_sub(self.conn.datagram_send_buffer_space()) as u64
    }

    /// Returns the number of datagrams sent. Never blocks: the session skips frames before the
    /// send queue gets deep (if it ever filled, quinn would drop the oldest datagrams).
    pub fn send(&mut self, f: &EncodedFrame) -> Result<usize, SendDatagramError> {
        if let Some(mtu) = self.conn.max_datagram_size() {
            self.packetizer.set_max_datagram(mtu);
        }
        let meta = FrameMeta {
            stream_id: self.stream_id,
            frame_id: self.next_frame_id,
            keyframe: f.keyframe,
            codec: f.codec,
            hdr: false,
            capture_ts_us: f.capture_us,
            encode_ts_us: f.encode_done_us,
        };
        self.next_frame_id = self.next_frame_id.wrapping_add(1);
        let mut sent = 0;
        let mut err = None;
        let (conn, last) = (&self.conn, &mut self.last);
        last.clear();
        self.packetizer.packetize(&meta, &f.data, |d| {
            if err.is_some() {
                return;
            }
            let d = Bytes::copy_from_slice(d);
            last.push(d.clone());
            match conn.send_datagram(d) {
                Ok(()) => sent += 1,
                Err(e) => err = Some(e),
            }
        });
        match err {
            Some(e) => Err(e),
            None => Ok(sent),
        }
    }

    /// Send the last frame once more, as it was, or only its last packet. The receiver ignores
    /// what it already has.
    pub fn repeat_last(&mut self, one_packet: bool) {
        let from = if one_packet { self.last.len().saturating_sub(1) } else { 0 };
        for d in &self.last[from..] {
            if self.conn.send_datagram(d.clone()).is_err() {
                return; // the packet size shrank, or the connection is gone: not worth more
            }
        }
    }
}
