//! The real client core against a stand-in host, over a relay that misbehaves like a real network:
//! bursty loss, delay and jitter, a slow link, blackouts, and an address that changes mid-session
//! (Wi-Fi to cellular). The host side uses the same sender and repair logic as `aether-host`.
//!
//! The question every test asks is the user's: once the screen stops changing, does the device
//! show what is on it?

use aether_client::{Config, Event, Frame, Handler, Mode, Session};
use aether_host_core::adapt::{Adapt, Limits, PathSample};
use aether_host_core::control as ctl;
use aether_host_core::quinn::{Connection, RecvStream, SendStream};
use aether_host_core::{pairing, sender::VideoSender, transport, video_out::VideoOut, EncodedFrame};
use aether_protocol::control::{pb, Msg};
use aether_protocol::Codec;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;

// ---- the network -------------------------------------------------------------------------------

#[derive(Clone, Copy, Default)]
struct Link {
    loss_pct: f64,
    /// Mean packets lost in a row; a burst is also over after 40 ms, as interference is (counted
    /// in packets alone, one burst would silence a quiet link for seconds).
    burst: f64,
    delay_ms: u64,
    jitter_ms: u64,
    /// 0: unlimited. A slow link queues up to 150 ms, then drops, as a router does.
    mbps: f64,
    /// Hands packets over only this often, as Wi-Fi with power saving does. 0: at once.
    every_ms: u64,
}

/// The clock the times of these links are measured from.
fn origin() -> Instant {
    static T: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *T.get_or_init(|| {
        // Windows lets a program sleep in steps of 16 ms unless it asks for better: links would be
        // slower than they say.
        #[cfg(windows)]
        {
            #[link(name = "winmm")]
            extern "system" {
                fn timeBeginPeriod(ms: u32) -> u32;
            }
            unsafe { timeBeginPeriod(1) };
        }
        Instant::now()
    })
}

/// The relay itself must not lose packets: a keyframe burst overflows a default-sized buffer.
fn socket() -> UdpSocket {
    let s = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let r = socket2::SockRef::from(&s);
    r.set_recv_buffer_size(8 << 20).unwrap();
    r.set_send_buffer_size(8 << 20).unwrap();
    s.set_nonblocking(true).unwrap();
    UdpSocket::from_std(s).unwrap()
}

struct Relay {
    addr: SocketAddr,
    /// Nothing gets through in either direction.
    down: Arc<AtomicBool>,
    /// Raise it: the device now appears at another address.
    moves: Arc<AtomicU32>,
}

static SEED: AtomicU32 = AtomicU32::new(1);

/// One direction: when a packet leaves the link, or None if it is lost.
struct Path {
    link: Link,
    burst_since: Option<Instant>,
    free_at: Instant,
    rng: u64,
}

impl Path {
    fn new(link: Link) -> Path {
        let seed = SEED.fetch_add(0x9E37_79B9, SeqCst) as u64 ^ std::process::id() as u64;
        Path { link, burst_since: None, free_at: Instant::now(), rng: seed | 1 }
    }

    /// 0..1
    fn random(&mut self) -> f64 {
        self.rng = self.rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.rng >> 33) as f64 / (1u64 << 31) as f64
    }

    fn lost(&mut self, now: Instant) -> bool {
        let (p, burst) = (self.link.loss_pct / 100.0, self.link.burst.max(1.0));
        if p <= 0.0 {
            return false;
        }
        if self.burst_since.is_some_and(|t| now - t > Duration::from_millis(40) || self.random() < 1.0 / burst) {
            self.burst_since = None;
        } else if self.burst_since.is_none() && self.random() < p / (burst * (1.0 - p)) {
            self.burst_since = Some(now);
        }
        self.burst_since.is_some()
    }

    fn out_at(&mut self, len: usize) -> Option<Instant> {
        let now = Instant::now();
        if self.lost(now) {
            return None;
        }
        let mut at = now;
        if self.link.mbps > 0.0 {
            self.free_at = self.free_at.max(now);
            if self.free_at - now > Duration::from_millis(150) {
                return None;
            }
            self.free_at += Duration::from_secs_f64(len as f64 * 8.0 / (self.link.mbps * 1e6));
            at = self.free_at;
        }
        let jitter = (self.random() * (self.link.jitter_ms + 1) as f64) as u64;
        at += Duration::from_millis(self.link.delay_ms + jitter);
        if self.link.every_ms > 0 {
            let (t, every) = ((at - origin()).as_micros() as u64, self.link.every_ms * 1000);
            at = origin() + Duration::from_micros(t.div_ceil(every) * every);
        }
        Some(at)
    }
}

