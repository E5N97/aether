//! Aether client core. One implementation of the receive path for every client: the Windows
//! test receiver links it as a Rust library, the iPad app links it as a static library through
//! the C API in [`ffi`]. It is the same reassembly and FEC code the protocol tests cover, so the
//! iPad never runs an untested reimplementation.
//!
//! A session owns one thread with a single-threaded tokio runtime. Video datagrams are reassembled
//! on that thread and complete access units go straight to the [`Handler`], with no queue between
//! the socket and the decoder.

pub mod ffi;
pub mod files;
mod sim;

pub use aether_protocol::Codec;
pub use sim::LossSim;

use aether_host_core::{control as ctl, transport};
use aether_protocol::control::{pb, Msg};
use aether_protocol::{audio, Reassembler};
use anyhow::{bail, Context, Result};
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

pub const DEFAULT_PORT: u16 = aether_host_core::DEFAULT_PORT;

pub struct Config {
    /// `host`, `host:port`, `ip`, `ip:port` or `[v6]:port`. Port defaults to 9777.
    pub addr: String,
    pub display: u32,
    pub device_name: String,
    pub os: String,
    /// Simulated loss before reassembly (testing only).
    pub loss: Option<LossSim>,
    /// Resolution the client wants; zero = the host display as it is.
    pub mode: Mode,
    /// This device's key, presented to the host. Without one the host cannot pair the device.
    pub identity: Option<Arc<transport::Identity>>,
    /// The host's fingerprint saved at pairing: any other host key is refused
    /// ([`Event::Closed`] with `host_key_changed`). None for a host not paired yet.
    pub pin: Option<[u8; 32]>,
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    /// Host creates a virtual display at width×height@refresh_hz.
    pub virtual_display: bool,
    /// Host turns its physical monitors off while streaming.
    pub only_display: bool,
    /// 4:4:4 colour, from hosts that can: the device must be able to decode it.
    pub full_chroma: bool,
    /// How big things are on the virtual display, in percent. 0: as set there.
    pub scale: u32,
}

/// What a probe learned.
pub struct Probe {
    pub rtt: Duration,
    /// Name, OS, every address the host can be reached on. `None` from hosts older than HostInfo.
    pub info: Option<pb::HostInfo>,
    /// The host's key fingerprint (SHA-256 of its public key).
    pub fingerprint: Option<[u8; 32]>,
}

/// One complete access unit (Annex-B), valid only for the duration of the callback.
pub struct Frame<'a> {
    pub data: &'a [u8],
    pub frame_id: u32,
    pub codec: Codec,
    pub keyframe: bool,
    /// Host clock, µs. Only differences between these two are meaningful on the client.
    pub capture_us: u64,
    pub encode_us: u64,
}

/// Cumulative counters. `#[repr(C)]` because the C API hands it out as is.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct Stats {
    pub rtt_us: u32,
    pub width: u32,
    pub height: u32,
    pub stream_fps: u32,
    pub frames: u64,
    pub bytes: u64,
    pub datagrams: u64,
    pub recovered_frames: u64,
    pub dropped_frames: u64,
    pub keyframe_requests: u64,
    pub late: u64,
    pub parity_unused: u64,
    pub duplicate: u64,
    pub sim_dropped: u64,
}

pub enum Event<'a> {
    Connected { fingerprint: String, max_datagram: usize },
    /// The host does not know this device yet and is asking someone at the PC to approve it.
    /// `code` (six digits, "123 456") is on the PC's prompt too; show it.
    Pairing { code: String },
    Video(&'a pb::VideoConfig),
    /// Once a second.
    Stats(Stats),
    /// Final event. The session thread exits after it. `host_key_changed`: the host presented a
    /// key other than the pinned one (its fingerprint); nothing was sent to it.
    Closed { reason: String, error: bool, host_key_changed: Option<[u8; 32]> },
    /// Windows started (true) or stopped painting the cursor into the video itself: hide any
    /// cursor the client draws meanwhile, or it shows twice.
    WindowsCursor(bool),
    /// The captured pointer was pushed past the top of the PC's screen: give it back to the device.
    PointerTopEdge,
    /// Nothing at all has arrived from the host for a while (`true`), or it is back (`false`). The
    /// connection may still recover by itself; if not, [`Event::Closed`] follows.
    Stalled(bool),
    /// Answer to a text-focus question: is the focus in a text field, and where is its caret?
    TextFocus(pb::TextFocus),
    /// The computer's lock screen came up or went, or a sign-in did not work (only after asking).
    LockScreen(pb::LockScreen),
    /// A game shakes a controller: its number, heavy motor, light motor (0..1).
    Rumble(u32, f32, f32),
    /// Files were copied on the computer (clipboard sharing on): [`files::Files`] can fetch them.
    FilesOffer(pb::FilesOffer),
}

