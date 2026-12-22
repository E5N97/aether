//! Files between a device and a computer, on a QUIC connection of their own (same port, same
//! pairing), so a big file never sits in front of the picture; [`crate::pace`] keeps it out of the
//! stream's way.
//!
//! The control stream carries `Hello`, then `FilesOpen` / `FilesReady`. Every file has a stream of
//! its own, opened by the device: `FilePut` (answered with the offset to go on from) or `FileGet`,
//! then the bytes, then `FileEnd` with the SHA-256 of the whole file. What has arrived is kept in
//! a `.aetherpart` file, so a transfer goes on where it stopped after a lost connection. The final
//! name is only given to a complete, verified file, and never to one that exists already.

use crate::control as ctl;
use crate::pace::Pace;
use aether_protocol::control::{pb, Msg};
use anyhow::{anyhow, bail, Context, Result};
use quinn::{Connection, RecvStream, SendStream, VarInt};
use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const BLOCK: usize = 1 << 20;
/// Files under way at once (many photos would otherwise wait a round trip each).
pub const AT_ONCE: usize = 4;
/// Stream code: the person cancelled. Anything else that ends a stream keeps what has arrived.
pub const CANCELLED: u32 = 0x4643; // "FC"
/// Tell the sender how far its file has got at least this often.
const REPORT_EVERY: u64 = 4 << 20;
const PART: &str = ".aetherpart";
const KEEP_PARTS: Duration = Duration::from_secs(3 * 24 * 3600);

/// Runs file system work as the person whose files they are (the Windows host is SYSTEM).
pub type AsUser = fn(&mut dyn FnMut()) -> Result<()>;

pub fn as_self(f: &mut dyn FnMut()) -> Result<()> {
    f();
    Ok(())
}

pub fn run_as<T>(run: AsUser, mut f: impl FnMut() -> Result<T>) -> Result<T> {
    let mut out = None;
    run(&mut || out = Some(f()))?;
    out.unwrap_or_else(|| Err(anyhow!("not run")))
}

/// The person stopped it, here or on the other side.
#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cancelled")
    }
}

impl std::error::Error for Cancelled {}

/// The other side said no, or the file can't be used: trying again won't help.
#[derive(Debug)]
pub struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

fn refused<T>(why: impl Into<String>) -> Result<T> {
    Err(Refused(why.into()).into())
}

/// Is trying again pointless?
pub fn is_final(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.is::<Cancelled>() || c.is::<Refused>() || c.is::<std::io::Error>() && !c.is::<quinn::ConnectionError>() && disk_error(c))
}

