//! The device's file transfers with one computer (`aether_host_core::files` is the engine).
//!
//! A few run at once, the rest wait their turn. A lost connection does not end a transfer: it
//! waits, connects again and goes on where it stopped. The connection is made when there is
//! something to move and closed soon after.

use crate::{connect_first, resolve};
use aether_host_core::files::{self, as_self, Inbox};
use aether_host_core::quinn::{Connection, RecvStream, SendStream};
use aether_host_core::{control as ctl, pace, transport};
use aether_protocol::control::{pb, Msg};
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, Semaphore};

/// Without any progress for this long, a transfer fails.
const GIVE_UP: Duration = Duration::from_secs(10 * 60);
/// The connection outlives the last transfer by this.
const LINGER: Duration = Duration::from_secs(15);

pub struct Config {
    pub addr: String,
    pub device_name: String,
    pub identity: Option<Arc<transport::Identity>>,
    pub pin: Option<[u8; 32]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum State {
    /// Bytes are moving.
    Running = 1,
    /// The connection is gone; it goes on by itself when it is back.
    Waiting = 2,
    /// `text`: the name on the computer (sent), or the path here (fetched).
    Done = 3,
    /// `text`: why, for the person.
    Failed = 4,
    Cancelled = 5,
}

#[derive(Clone, Debug)]
pub struct Update {
    pub id: u64,
    pub state: State,
    pub done: u64,
    pub total: u64,
    pub text: String,
}

type OnUpdate = Box<dyn Fn(Update) + Send + Sync>;

pub enum Job {
    /// Send the file at `path` as `name`.
    Send { path: PathBuf, name: String },
    /// Fetch file `index` of an offer into `dir`.
    Fetch { offer: u64, index: u32, item: pb::FileItem, dir: PathBuf },
}

/// An open connection, for as long as someone holds it.
struct Link {
    conn: Connection,
    endpoint: transport::Client,
    control: tokio::task::JoinHandle<()>,
}

impl Drop for Link {
    fn drop(&mut self) {
        self.control.abort();
        self.conn.close(0u32.into(), b"done");
        let _ = &self.endpoint;
    }
}

struct Shared {
    cfg: Config,
    /// None once closed: nothing is reported after that.
    on_update: RwLock<Option<OnUpdate>>,
    link: tokio::sync::Mutex<Option<Arc<Link>>>,
    slots: Semaphore,
    cancels: Mutex<HashMap<u64, Arc<Notify>>>,
}

pub struct Files {
    rt: Option<tokio::runtime::Runtime>,
    shared: Arc<Shared>,
}

impl Files {
    pub fn new(cfg: Config, on_update: impl Fn(Update) + Send + Sync + 'static) -> Result<Files> {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(3).thread_name("aether-files").enable_all().build()?;
        let shared = Arc::new(Shared {
            cfg,
            on_update: RwLock::new(Some(Box::new(on_update))),
            link: Default::default(),
            slots: Semaphore::new(files::AT_ONCE),
            cancels: Default::default(),
        });
        Ok(Files { rt: Some(rt), shared })
    }

    /// Queue a transfer. `id` names it in the updates.
    pub fn start(&self, id: u64, job: Job) {
        let cancel = Arc::new(Notify::new());
        self.shared.cancels.lock().unwrap().insert(id, cancel.clone());
        let me = self.shared.clone();
        if let Some(rt) = &self.rt {
            rt.spawn(async move {
                let last = me.transfer(id, &job, &cancel).await;
                me.cancels.lock().unwrap().remove(&id);
                me.tell(last);
                me.hang_up_later().await;
            });
        }
    }

    pub fn cancel(&self, id: u64) {
        if let Some(c) = self.shared.cancels.lock().unwrap().get(&id) {
            c.notify_one();
        }
    }
}

impl Drop for Files {
    /// Transfers under way stop where they are; what has arrived is kept for another try.
    fn drop(&mut self) {
        *self.shared.on_update.write().unwrap() = None;
        if let Some(rt) = self.rt.take() {
            rt.shutdown_background();
        }
    }
}

impl Shared {
    fn tell(&self, u: Update) {
        if let Some(f) = self.on_update.read().unwrap().as_ref() {
            f(u);
        }
    }

