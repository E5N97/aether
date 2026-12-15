//! `aether-host` — serve this PC's desktop to Aether clients.
//!
//!   aether-host displays                 list capturable displays
//!   aether-host bench  -d 0 -s 10        capture+encode locally, print per-stage latency
//!   aether-host serve  -d 0              wait for a client (port 9777)
//!   aether-host recv   127.0.0.1:9777    test receiver: stats + optional .h264 dump

use aether_host_core::control as ctl;
use aether_host_core::stats::Stage;
use aether_host_core::{sender::VideoSender, transport, EncodedFrame, DEFAULT_PORT};
use aether_host_core::addrs;
use aether_host_windows::{clock, display, input, tray, vdd, Pipeline, PipelineConfig};
use aether_protocol::control::{pb, Msg};
use aether_client::LossSim;
use aether_protocol::Codec;
use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Parser)]
#[command(name = "aether-host", version, about = "Aether remote desktop host")]
struct Cli {
    #[command(subcommand)]
    /// With no command (e.g. double-clicked), serve display 0 with default settings.
    cmd: Option<Cmd>,
}

#[derive(clap::Args, Clone, Copy)]
struct EncodeArgs {
    /// Display index (see `displays`).
    #[arg(short, long, default_value_t = 0)]
    display: usize,
    /// Target bitrate in Mbit/s.
    #[arg(short, long, default_value_t = 60)]
    bitrate: u64,
    /// Do not pin the media thread to CCD0.
    #[arg(long)]
    no_pin: bool,
    /// Video codec.
    #[arg(short, long, value_enum, default_value_t = CodecArg::Hevc)]
    codec: CodecArg,
}

#[derive(clap::ValueEnum, Clone, Copy, PartialEq, Eq)]
enum CodecArg {
    H264,
    Hevc,
}

impl CodecArg {
    fn amf(self) -> aether_host_windows::amf::Codec {
        match self {
            CodecArg::H264 => aether_host_windows::amf::Codec::H264,
            CodecArg::Hevc => aether_host_windows::amf::Codec::Hevc,
        }
    }
    fn wire(self) -> Codec {
        match self {
            CodecArg::H264 => Codec::H264,
            CodecArg::Hevc => Codec::Hevc,
        }
    }
    fn pb(self) -> pb::Codec {
        match self {
            CodecArg::H264 => pb::Codec::H264,
            CodecArg::Hevc => pb::Codec::Hevc,
        }
    }
    fn name(self) -> &'static str {
        match self {
            CodecArg::H264 => "H.264",
            CodecArg::Hevc => "HEVC",
        }
    }
}

#[derive(Subcommand)]
enum Cmd {
    /// List displays.
    Displays,
    /// Capture + encode locally (no network) and report per-stage latency.
    Bench {
        #[command(flatten)]
        enc: EncodeArgs,
        #[arg(short, long, default_value_t = 10)]
        seconds: u64,
    },
    /// Serve the desktop to one client at a time.
    Serve {
        #[command(flatten)]
        enc: EncodeArgs,
        /// Dual-stack by default: IPv6 and IPv4 (Tailscale and LAN) on one port.
        #[arg(long, default_value_t = SocketAddr::new(std::net::Ipv6Addr::UNSPECIFIED.into(), DEFAULT_PORT))]
        bind: SocketAddr,
        /// Forward error correction overhead, percent.
        /// FEC overhead, percent. 30% + floor of 4 measured best for bursty Wi-Fi loss
        /// (PROJECT.md §9); adaptive FEC driven by client loss reports replaces this.
        #[arg(long, default_value_t = 30)]
        fec: u8,
        /// Minimum FEC parity shards per frame (protects small frames from loss bursts).
        #[arg(long, default_value_t = 4)]
        fec_min: usize,
    },
    /// Check whether a host is online (what the iPad library does), without starting a session.
    Probe { addr: String },
    /// Test receiver: connect, reassemble, report latency, optionally save the H.264 stream.
    Recv {
        addr: SocketAddr,
        #[arg(short, long, default_value_t = 0)]
        display: u32,
        #[arg(short, long, default_value_t = 10)]
        seconds: u64,
        #[arg(short, long)]
        out: Option<PathBuf>,
        /// Simulated packet loss, percent (applied before reassembly).
        #[arg(long, default_value_t = 0.0)]
        loss: f64,
        /// Mean loss-burst length in packets (1 = independent random loss; Wi-Fi is bursty).
        #[arg(long, default_value_t = 1.0)]
        burst: f64,
        /// Only print the final summary (plus one machine-readable RESULT line).
        #[arg(short, long)]
        quiet: bool,
        /// Ask for a virtual display of this size, e.g. 2752x2064@120 (what the iPad sends).
        #[arg(long)]
        virtual_display: Option<String>,
        /// With --virtual-display: turn the physical monitors off while streaming.
        #[arg(long)]
        only: bool,
        /// Move the host pointer to the centre of the stream (input path check).
        #[arg(long, hide = true)]
        test_input: bool,
        /// Write the received audio to this WAV file (48 kHz stereo s16), and report its level.
        #[arg(long, hide = true)]
        audio_out: Option<PathBuf>,
    },
}