fn disk_error(c: &(dyn std::error::Error + 'static)) -> bool {
    // quinn wraps its own errors in io::Error in places; those carry an inner error.
    c.downcast_ref::<std::io::Error>().is_some_and(|e| e.raw_os_error().is_some())
}

/// The reason in a person's words.
pub fn plain(e: &anyhow::Error) -> String {
    for c in e.chain() {
        if let Some(r) = c.downcast_ref::<Refused>() {
            return r.0.clone(); // written for people as it is
        }
        if let Some(io) = c.downcast_ref::<std::io::Error>() {
            return match io.kind() {
                std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded => "the disk is full".into(),
                std::io::ErrorKind::PermissionDenied => "no permission to use that file or folder".into(),
                std::io::ErrorKind::NotFound => "the file is no longer there".into(),
                _ => io.to_string(),
            };
        }
    }
    format!("{e:#}")
}

/// A name that is safe on every system: no folders, no device names, nothing hidden, not too long.
pub fn safe_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or("");
    let mut s: String = last
        .chars()
        .map(|c| if c.is_control() || "<>:\"|?*".contains(c) || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') { '_' } else { c })
        .collect();
    s = s.trim_start_matches([' ', '.']).trim_end_matches([' ', '.']).to_string();
    if s.ends_with(PART) {
        s.push('_');
    }
    let stem = s.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || (stem.chars().count() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.chars().last().is_some_and(|c| c.is_ascii_digit() || "¹²³".contains(c)));
    if device {
        s.insert(0, '_');
    }
    if s.is_empty() {
        return "File".into();
    }
    // 255 bytes is the limit on most systems; leave room for " (12)" and the part file's ending.
    let (stem, ext) = split_ext(&s);
    let ext = if ext.len() > 40 { "" } else { ext };
    let mut stem = stem.to_string();
    while stem.len() + ext.len() > 180 {
        stem.pop();
    }
    format!("{}{ext}", stem.trim_end())
}

/// "photo.jpg" → ("photo", ".jpg").
fn split_ext(s: &str) -> (&str, &str) {
    match s.rfind('.') {
        Some(i) if i > 0 => s.split_at(i),
        _ => (s, ""),
    }
}

static BUSY: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

/// One writer per part file.
struct Busy(PathBuf);

impl Busy {
    /// A connection that died without saying so may still hold it for a moment.
    async fn claim(p: &Path) -> Result<Busy> {
        for _ in 0..50 {
            if BUSY.lock().unwrap().get_or_insert_with(Default::default).insert(p.to_path_buf()) {
                return Ok(Busy(p.to_path_buf()));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        bail!("this file is already being received")
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        if let Some(s) = BUSY.lock().unwrap().as_mut() {
            s.remove(&self.0);
        }
    }
}

/// Where received files go.
#[derive(Clone)]
pub struct Inbox {
    pub dir: PathBuf,
    pub run: AsUser,
}

impl Inbox {
    fn part(&self, id: &[u8], name: &str, size: u64) -> PathBuf {
        let mut key = id.to_vec();
        key.extend_from_slice(&size.to_be_bytes());
        let hex = crate::transport::fingerprint_hex(&crate::transport::sha256(&key)[..8]);
        self.dir.join(format!("{name}.{hex}{PART}"))
    }

    /// Drop what has arrived of a file that is not wanted any more.
    pub fn forget(&self, id: &[u8], name: &str, size: u64) {
        self.discard(&self.part(id, &safe_name(name), size));
    }

    /// Parts nobody came back for.
    fn tidy(&self) {
        let _ = run_as(self.run, || {
            for e in std::fs::read_dir(&self.dir)?.flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                let ours = n.strip_suffix(PART).and_then(|s| s.rsplit_once('.')).is_some_and(|(_, h)| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()));
                let old = e.metadata().ok().filter(|m| m.is_file()).and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|a| a > KEEP_PARTS);
                if ours && old {
                    let _ = std::fs::remove_file(e.path());
                }
            }
            Ok(())
        });
    }

    fn open_part(&self, part: &Path) -> Result<File> {
        run_as(self.run, || {
            std::fs::create_dir_all(&self.dir)?;
            Ok(std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(part)?)
        })
    }

    fn discard(&self, part: &Path) {
        let _ = run_as(self.run, || Ok(std::fs::remove_file(part)?));
    }

    /// Give a complete file its name: "photo.jpg", or "photo (2).jpg" if that exists.
    fn place(&self, part: &Path, name: &str) -> Result<PathBuf> {
        let (stem, ext) = split_ext(name);
        run_as(self.run, || {
            for n in 1..10_000 {
                let to = self.dir.join(if n == 1 { name.to_string() } else { format!("{stem} ({n}){ext}") });
                // Claims the name; the rename then only ever replaces this empty file of ours.
                match std::fs::OpenOptions::new().write(true).create_new(true).open(&to) {
                    Ok(f) => drop(f),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists || to.exists() => continue,
                    Err(e) => return Err(e.into()),
                }
                if let Err(e) = std::fs::rename(part, &to) {
                    let _ = std::fs::remove_file(&to);
                    return Err(e.into());
                }
                return Ok(to);
            }
            bail!("too many files with that name")
        })
    }

    /// Receive one file from `recv`. `begin` is told the offset to go on from, before any bytes.
    async fn receive<F>(&self, put: &pb::FilePut, recv: &mut RecvStream, begin: impl FnOnce(u64) -> F, progress: &(dyn Fn(u64) + Sync)) -> Result<PathBuf>
    where
        F: std::future::Future<Output = Result<u64>>,
    {
        let name = safe_name(&put.name);
        let part = self.part(&put.id, &name, put.size);
        let _busy = Busy::claim(&part).await?;
        let r = self.receive_part(put, &part, recv, begin, progress).await;
        match r {
            Ok(()) => {
                let (me, p) = (self.clone(), part.clone());
                let done = tokio::task::spawn_blocking(move || me.place(&p, &name)).await?;
                if done.is_err() {
                    self.discard(&part);
                }
                done
            }
            Err(e) => {
                if is_final(&e) {
                    self.discard(&part);
                }
                Err(e)
            }
        }
    }

    async fn receive_part<F>(&self, put: &pb::FilePut, part: &Path, recv: &mut RecvStream, begin: impl FnOnce(u64) -> F, progress: &(dyn Fn(u64) + Sync)) -> Result<()>
    where
        F: std::future::Future<Output = Result<u64>>,
    {
        let (me, p, size) = (self.clone(), part.to_path_buf(), put.size);
        let file = tokio::task::spawn_blocking(move || {
            let f = me.open_part(&p)?;
            if f.metadata()?.len() > size {
                f.set_len(0)?;
            }
            Ok::<_, anyhow::Error>(f)
        })
        .await??;
        let have = file.metadata()?.len();
        let from = begin(have).await?;
        if from > have {
            bail!("the other side skipped part of the file");
        }
        progress(from);
        // Written and hashed on a thread of its own, a few blocks behind the network.
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(8);
        let modified = put.modified;
        let writer = tokio::task::spawn_blocking(move || -> Result<[u8; 32]> {
            let mut file = file;
            let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
            file.set_len(from)?;
            hash_first(&mut file, from, &mut hash)?;
            while let Some(b) = rx.blocking_recv() {
                file.write_all(&b)?;
                hash.update(&b);
            }
            if modified > 0 {
                let _ = file.set_modified(UNIX_EPOCH + Duration::from_secs(modified as u64));
            }
            Ok(digest(hash))
        });
        let got: Result<()> = async {
            let mut left = size - from;
            while left > 0 {
                let mut b = vec![0u8; BLOCK.min(left as usize)];
                let mut n = 0;
                while n < b.len() {
                    match recv.read(&mut b[n..]).await.map_err(read_error)? {
                        Some(k) => n += k,
                        None => bail!("the file ended early"),
                    }
                    progress(size - left + n as u64);
                }
                left -= n as u64;
                if tx.send(b).await.is_err() {
                    break; // the disk said no; the writer has the reason
                }
            }
            Ok(())
        }
        .await;
        drop(tx);
        // What did arrive is on disk before anything else happens to it.
        let sum = writer.await?;
        got?;
        let sum = sum?;
        match ctl::read_max(recv, 4096).await? {
            Msg::FileEnd(e) if e.sha256 == sum => Ok(()),
            Msg::FileEnd(_) => refused("the file changed on the way, please send it again"),
            _ => bail!("unexpected message"),
        }
    }
}

