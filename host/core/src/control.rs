//! Length-prefixed protobuf envelopes over a QUIC stream.

use aether_protocol::control::{self, Msg};
use anyhow::{anyhow, Result};
use quinn::{Connection, RecvStream, SendStream, VarInt};

pub async fn write(send: &mut SendStream, msg: Msg) -> Result<()> {
    send.write_all(&control::frame(msg)).await?;
    Ok(())
}

pub async fn read(recv: &mut RecvStream) -> Result<Msg> {
    let mut len = [0u8; 4];
    recv.read_exact(&mut len).await?;
    let len = control::check_len(u32::from_be_bytes(len)).map_err(|e| anyhow!("{e:?}"))?;
    let mut body = vec![0u8; len];
    recv.read_exact(&mut body).await?;
    control::decode(&body).map_err(|e| anyhow!("{e:?}"))
}

/// Error code for a unidirectional message stream the receiver refused (too large, garbled).
pub const REFUSED: u32 = 0x434c; // "CL"

/// Send one message on a fresh unidirectional stream: bulk content (the clipboard) that must not
/// hold up the control stream. Lower priority than the control stream. Returns once the data is
/// handed to QUIC (not necessarily received).
pub async fn write_uni(conn: &Connection, msg: Msg) -> Result<()> {
    let mut s = conn.open_uni().await?;
    let _ = s.set_priority(-1);
    s.write_all(&control::frame(msg)).await?;
    s.finish()?;
    // Wait until the peer has all of it (or gave up), so a session ending right after a send
    // does not cut it off.
    let _ = s.stopped().await;
    Ok(())
}

/// Read the one message on a unidirectional stream. A message over the size limit is refused
/// (the stream is stopped) and reported as an error; the connection is unaffected.
pub async fn read_uni(recv: &mut RecvStream) -> Result<Msg> {
    let mut len = [0u8; 4];
    recv.read_exact(&mut len).await?;
    let len = match control::check_len(u32::from_be_bytes(len)) {
        Ok(l) => l,
        Err(e) => {
            let _ = recv.stop(VarInt::from_u32(REFUSED));
            return Err(anyhow!("{e:?}"));
        }
    };
    let mut body = vec![0u8; len];
    recv.read_exact(&mut body).await?;
    control::decode(&body).map_err(|e| anyhow!("{e:?}"))
}