type Parcel = (Arc<UdpSocket>, SocketAddr, Vec<u8>, Instant);

/// Delivers in order: networks delay packets but rarely shuffle them (QUIC drops one that arrives
/// more than 128 packets late, so shuffling a burst would be loss of the test's own making).
fn courier() -> tokio::sync::mpsc::UnboundedSender<Parcel> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Parcel>();
    tokio::spawn(async move {
        while let Some((sock, to, data, at)) = rx.recv().await {
            if at > Instant::now() {
                tokio::time::sleep_until(at.into()).await;
            }
            let _ = sock.send_to(&data, to).await;
        }
    });
    tx
}

async fn relay(host: SocketAddr, link: Link) -> Relay {
    origin();
    let front = Arc::new(socket());
    let addr = front.local_addr().unwrap();
    let (down, moves) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU32::new(0)));
    let device: Arc<Mutex<Option<SocketAddr>>> = Default::default();
    let (d, m) = (down.clone(), moves.clone());
    tokio::spawn(async move {
        let mut seen = u32::MAX;
        let mut back: Option<Arc<UdpSocket>> = None;
        let mut up = Path::new(link);
        let to_host = courier();
        let mut buf = vec![0u8; 65536];
        loop {
            let Ok((n, from)) = front.recv_from(&mut buf).await else { continue };
            *device.lock().unwrap() = Some(from);
            if seen != m.load(SeqCst) {
                seen = m.load(SeqCst);
                let s = Arc::new(socket());
                back = Some(s.clone());
                let (front, device, d) = (front.clone(), device.clone(), d.clone());
                tokio::spawn(async move {
                    let mut dn = Path::new(link);
                    let to_device = courier();
                    let mut buf = vec![0u8; 65536];
                    loop {
                        let Ok((n, _)) = s.recv_from(&mut buf).await else { continue };
                        let Some(to) = *device.lock().unwrap() else { continue };
                        if !d.load(SeqCst) {
                            if let Some(at) = dn.out_at(n) {
                                let _ = to_device.send((front.clone(), to, buf[..n].to_vec(), at));
                            }
                        }
                    }
                });
            }
            if !d.load(SeqCst) {
                if let (Some(at), Some(s)) = (up.out_at(n), &back) {
                    let _ = to_host.send((s.clone(), host, buf[..n].to_vec(), at));
                }
            }
        }
    });
    Relay { addr, down, moves }
}

// ---- the host ----------------------------------------------------------------------------------

struct FakeHost {
    addr: SocketAddr,
    /// What is on the "screen": goes up with every change.
    screen: Arc<AtomicU32>,
    moving: Arc<AtomicBool>,
    frame_bytes: Arc<AtomicU64>,
    keyframes: Arc<AtomicU64>,
    ended: Arc<Mutex<Option<String>>>,
    /// The last 40 ticks (100 ms) as the host saw them, for a failed test's output.
    trace: Arc<Mutex<Vec<String>>>,
    /// Send a message this client has no name for, once.
    odd_message: Arc<AtomicBool>,
}

const FPS: u64 = 60;
const BPS: u64 = 40_000_000;