fn pipeline_cfg(e: EncodeArgs) -> PipelineConfig {
    PipelineConfig { display: e.display, codec: e.codec.amf(), bitrate_bps: e.bitrate * 1_000_000, idle_refresh_ms: 0, pin_ccd0: !e.no_pin }
}

fn to_core(f: aether_host_windows::EncodedFrame, codec: Codec) -> EncodedFrame {
    EncodedFrame { data: f.data, keyframe: f.keyframe, codec, capture_us: f.capture_us, encode_done_us: f.encode_done_us }
}

#[tokio::main]
async fn main() -> Result<()> {
    display::set_dpi_aware();
    let double_clicked = std::env::args().len() == 1;
    let cmd = Cli::parse().cmd.unwrap_or(Cmd::Serve {
        enc: EncodeArgs { display: 0, bitrate: 60, no_pin: false, codec: CodecArg::Hevc },
        bind: SocketAddr::new(std::net::Ipv6Addr::UNSPECIFIED.into(), DEFAULT_PORT),
        fec: 30,
        fec_min: 4,
    });
    if double_clicked && !tray::is_elevated() {
        // The iPad-sized virtual display needs administrator rights (as Sunshine's service has).
        // If the user declines the UAC prompt, carry on without it.
        if tray::relaunch_elevated() {
            return Ok(());
        }
    }
    if double_clicked {
        // Double-click: live in the tray, not a console window.
        if let Some(log) = tray::detach_console() {
            println!("Aether host log ({})", log.display());
        }
    }
    let result = run(cmd).await;
    if let (Err(e), true) = (&result, double_clicked) {
        eprintln!("error: {e:#}");
        tray::error_box(&format!("Aether host could not start:\n\n{e:#}"));
    }
    result
}

async fn run(cmd: Cmd) -> Result<()> {
    match cmd {
        Cmd::Displays => {
            for d in display::list()? {
                println!(
                    "[{}] {}×{} @ {} Hz  {}  on {}  at ({}, {})",
                    d.index, d.width, d.height, d.refresh_hz, d.device_name, d.adapter_name, d.x, d.y
                );
            }
            Ok(())
        }
        Cmd::Bench { enc, seconds } => bench(enc, seconds).await,
        Cmd::Probe { addr } => {
            match tokio::task::spawn_blocking(move || aether_client::probe(&addr, Duration::from_secs(2))).await? {
                Ok(p) => {
                    println!("online, rtt {:.2} ms", p.rtt.as_secs_f64() * 1000.0);
                    if let Some(i) = p.info {
                        println!("{} ({}), virtual display {}", i.name, i.os, if i.virtual_display { "available" } else { "unavailable" });
                        for a in i.addresses {
                            println!("  {:<9} {:<40} {}", a.kind, a.ip, a.interface);
                        }
                    }
                }
                Err(e) => println!("offline ({e:#})"),
            }
            Ok(())
        }
        Cmd::Serve { enc, bind, fec, fec_min } => serve(enc, bind, fec, fec_min).await,
        Cmd::Recv { addr, display, seconds, out, loss, burst, quiet, virtual_display, only, test_input, audio_out } => {
            let mut mode = aether_client::Mode::default();
            if let Some(v) = virtual_display {
                let (wh, hz) = v.split_once('@').unwrap_or((&v, "60"));
                let (w, h) = wh.split_once('x').ok_or_else(|| anyhow::anyhow!("use WxH@Hz"))?;
                mode = aether_client::Mode { width: w.parse()?, height: h.parse()?, refresh_hz: hz.parse()?, virtual_display: true, only_display: only };
            }
            recv(addr, display, seconds, out, LossSim::new(loss, burst), quiet, mode, test_input, audio_out)
        }
    }
}