fn read_error(e: quinn::ReadError) -> anyhow::Error {
    match e {
        quinn::ReadError::Reset(c) if c == VarInt::from_u32(CANCELLED) => Cancelled.into(),
        e => e.into(),
    }
}

fn digest(c: ring::digest::Context) -> [u8; 32] {
    c.finish().as_ref().try_into().unwrap()
}

fn hash_first(f: &mut File, n: u64, hash: &mut ring::digest::Context) -> Result<()> {
    f.seek(SeekFrom::Start(0))?;
    let mut b = vec![0u8; BLOCK];
    let mut left = n;
    while left > 0 {
        let k = f.read(&mut b[..BLOCK.min(left as usize)])?;
        if k == 0 {
            return refused("the file changed while it was being sent");
        }
        hash.update(&b[..k]);
        left -= k as u64;
    }
    Ok(())
}

pub fn modified(m: &std::fs::Metadata) -> i64 {
    m.modified().ok().and_then(|t: SystemTime| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64)
}

/// Send `file` from `from` on, then its checksum.
async fn send_bytes(file: File, from: u64, size: u64, send: &mut SendStream, progress: &(dyn Fn(u64) + Sync)) -> Result<()> {
    progress(from);
    let (tx, mut rx) = tokio::sync::mpsc::channel::<bytes::Bytes>(8);
    let reader = tokio::task::spawn_blocking(move || -> Result<[u8; 32]> {
        let mut file = file;
        let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
        hash_first(&mut file, from, &mut hash)?;
        let mut left = size - from;
        while left > 0 {
            let mut b = vec![0u8; BLOCK.min(left as usize)];
            if file.read_exact(&mut b).is_err() {
                return refused("the file changed while it was being sent");
            }
            hash.update(&b);
            left -= b.len() as u64;
            if tx.blocking_send(b.into()).is_err() {
                break; // nobody is sending any more
            }
        }
        Ok(digest(hash))
    });
    let mut done = from;
    while let Some(b) = rx.recv().await {
        let mut b = b;
        // In pieces, so the progress moves on a slow network too.
        while !b.is_empty() {
            let piece = b.split_to(b.len().min(64 << 10));
            let n = piece.len() as u64;
            send.write_chunk(piece).await.map_err(|e| match e {
                quinn::WriteError::Stopped(c) if c == VarInt::from_u32(CANCELLED) => anyhow::Error::from(Cancelled),
                e => e.into(),
            })?;
            done += n;
            progress(done);
        }
    }
    let sum = reader.await??;
    ctl::write(send, Msg::FileEnd(pb::FileEnd { sha256: sum.to_vec() })).await?;
    let _ = send.finish();
    Ok(())
}