fn host() -> FakeHost {
    let id = transport::Identity::from_pkcs8(&transport::Identity::generate_key().unwrap(), "host").unwrap();
    let srv = transport::server("127.0.0.1:0".parse().unwrap(), &id).unwrap();
    let h = FakeHost {
        addr: srv.endpoint.local_addr().unwrap(),
        screen: Arc::new(AtomicU32::new(1)),
        moving: Arc::new(AtomicBool::new(false)),
        frame_bytes: Arc::new(AtomicU64::new(20_000)),
        keyframes: Default::default(),
        ended: Default::default(),
        trace: Default::default(),
        odd_message: Default::default(),
    };
    let trace = h.trace.clone();
    let (screen, moving, bytes, keys, ended, odd) = (h.screen.clone(), h.moving.clone(), h.frame_bytes.clone(), h.keyframes.clone(), h.ended.clone(), h.odd_message.clone());
    tokio::spawn(async move {
        let conn = srv.endpoint.accept().await.unwrap().await.unwrap();
        let (mut send, mut recv) = conn.accept_bi().await.unwrap();
        ctl::read(&mut recv).await.unwrap(); // Hello
        ctl::read(&mut recv).await.unwrap(); // SessionStart
        let vc = pb::VideoConfig { codec: 1, width: 1920, height: 1080, fps: FPS as u32, stream_id: 1, ..Default::default() };
        ctl::write(&mut send, Msg::VideoConfig(vc)).await.unwrap();
        let mut out = VideoOut::new(VideoSender::new(conn.clone(), 1, 30, 4).unwrap());
        let mut adapt = Adapt::new(Limits::for_session(BPS, 30));
        let (t0, mut last) = (Instant::now(), conn.stats().path);
        let force = Arc::new(AtomicBool::new(true));
        let f = force.clone();
        tokio::spawn(async move {
            while let Ok(m) = ctl::read(&mut recv).await {
                if matches!(m, Msg::KeyframeRequest(_)) {
                    f.store(true, SeqCst);
                }
            }
        });
        let mut frame = tokio::time::interval(Duration::from_micros(1_000_000 / FPS));
        frame.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        let mut shown = 0;
        let reason = loop {
            tokio::select! {
                _ = frame.tick() => {
                    if moving.load(SeqCst) {
                        screen.fetch_add(1, SeqCst);
                    }
                    if odd.swap(false, SeqCst) {
                        // An envelope with only a version: what an unknown message decodes to.
                        send.write_all(&[0, 0, 0, 2, 0x08, 0x01]).await.unwrap();
                    }
                    let now = screen.load(SeqCst);
                    // Like the encoder: a still screen gives no frames, unless a keyframe is wanted.
                    let key = force.swap(false, SeqCst);
                    if now == shown && !key {
                        continue;
                    }
                    shown = now;
                    let mut data = vec![0u8; if key { 150_000 } else { bytes.load(SeqCst) as usize }];
                    data[..4].copy_from_slice(&now.to_be_bytes());
                    keys.fetch_add(key as u64, SeqCst);
                    let f = EncodedFrame { data, keyframe: key, codec: Codec::Hevc, capture_us: 0, encode_done_us: 0 };
                    match out.offer(&f, adapt.bps()) {
                        Ok(r) => if r.ask_keyframe { force.store(true, SeqCst) },
                        Err(e) => break e.to_string(),
                    }
                }
                _ = tick.tick() => {
                    let p = conn.stats().path;
                    let s = PathSample {
                        queued_bytes: out.sender.queued_bytes(),
                        rtt_ms: p.rtt.as_secs_f64() * 1e3,
                        min_rtt_ms: p.min_rtt.as_secs_f64() * 1e3,
                        sent_packets: p.sent_packets - last.sent_packets,
                        lost_packets: p.lost_packets - last.lost_packets,
                    };
                    last = p;
                    if let Some(f) = adapt.on_path(t0.elapsed().as_millis() as u64, s).and_then(|c| c.fec) {
                        out.sender.set_fec_percent(f);
                    }
                    let mut tr = trace.lock().unwrap();
                    if tr.len() >= 40 { tr.remove(0); }
                    tr.push(format!("{:5} ms: screen {} keys {} queue {} KB skipping {} cwnd {} KB rtt {:.1} sent {} lost {} rate {:.0} M", t0.elapsed().as_millis(), screen.load(SeqCst),
                        keys.load(SeqCst), out.sender.queued_bytes() >> 10, out.gate.skipping(), p.cwnd >> 10, p.rtt.as_secs_f64() * 1e3, s.sent_packets, s.lost_packets, adapt.bps() as f64 / 1e6));
                    drop(tr);
                    if out.tick(adapt.bps()) { force.store(true, SeqCst) }
                }
                _ = tokio::time::sleep_until(out.repeat_at().unwrap_or_else(Instant::now).into()), if out.repeat_at().is_some() => out.repeat(),
                e = conn.closed() => break e.to_string(),
            }
        };
        *ended.lock().unwrap() = Some(reason);
    });
    h
}