async fn bench(enc: EncodeArgs, seconds: u64) -> Result<()> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let p = tokio::task::spawn_blocking(move || {
        Pipeline::start(pipeline_cfg(enc), Box::new(move |f| {
            let _ = tx.send(f);
        }))
    })
    .await?
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    println!("AMF {} {}×{} @ {} fps, {} Mbit/s — move something on that display…", enc.codec.name(), p.info.width, p.info.height, p.info.fps, enc.bitrate);

    let (mut cap, mut encd, mut total) = (Stage::default(), Stage::default(), Stage::default());
    let (mut frames, mut bytes, mut keys) = (0u64, 0u64, 0u64);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
    loop {
        tokio::select! {
            f = rx.recv() => {
                let Some(f) = f else { break };
                cap.record_us(f.convert_done_us as i64 - f.capture_us as i64);
                encd.record_us(f.encode_done_us as i64 - f.convert_done_us as i64);
                total.record_us(f.encode_done_us as i64 - f.capture_us as i64);
                frames += 1;
                bytes += f.data.len() as u64;
                keys += f.keyframe as u64;
            }
            _ = tokio::time::sleep_until(deadline) => break,
        }
    }
    drop(p);
    println!("\n{frames} frames ({:.1} fps), {keys} keyframes, {:.1} Mbit/s", frames as f64 / seconds as f64, bytes as f64 * 8.0 / seconds as f64 / 1e6);
    println!("present→converted  {}", cap.summary());
    println!("converted→encoded  {}", encd.summary());
    println!("present→encoded    {}", total.summary());
    Ok(())
}

/// Shared by every connection the host accepts.
struct Host {
    enc: EncodeArgs,
    fec: u8,
    fec_min: usize,
    tray: tray::Tray,
    /// Cancel signal of the session currently streaming; a new client takes over from it.
    current: std::sync::Mutex<Option<Arc<tokio::sync::Notify>>>,
    /// One encoder pipeline at a time.
    pipeline: tokio::sync::Mutex<()>,
}

async fn serve(enc: EncodeArgs, bind: SocketAddr, fec: u8, fec_min: usize) -> Result<()> {
    vdd::recover(); // monitors left off by a session that crashed
    let server = transport::server(bind)?;
    let all = addrs::list();
    let mut shown: Vec<String> = all.iter().map(|a| a.ip.to_string()).collect();
    if shown.is_empty() {
        shown.extend(tailscale_ip().map(|ip| ip.to_string()));
    }
    let address = shown.first().cloned();
    println!("Aether host is running on port {}. Leave this window open.", bind.port());
    match &address {
        Some(ip) => println!("On the iPad, add this host with the address  {ip}"),
        None => println!("No Tailscale or LAN address found; the iPad will not be able to reach this PC."),
    }
    for a in &all {
        println!("  {:<9} {:<40} {}", a.kind.as_str(), a.ip, a.interface);
    }
    match vdd::check() {
        Ok(()) => println!("Virtual display (iPad resolution): available"),
        Err(e) => println!("Virtual display (iPad resolution): not available: {e:#}"),
    }
    println!("Waiting for the iPad to connect...  (host key {})", &transport::fingerprint_hex(&server.cert_fingerprint)[..16]);
    let host = Arc::new(Host {
        enc,
        fec,
        fec_min,
        tray: tray::Tray::spawn(shown),
        current: Default::default(),
        pipeline: Default::default(),
    });
    // Every connection gets its own task, so online checks are answered even mid-stream.
    while let Some(incoming) = server.endpoint.accept().await {
        let host = host.clone();
        tokio::spawn(async move {
            let Ok(conn) = incoming.await else { return };
            handle(conn, host).await;
        });
    }
    Ok(())
}

