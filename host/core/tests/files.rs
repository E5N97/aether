//! Whole file transfers between a stand-in host and a device, over loopback.

use aether_host_core::control as ctl;
use aether_host_core::files::{self, as_self, AsUser, FileHost, Inbox};
use aether_host_core::pace::Pace;
use aether_host_core::quinn::Connection;
use aether_host_core::transport::{self, Identity};
use aether_protocol::control::Msg;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Notify;

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("aether-files-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn noise(n: usize) -> Vec<u8> {
    let mut x = 0x9E37_79B9_7F4A_7C15u64 ^ n as u64;
    let mut v = Vec::with_capacity(n + 8);
    while v.len() < n {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.extend_from_slice(&x.to_le_bytes());
    }
    v.truncate(n);
    v
}

struct TestHost {
    dir: PathBuf,
    offered: Vec<PathBuf>,
    refuse: Option<String>,
}

impl FileHost for TestHost {
    fn inbox(&self) -> anyhow::Result<Inbox> {
        match &self.refuse {
            Some(why) => Err(files::Refused(why.clone()).into()),
            None => Ok(Inbox { dir: self.dir.clone(), run: as_self }),
        }
    }
    fn offered(&self, offer: u64, index: u32) -> Option<PathBuf> {
        (offer == 7).then(|| self.offered.get(index as usize).cloned())?
    }
    fn run(&self) -> AsUser {
        as_self
    }
}

fn host(h: TestHost) -> (SocketAddr, Arc<TestHost>) {
    let id = Identity::from_pkcs8(&Identity::generate_key().unwrap(), "host").unwrap();
    let srv = transport::server("127.0.0.1:0".parse().unwrap(), &id).unwrap();
    let addr = srv.endpoint.local_addr().unwrap();
    let h = Arc::new(h);
    let me = h.clone();
    tokio::spawn(async move {
        while let Some(i) = srv.endpoint.accept().await {
            let me = me.clone();
            tokio::spawn(async move {
                let conn = i.await.unwrap();
                let (send, mut recv) = conn.accept_bi().await.unwrap();
                let Msg::Hello(_) = ctl::read(&mut recv).await.unwrap() else { panic!() };
                let Msg::FilesOpen(o) = ctl::read(&mut recv).await.unwrap() else { panic!() };
                files::serve(conn, send, recv, o, me).await;
            });
        }
    });
    (addr, h)
}

fn plain_host(name: &str, offered: Vec<PathBuf>) -> TestHost {
    TestHost { dir: dir(name), offered, refuse: None }
}

struct Device {
    client: transport::Client,
    conn: Connection,
    _control: (aether_host_core::quinn::SendStream, aether_host_core::quinn::RecvStream),
}

async fn device(addr: SocketAddr, live: bool) -> anyhow::Result<Device> {
    let id = Identity::from_pkcs8(&Identity::generate_key().unwrap(), "device").unwrap();
    let client = transport::client(Some(&id), None)?;
    let conn = client.endpoint.connect(addr, "aether")?.await?;
    let control = files::open(&conn, "test", live).await?;
    Ok(Device { client, conn, _control: control })
}