// ---- the device --------------------------------------------------------------------------------

#[derive(Default)]
struct Seen {
    screen: u32,
    frames: u64,
    stalls: Vec<bool>,
    /// Keyframes asked for, as of the last second.
    asked: u64,
    closed: Option<String>,
    code: Option<String>,
}

struct Device(Arc<Mutex<Seen>>);

impl Handler for Device {
    fn frame(&mut self, f: Frame<'_>) {
        let mut s = self.0.lock().unwrap();
        s.screen = u32::from_be_bytes(f.data[..4].try_into().unwrap());
        s.frames += 1;
    }
    fn event(&mut self, e: Event<'_>) {
        let mut s = self.0.lock().unwrap();
        match e {
            Event::Stalled(on) => s.stalls.push(on),
            Event::Stats(st) => s.asked = st.keyframe_requests as u64,
            Event::Closed { reason, .. } => s.closed = Some(reason),
            Event::Pairing { code } => s.code = Some(code),
            _ => {}
        }
    }
}

/// A PC that is asking someone to approve the device never answers: Cancel must not wait for it.
#[tokio::test(flavor = "multi_thread")]
async fn cancelling_while_waiting_for_approval_is_immediate() {
    let id = transport::Identity::from_pkcs8(&transport::Identity::generate_key().unwrap(), "host").unwrap();
    let srv = transport::server("127.0.0.1:0".parse().unwrap(), &id).unwrap();
    let addr = srv.endpoint.local_addr().unwrap();
    let (asked, hung_up) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let (a, u) = (asked.clone(), hung_up.clone());
    tokio::spawn(async move {
        let (conn, mut send, mut recv) = asks_to_pair(&srv).await;
        let device = transport::peer_fingerprint(&conn).unwrap();
        pairing::as_host(&mut send, &mut recv, &id.fingerprint, &device).await.unwrap();
        a.store(true, SeqCst);
        conn.closed().await;
        u.store(true, SeqCst);
    });
    let (session, seen) = connect_as(addr, Some(new_key("device")));
    wait("the question", Duration::from_secs(4), || asked.load(SeqCst)).await;
    let t = Instant::now();
    tokio::task::spawn_blocking(move || session.stop()).await.unwrap();
    assert!(t.elapsed() < Duration::from_millis(500), "stop took {:?}", t.elapsed());
    wait("the PC noticing", Duration::from_secs(1), || hung_up.load(SeqCst)).await;
    assert_eq!(seen.lock().unwrap().closed.as_deref(), Some("disconnected"));
}

fn new_key(name: &str) -> transport::Identity {
    transport::Identity::from_pkcs8(&transport::Identity::generate_key().unwrap(), name).unwrap()
}

/// A device that isn't paired yet, up to where the host would ask.
async fn asks_to_pair(srv: &transport::Server) -> (Connection, SendStream, RecvStream) {
    let conn = srv.endpoint.accept().await.unwrap().await.unwrap();
    let (send, mut recv) = conn.accept_bi().await.unwrap();
    assert!(matches!(ctl::read(&mut recv).await.unwrap(), Msg::Hello(h) if h.pair_nonce));
    assert!(matches!(ctl::read(&mut recv).await.unwrap(), Msg::SessionStart(_)));
    (conn, send, recv)
}