async fn handle(conn: aether_host_core::quinn::Connection, host: Arc<Host>) {
    use aether_host_core::quinn::{ConnectionError, VarInt};
    let streams = tokio::time::timeout(Duration::from_secs(5), conn.accept_bi()).await;
    let (send, mut recv) = match streams {
        Ok(Ok(s)) => s,
        Ok(Err(ConnectionError::ApplicationClosed(c))) if c.error_code == VarInt::from_u32(aether_protocol::PROBE_CLOSE_CODE) => return,
        _ => return conn.close(0u32.into(), b"no session"),
    };
    let mut send = send;
    let hello = match tokio::time::timeout(Duration::from_secs(5), ctl::read(&mut recv)).await {
        Ok(Ok(Msg::Hello(h))) => h,
        _ => return conn.close(0u32.into(), b"bad hello"),
    };
    if hello.probe {
        // Online check from the iPad library: say who and where we are, no session.
        let _ = ctl::write(&mut send, Msg::HostInfo(host_info())).await;
        let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
        return;
    }
    let start = match tokio::time::timeout(Duration::from_secs(5), ctl::read(&mut recv)).await {
        Ok(Ok(Msg::SessionStart(s))) => s,
        _ => return conn.close(0u32.into(), b"bad hello"),
    };
    println!(
        "{} ({}) connected from {}, display {}, wants {}x{}@{} virtual={} only={}",
        hello.device_name, hello.os, conn.remote_address(), start.selected_display, start.width, start.height, start.refresh_hz,
        start.virtual_display, start.only_display
    );

    // Take over from any session still running (e.g. the same iPad reconnecting after a blip).
    let cancel = Arc::new(tokio::sync::Notify::new());
    if let Some(old) = host.current.lock().unwrap().replace(cancel.clone()) {
        old.notify_one();
    }
    let _pipeline = host.pipeline.lock().await;
    if host.current.lock().unwrap().as_ref().is_some_and(|c| !Arc::ptr_eq(c, &cancel)) {
        return conn.close(0u32.into(), b"superseded"); // an even newer client arrived meanwhile
    }

    let name = if hello.device_name.is_empty() { "iPad".to_string() } else { hello.device_name.clone() };
    if let Err(e) = session(&conn, send, recv, start, &host, &name, cancel.clone()).await {
        println!("session ended: {e:#}");
    } else {
        println!("{name} disconnected");
    }
    conn.close(0u32.into(), b"bye");
    let mut cur = host.current.lock().unwrap();
    if cur.as_ref().is_some_and(|c| Arc::ptr_eq(c, &cancel)) {
        *cur = None;
        host.tray.set_status(tray::Status::Waiting);
    }
}