    async fn transfer(self: &Arc<Self>, id: u64, job: &Job, cancel: &Notify) -> Update {
        let seen = Mutex::new((0u64, 0u64, Instant::now(), None::<Instant>)); // done, total, when it moved, when told
        let update = |state, text: String| {
            let s = seen.lock().unwrap();
            Update { id, state, done: s.0, total: s.1, text }
        };
        let cancelled = || update(State::Cancelled, String::new());
        let _slot = tokio::select! {
            s = self.slots.acquire() => s,
            _ = cancel.notified() => return cancelled(),
        };
        let progress = |done: u64, total: u64| {
            let mut s = seen.lock().unwrap();
            if done > s.0 {
                s.2 = Instant::now();
            }
            (s.0, s.1) = (done, total);
            if done >= total || s.3.is_none_or(|t| t.elapsed() > Duration::from_millis(100)) {
                s.3 = Some(Instant::now());
                drop(s);
                self.tell(Update { id, state: State::Running, done, total, text: String::new() });
            }
        };
        let mut tries = 0u32;
        loop {
            let before = seen.lock().unwrap().0;
            let link = tokio::select! {
                l = self.link() => l,
                _ = cancel.notified() => return cancelled(),
            };
            let r = match link {
                Ok(l) => self.once(&l, job, cancel, &progress).await,
                Err(e) => Err(e),
            };
            let e = match r {
                Ok(text) => return update(State::Done, text),
                Err(e) if e.chain().any(|c| c.is::<files::Cancelled>()) => return cancelled(),
                Err(e) if files::is_final(&e) => return update(State::Failed, files::plain(&e)),
                Err(e) if e.downcast_ref::<transport::HostKeyChanged>().is_some() => {
                    return update(State::Failed, "This computer's identity has changed. Connect to it first.".into());
                }
                Err(e) => e,
            };
            let (done, since) = { let s = seen.lock().unwrap(); (s.0, s.2) };
            if since.elapsed() > GIVE_UP {
                return update(State::Failed, format!("The computer can't be reached ({e:#})"));
            }
            tries = if done > before { 0 } else { tries + 1 };
            self.tell(update(State::Waiting, format!("{e:#}")));
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(500 << tries.min(4))) => {}
                _ = cancel.notified() => {
                    if let Job::Fetch { item, dir, .. } = job {
                        inbox(dir).forget(&fetch_id(item), &item.name, item.size);
                    }
                    return cancelled();
                }
            }
        }
    }

    async fn once(&self, link: &Link, job: &Job, cancel: &Notify, progress: &(dyn Fn(u64, u64) + Sync)) -> Result<String> {
        match job {
            Job::Send { path, name } => {
                // The same file is the same transfer, even after the app was closed.
                let m = std::fs::metadata(path)?;
                let id = transfer_id("send", name, m.len(), files::modified(&m));
                files::put(&link.conn, &id, path, name, cancel, progress).await
            }
            Job::Fetch { offer, index, item, dir } => {
                let p = files::get(&link.conn, &fetch_id(item), *offer, *index, item, &inbox(dir), cancel, progress).await?;
                Ok(p.to_string_lossy().into_owned())
            }
        }
    }

    async fn link(&self) -> Result<Arc<Link>> {
        let mut held = self.link.lock().await;
        if let Some(l) = held.as_ref().filter(|l| l.conn.close_reason().is_none()) {
            return Ok(l.clone());
        }
        *held = None;
        let l = Arc::new(self.connect().await?);
        *held = Some(l.clone());
        Ok(l)
    }

    async fn connect(&self) -> Result<Link> {
        let c = &self.cfg;
        let wait = Duration::from_secs(8);
        let addrs = tokio::time::timeout(wait, resolve(&c.addr)).await.context("no answer when looking up the computer")??;
        let endpoint = transport::file_client(c.identity.as_deref(), c.pin)?;
        let conn = connect_first(&endpoint, &addrs, wait).await?;
        let (send, recv) = files::open(&conn, &c.device_name, pace::is_live()).await?;
        Ok(Link { conn, endpoint, control: tokio::spawn(say_when_live(send, recv)) })
    }

    async fn hang_up_later(self: &Arc<Self>) {
        tokio::time::sleep(LINGER).await;
        let mut held = self.link.lock().await;
        if self.cancels.lock().unwrap().is_empty() {
            *held = None;
        }
    }
}

/// The computer gives way to our stream, too, whichever computer that comes from.
async fn say_when_live(mut send: SendStream, _recv: RecvStream) {
    let mut said = pace::is_live();
    loop {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let live = pace::is_live();
        if live != said {
            said = live;
            if ctl::write(&mut send, Msg::FilesOpen(pb::FilesOpen { live })).await.is_err() {
                return;
            }
        }
    }
}

fn inbox(dir: &std::path::Path) -> Inbox {
    Inbox { dir: dir.to_path_buf(), run: as_self }
}

fn transfer_id(kind: &str, name: &str, size: u64, modified: i64) -> [u8; 16] {
    let h = transport::sha256(format!("{kind}\0{name}\0{size}\0{modified}").as_bytes());
    h[..16].try_into().unwrap()
}

fn fetch_id(item: &pb::FileItem) -> [u8; 16] {
    transfer_id("fetch", &item.name, item.size, item.modified)
}