pub trait Handler: Send + 'static {
    fn frame(&mut self, frame: Frame<'_>);
    fn event(&mut self, event: Event<'_>);
    /// One audio frame (see [`aether_protocol::audio`]): interleaved stereo s16 at 48 kHz,
    /// normally 5 ms (240 sample frames). `seq` increments by one per frame, so a gap means loss.
    /// `capture_us` is the host clock. Valid only for the duration of the call.
    fn audio(&mut self, _seq: u32, _capture_us: u64, _pcm: &[i16]) {}
    /// The PC's clipboard changed (or its current content, once sharing is switched on).
    /// Older transfers that arrive after a newer one are already dropped.
    fn clipboard(&mut self, _clip: pb::Clipboard) {}
    /// The host has put the client's clipboard `seq` on the PC's clipboard (`ok`), or could not.
    fn clipboard_ack(&mut self, _seq: u64, _ok: bool) {}
}

enum Cmd {
    Keyframe,
    /// Show video (`true`) or not (the app is in the background): frames are dropped, not decoded.
    Video(bool),
    Control(Msg),
    Clipboard(pb::Clipboard),
    Stop,
}

/// What the host sent besides video and audio, for the session loop.
enum Incoming {
    Clipboard(pb::Clipboard),
    Ack(u64, bool),
    WindowsCursor(bool),
    TopEdge,
    TextFocus(pb::TextFocus),
    LockScreen(pb::LockScreen),
    Rumble(pb::GamepadRumble),
    Files(pb::FilesOffer),
}

pub struct Session {
    cmd: mpsc::UnboundedSender<Cmd>,
    thread: Option<JoinHandle<Stats>>,
}

impl Session {
    pub fn start(cfg: Config, handler: impl Handler) -> Session {
        let (tx, rx) = mpsc::unbounded_channel();
        let thread = std::thread::Builder::new()
            .name("aether-net".into())
            .spawn(move || {
                raise_priority();
                let mut h = handler;
                let mut stats = Stats::default();
                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build();
                let result = match rt {
                    Ok(rt) => rt.block_on(run(cfg, &mut h, rx, &mut stats)),
                    Err(e) => Err(e.into()),
                };
                let (reason, error, host_key_changed) = match result {
                    Ok(()) => ("disconnected".to_string(), false, None),
                    Err(e) => (format!("{e:#}"), true, e.downcast_ref::<transport::HostKeyChanged>().map(|k| k.seen)),
                };
                h.event(Event::Closed { reason, error, host_key_changed });
                stats
            })
            .expect("spawn aether-net thread");
        Session { cmd: tx, thread: Some(thread) }
    }

    pub fn request_keyframe(&self) {
        let _ = self.cmd.send(Cmd::Keyframe);
    }

    /// `false` while the app is in the background: video is dropped (audio keeps playing).
    /// `true` again asks for a keyframe and shows video from it.
    pub fn set_video_active(&self, active: bool) {
        let _ = self.cmd.send(Cmd::Video(active));
    }

    /// Send a control-stream message (input events, clipboard, …).
    pub fn send(&self, msg: Msg) {
        let _ = self.cmd.send(Cmd::Control(msg));
    }

    /// Share the clipboard with the host (also announces that this client understands it).
    /// Until this is called with `true`, the host sends no clipboard.
    pub fn set_clipboard_enabled(&self, enabled: bool) {
        self.send(Msg::ClipboardMode(pb::ClipboardMode { enabled, files: enabled }));
    }

    /// Send clipboard content on its own stream (never delays input). Content over
    /// [`aether_protocol::clipboard::MAX_CLIPBOARD_BYTES`] is refused here: returns false.
    pub fn send_clipboard(&self, clip: pb::Clipboard) -> bool {
        if !aether_protocol::clipboard::sendable(&clip.items) {
            return false;
        }
        self.cmd.send(Cmd::Clipboard(clip)).is_ok()
    }

    /// Disconnect, wait for the session thread, return the final counters.
    pub fn stop(mut self) -> Stats {
        self.shutdown()
    }

    fn shutdown(&mut self) -> Stats {
        let _ = self.cmd.send(Cmd::Stop);
        self.thread.take().and_then(|t| t.join().ok()).unwrap_or_default()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.thread.is_some() {
            self.shutdown();
        }
    }
}

/// Is a host up? Completes a QUIC handshake, asks for [`pb::HostInfo`] (a `Hello` with
/// `probe` set), then closes with [`aether_protocol::PROBE_CLOSE_CODE`]. Blocking; does not
/// disturb a live session.
///
/// `identity`: this device's key (a paired device gets the host's full details; others only its
/// name). `pin`: the host's saved fingerprint; another key fails with
/// [`transport::HostKeyChanged`] (downcast the error).
pub fn probe(addr: &str, timeout: Duration, identity: Option<&transport::Identity>, pin: Option<[u8; 32]>) -> Result<Probe> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async {
        let addrs = tokio::time::timeout(timeout, resolve(addr)).await.context("resolve timed out")??;
        let client = transport::client(identity, pin)?;
        let conn = connect_first(&client, &addrs, timeout).await?;
        let fingerprint = *client.verifier.seen.lock().unwrap();
        let rtt = conn.rtt();
        let info = tokio::time::timeout(timeout.min(Duration::from_millis(800)), async {
            let (mut send, mut recv) = conn.open_bi().await?;
            ctl::write(&mut send, Msg::Hello(pb::Hello { probe: true, ..Default::default() })).await?;
            match ctl::read(&mut recv).await? {
                Msg::HostInfo(i) => Ok::<_, anyhow::Error>(Some(i)),
                _ => Ok(None),
            }
        })
        .await
        .ok()
        .and_then(|r| r.ok())
        .flatten();
        conn.close(aether_protocol::PROBE_CLOSE_CODE.into(), b"probe");
        let _ = tokio::time::timeout(Duration::from_millis(50), client.endpoint.wait_idle()).await;
        Ok(Probe { rtt, info, fingerprint })
    })
}