async fn session(
    conn: &aether_host_core::quinn::Connection,
    mut send: aether_host_core::quinn::SendStream,
    mut recv: aether_host_core::quinn::RecvStream,
    start: pb::SessionStart,
    host: &Host,
    name: &str,
    cancel: Arc<tokio::sync::Notify>,
) -> Result<()> {
    let (enc, fec, fec_min) = (host.enc, host.fec, host.fec_min);
    let mut cfg = pipeline_cfg(enc);
    cfg.display = start.selected_display as usize;

    // A display of the iPad's own size and refresh rate, so Windows lays out for it 1:1.
    let mut virtual_display = None;
    let device = name.to_string();
    if start.virtual_display && start.width > 0 && start.height > 0 {
        let (w, h, hz, only) = (start.width, start.height, start.refresh_hz.clamp(30, 240), start.only_display);
        match tokio::task::spawn_blocking(move || vdd::VirtualDisplay::create(w, h, hz, only, &device).and_then(|vd| vd.info().map(|i| (vd, i)))).await? {
            Ok((vd, info)) => {
                println!("  virtual display {} {}x{} @ {} Hz{}", info.device_name, info.width, info.height, info.refresh_hz, if only { ", other monitors off" } else { "" });
                cfg.display = info.index;
                virtual_display = Some(vd);
            }
            Err(e) => println!("  virtual display unavailable, streaming display {}: {e:#}", cfg.display),
        }
    }
    let rect = display::list()?
        .into_iter()
        .find(|d| d.index == cfg.display)
        .map(|d| input::Rect { x: d.x, y: d.y, width: d.width as i32, height: d.height as i32 });
    let (tx, mut rx) = tokio::sync::mpsc::channel::<EncodedFrame>(8);
    let overflowed = Arc::new(AtomicBool::new(false));
    let of = overflowed.clone();
    let wire_codec = enc.codec.wire();
    let pipeline = tokio::task::spawn_blocking(move || {
        Pipeline::start(cfg, Box::new(move |f| {
            if tx.try_send(to_core(f, wire_codec)).is_err() {
                of.store(true, Ordering::Relaxed); // a dropped AU breaks references → resync
            }
        }))
    })
    .await?
    .map_err(|e| anyhow::anyhow!("{e}"))?;

    let vc = pb::VideoConfig {
        codec: enc.codec.pb() as i32,
        width: pipeline.info.width,
        height: pipeline.info.height,
        fps: pipeline.info.fps,
        bitrate_kbps: (enc.bitrate * 1000) as u32,
        hdr: false,
        fec_percent: fec as u32,
        stream_id: 1,
    };
    println!("  streaming {} {}x{} @ {} fps, {} Mbit/s, FEC {}%", enc.codec.name(), vc.width, vc.height, vc.fps, enc.bitrate, fec);
    host.tray.set_status(tray::Status::Streaming {
        client: name.to_string(),
        detail: format!("{} {}x{} @ {} fps", enc.codec.name(), vc.width, vc.height, vc.fps),
    });
    ctl::write(&mut send, Msg::VideoConfig(vc)).await?;
    let audio = start_audio(&mut send, conn).await; // PC sound → audio datagrams; None if unavailable

    let force = pipeline.force_idr.clone();
    let draw_cursor = pipeline.draw_cursor.clone();
    let control = tokio::spawn(async move {
        let mut inj = rect.map(input::Injector::new);
        loop {
            match ctl::read(&mut recv).await {
                Ok(Msg::KeyframeRequest(_)) => force.store(true, Ordering::Release),
                Ok(Msg::CursorMode(m)) => draw_cursor.store(m.host_draws, Ordering::Relaxed),
                Ok(Msg::Input(ev)) => {
                    if let (Some(inj), Some(e)) = (inj.as_mut(), ev.event) {
                        inject(inj, e);
                    }
                }
                Ok(Msg::Disconnect(_)) | Err(_) => break,
                Ok(_) => {}
            }
        }
        drop(inj.take()); // releases held keys/buttons
    });

    let mut sender = VideoSender::new(conn.clone(), 1, fec, fec_min)?;
    let mut send_time = Stage::default();
    let mut last_report = Instant::now();
    loop {
        tokio::select! {
            f = rx.recv() => {
                let Some(f) = f else { break };
                if overflowed.swap(false, Ordering::Relaxed) {
                    pipeline.request_keyframe();
                }
                let t0 = clock::now_us();
                if let Err(e) = sender.send(&f) {
                    eprintln!("send: {e}");
                    break;
                }
                send_time.record_us((clock::now_us() - t0) as i64);
                if last_report.elapsed() >= Duration::from_secs(5) {
                    println!("  packetize+send {}", send_time.summary());
                    send_time.clear();
                    last_report = Instant::now();
                }
            }
            _ = conn.closed() => break,
            _ = cancel.notified() => { println!("  {name} replaced by a new connection"); break }
        }
    }
    control.abort();
    drop(audio);
    drop(pipeline);
    if let Some(vd) = virtual_display {
        // Restoring the user's monitors blocks for a moment.
        let _ = tokio::task::spawn_blocking(move || drop(vd)).await;
    }
    println!("client disconnected");
    Ok(())
}