// ---- the computer's side -----------------------------------------------------------------------

/// What the host's file connection needs from the host.
pub trait FileHost: Send + Sync + 'static {
    /// Where files from a device go; an error says why not (nobody signed in, switched off).
    fn inbox(&self) -> Result<Inbox>;
    /// File `index` of what was copied under `offer`, if it was offered to this device.
    fn offered(&self, offer: u64, index: u32) -> Option<PathBuf>;
    fn run(&self) -> AsUser;
    fn received(&self, _path: &Path, _size: u64) {}
    fn sent(&self, _path: &Path, _size: u64) {}
}

/// Serve one device's file connection until it ends. `Hello` and `FilesOpen` have been read.
pub async fn serve(conn: Connection, mut send: SendStream, mut recv: RecvStream, open: pb::FilesOpen, host: Arc<dyn FileHost>) {
    let ready = match host.inbox() {
        Ok(_) => pb::FilesReady { ok: true, reason: String::new() },
        Err(e) => pb::FilesReady { ok: false, reason: plain(&e) },
    };
    let ok = ready.ok;
    if ctl::write(&mut send, Msg::FilesReady(ready)).await.is_err() || !ok {
        let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
        return;
    }
    let pace = Pace::of(&conn);
    if let Some(p) = &pace {
        p.set_files();
        p.set_peer_live(open.live);
    }
    conn.set_send_window(16 << 20);
    if let Ok(i) = host.inbox() {
        tokio::task::spawn_blocking(move || i.tidy());
    }
    let control = async {
        while let Ok(m) = ctl::read_max(&mut recv, 4096).await {
            if let (Msg::FilesOpen(o), Some(p)) = (m, &pace) {
                p.set_peer_live(o.live);
            }
        }
    };
    let files = async {
        while let Ok((s, r)) = conn.accept_bi().await {
            tokio::spawn(one(s, r, host.clone()));
        }
    };
    tokio::join!(control, files);
}