fn names(d: &Path) -> Vec<String> {
    let mut v: Vec<_> = std::fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

#[tokio::test(flavor = "multi_thread")]
async fn sends_and_never_overwrites() {
    let (addr, h) = host(plain_host("send", vec![]));
    let src = dir("send-src");
    let d = device(addr, false).await.unwrap();
    for (i, n) in [0usize, 1, 1 << 20, 3_333_333].into_iter().enumerate() {
        let f = src.join("a.bin");
        std::fs::write(&f, noise(n)).unwrap();
        let name = files::put(&d.conn, &[i as u8; 16], &f, "../a.bin", &Notify::new(), &|_, _| {}).await.unwrap();
        assert_eq!(name, if i == 0 { "a.bin".to_string() } else { format!("a ({}).bin", i + 1) });
        assert!(std::fs::read(h.dir.join(name)).unwrap() == noise(n));
    }
    assert_eq!(names(&h.dir).len(), 4, "no leftovers: {:?}", names(&h.dir));
}

#[tokio::test(flavor = "multi_thread")]
async fn goes_on_after_a_lost_connection_both_ways() {
    let src = dir("resume-src");
    let f = src.join("movie.mov");
    let data = noise(60 << 20);
    std::fs::write(&f, &data).unwrap();
    let (addr, h) = host(plain_host("resume", vec![f.clone()]));
    let inbox = Inbox { dir: dir("resume-in"), run: as_self };
    let item = files::offer(7, &[f.clone(), src.clone()], as_self).unwrap().0;
    assert_eq!((item.items.len(), item.folders), (1, 1));
    for up in [true, false] {
        let d = device(addr, false).await.unwrap();
        let conn = d.conn.clone();
        let cut = |done: u64, _| {
            if done > 30 << 20 {
                conn.close(9u32.into(), b"network gone");
            }
        };
        let r = if up {
            files::put(&d.conn, &[1; 16], &f, "movie.mov", &Notify::new(), &cut).await.map(|_| ())
        } else {
            files::get(&d.conn, &[2; 16], 7, 0, &item.items[0], &inbox, &Notify::new(), &cut).await.map(|_| ())
        };
        let e = r.unwrap_err();
        assert!(!files::is_final(&e), "worth another try: {e:#}");
        let d = device(addr, false).await.unwrap();
        let first = AtomicU64::new(u64::MAX);
        let note = |done: u64, _| {
            first.fetch_min(done, SeqCst);
        };
        let got = if up {
            h.dir.join(files::put(&d.conn, &[1; 16], &f, "movie.mov", &Notify::new(), &note).await.unwrap())
        } else {
            files::get(&d.conn, &[2; 16], 7, 0, &item.items[0], &inbox, &Notify::new(), &note).await.unwrap()
        };
        assert!(first.load(SeqCst) > 5 << 20, "up {up}: started again at {}", first.load(SeqCst));
        assert!(std::fs::read(&got).unwrap() == data);
    }
    assert_eq!(names(&h.dir), ["movie.mov"]);
    assert_eq!(names(&inbox.dir), ["movie.mov"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_damaged_part_is_never_kept() {
    let src = dir("bad-src");
    let f = src.join("x.bin");
    std::fs::write(&f, noise(60 << 20)).unwrap();
    let (addr, h) = host(plain_host("bad", vec![]));
    let d = device(addr, false).await.unwrap();
    let conn = d.conn.clone();
    let cut = |n: u64, _| {
        if n > 30 << 20 {
            conn.close(9u32.into(), b"");
        }
    };
    files::put(&d.conn, &[3; 16], &f, "x.bin", &Notify::new(), &cut).await.unwrap_err();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let part = h.dir.join(&names(&h.dir)[0]);
    let mut b = std::fs::read(&part).unwrap();
    assert!(b.len() > 100);
    b[100] ^= 1;
    std::fs::write(&part, b).unwrap();
    let d = device(addr, false).await.unwrap();
    let e = files::put(&d.conn, &[3; 16], &f, "x.bin", &Notify::new(), &|_, _| {}).await.unwrap_err();
    assert!(files::is_final(&e) && e.to_string().contains("changed"), "{e:#}");
    assert!(names(&h.dir).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn cancelling_leaves_nothing() {
    let src = dir("cancel-src");
    let f = src.join("x.bin");
    std::fs::write(&f, noise(80 << 20)).unwrap();
    let (addr, h) = host(plain_host("cancel", vec![f.clone()]));
    let inbox = Inbox { dir: dir("cancel-in"), run: as_self };
    let item = files::offer(7, &[f.clone()], as_self).unwrap().0;
    let d = device(addr, false).await.unwrap();
    let stop = Notify::new();
    let at = |n: u64, _| {
        if n > 20 << 20 {
            stop.notify_one();
        }
    };
    assert!(files::is_final(&files::put(&d.conn, &[4; 16], &f, "x.bin", &stop, &at).await.unwrap_err()));
    let stop = Notify::new();
    let at = |n: u64, _| {
        if n > 20 << 20 {
            stop.notify_one();
        }
    };
    assert!(files::is_final(&files::get(&d.conn, &[5; 16], 7, 0, &item.items[0], &inbox, &stop, &at).await.unwrap_err()));
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(names(&h.dir).is_empty() && names(&inbox.dir).is_empty(), "{:?} {:?}", names(&h.dir), names(&inbox.dir));
    // The connection is still good.
    std::fs::write(&f, b"small").unwrap();
    files::put(&d.conn, &[6; 16], &f, "x.bin", &Notify::new(), &|_, _| {}).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn only_what_was_copied_can_be_fetched() {
    let src = dir("offer-src");
    let f = src.join("secret.txt");
    std::fs::write(&f, b"secret").unwrap();
    let (addr, _) = host(plain_host("offer", vec![f.clone()]));
    let item = files::offer(7, &[f], as_self).unwrap().0;
    let d = device(addr, false).await.unwrap();
    let inbox = Inbox { dir: dir("offer-in"), run: as_self };
    for (offer, index) in [(6, 0), (7, 1), (0, 0)] {
        let e = files::get(&d.conn, &[1; 16], offer, index, &item.items[0], &inbox, &Notify::new(), &|_, _| {}).await.unwrap_err();
        assert!(files::is_final(&e), "{e:#}");
    }
    assert!(names(&inbox.dir).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_that_says_no_says_why() {
    let (addr, _) = host(TestHost { refuse: Some("nobody is signed in".into()), ..plain_host("no", vec![]) });
    let e = device(addr, false).await.err().unwrap();
    assert!(files::is_final(&e) && e.to_string() == "nobody is signed in", "{e:#}");
}

#[tokio::test(flavor = "multi_thread")]
async fn many_small_files_at_once() {
    let src = dir("many-src");
    let (addr, h) = host(plain_host("many", vec![]));
    let d = Arc::new(device(addr, false).await.unwrap());
    let mut all = tokio::task::JoinSet::new();
    for i in 0..60u8 {
        let f = src.join(format!("{i}.jpg"));
        std::fs::write(&f, noise(100_000 + i as usize)).unwrap();
        let d = d.clone();
        all.spawn(async move { files::put(&d.conn, &[i; 16], &f, "IMG.jpg", &Notify::new(), &|_, _| {}).await.unwrap() });
    }
    all.join_all().await;
    assert_eq!(names(&h.dir).len(), 60);
}

/// `cargo test --release -p aether-host-core --test files -- --ignored --nocapture speed`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement"]
async fn speed() {
    let src = dir("speed-src");
    let f = src.join("big.bin");
    let size = 1usize << 30;
    std::fs::write(&f, noise(size)).unwrap();
    let (addr, h) = host(plain_host("speed", vec![f.clone()]));
    let inbox = Inbox { dir: dir("speed-in"), run: as_self };
    let item = files::offer(7, &[f.clone()], as_self).unwrap().0;
    for live in [false, true] {
        let d = device(addr, live).await.unwrap();
        assert!(Pace::of(&d.conn).is_some());
        let t = Instant::now();
        let n = files::put(&d.conn, &[live as u8; 16], &f, "big.bin", &Notify::new(), &|_, _| {}).await.unwrap();
        let up = size as f64 * 8e-9 / t.elapsed().as_secs_f64();
        let _ = std::fs::remove_file(h.dir.join(n));
        let t = Instant::now();
        let p = files::get(&d.conn, &[2 + live as u8; 16], 7, 0, &item.items[0], &inbox, &Notify::new(), &|_, _| {}).await.unwrap();
        println!("beside a stream: {live}: to the host {up:.2} Gbit/s, from it {:.2} Gbit/s, MTU {}", size as f64 * 8e-9 / t.elapsed().as_secs_f64(), d.conn.stats().path.current_mtu);
        let _ = std::fs::remove_file(p);
        d.client.endpoint.close(0u32.into(), b"");
    }
    for d in [src, h.dir.clone(), inbox.dir] {
        let _ = std::fs::remove_dir_all(d);
    }
}