/// Announce the audio stream and start WASAPI loopback capture; every 5 ms frame goes out as an
/// audio datagram straight from the capture thread. Audio is optional: on failure, log and stream
/// video only.
async fn start_audio(
    send: &mut aether_host_core::quinn::SendStream,
    conn: &aether_host_core::quinn::Connection,
) -> Option<aether_host_windows::audio::AudioCapture> {
    use aether_host_windows::audio::AudioCapture;
    let ac = pb::AudioConfig { sample_rate: 48_000, channels: 2, frame_ms: 5 };
    if let Err(e) = ctl::write(send, Msg::AudioConfig(ac)).await {
        println!("  audio off: {e:#}");
        return None;
    }
    let mut sender = aether_host_core::sender::AudioSender::new(conn.clone());
    let sink: aether_host_windows::audio::FrameSink = Box::new(move |ts, pcm| {
        let _ = sender.send(ts, pcm); // only fails once the connection is gone
    });
    match tokio::task::spawn_blocking(move || AudioCapture::start(sink)).await {
        Ok(Ok(cap)) => {
            println!("  audio {}, 5 ms PCM datagrams", cap.description);
            Some(cap)
        }
        Ok(Err(e)) => {
            println!("  audio unavailable, streaming without sound: {e:#}");
            None
        }
        Err(e) => {
            println!("  audio unavailable: {e}");
            None
        }
    }
}

fn inject(inj: &mut input::Injector, e: pb::input_event::Event) {
    use pb::input_event::Event as E;
    match e {
        E::Key(k) => inj.key(k.hid_usage, k.down),
        E::PointerMove(m) if m.relative => inj.move_rel(m.x, m.y),
        E::PointerMove(m) => inj.move_abs(m.x, m.y),
        E::PointerButton(b) => inj.button(b.button, b.down),
        // Points → wheel units (120 per notch ≈ 40 pt of scrolling).
        E::Scroll(s) => inj.scroll((s.dx * 3.0).round() as i32, (s.dy * 3.0).round() as i32),
        _ => {}
    }
}

fn host_info() -> pb::HostInfo {
    pb::HostInfo {
        name: std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows PC".into()),
        os: "Windows".into(),
        addresses: addrs::list()
            .into_iter()
            .map(|a| pb::HostAddress { ip: a.ip.to_string(), kind: a.kind.as_str().into(), interface: a.interface })
            .collect(),
        displays: display::list()
            .unwrap_or_default()
            .into_iter()
            .map(|d| pb::Display { id: d.index as u32, name: d.device_name, width: d.width, height: d.height, refresh_hz: d.refresh_hz, primary: d.x == 0 && d.y == 0, is_virtual: false })
            .collect(),
        virtual_display: vdd::available(),
    }
}

/// Test receiver state, filled on the client core's network thread.
#[derive(Default)]
struct RecvState {
    file: Option<std::io::BufWriter<std::fs::File>>,
    enc: Stage,
    net: Stage,
    total: Stage,
    all_enc: Stage,
    all_net: Stage,
    all_total: Stage,
    all_gap: Stage,
    last_arrival: Option<u64>,
    stalls: u64,
    stall_us: u64,
    last_stats: aether_client::Stats,
    closed: Option<String>,
    quiet: bool,
    write_error: Option<String>,
    audio: RecvAudio,
}

/// Audio seen by the test receiver.
#[derive(Default)]
struct RecvAudio {
    pcm: Vec<i16>,
    frames: u64,
    lost: u64,
    last_seq: Option<u32>,
    latency: Stage,
    /// Record samples (only with --audio-out).
    keep: bool,
}

impl RecvAudio {
    fn push(&mut self, seq: u32, capture_us: u64, pcm: &[i16]) {
        if let Some(last) = self.last_seq {
            let gap = seq.wrapping_sub(last).wrapping_sub(1);
            if gap < 1000 { self.lost += gap as u64; }
        }
        self.last_seq = Some(seq);
        self.frames += 1;
        self.latency.record_us(clock::now_us() as i64 - capture_us as i64);
        if self.keep { self.pcm.extend_from_slice(pcm); }
    }