/// End whatever session the host is running (the library's "End session": someone at the PC with
/// its monitors still off, say). Paired devices only; returns the host's answer ("session ended",
/// "no session was running"). Blocking.
pub fn end_session(addr: &str, timeout: Duration, identity: Option<&transport::Identity>, pin: Option<[u8; 32]>, device_name: &str) -> Result<String> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async {
        let addrs = tokio::time::timeout(timeout, resolve(addr)).await.context("resolve timed out")??;
        let client = transport::client(identity, pin)?;
        let conn = connect_first(&client, &addrs, timeout).await?;
        let answer = tokio::time::timeout(timeout, async {
            let (mut send, mut recv) = conn.open_bi().await?;
            ctl::write(&mut send, Msg::Hello(pb::Hello { device_name: device_name.to_string(), ..Default::default() })).await?;
            ctl::write(&mut send, Msg::Disconnect(pb::Disconnect::default())).await?;
            match ctl::read(&mut recv).await {
                Ok(Msg::Disconnect(d)) => Ok::<_, anyhow::Error>(d.reason),
                // Hosts before 1.0.8 close the connection instead (they don't know the request).
                _ => bail!("this host can't end sessions remotely (update it to Aether 1.0.8 or later)"),
            }
        })
        .await
        .context("no answer from the host")??;
        conn.close(0u32.into(), b"done");
        let _ = tokio::time::timeout(Duration::from_millis(200), client.endpoint.wait_idle()).await;
        Ok(answer)
    })
}

/// The receive thread is the start of the display path: give it the scheduler's top QoS.
fn raise_priority() {
    #[cfg(target_vendor = "apple")]
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0);
    }
}

/// QUIC + TLS handshake. A host whose key is not the pinned one fails with
/// [`transport::HostKeyChanged`], not a generic TLS error.
async fn connect(client: &transport::Client, addr: SocketAddr, timeout: Duration) -> Result<aether_host_core::quinn::Connection> {
    match tokio::time::timeout(timeout, client.endpoint.connect(addr, "aether")?).await {
        Ok(Ok(c)) => Ok(c),
        Ok(Err(e)) => match client.verifier.mismatch() {
            Some(seen) => Err(transport::HostKeyChanged { seen }.into()),
            None => Err(anyhow::Error::from(e).context(format!("connect to {addr}"))),
        },
        Err(_) => bail!("no answer from {addr}"),
    }
}