#[tokio::test(flavor = "multi_thread")]
async fn both_screens_show_the_same_new_code_each_time() {
    let id = new_key("host");
    let srv = transport::server("127.0.0.1:0".parse().unwrap(), &id).unwrap();
    let addr = srv.endpoint.local_addr().unwrap();
    let key = transport::Identity::generate_key().unwrap();
    let mut codes = Vec::new();
    for _ in 0..3 {
        let (session, seen) = connect_as(addr, Some(transport::Identity::from_pkcs8(&key, "device").unwrap()));
        let (conn, mut send, mut recv) = asks_to_pair(&srv).await;
        let code = pairing::as_host(&mut send, &mut recv, &id.fingerprint, &transport::peer_fingerprint(&conn).unwrap()).await.unwrap();
        wait("the code", Duration::from_secs(2), || seen.lock().unwrap().code.is_some()).await;
        assert_eq!(seen.lock().unwrap().code.as_deref(), Some(code.as_str()));
        codes.push(code);
        tokio::task::spawn_blocking(move || session.stop()).await.unwrap();
    }
    codes.dedup();
    assert!(codes.len() > 1, "the same keys must not mean the same code");
}

/// Someone between the two, with keys of their own. Passing the real host's messages on is
/// noticed, as they are bound to the keys, and nothing is shown.
#[tokio::test(flavor = "multi_thread")]
async fn a_machine_in_the_middle_is_noticed() {
    let (real, fake) = (new_key("host"), new_key("host"));
    let host = transport::server("127.0.0.1:0".parse().unwrap(), &real).unwrap();
    let middle = transport::server("127.0.0.1:0".parse().unwrap(), &fake).unwrap();
    let (host_addr, middle_addr) = (host.endpoint.local_addr().unwrap(), middle.endpoint.local_addr().unwrap());
    let (session, seen) = connect_as(middle_addr, Some(new_key("device")));
    let real_host = tokio::spawn(async move {
        let (conn, mut send, mut recv) = asks_to_pair(&host).await;
        let _ = pairing::as_host(&mut send, &mut recv, &real.fingerprint, &transport::peer_fingerprint(&conn).unwrap()).await;
        conn.closed().await;
    });
    let (_device, mut to_device, mut from_device) = asks_to_pair(&middle).await;
    let client = transport::client(Some(&new_key("device")), None).unwrap();
    let conn = client.endpoint.connect(host_addr, "aether").unwrap().await.unwrap();
    let (mut to_host, mut from_host) = conn.open_bi().await.unwrap();
    ctl::write(&mut to_host, Msg::Hello(pb::Hello { pair_nonce: true, ..Default::default() })).await.unwrap();
    ctl::write(&mut to_host, Msg::SessionStart(Default::default())).await.unwrap();
    ctl::write(&mut to_device, ctl::read(&mut from_host).await.unwrap()).await.unwrap();
    ctl::write(&mut to_host, ctl::read(&mut from_device).await.unwrap()).await.unwrap();
    ctl::write(&mut to_device, ctl::read(&mut from_host).await.unwrap()).await.unwrap();
    wait("the device refusing", Duration::from_secs(2), || seen.lock().unwrap().closed.is_some()).await;
    let s = seen.lock().unwrap();
    assert!(s.closed.as_ref().unwrap().contains("Pairing stopped") && s.code.is_none(), "{:?}", s.closed);
    drop(s);
    conn.close(0u32.into(), b"");
    real_host.await.unwrap();
    tokio::task::spawn_blocking(move || session.stop()).await.unwrap();
}

