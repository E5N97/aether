//! Length-prefixed protobuf envelopes over a QUIC stream.

use aether_protocol::control::{self, Msg};
use anyhow::{anyhow, Result};
use quinn::{RecvStream, SendStream};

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