/// Connect to whichever of a name's addresses answers first. They are tried in the resolver's
/// order, a short head start apart: a name often has an IPv6 address that leads nowhere from here.
async fn connect_first(client: &transport::Client, addrs: &[SocketAddr], timeout: Duration) -> Result<aether_host_core::quinn::Connection> {
    const HEAD_START: Duration = Duration::from_millis(300);
    let mut tries = addrs.iter().take(6).enumerate().map(|(i, &a)| {
        Box::pin(async move {
            tokio::time::sleep(HEAD_START * i as u32).await;
            connect(client, a, timeout).await
        })
    }).collect::<Vec<_>>();
    let mut first_err = None;
    while !tries.is_empty() {
        let (r, i) = std::future::poll_fn(|cx| {
            for (i, t) in tries.iter_mut().enumerate() {
                if let std::task::Poll::Ready(r) = t.as_mut().poll(cx) {
                    return std::task::Poll::Ready((r, i));
                }
            }
            std::task::Poll::Pending
        })
        .await;
        match r {
            Ok(c) => return Ok(c),
            // Someone else's key: say so now, whatever the other addresses do.
            Err(e) if e.downcast_ref::<transport::HostKeyChanged>().is_some() => return Err(e),
            Err(e) => {
                first_err.get_or_insert(e);
                drop(tries.swap_remove(i));
            }
        }
    }
    Err(first_err.unwrap_or_else(|| anyhow::anyhow!("no address to connect to")))
}

async fn resolve(addr: &str) -> Result<Vec<SocketAddr>> {
    if let Ok(a) = addr.parse::<SocketAddr>() {
        return Ok(vec![a]);
    }
    if let Ok(ip) = addr.trim_matches(|c| c == '[' || c == ']').parse::<std::net::IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, DEFAULT_PORT)]);
    }
    let with_port = if addr.contains(':') { addr.to_string() } else { format!("{addr}:{DEFAULT_PORT}") };
    // The client endpoint is dual-stack, so the resolver's own preference order stands.
    let all: Vec<SocketAddr> = tokio::net::lookup_host(&with_port).await.with_context(|| format!("resolve {addr}"))?.collect();
    if all.is_empty() {
        bail!("no address for {addr}");
    }
    Ok(all)
}

/// A session the host has agreed to.
struct Started {
    conn: aether_host_core::quinn::Connection,
    send: aether_host_core::quinn::SendStream,
    recv: aether_host_core::quinn::RecvStream,
    vc: pb::VideoConfig,
}

/// Connect, be approved if need be, and hear what the host will stream.
async fn begin(cfg: &Config, client: &transport::Client, h: &mut impl Handler) -> Result<Started> {
    let addrs = tokio::time::timeout(Duration::from_secs(8), resolve(&cfg.addr)).await.with_context(|| format!("no answer when looking up {}", cfg.addr))??;
    let conn = connect_first(client, &addrs, Duration::from_secs(8)).await?;
    let host_fp = *client.verifier.seen.lock().unwrap();
    let fingerprint = host_fp.map(|f| transport::fingerprint_hex(&f)).unwrap_or_default();
    h.event(Event::Connected { fingerprint, max_datagram: conn.max_datagram_size().unwrap_or(0) });

    let (mut send, mut recv) = conn.open_bi().await?;
    ctl::write(&mut send, Msg::Hello(pb::Hello {
        device_name: cfg.device_name.clone(),
        os: cfg.os.clone(),
        decode_codecs: vec![pb::Codec::Hevc as i32, pb::Codec::H264 as i32],
        pair_nonce: true,
        ..Default::default()
    }))
    .await?;
    ctl::write(&mut send, Msg::SessionStart(pb::SessionStart {
        selected_display: cfg.display,
        width: cfg.mode.width,
        height: cfg.mode.height,
        refresh_hz: cfg.mode.refresh_hz,
        virtual_display: cfg.mode.virtual_display,
        only_display: cfg.mode.only_display,
        full_chroma: cfg.mode.full_chroma,
        scale: cfg.mode.scale,
        ..Default::default()
    })).await?;
    // A paired device gets VideoConfig at once. An unknown one first hears that the PC is asking
    // for approval (PairResponse pending), then accepted, then VideoConfig; or Disconnect.
    let mut deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let mut pairing = false;
    let vc = loop {
        let msg = match tokio::time::timeout_at(deadline, ctl::read(&mut recv)).await {
            Ok(m) => m?,
            Err(_) if pairing => bail!("nobody approved this device on the PC in time"),
            Err(_) => bail!("host did not start the stream"),
        };
        match msg {
            Msg::VideoConfig(vc) => break vc,
            Msg::PairResponse(p) if p.pending && !pairing => {
                pairing = true;
                let (Some(host), Some(me)) = (&host_fp, &cfg.identity) else { bail!("this device has no key to pair with") };
                let code = aether_host_core::pairing::as_device(&mut send, &mut recv, &p, host, &me.fingerprint).await?;
                // The PC's prompt times out after 2 minutes.
                deadline = tokio::time::Instant::now() + Duration::from_secs(150);
                h.event(Event::Pairing { code });
            }
            Msg::PairResponse(_) => {}
            Msg::Disconnect(d) => bail!("host refused: {}", d.reason),
            _ => bail!("unexpected first message from host"),
        }
    };
    Ok(Started { conn, send, recv, vc })
}