/// Up to 1.0.17 the code came from the keys alone. Going along with that would let someone in the
/// middle ask for it.
#[tokio::test(flavor = "multi_thread")]
async fn the_old_way_of_pairing_is_refused() {
    let id = new_key("host");
    let srv = transport::server("127.0.0.1:0".parse().unwrap(), &id).unwrap();
    let (session, seen) = connect_as(srv.endpoint.local_addr().unwrap(), Some(new_key("device")));
    let (_conn, mut send, _recv) = asks_to_pair(&srv).await;
    let old = pb::PairResponse { pending: true, host_spki_sha256: id.fingerprint.to_vec(), ..Default::default() };
    ctl::write(&mut send, Msg::PairResponse(old)).await.unwrap();
    wait("the refusal", Duration::from_secs(2), || seen.lock().unwrap().closed.is_some()).await;
    let s = seen.lock().unwrap();
    assert!(s.closed.as_ref().unwrap().contains("too old to pair safely") && s.code.is_none(), "{:?}", s.closed);
    drop(s);
    tokio::task::spawn_blocking(move || session.stop()).await.unwrap();
}

fn connect(addr: impl ToString) -> (Session, Arc<Mutex<Seen>>) {
    connect_as(addr, None)
}

fn connect_as(addr: impl ToString, identity: Option<transport::Identity>) -> (Session, Arc<Mutex<Seen>>) {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let cfg = Config { addr: addr.to_string(), display: 0, device_name: "test".into(), os: "test".into(), loss: None, mode: Mode::default(), identity: identity.map(Into::into), pin: None };
    (Session::start(cfg, Device(seen.clone())), seen)
}

