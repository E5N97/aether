//! Pairing: both screens show the same six digits, and the user compares them.
//!
//! The digits come from both public keys and a fresh random number from each side. The host sends
//! a hash of its number first and the number itself only after it has the device's, so nobody can
//! choose a key or a number that leads to certain digits: a machine in the middle gets one blind
//! guess in a million, in front of the user. Digits from the keys alone would not do. Six of them
//! are found by trying about a million keys, which takes seconds.
//!
//! Neither side accepts the older way (up to 1.0.17), or the one in the middle would ask for it.
//! Devices paired already have each other's keys and never come here.

use crate::control as ctl;
use crate::transport::sha256;
use aether_protocol::control::{pb, Msg};
use anyhow::{bail, Context, Result};
use quinn::{RecvStream, SendStream};
use std::time::Duration;

type Bytes32 = [u8; 32];
const ANSWER: Duration = Duration::from_secs(10);

fn nonce() -> Result<Bytes32> {
    let mut n = [0; 32];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut n).ok().context("no random numbers")?;
    Ok(n)
}

fn hash(label: &[u8], parts: &[&Bytes32]) -> Bytes32 {
    let mut b = label.to_vec();
    parts.iter().for_each(|p| b.extend_from_slice(*p));
    sha256(&b)
}

fn commitment(host: &Bytes32, device: &Bytes32, host_nonce: &Bytes32) -> Bytes32 {
    hash(b"aether-pair-v2 commit", &[host, device, host_nonce])
}

/// "123 456"
fn code(host: &Bytes32, device: &Bytes32, host_nonce: &Bytes32, device_nonce: &Bytes32) -> String {
    let d = hash(b"aether-pair-v2 code", &[host, device, host_nonce, device_nonce]);
    let n = u32::from_be_bytes([d[0], d[1], d[2], d[3]]) % 1_000_000;
    format!("{:03} {:03}", n / 1000, n % 1000)
}

/// The host's half: the digits to show. `host` and `device` are the fingerprints of the two keys
/// as this side saw them in the handshake.
pub async fn as_host(send: &mut SendStream, recv: &mut RecvStream, host: &Bytes32, device: &Bytes32) -> Result<String> {
    let mine = nonce()?;
    let hello = pb::PairResponse {
        pending: true,
        host_spki_sha256: host.to_vec(),
        commitment: commitment(host, device, &mine).to_vec(),
        ..Default::default()
    };
    ctl::write(send, Msg::PairResponse(hello)).await?;
    let theirs = match tokio::time::timeout(ANSWER, ctl::read_max(recv, 4096)).await.context("no answer to the pairing")?? {
        Msg::PairRequest(r) => Bytes32::try_from(r.nonce).ok().context("bad pairing number")?,
        _ => bail!("not an answer to the pairing"),
    };
    ctl::write(send, Msg::PairResponse(pb::PairResponse { pending: true, nonce: mine.to_vec(), ..Default::default() })).await?;
    Ok(code(host, device, &mine, &theirs))
}

/// The device's half, from the host's first [`pb::PairResponse`]: the digits to show.
pub async fn as_device(send: &mut SendStream, recv: &mut RecvStream, first: &pb::PairResponse, host: &Bytes32, device: &Bytes32) -> Result<String> {
    let Ok(promised) = Bytes32::try_from(first.commitment.as_slice()) else {
        bail!("Aether on this computer is too old to pair safely. Update it to 1.0.18 or later, then connect again.");
    };
    let mine = nonce()?;
    ctl::write(send, Msg::PairRequest(pb::PairRequest { nonce: mine.to_vec(), ..Default::default() })).await?;
    let theirs = match tokio::time::timeout(ANSWER, ctl::read_max(recv, 4096)).await.context("no answer to the pairing")?? {
        Msg::PairResponse(r) => Bytes32::try_from(r.nonce).ok().context("bad pairing number")?,
        Msg::Disconnect(d) => bail!("host refused: {}", d.reason),
        _ => bail!("not an answer to the pairing"),
    };
    if commitment(host, device, &theirs) != promised {
        bail!("Pairing stopped: something between this device and the computer changed the messages. Try again on a network you trust.");
    }
    Ok(code(host, device, &theirs, &mine))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn six_digits_that_depend_on_everything() {
        let n: Vec<Bytes32> = (0..5).map(|_| nonce().unwrap()).collect();
        let c = code(&n[0], &n[1], &n[2], &n[3]);
        assert!(c.len() == 7 && c.chars().enumerate().all(|(i, ch)| if i == 3 { ch == ' ' } else { ch.is_ascii_digit() }), "{c}");
        assert_eq!(c, code(&n[0], &n[1], &n[2], &n[3]));
        // Whole hashes, as two codes are the same once in a million.
        let all = |a: [usize; 4]| hash(b"x", &a.map(|i| &n[i]));
        for other in [[4, 1, 2, 3], [0, 4, 2, 3], [0, 1, 4, 3], [0, 1, 2, 4], [1, 0, 2, 3], [0, 1, 3, 2]] {
            assert_ne!(all([0, 1, 2, 3]), all(other));
        }
        assert_ne!(commitment(&n[0], &n[1], &n[2]), commitment(&n[0], &n[4], &n[2]), "a relayed one fits only its own keys");
    }
}