async fn run(mut cfg: Config, h: &mut impl Handler, mut cmds: mpsc::UnboundedReceiver<Cmd>, stats: &mut Stats) -> Result<()> {
    let _live = aether_host_core::pace::Live::new(); // file transfers give way
    let client = transport::client(cfg.identity.as_deref(), cfg.pin)?;
    // What the app asked for before the stream started (clipboard sharing on, say), in order.
    let mut early = std::collections::VecDeque::new();
    let started = {
        let begin = begin(&cfg, &client, h);
        tokio::pin!(begin);
        loop {
            tokio::select! {
                biased;
                c = cmds.recv() => match c {
                    Some(Cmd::Stop) | None => break None,
                    Some(c) => early.push_back(c),
                },
                r = &mut begin => break Some(r?),
            }
        }
    };
    let Some(Started { conn, mut send, mut recv, vc }) = started else {
        // Cancelled while connecting or waiting for approval: hang up at once, so the PC takes
        // its question away.
        client.endpoint.close(0u32.into(), b"cancelled");
        let _ = tokio::time::timeout(Duration::from_millis(100), client.endpoint.wait_idle()).await;
        return Ok(());
    };
    stats.width = vc.width;
    stats.height = vc.height;
    stats.stream_fps = vc.fps;
    h.event(Event::Video(&vc));

    // Host → client control messages. Its end means the host hung up.
    let (in_tx, mut incoming) = mpsc::unbounded_channel::<Incoming>();
    let tx = in_tx.clone();
    let mut control = tokio::spawn(async move {
        loop {
            match ctl::read(&mut recv).await {
                Ok(Msg::Disconnect(d)) => return d.reason,
                Ok(Msg::ClipboardAck(a)) => {
                    let _ = tx.send(Incoming::Ack(a.seq, a.ok));
                }
                Ok(Msg::CursorMode(m)) => {
                    let _ = tx.send(Incoming::WindowsCursor(m.windows_draws));
                }
                Ok(Msg::PointerEdge(_)) => {
                    let _ = tx.send(Incoming::TopEdge);
                }
                Ok(Msg::TextFocus(t)) => {
                    let _ = tx.send(Incoming::TextFocus(t));
                }
                Ok(Msg::LockScreen(l)) => {
                    let _ = tx.send(Incoming::LockScreen(l));
                }
                Ok(Msg::GamepadRumble(r)) => {
                    let _ = tx.send(Incoming::Rumble(r));
                }
                Ok(Msg::FilesOffer(o)) => {
                    let _ = tx.send(Incoming::Files(o));
                }
                Ok(Msg::Clipboard(c)) => {
                    let _ = tx.send(Incoming::Clipboard(c));
                }
                Ok(_) => {}
                Err(e) => return format!("control stream closed: {e}"),
            }
        }
    });
    // The host's clipboard arrives on unidirectional streams, one per copy.
    let uni_conn = conn.clone();
    let uni = tokio::spawn(async move {
        while let Ok(mut s) = uni_conn.accept_uni().await {
            let tx = in_tx.clone();
            tokio::spawn(async move {
                if let Ok(Msg::Clipboard(c)) = ctl::read_uni(&mut s).await {
                    let _ = tx.send(Incoming::Clipboard(c));
                }
            });
        }
    });
    let mut newest_clip = 0u64;

    let mut reasm = Reassembler::new(vc.stream_id as u16, 4);
    let mut pcm: Vec<i16> = Vec::with_capacity(audio::AUDIO_FRAME_SAMPLES * audio::AUDIO_CHANNELS as usize);
    let mut got_key = false;
    // After a lost frame (or a decode error) nothing decodes until the next keyframe: drop frames
    // until it comes (a frozen picture, not a smeared one) and keep asking.
    let mut need_key = false;
    let mut video_on = true;
    let mut last_req = Instant::now() - Duration::from_secs(1);
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.tick().await;
    // Both ends answer each other's keep-alives every second, so silence this long is trouble.
    const STALL: Duration = Duration::from_millis(2200);
    let mut watch = tokio::time::interval(Duration::from_millis(200));
    watch.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut heard = (conn.stats().udp_rx.datagrams, Instant::now());
    let mut stalled = false;
    // A frame that has begun to arrive, and since when.
    let mut pending: Option<(u32, Instant)> = None;

    let result: Result<()> = loop {
        tokio::select! {
            biased;
            // Input first: it must never wait behind a burst of video datagrams.
            c = async { match early.pop_front() { Some(c) => Some(c), None => cmds.recv().await } } => match c {
                Some(Cmd::Keyframe) => {
                    // The decoder failed: references are gone until the next keyframe.
                    let repeat = need_key && last_req.elapsed() < Duration::from_millis(100);
                    need_key = got_key;
                    if !repeat {
                        ctl::write(&mut send, Msg::KeyframeRequest(pb::KeyframeRequest { stream_id: vc.stream_id, last_good_frame_id: 0 })).await?;
                        stats.keyframe_requests += 1;
                        last_req = Instant::now();
                    }
                }
                Some(Cmd::Video(on)) if on != video_on => {
                    video_on = on;
                    if on && got_key {
                        // Back from the background: start again from a fresh keyframe.
                        need_key = true;
                        ctl::write(&mut send, Msg::KeyframeRequest(pb::KeyframeRequest { stream_id: vc.stream_id, last_good_frame_id: 0 })).await?;
                        stats.keyframe_requests += 1;
                        last_req = Instant::now();
                    }
                }
                Some(Cmd::Video(_)) => {}
                Some(Cmd::Control(m)) => ctl::write(&mut send, m).await?,
                Some(Cmd::Clipboard(c)) => {
                    let conn = conn.clone();
                    tokio::spawn(async move { let _ = ctl::write_uni(&conn, Msg::Clipboard(c)).await; });
                }
                Some(Cmd::Stop) | None => break Ok(()),
            },
            d = conn.read_datagram() => {
                let d = match d { Ok(d) => d, Err(e) => break Err(e).context("connection lost") };
                // Audio and video share the datagram channel; the first byte tells them apart.
                if audio::is_audio(&d) {
                    if let Ok((ah, payload)) = audio::AudioHeader::parse(&d) {
                        if ah.channels == audio::AUDIO_CHANNELS {
                            audio::decode_pcm(payload, &mut pcm);
                            h.audio(ah.seq, ah.capture_us, &pcm);
                        }
                    }
                    continue;
                }
                if cfg.loss.as_mut().is_some_and(|l| l.drop_next()) { continue; }
                let Ok(Some(f)) = reasm.push(&d) else {
                    // Nothing decodable yet. If the opening keyframe was lost, ask again.
                    if !got_key && last_req.elapsed() > Duration::from_millis(250) && reasm.stats().delivered > 0 {
                        ctl::write(&mut send, Msg::KeyframeRequest(pb::KeyframeRequest { stream_id: vc.stream_id, last_good_frame_id: 0 })).await?;
                        stats.keyframe_requests += 1;
                        last_req = Instant::now();
                    }
                    continue;
                };
                if f.flags.keyframe {
                    got_key = true;
                    need_key = false;
                } else if f.frames_skipped > 0 && got_key {
                    // A skipped frame breaks the reference chain: everything until the next IDR is garbage.
                    need_key = true;
                    if video_on && last_req.elapsed() > Duration::from_millis(50) {
                        ctl::write(&mut send, Msg::KeyframeRequest(pb::KeyframeRequest { stream_id: vc.stream_id, last_good_frame_id: f.frame_id })).await?;
                        stats.keyframe_requests += 1;
                        last_req = Instant::now();
                    }
                } else if need_key && video_on && last_req.elapsed() > Duration::from_millis(300) {
                    // Still no keyframe. Naming the newest frame lets the host ignore this if one is
                    // already on its way, and send one if it was lost.
                    ctl::write(&mut send, Msg::KeyframeRequest(pb::KeyframeRequest { stream_id: vc.stream_id, last_good_frame_id: f.frame_id })).await?;
                    stats.keyframe_requests += 1;
                    last_req = Instant::now();
                }
                if !got_key || need_key || !video_on { continue; }
                stats.frames += 1;
                stats.bytes += f.data.len() as u64;
                h.frame(Frame {
                    data: &f.data,
                    frame_id: f.frame_id,
                    codec: f.flags.codec,
                    keyframe: f.flags.keyframe,
                    capture_us: f.capture_ts_us,
                    encode_us: f.encode_ts_us,
                });
            }
            Some(i) = incoming.recv() => match i {
                Incoming::Rumble(r) => h.event(Event::Rumble(r.index, r.strong, r.weak)),
                Incoming::Files(o) => h.event(Event::FilesOffer(o)),
                Incoming::Ack(seq, ok) => h.clipboard_ack(seq, ok),
                Incoming::WindowsCursor(on) => h.event(Event::WindowsCursor(on)),
                Incoming::TopEdge => h.event(Event::PointerTopEdge),
                Incoming::TextFocus(t) => h.event(Event::TextFocus(t)),
                Incoming::LockScreen(l) => h.event(Event::LockScreen(l)),
                // Transfers run side by side; one that finishes after a newer copy is stale.
                Incoming::Clipboard(c) if c.seq > newest_clip || newest_clip == 0 => {
                    newest_clip = c.seq;
                    h.clipboard(c);
                }
                Incoming::Clipboard(_) => {}
            },
            reason = &mut control => break Err(anyhow::anyhow!("host ended the session: {}", reason.unwrap_or_default())),
            now = watch.tick() => {
                let now = now.into_std();
                let n = conn.stats().udp_rx.datagrams;
                if n != heard.0 {
                    heard = (n, now);
                }
                let quiet = now.duration_since(heard.1) > STALL;
                if quiet != stalled {
                    stalled = quiet;
                    h.event(Event::Stalled(stalled));
                }
                // A still screen sends nothing more to notice a loss by: frames that never became
                // complete, or a keyframe that never came, are asked for from here.
                let p = reasm.newest_pending();
                pending = p.map(|id| match pending { Some((old, t)) if old == id => (id, t), _ => (id, now) });
                let stuck = pending.is_some_and(|(_, t)| now.duration_since(t) > Duration::from_millis(400));
                if video_on && !stalled && (!got_key || need_key || stuck) && last_req.elapsed() > Duration::from_millis(600) {
                    need_key = got_key;
                    ctl::write(&mut send, Msg::KeyframeRequest(pb::KeyframeRequest { stream_id: vc.stream_id, last_good_frame_id: 0 })).await?;
                    stats.keyframe_requests += 1;
                    last_req = Instant::now();
                }
            }
            _ = tick.tick() => {
                fill(stats, &reasm, &cfg, &conn);
                h.event(Event::Stats(*stats));
            }
        }
    };

    fill(stats, &reasm, &cfg, &conn);
    control.abort();
    uni.abort();
    let _ = ctl::write(&mut send, Msg::Disconnect(pb::Disconnect { reason: "client closed".into(), keep_session: false })).await;
    conn.close(0u32.into(), b"bye");
    // Let the CONNECTION_CLOSE leave the socket before the runtime goes away.
    let _ = tokio::time::timeout(Duration::from_millis(100), client.endpoint.wait_idle()).await;
    result
}

fn fill(stats: &mut Stats, reasm: &Reassembler, cfg: &Config, conn: &aether_host_core::quinn::Connection) {
    let s = reasm.stats();
    stats.rtt_us = conn.rtt().as_micros().min(u32::MAX as u128) as u32;
    stats.datagrams = s.datagrams;
    stats.recovered_frames = s.recovered_frames;
    stats.dropped_frames = s.dropped_incomplete;
    stats.late = s.late;
    stats.parity_unused = s.parity_unused;
    stats.duplicate = s.duplicate;
    stats.sim_dropped = cfg.loss.as_ref().map_or(0, |l| l.dropped);
}