async fn one(mut send: SendStream, mut recv: RecvStream, host: Arc<dyn FileHost>) {
    let r = match tokio::time::timeout(Duration::from_secs(10), ctl::read_max(&mut recv, 16 * 1024)).await {
        Ok(Ok(Msg::FilePut(p))) => take(&p, &mut send, &mut recv, &host).await,
        Ok(Ok(Msg::FileGet(g))) => give(&g, &mut send, &host).await,
        _ => return,
    };
    if let Err(e) = r {
        if e.chain().any(|c| c.is::<Cancelled>()) {
            println!("  file transfer cancelled");
            return;
        }
        println!("  file transfer stopped: {e:#}");
        if is_final(&e) {
            let _ = recv.stop(VarInt::from_u32(0));
            let _ = ctl::write(&mut send, Msg::FileStatus(pb::FileStatus { error: plain(&e), ..Default::default() })).await;
            let _ = send.finish();
            let _ = tokio::time::timeout(Duration::from_secs(5), send.stopped()).await;
        }
    }
}

async fn take(put: &pb::FilePut, send: &mut SendStream, recv: &mut RecvStream, host: &Arc<dyn FileHost>) -> Result<()> {
    if put.id.len() < 8 || put.id.len() > 32 {
        return refused("bad request");
    }
    let inbox = match host.inbox() {
        Ok(i) => i,
        Err(e) => return refused(plain(&e)),
    };
    // The device shows what has arrived here, not what it has queued.
    let (at, mut arrived) = tokio::sync::watch::channel(None::<u64>);
    let (done, mut finished) = tokio::sync::oneshot::channel::<()>();
    let receive = async {
        let r = inbox
            .receive(put, recv, |have| {
                at.send_replace(Some(have));
                async move { Ok(have) }
            }, &|n| {
                at.send_replace(Some(n));
            })
            .await;
        let _ = done.send(());
        r
    };
    let report = async {
        let mut told = None;
        loop {
            let soon = tokio::time::sleep(if told.is_none() { Duration::ZERO } else { Duration::from_millis(100) });
            tokio::pin!(soon);
            // Every 100 ms, or every few megabytes on a fast network.
            loop {
                tokio::select! {
                    _ = &mut finished => return,
                    _ = &mut soon => break,
                    r = arrived.changed() => {
                        let n = *arrived.borrow_and_update();
                        if r.is_err() || n.zip(told).is_some_and(|(n, t)| n >= t + REPORT_EVERY) {
                            break;
                        }
                    }
                }
            }
            let n = *arrived.borrow();
            if n.is_none() {
                tokio::select! {
                    _ = &mut finished => return,
                    _ = arrived.changed() => {}
                }
            }
            let n = *arrived.borrow_and_update();
            if n != told {
                told = n;
                let status = pb::FileStatus { offset: n.unwrap_or(0), ..Default::default() };
                if ctl::write(send, Msg::FileStatus(status)).await.is_err() {
                    let _ = (&mut finished).await;
                    return;
                }
            }
        }
    };
    let (path, ()) = tokio::join!(receive, report);
    let path = path?;
    host.received(&path, put.size);
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    ctl::write(send, Msg::FileStatus(pb::FileStatus { done: true, name, ..Default::default() })).await?;
    let _ = send.finish();
    let _ = tokio::time::timeout(Duration::from_secs(5), send.stopped()).await;
    Ok(())
}

async fn give(get: &pb::FileGet, send: &mut SendStream, host: &Arc<dyn FileHost>) -> Result<()> {
    // Only what someone at the computer copied, never a path from the device.
    let Some(path) = host.offered(get.offer, get.index) else {
        return refused("that copy is no longer available, copy the file on the computer again");
    };
    let (run, p) = (host.run(), path.clone());
    let (file, meta) = tokio::task::spawn_blocking(move || {
        run_as(run, || {
            let f = File::open(&p)?;
            let m = f.metadata()?;
            Ok((f, m))
        })
    })
    .await??;
    if !meta.is_file() {
        return refused("folders can't be sent");
    }
    let (size, modified) = (meta.len(), modified(&meta));
    let from = if get.size == size && get.modified == modified { get.offset.min(size) } else { 0 };
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    ctl::write(send, Msg::FilePut(pb::FilePut { id: vec![], name, size, modified })).await?;
    ctl::write(send, Msg::FileStatus(pb::FileStatus { offset: from, ..Default::default() })).await?;
    send_bytes(file, from, size, send, &|_| {}).await?;
    if let Ok(Ok(None)) = tokio::time::timeout(Duration::from_secs(30), send.stopped()).await {
        host.sent(&path, size);
    }
    Ok(())
}

