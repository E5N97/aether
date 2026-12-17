//! Clipboard content as it travels between host and client (`Clipboard` / `ClipItem` in the
//! proto), plus the size cap and the echo guard both ends use.
//!
//! A copy on either side becomes one `Clipboard` message with one item per representation
//! ("text/plain" UTF-8, "image/png", optionally "text/html"). It rides its own unidirectional
//! QUIC stream (see `aether-host-core::control::write_uni`), so a big image never holds up input.

use crate::control::pb::{ClipItem, Clipboard};

pub const MIME_TEXT: &str = "text/plain";
pub const MIME_PNG: &str = "image/png";
pub const MIME_HTML: &str = "text/html";

/// Most item data one clipboard message may carry. Bigger content is skipped, not sent.
pub const MAX_CLIPBOARD_BYTES: usize = 32 * 1024 * 1024;

/// Total item data (what the cap applies to).
pub fn payload_len(items: &[ClipItem]) -> usize {
    items.iter().map(|i| i.data.len() + i.mime.len()).sum()
}

/// Within the cap, and not empty.
pub fn sendable(items: &[ClipItem]) -> bool {
    !items.is_empty() && payload_len(items) <= MAX_CLIPBOARD_BYTES
}

pub fn item<'a>(items: &'a [ClipItem], mime: &str) -> Option<&'a ClipItem> {
    items.iter().find(|i| i.mime == mime)
}

pub fn text(s: impl Into<String>) -> ClipItem {
    ClipItem { mime: MIME_TEXT.into(), data: s.into().into_bytes() }
}

pub fn png(data: Vec<u8>) -> ClipItem {
    ClipItem { mime: MIME_PNG.into(), data }
}

/// A fingerprint of the content (FNV-1a 64 over mime and data, in order). Equal content from
/// either side hashes the same, so it tells "this is what we just sent / just received" apart
/// from a new copy.
pub fn content_hash(items: &[ClipItem]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |b: &[u8]| {
        for &x in b {
            h ^= x as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    for i in items {
        eat(i.mime.as_bytes());
        eat(&(i.data.len() as u64).to_le_bytes());
        eat(&i.data);
    }
    h
}

/// Short description for logs: "text 12 B + image/png 1.2 MB".
pub fn describe(items: &[ClipItem]) -> String {
    let size = |n: usize| {
        if n >= 1 << 20 {
            format!("{:.1} MB", n as f64 / (1 << 20) as f64)
        } else if n >= 1 << 10 {
            format!("{:.1} KB", n as f64 / 1024.0)
        } else {
            format!("{n} B")
        }
    };
    let parts: Vec<String> = items.iter().map(|i| format!("{} {}", i.mime, size(i.data.len()))).collect();
    if parts.is_empty() { "empty".into() } else { parts.join(" + ") }
}

/// Stops a clipboard bouncing between the two machines forever: the content last sent to or
/// received from the other side is remembered, and the same content seen again (our own write
/// being reported back as a change) is not sent back.
#[derive(Default, Debug)]
pub struct EchoGuard {
    last: Option<u64>,
}

impl EchoGuard {
    /// We sent this content to the other side, or applied what it sent us.
    pub fn remember(&mut self, items: &[ClipItem]) {
        self.last = Some(content_hash(items));
    }

    /// Is a local change worth sending? Remembers it when it is.
    pub fn should_send(&mut self, items: &[ClipItem]) -> bool {
        let h = content_hash(items);
        if self.last == Some(h) {
            return false;
        }
        self.last = Some(h);
        true
    }

    /// Does content from the other side differ from what we already have from or gave to it?
    pub fn is_new(&self, items: &[ClipItem]) -> bool {
        self.last != Some(content_hash(items))
    }

    pub fn forget(&mut self) {
        self.last = None;
    }
}

pub fn message(seq: u64, items: Vec<ClipItem>) -> Clipboard {
    Clipboard { seq, items }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::{self, Msg};

    #[test]
    fn echo_guard() {
        let a = vec![text("hello")];
        let b = vec![text("hello"), png(vec![1, 2, 3])];
        let mut g = EchoGuard::default();
        assert!(g.should_send(&a));
        assert!(!g.should_send(&a), "same content again is an echo");
        // The other side sent b, we applied it; our clipboard watcher then reports b.
        assert!(g.is_new(&b));
        g.remember(&b);
        assert!(!g.should_send(&b));
        assert!(!g.is_new(&b));
        // A genuinely new copy goes out.
        assert!(g.should_send(&a));
        g.forget();
        assert!(g.should_send(&a));
        // Same bytes under another type are different content.
        assert_ne!(content_hash(&[text("x")]), content_hash(&[ClipItem { mime: MIME_HTML.into(), data: b"x".to_vec() }]));
    }

    #[test]
    fn cap() {
        assert!(!sendable(&[]));
        assert!(sendable(&[text("hi")]));
        let big = png(vec![0; MAX_CLIPBOARD_BYTES]);
        assert!(!sendable(&[big]), "mime counts toward the cap");
        let fits = png(vec![0; MAX_CLIPBOARD_BYTES - MIME_PNG.len()]);
        assert!(sendable(std::slice::from_ref(&fits)));
        // The largest sendable message still passes the framing limit.
        let bytes = control::frame(Msg::Clipboard(message(u64::MAX, vec![fits])));
        let len = u32::from_be_bytes(bytes[..4].try_into().unwrap());
        assert!(control::check_len(len).is_ok());
        assert!(control::check_len((control::MAX_MESSAGE + 1) as u32).is_err());
    }

    #[test]
    fn protobuf_roundtrip() {
        let text_big = "Grüße 👋 ".repeat(200_000); // ~2.4 MB of multi-byte UTF-8
        let items = vec![text(text_big.clone()), png(vec![0x89, b'P', b'N', b'G', 0, 255])];
        let bytes = control::frame(Msg::Clipboard(message(7, items.clone())));
        let len = control::check_len(u32::from_be_bytes(bytes[..4].try_into().unwrap())).unwrap();
        assert_eq!(len, bytes.len() - 4);
        match control::decode(&bytes[4..]).unwrap() {
            Msg::Clipboard(c) => {
                assert_eq!(c.seq, 7);
                assert_eq!(c.items, items);
                assert_eq!(String::from_utf8(item(&c.items, MIME_TEXT).unwrap().data.clone()).unwrap(), text_big);
            }
            other => panic!("{other:?}"),
        }
        let ack = control::frame(Msg::ClipboardAck(control::pb::ClipboardAck { seq: 7, ok: true }));
        assert!(matches!(control::decode(&ack[4..]).unwrap(), Msg::ClipboardAck(a) if a.seq == 7 && a.ok));
        assert_eq!(describe(&items[1..]), "image/png 6 B");
    }
}
