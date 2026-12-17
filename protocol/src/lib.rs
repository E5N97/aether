//! Aether wire protocol.
//!
//! * [`header`] — the 32-byte v1 video datagram header (see PROJECT.md §8.2).
//! * [`packetize`] — split an encoded access unit into self-contained datagrams.
//! * [`reassembly`] — loss/reorder-tolerant, newest-frame-wins frame reassembly.
//! * [`audio`] — the 16-byte PCM audio datagram header (first byte 0xA5, never a video version).

pub mod audio;
pub mod clipboard;
pub mod control;
pub mod fec;
pub mod header;
pub mod packetize;
pub mod reassembly;

pub use header::{Codec, Flags, HeaderError, VideoHeader, HEADER_LEN, PROTOCOL_VERSION};
pub use packetize::{FrameMeta, Packetizer};
pub use reassembly::{Reassembler, ReassembledFrame, ReassemblyStats};

/// QUIC ALPN identifier for protocol v1.
pub const ALPN: &[u8] = b"aether/1";

/// QUIC application close code a client uses to say "I was only checking you are online":
/// the host completes the handshake (proving it is up) and drops the connection silently.
pub const PROBE_CLOSE_CODE: u32 = 0x5052;

/// `true` if frame id `a` is newer than `b`, tolerant of u32 wraparound.
#[inline]
pub fn frame_newer(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}
