//! Control/input messages (protobuf, `proto/aether.proto`) framed as `u32 BE length ‖ Envelope`
//! on reliable QUIC streams.

pub mod pb {
    include!(concat!(env!("OUT_DIR"), "/aether.v1.rs"));
}

pub use pb::envelope::Msg;
pub use pb::Envelope;
use prost::Message;

pub const CONTROL_VERSION: u32 = 1;
/// Upper bound on one framed message: the largest clipboard (32 MiB of item data, see
/// [`crate::clipboard::MAX_CLIPBOARD_BYTES`]) plus room for its protobuf overhead.
pub const MAX_MESSAGE: usize = crate::clipboard::MAX_CLIPBOARD_BYTES + 64 * 1024;

pub fn envelope(msg: Msg) -> Envelope {
    Envelope { protocol_version: CONTROL_VERSION, msg: Some(msg) }
}

/// Encode with length prefix.
pub fn frame(msg: Msg) -> Vec<u8> {
    let env = envelope(msg);
    let len = env.encoded_len();
    let mut out = Vec::with_capacity(4 + len);
    out.extend_from_slice(&(len as u32).to_be_bytes());
    env.encode(&mut out).expect("vec grows");
    out
}

#[derive(Debug)]
pub enum DecodeError {
    TooLarge(usize),
    Protobuf(prost::DecodeError),
    Version(u32),
    Empty,
}

/// Decode one envelope body (without the length prefix).
pub fn decode(body: &[u8]) -> Result<Msg, DecodeError> {
    let env = Envelope::decode(body).map_err(DecodeError::Protobuf)?;
    if env.protocol_version != CONTROL_VERSION {
        return Err(DecodeError::Version(env.protocol_version));
    }
    env.msg.ok_or(DecodeError::Empty)
}

pub fn check_len(len: u32) -> Result<usize, DecodeError> {
    let len = len as usize;
    if len > MAX_MESSAGE { Err(DecodeError::TooLarge(len)) } else { Ok(len) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let bytes = frame(Msg::KeyframeRequest(pb::KeyframeRequest { stream_id: 1, last_good_frame_id: 42 }));
        let len = u32::from_be_bytes(bytes[..4].try_into().unwrap());
        assert_eq!(check_len(len).unwrap(), bytes.len() - 4);
        match decode(&bytes[4..]).unwrap() {
            Msg::KeyframeRequest(k) => assert_eq!(k.last_good_frame_id, 42),
            other => panic!("{other:?}"),
        }
    }

    /// A newer app's gesture (the pinch, for a host that has never heard of it) must not end the session.
    #[test]
    fn an_unknown_input_is_skipped() {
        let mut input = prost::Message::encode_to_vec(&pb::InputEvent { client_ts_us: 7, event: None });
        input.extend([0xFA, 0x07, 0x02, 0x08, 0x01]);   // field 127, two bytes long
        let event = <pb::InputEvent as prost::Message>::decode(&input[..]).unwrap();
        assert_eq!((event.client_ts_us, event.event), (7, None));
    }
}
