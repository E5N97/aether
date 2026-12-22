//! File transfer on the host: who may send and fetch, where received files go, and what someone
//! copied here for the device to fetch. The transfer itself is `aether_host_core::files`.

use crate::host_platform::{config::Config, tray, user_files};
use crate::{COMPUTER, transport};
use aether_host_core::control as ctl;
use aether_host_core::files::{self, AsUser, FileHost, Inbox, Refused};
use aether_host_core::quinn::{Connection, RecvStream, SendStream};
use aether_protocol::control::{pb, Msg};
use anyhow::Result;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What was copied here last, and the device it was offered to.
struct Offer {
    seq: u64,
    device: [u8; 32],
    paths: Vec<PathBuf>,
}

pub struct Files {
    tray: tray::Tray,
    offer: Mutex<Option<Offer>>,
    connections: Mutex<Vec<([u8; 32], Connection)>>,
    /// Received since the last notice, and the newest one's name.
    news: Mutex<(u32, String)>,
}

impl Files {
    pub fn new(tray: tray::Tray) -> Arc<Files> {
        Arc::new(Files { tray, offer: Default::default(), connections: Default::default(), news: Default::default() })
    }

    /// Files were copied: remember them for `device` and describe them. None: only folders, or
    /// switched off.
    pub fn copied(&self, device: [u8; 32], paths: &[PathBuf]) -> Option<pb::FilesOffer> {
        if paths.is_empty() || !Config::load().file_transfer {
            return None;
        }
        let mut last = self.offer.lock().unwrap();
        // Never the number of an earlier offer, not even one from before a restart.
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_micros() as u64);
        let seq = now.max(last.as_ref().map_or(0, |o| o.seq) + 1);
        match files::offer(seq, paths, user_files::as_user) {
            Ok((o, paths)) if !o.items.is_empty() => {
                *last = Some(Offer { seq, device, paths });
                Some(o)
            }
            Ok(_) => None,
            Err(e) => {
                println!("  copied files not offered: {e:#}");
                None
            }
        }
    }

    /// A paired device's file connection, until it ends.
    pub async fn serve(self: &Arc<Self>, conn: Connection, send: SendStream, recv: RecvStream, open: pb::FilesOpen, device: [u8; 32]) {
        self.connections.lock().unwrap().push((device, conn.clone()));
        files::serve(conn.clone(), send, recv, open, Arc::new(For { files: self.clone(), device })).await;
        conn.close(0u32.into(), b"bye");
        self.connections.lock().unwrap().retain(|(_, c)| c.stable_id() != conn.stable_id());
    }

    /// Say no, and why.
    pub async fn refuse(conn: &Connection, mut send: SendStream, reason: String) {
        let _ = ctl::write(&mut send, Msg::FilesReady(pb::FilesReady { ok: false, reason })).await;
        let _ = send.finish();
        let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
        conn.close(0u32.into(), b"refused");
    }

    /// The device was removed from the paired list.
    pub fn unpaired(&self, fingerprint: &str) {
        for (d, c) in self.connections.lock().unwrap().iter() {
            if transport::fingerprint_hex(d) == fingerprint {
                c.close(0u32.into(), b"not paired");
            }
        }
    }

    /// One notice for a batch of photos, not fifty.
    fn announce(self: &Arc<Self>, name: String) {
        let first = {
            let mut n = self.news.lock().unwrap();
            *n = (n.0 + 1, name);
            n.0 == 1
        };
        if !first {
            return;
        }
        let me = self.clone();
        tokio::spawn(async move {
            let mut seen = 0;
            loop {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                let mut n = me.news.lock().unwrap();
                if n.0 != seen {
                    seen = n.0;
                    continue;
                }
                let (count, name) = std::mem::take(&mut *n);
                drop(n);
                let body = if count == 1 { format!("{name} is in Downloads") } else { format!("{count} files are in Downloads") };
                return me.tray.toast(if count == 1 { "File received" } else { "Files received" }, &body);
            }
        });
    }
}

/// The transfer engine's view of this host, for one device.
struct For {
    files: Arc<Files>,
    device: [u8; 32],
}

impl FileHost for For {
    fn inbox(&self) -> Result<Inbox> {
        if !Config::load().file_transfer {
            return Err(Refused(format!("File transfer is turned off on this {COMPUTER}")).into());
        }
        // Tests keep their files out of the real folder.
        let dir = match std::env::var_os("AETHER_DOWNLOADS") {
            Some(d) => d.into(),
            None => user_files::downloads()?,
        };
        Ok(Inbox { dir, run: user_files::as_user })
    }

    fn offered(&self, offer: u64, index: u32) -> Option<PathBuf> {
        if !Config::load().file_transfer {
            return None;
        }
        let o = self.files.offer.lock().unwrap();
        let o = o.as_ref().filter(|o| o.seq == offer && o.device == self.device)?;
        o.paths.get(index as usize).cloned()
    }

    fn run(&self) -> AsUser {
        user_files::as_user
    }

    fn received(&self, path: &Path, size: u64) {
        println!("  file ← device: {}", files::size_text(size));
        user_files::received(path);
        self.files.announce(path.file_name().unwrap_or_default().to_string_lossy().into_owned());
    }

    fn sent(&self, _: &Path, size: u64) {
        println!("  file → device: {}", files::size_text(size));
    }
}