async fn wait(what: &str, limit: Duration, mut ok: impl FnMut() -> bool) -> Duration {
    let t = Instant::now();
    while !ok() {
        assert!(t.elapsed() < limit, "{what}: not within {limit:?}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    t.elapsed()
}

struct Rig {
    host: FakeHost,
    relay: Relay,
    session: Session,
    seen: Arc<Mutex<Seen>>,
}

async fn rig(link: Link) -> Rig {
    let host = host();
    let relay = relay(host.addr, link).await;
    let (session, seen) = connect(relay.addr);
    let s = seen.clone();
    wait("the first picture", Duration::from_secs(6), || s.lock().unwrap().screen == 1).await;
    Rig { host, relay, session, seen }
}

impl Rig {
    async fn moves_for(&self, d: Duration) {
        self.host.moving.store(true, SeqCst);
        tokio::time::sleep(d).await;
        self.host.moving.store(false, SeqCst);
    }

    /// The device shows what is on the screen.
    async fn up_to_date(&self, limit: Duration) -> Duration {
        let (keys, t) = (self.host.keyframes.load(SeqCst), Instant::now());
        while self.seen.lock().unwrap().screen != self.host.screen.load(SeqCst) {
            if t.elapsed() > limit {
                println!("stuck: device shows {}, asked for {} keyframes in all, screen {}, {} keyframes sent meanwhile", self.seen.lock().unwrap().screen, self.seen.lock().unwrap().asked, self.host.screen.load(SeqCst), self.host.keyframes.load(SeqCst) - keys);
                println!("{}", self.host.trace.lock().unwrap().join("\n"));
                panic!("the device showing the current screen: not within {limit:?}");
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        t.elapsed()
    }

    fn closed(&self) -> Option<String> {
        self.seen.lock().unwrap().closed.clone()
    }

    async fn stop(self) {
        tokio::task::spawn_blocking(move || self.session.stop()).await.unwrap();
    }
}

const WIFI: Link = Link { loss_pct: 0.0, burst: 1.0, delay_ms: 2, jitter_ms: 1, mbps: 0.0, every_ms: 0 };

#[tokio::test(flavor = "multi_thread")]
async fn typing_over_bad_wifi_always_ends_on_the_right_picture() {
    let r = rig(Link { loss_pct: 10.0, burst: 12.0, ..WIFI }).await;
    r.host.frame_bytes.store(3_000, SeqCst); // a letter appears
    let mut took = vec![];
    for _ in 0..60 {
        r.host.screen.fetch_add(1, SeqCst);
        took.push(r.up_to_date(Duration::from_secs(4)).await.as_millis());
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    took.sort();
    println!("letters shown after (ms): {took:?}");
    assert!(took[took.len() * 9 / 10] < 700, "nine in ten letters repair themselves without a keyframe");
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn motion_over_lossy_wifi_then_still() {
    let r = rig(Link { loss_pct: 5.0, burst: 8.0, jitter_ms: 6, ..WIFI }).await;
    for _ in 0..8 {
        r.moves_for(Duration::from_millis(500)).await;
        println!("still picture right after {:?}", r.up_to_date(Duration::from_secs(4)).await);
    }
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_too_slow_for_the_stream_still_ends_on_the_right_picture() {
    let r = rig(Link { mbps: 12.0, delay_ms: 15, ..WIFI }).await;
    r.host.frame_bytes.store(80_000, SeqCst); // 38 Mbit/s into 12
    for _ in 0..3 {
        r.moves_for(Duration::from_millis(1500)).await;
        let t = r.up_to_date(Duration::from_secs(4)).await;
        println!("caught up in {t:?}");
    }
    assert_eq!(r.closed(), None);
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_short_blackout_is_announced_and_survived() {
    let r = rig(WIFI).await;
    r.relay.down.store(true, SeqCst);
    r.moves_for(Duration::from_millis(1000)).await;
    let s = r.seen.clone();
    wait("the stall notice", Duration::from_secs(4), || s.lock().unwrap().stalls == [true]).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    r.relay.down.store(false, SeqCst);
    let t = r.up_to_date(Duration::from_secs(4)).await;
    println!("back after {t:?}");
    wait("the all-clear", Duration::from_secs(2), || s.lock().unwrap().stalls == [true, false]).await;
    assert_eq!(r.closed(), None);
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_long_blackout_ends_the_session_on_both_sides() {
    let r = rig(WIFI).await;
    r.relay.down.store(true, SeqCst);
    wait("the device giving up", Duration::from_secs(14), || r.closed().is_some()).await;
    let ended = r.host.ended.clone();
    wait("the host giving up", Duration::from_secs(4), || ended.lock().unwrap().is_some()).await;
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_address_mid_session_carries_on() {
    let r = rig(WIFI).await;
    for _ in 0..3 {
        r.relay.moves.fetch_add(1, SeqCst);
        r.moves_for(Duration::from_millis(700)).await;
        r.up_to_date(Duration::from_secs(3)).await;
    }
    assert_eq!(r.closed(), None);
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_from_a_newer_host_is_ignored() {
    let r = rig(WIFI).await;
    r.host.odd_message.store(true, SeqCst);
    r.moves_for(Duration::from_millis(500)).await;
    r.up_to_date(Duration::from_secs(1)).await;
    assert_eq!(r.closed(), None);
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_still_screen_costs_nothing() {
    let r = rig(WIFI).await;
    r.moves_for(Duration::from_millis(500)).await;
    r.up_to_date(Duration::from_secs(1)).await;
    let (keys, frames) = (r.host.keyframes.load(SeqCst), r.seen.lock().unwrap().frames);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(r.host.keyframes.load(SeqCst), keys, "no keyframes asked for");
    assert_eq!(r.seen.lock().unwrap().frames, frames, "repeats are not shown twice");
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_whose_first_address_is_dead_still_connects() {
    // "localhost" resolves to ::1 first on many systems; the stand-in host listens on IPv4 only.
    let h = host();
    let (session, seen) = connect(format!("localhost:{}", h.addr.port()));
    wait("the first picture", Duration::from_secs(5), || seen.lock().unwrap().screen == 1).await;
    tokio::task::spawn_blocking(move || session.stop()).await.unwrap();
}

// ---- files beside a stream ---------------------------------------------------------------------

struct Downloads(std::path::PathBuf);

impl aether_host_core::files::FileHost for Downloads {
    fn inbox(&self) -> anyhow::Result<aether_host_core::files::Inbox> {
        Ok(aether_host_core::files::Inbox { dir: self.0.clone(), run: aether_host_core::files::as_self })
    }
    fn offered(&self, _: u64, _: u32) -> Option<std::path::PathBuf> {
        None
    }
    fn run(&self) -> aether_host_core::files::AsUser {
        aether_host_core::files::as_self
    }
}

/// Send a file over a 60 Mbit/s link with a deep queue. Returns the share of the link used and
/// how long packets waited in the queue (median and 95th percentile, ms).
async fn file_over_a_slow_link(live: bool, every_ms: u64) -> (f64, f64, f64) {
    use aether_host_core::files;
    const MBPS: f64 = 60.0;
    let dir = std::env::temp_dir().join(format!("aether-net-files-{}-{live}-{every_ms}", std::process::id()));
    std::fs::create_dir_all(dir.join("in")).unwrap();
    let file = dir.join("video.mov");
    std::fs::write(&file, vec![7u8; 60 << 20]).unwrap();
    let id = transport::Identity::from_pkcs8(&transport::Identity::generate_key().unwrap(), "host").unwrap();
    let srv = transport::server("127.0.0.1:0".parse().unwrap(), &id).unwrap();
    let net = relay(srv.endpoint.local_addr().unwrap(), Link { delay_ms: 5, mbps: MBPS, every_ms, ..Default::default() }).await;
    let inbox = dir.join("in");
    tokio::spawn(async move {
        let conn = srv.endpoint.accept().await.unwrap().await.unwrap();
        let (send, mut recv) = conn.accept_bi().await.unwrap();
        ctl::read(&mut recv).await.unwrap();
        let Msg::FilesOpen(open) = ctl::read(&mut recv).await.unwrap() else { panic!() };
        files::serve(conn, send, recv, open, Arc::new(Downloads(inbox))).await;
    });
    let client = transport::file_client(None, None).unwrap();
    let conn = client.endpoint.connect(net.addr, "aether").unwrap().await.unwrap();
    let _control = files::open(&conn, "test", live).await.unwrap();
    let (at, stop) = (AtomicU64::new(0), tokio::sync::Notify::new());
    let progress = |n: u64, _| at.store(n, SeqCst);
    let put = files::put(&conn, &[1; 16], &file, "video.mov", &stop, &progress);
    let watch = async {
        tokio::time::sleep(Duration::from_secs(2)).await; // past the start
        let (from, t) = (at.load(SeqCst), Instant::now());
        let mut waits = vec![];
        while t.elapsed() < Duration::from_secs(5) {
            tokio::time::sleep(Duration::from_millis(20)).await;
            waits.push(conn.rtt().as_secs_f64() * 1000.0 - 10.0);
        }
        waits.sort_by(f64::total_cmp);
        let used = (at.load(SeqCst) - from) as f64 * 8e-6 / t.elapsed().as_secs_f64() / MBPS;
        (used, waits[waits.len() / 2], waits[waits.len() * 95 / 100])
    };
    let r = tokio::select! {
        r = put => panic!("over too soon: {r:?}"),
        w = watch => w,
    };
    let _ = std::fs::remove_dir_all(dir);
    r
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_beside_a_stream_does_not_fill_the_queue() {
    let (free, beside) = tokio::join!(file_over_a_slow_link(false, 0), file_over_a_slow_link(true, 0));
    println!("alone: {:.0}% of the link, waits {:.0} / {:.0} ms", free.0 * 100.0, free.1, free.2);
    println!("beside a stream: {:.0}% of the link, waits {:.0} / {:.0} ms", beside.0 * 100.0, beside.1, beside.2);
    assert!(free.0 > 0.8, "alone it should use the link");
    assert!(beside.0 > 0.5, "it should still get somewhere");
    assert!(beside.1 < 12.0 && beside.2 < 25.0, "the picture would wait");
}

/// Wi-Fi that delivers in bursts makes packets wait by itself: the file must not take that for a
/// queue and stop.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_beside_a_stream_gets_through_bursty_wifi() {
    let (used, median, late) = file_over_a_slow_link(true, 12).await;
    println!("in bursts: {:.0}% of the link, waits {median:.0} / {late:.0} ms", used * 100.0);
    assert!(used > 0.4, "it should still get somewhere");
    assert!(median < 35.0 && late < 50.0, "the picture would wait");
}
