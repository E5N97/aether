//! Platform-independent host core: QUIC transport tuned for real-time video, the length-prefixed
//! protobuf control channel, the datagram video sender, and p50/p95 stats.

pub mod adapt;
pub mod addrs;
pub mod clipboard;
pub mod control;
pub mod files;
pub mod pace;
pub mod pads;
pub mod pairing;
pub mod pen;
pub mod sender;
pub mod stats;
pub mod text_focus;
pub mod touch;
pub mod transport;
pub mod video_out;

pub use quinn;

/// One encoded access unit, as produced by a platform pipeline.
#[derive(Debug, Clone)]
pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub keyframe: bool,
    pub codec: aether_protocol::Codec,
    /// Host clock, microseconds.
    pub capture_us: u64,
    pub encode_done_us: u64,
}

pub const DEFAULT_PORT: u16 = 9777;