// ---- the device's side -------------------------------------------------------------------------

/// Ends the streams with "cancelled" unless the transfer got to its end.
struct Streams {
    send: SendStream,
    recv: RecvStream,
    cancelled: bool,
}

impl Drop for Streams {
    fn drop(&mut self) {
        if self.cancelled {
            let _ = self.send.reset(VarInt::from_u32(CANCELLED));
            let _ = self.recv.stop(VarInt::from_u32(CANCELLED));
        }
    }
}

/// Tell the host what this connection is for and hear whether it takes files.
pub async fn open(conn: &Connection, device_name: &str, live: bool) -> Result<(SendStream, RecvStream)> {
    let (mut send, mut recv) = conn.open_bi().await?;
    ctl::write(&mut send, Msg::Hello(pb::Hello { device_name: device_name.into(), ..Default::default() })).await?;
    ctl::write(&mut send, Msg::FilesOpen(pb::FilesOpen { live })).await?;
    match tokio::time::timeout(Duration::from_secs(8), ctl::read_max(&mut recv, 4096)).await {
        Ok(Ok(Msg::FilesReady(r))) if r.ok => {
            if let Some(p) = Pace::of(conn) {
                p.set_files();
                p.set_peer_live(live);
            }
            conn.set_send_window(16 << 20);
            Ok((send, recv))
        }
        Ok(Ok(Msg::FilesReady(r))) => refused(r.reason),
        _ => match conn.close_reason() {
            Some(quinn::ConnectionError::ApplicationClosed(c)) if c.reason.as_ref() == b"bad hello" => refused("this computer needs a newer Aether to exchange files"),
            _ => bail!("the computer did not answer"),
        },
    }
}

/// Send the file at `path`. Returns the name the host gave it. Dropping the future without
/// `cancel` keeps what has arrived, for the next try with the same `id`.
pub async fn put(conn: &Connection, id: &[u8], path: &Path, name: &str, cancel: &tokio::sync::Notify, progress: &(dyn Fn(u64, u64) + Sync)) -> Result<String> {
    let p = path.to_path_buf();
    let (file, meta) = tokio::task::spawn_blocking(move || {
        let f = File::open(&p)?;
        let m = f.metadata()?;
        Ok::<_, std::io::Error>((f, m))
    })
    .await??;
    if !meta.is_file() {
        return refused("folders can't be sent");
    }
    let size = meta.len();
    let (send, recv) = conn.open_bi().await?;
    let mut s = Streams { send, recv, cancelled: false };
    let work = async {
        ctl::write(&mut s.send, Msg::FilePut(pb::FilePut { id: id.to_vec(), name: name.into(), size, modified: modified(&meta) })).await?;
        let from = match ctl::read_max(&mut s.recv, 4096).await? {
            Msg::FileStatus(f) if !f.error.is_empty() => return refused(f.error),
            Msg::FileStatus(f) if f.offset <= size => f.offset,
            _ => bail!("unexpected answer"),
        };
        progress(from, size);
        let sending = send_bytes(file, from, size, &mut s.send, &|_| {});
        // The host says how much has arrived, and why if it stops the transfer.
        let answers = async {
            loop {
                match ctl::read_max(&mut s.recv, 4096).await? {
                    Msg::FileStatus(f) if f.done => {
                        progress(size, size);
                        return Ok(f.name);
                    }
                    Msg::FileStatus(f) if !f.error.is_empty() => return refused(f.error),
                    Msg::FileStatus(f) => progress(f.offset.min(size), size),
                    _ => bail!("unexpected answer"),
                }
            }
        };
        tokio::pin!(sending, answers);
        let sent = tokio::select! {
            r = &mut answers => return r,
            r = &mut sending => r,
        };
        match sent {
            Err(e) if is_final(&e) => Err(e),
            sent => answers.await.map_err(|e| if is_final(&e) { e } else { sent.err().unwrap_or(e) }),
        }
    };
    let r = tokio::select! {
        r = work => r,
        _ = cancel.notified() => Err(Cancelled.into()),
    };
    s.cancelled = r.as_ref().is_err_and(is_final);
    r
}