    /// Write a 48 kHz stereo s16 WAV and print what was received.
    fn report(&self, path: &std::path::Path) -> Result<()> {
        let data_len = (self.pcm.len() * 2) as u32;
        let mut w = std::io::BufWriter::new(std::fs::File::create(path)?);
        w.write_all(b"RIFF")?;
        w.write_all(&(36 + data_len).to_le_bytes())?;
        w.write_all(b"WAVEfmt ")?;
        w.write_all(&16u32.to_le_bytes())?;
        w.write_all(&1u16.to_le_bytes())?; // PCM
        w.write_all(&2u16.to_le_bytes())?;
        w.write_all(&48_000u32.to_le_bytes())?;
        w.write_all(&(48_000u32 * 4).to_le_bytes())?;
        w.write_all(&4u16.to_le_bytes())?;
        w.write_all(&16u16.to_le_bytes())?;
        w.write_all(b"data")?;
        w.write_all(&data_len.to_le_bytes())?;
        for s in &self.pcm {
            w.write_all(&s.to_le_bytes())?;
        }
        w.flush()?;
        let peak = self.pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        let nonzero = self.pcm.iter().filter(|&&s| s != 0).count();
        let rms = (self.pcm.iter().map(|&s| (s as f64) * (s as f64)).sum::<f64>() / self.pcm.len().max(1) as f64).sqrt();
        let db = |v: f64| if v > 0.0 { format!("{:.1} dBFS", 20.0 * (v / 32768.0).log10()) } else { "silent".into() };
        println!(
            "audio: {} frames ({} sample frames, {:.2} s), lost {}, peak {} ({}), rms {}, non-zero samples {}, capture→received {}",
            self.frames, self.pcm.len() / 2, self.pcm.len() as f64 / 2.0 / 48_000.0, self.lost, peak, db(peak as f64), db(rms), nonzero,
            self.latency.summary()
        );
        println!("saved {}", path.display());
        Ok(())
    }
}

struct RecvHandler(Arc<Mutex<RecvState>>);

impl aether_client::Handler for RecvHandler {
    fn frame(&mut self, f: aether_client::Frame<'_>) {
        // Host and receiver share QPC on loopback/same machine, so host timestamps are comparable.
        let now = clock::now_us();
        let mut s = self.0.lock().unwrap();
        let e = f.encode_us as i64 - f.capture_us as i64;
        let n = now as i64 - f.encode_us as i64;
        let t = now as i64 - f.capture_us as i64;
        for (st, v) in [(0, e), (1, n), (2, t)] {
            match st {
                0 => { s.enc.record_us(v); s.all_enc.record_us(v) }
                1 => { s.net.record_us(v); s.all_net.record_us(v) }
                _ => { s.total.record_us(v); s.all_total.record_us(v) }
            }
        }
        if let Some(prev) = s.last_arrival {
            s.all_gap.record_us((now - prev) as i64);
            if now - prev > s.stall_us { s.stalls += 1; }
        }
        s.last_arrival = Some(now);
        if let Some(w) = s.file.as_mut() {
            if let Err(e) = w.write_all(f.data) { s.write_error = Some(e.to_string()); }
        }
    }

    fn audio(&mut self, seq: u32, capture_us: u64, pcm: &[i16]) {
        self.0.lock().unwrap().audio.push(seq, capture_us, pcm);
    }

    fn event(&mut self, e: aether_client::Event<'_>) {
        let mut s = self.0.lock().unwrap();
        match e {
            aether_client::Event::Connected { fingerprint, max_datagram } => {
                println!("connected (host cert {fingerprint}), path MTU → {max_datagram} B datagrams");
            }
            aether_client::Event::Video(vc) => {
                // A gap longer than 2 frame intervals is a visible hitch.
                s.stall_us = 2_000_000 / vc.fps.max(1) as u64;
                println!("stream: {}×{} @ {} fps, {} kbit/s, FEC {}%", vc.width, vc.height, vc.fps, vc.bitrate_kbps, vc.fec_percent);
            }
            aether_client::Event::Stats(st) => {
                let prev = s.last_stats;
                s.last_stats = st;
                if !s.quiet {
                    println!("{:4} fps  {:5.1} Mbit/s | capture→encoded p50 {:5.2} | →received p50 {:5.2} | total p50 {:5.2} p95 {:5.2} ms | rtt {:.2} ms | FEC saves {} lost {}",
                        st.frames - prev.frames, (st.bytes - prev.bytes) as f64 * 8.0 / 1e6, s.enc.summary().p50, s.net.summary().p50,
                        s.total.summary().p50, s.total.summary().p95, st.rtt_us as f64 / 1000.0, st.recovered_frames, st.dropped_frames);
                }
                s.enc.clear(); s.net.clear(); s.total.clear();
            }
            aether_client::Event::Closed { reason, error } => {
                if error { s.closed = Some(reason); }
            }
        }
    }
}

