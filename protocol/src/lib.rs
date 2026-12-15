//! Aether wire protocol.
//!
//! * [`header`] — the 32-byte v1 video datagram header (see PROJECT.md §8.2).
//! * [`packetize`] — split an encoded access unit into self-contained datagrams.
//! * [`reassembly`] — loss/reorder-tolerant, newest-frame-wins frame reassembly.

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

/// `true` if frame id `a` is newer than `b`, tolerant of u32 wraparound.
#[inline]
pub fn frame_newer(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}