/// Fetch file `index` of what the computer offered, into `inbox`.
pub async fn get(conn: &Connection, id: &[u8], offer: u64, index: u32, expect: &pb::FileItem, inbox: &Inbox, cancel: &tokio::sync::Notify, progress: &(dyn Fn(u64, u64) + Sync)) -> Result<PathBuf> {
    let (send, recv) = conn.open_bi().await?;
    let mut s = Streams { send, recv, cancelled: false };
    let part = inbox.part(id, &safe_name(&expect.name), expect.size);
    let have = std::fs::metadata(&part).map_or(0, |m| m.len()).min(expect.size);
    let work = async {
        ctl::write(&mut s.send, Msg::FileGet(pb::FileGet { offer, index, offset: have, size: expect.size, modified: expect.modified })).await?;
        let mut file = match ctl::read_max(&mut s.recv, 16 * 1024).await? {
            Msg::FilePut(f) => f,
            Msg::FileStatus(f) if !f.error.is_empty() => return refused(f.error),
            _ => bail!("unexpected answer"),
        };
        let Msg::FileStatus(st) = ctl::read_max(&mut s.recv, 4096).await? else { bail!("unexpected answer") };
        file.id = id.to_vec();
        let size = file.size;
        inbox.receive(&file, &mut s.recv, |_| async move { Ok(st.offset) }, &|d| progress(d, size)).await
    };
    let r = tokio::select! {
        r = work => r,
        _ = cancel.notified() => Err(anyhow::Error::from(Cancelled)),
    };
    s.cancelled = r.as_ref().is_err_and(is_final);
    if s.cancelled {
        inbox.discard(&part);
    }
    r.context("receive")
}

pub fn size_text(n: u64) -> String {
    match n {
        0..=999_999 => format!("{} KB", n.div_ceil(1000)),
        1_000_000..=999_999_999 => format!("{:.1} MB", n as f64 / 1e6),
        _ => format!("{:.2} GB", n as f64 / 1e9),
    }
}

/// Describe copied files for the device; folders are only counted.
pub fn offer(seq: u64, paths: &[PathBuf], run: AsUser) -> Result<(pb::FilesOffer, Vec<PathBuf>)> {
    run_as(run, || {
        let (mut items, mut kept, mut folders) = (vec![], vec![], 0);
        for p in paths.iter().take(500) {
            match std::fs::metadata(p) {
                Ok(m) if m.is_file() => {
                    items.push(pb::FileItem { name: p.file_name().unwrap_or_default().to_string_lossy().into_owned(), size: m.len(), modified: modified(&m) });
                    kept.push(p.clone());
                }
                Ok(_) => folders += 1,
                Err(_) => {}
            }
        }
        Ok((pb::FilesOffer { seq, items, folders }, kept))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cannot_leave_the_folder() {
        for (from, to) in [
            ("photo.jpg", "photo.jpg"),
            ("../../etc/passwd", "passwd"),
            ("C:\\Windows\\System32\\evil.dll", "evil.dll"),
            ("a:stream", "a_stream"),
            ("nul", "_nul"),
            ("COM1.txt", "_COM1.txt"),
            ("con .txt", "_con.txt"),
            (".profile", "profile"),
            ("name. . ", "name"),
            ("", "File"),
            ("..", "File"),
            ("line\nbreak\u{202e}gpj.exe", "line_break_gpj.exe"),
            ("x.aetherpart", "x.aetherpart_"),
            ("Grüße 😀.png", "Grüße 😀.png"),
        ] {
            assert_eq!(safe_name(from), to, "{from:?}");
        }
        let long = safe_name(&format!("{}.jpeg", "é".repeat(300)));
        assert!(long.len() <= 180 && long.ends_with(".jpeg"));
    }
}