fn recv(addr: SocketAddr, display: u32, seconds: u64, out: Option<PathBuf>, loss: Option<LossSim>, quiet: bool, mode: aether_client::Mode, test_input: bool, audio_out: Option<PathBuf>) -> Result<()> {
    let file = out.as_ref().map(std::fs::File::create).transpose()?.map(std::io::BufWriter::new);
    let state = Arc::new(Mutex::new(RecvState { file, quiet, stall_us: u64::MAX, audio: RecvAudio { keep: audio_out.is_some(), ..Default::default() }, ..Default::default() }));
    let cfg = aether_client::Config {
        addr: addr.to_string(),
        display,
        device_name: "aether-recv".into(),
        os: "Windows test receiver".into(),
        loss,
        mode,
    };
    let session = aether_client::Session::start(cfg, RecvHandler(state.clone()));
    if test_input {
        std::thread::sleep(Duration::from_secs(2));
        use aether_protocol::control::pb::input_event::Event as E;
        session.send(Msg::Input(pb::InputEvent { client_ts_us: 0, event: Some(E::PointerMove(pb::PointerMove { relative: false, x: 0.5, y: 0.5 })) }));
    }
    // Stop early if the session dies (host gone, connect failure).
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < deadline && state.lock().unwrap().closed.is_none() {
        std::thread::sleep(Duration::from_millis(50));
    }
    let st = session.stop();
    let mut s = state.lock().unwrap();
    if let Some(e) = s.closed.take() {
        bail!("{e}");
    }
    if let Some(w) = s.file.as_mut() { w.flush()?; }
    if let Some(e) = &s.write_error { bail!("writing stream: {e}"); }

    println!("\n== {} frames in {seconds}s ==", st.frames);
    println!("capture→encoded   {}", s.all_enc.summary());
    println!("encoded→received  {}", s.all_net.summary());
    println!("capture→received  {}", s.all_total.summary());
    println!("frame interval    {}", s.all_gap.summary());
    println!(
        "datagrams {}  late {}  unused parity {}  dup {}  FEC-recovered frames {}  dropped frames {}  keyframe requests {}  rtt {:.2} ms",
        st.datagrams, st.late, st.parity_unused, st.duplicate, st.recovered_frames, st.dropped_frames, st.keyframe_requests, st.rtt_us as f64 / 1000.0
    );
    if st.sim_dropped > 0 {
        println!("simulated loss: dropped {} of {} datagrams ({:.2}%)", st.sim_dropped, st.datagrams + st.sim_dropped,
            st.sim_dropped as f64 * 100.0 / (st.datagrams + st.sim_dropped) as f64);
    }
    println!("stalls (gap > 2 frames) {}", s.stalls);
    let t = s.all_total.summary();
    println!(
        "RESULT fps={:.1} mbps={:.1} p50={:.2} p95={:.2} p99={:.2} recovered={} dropped={} kf_req={} stalls={} simloss={:.2}",
        st.frames as f64 / seconds as f64, st.bytes as f64 * 8.0 / seconds as f64 / 1e6, t.p50, t.p95, t.p99,
        st.recovered_frames, st.dropped_frames, st.keyframe_requests, s.stalls,
        st.sim_dropped as f64 * 100.0 / (st.datagrams + st.sim_dropped).max(1) as f64
    );
    if let Some(p) = out {
        println!("saved {}", p.display());
    }
    if let Some(p) = audio_out {
        s.audio.report(&p)?;
    }
    Ok(())
}
/// This PC's Tailscale IPv4, if Tailscale is up. Routing a UDP socket toward Tailscale's
/// MagicDNS address picks the tailnet interface; connect() on UDP sends nothing.
fn tailscale_ip() -> Option<std::net::Ipv4Addr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("100.100.100.100:53").ok()?;
    match s.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(ip) if ip.octets()[0] == 100 && (ip.octets()[1] & 0xC0) == 64 => Some(ip),
        _ => None,
    }
}