//! `aether-host` — serve this PC's desktop to Aether clients.
//!
//!   aether-host displays                 list capturable displays
//!   aether-host bench  -d 0 -s 10        capture+encode locally, print per-stage latency
//!   aether-host serve  -d 0              wait for a client (port 9777)
//!   aether-host recv   127.0.0.1:9777    test receiver: stats + optional .h264 dump

use aether_host_core::control as ctl;
use aether_host_core::stats::Stage;
use aether_host_core::{sender::VideoSender, transport, EncodedFrame, DEFAULT_PORT};
use aether_host_windows::{clock, display, Pipeline, PipelineConfig};
use aether_protocol::control::{pb, Msg};
use aether_protocol::{Codec, Reassembler};
use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Parser)]
#[command(name = "aether-host", version, about = "Aether remote desktop host")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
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
        #[arg(long, default_value_t = SocketAddr::from(([0, 0, 0, 0], DEFAULT_PORT)))]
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
    },
}

/// Gilbert–Elliott two-state loss model: in the Bad state every packet is lost. With mean burst
/// length B and long-run loss L: P(B→G) = 1/B, P(G→B) = L·P(B→G)/(1−L).
struct LossSim {
    rng: u64,
    bad: bool,
    p_gb: f64,
    p_bg: f64,
    pub dropped: u64,
}

impl LossSim {
    fn new(loss_pct: f64, burst: f64) -> Option<Self> {
        if loss_pct <= 0.0 {
            return None;
        }
        let l = (loss_pct / 100.0).min(0.9);
        let p_bg = 1.0 / burst.max(1.0);
        Some(LossSim { rng: 0x9E37_79B9_7F4A_7C15, bad: false, p_gb: l * p_bg / (1.0 - l), p_bg, dropped: 0 })
    }

    fn uniform(&mut self) -> f64 {
        // xorshift64*: deterministic, so runs are reproducible.
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        (self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
    }

    fn drop_next(&mut self) -> bool {
        let u = self.uniform();
        self.bad = if self.bad { u >= self.p_bg } else { u < self.p_gb };
        self.dropped += self.bad as u64;
        self.bad
    }
}

fn pipeline_cfg(e: EncodeArgs) -> PipelineConfig {
    PipelineConfig { display: e.display, codec: e.codec.amf(), bitrate_bps: e.bitrate * 1_000_000, idle_refresh_ms: 0, pin_ccd0: !e.no_pin }
}

fn to_core(f: aether_host_windows::EncodedFrame, codec: Codec) -> EncodedFrame {
    EncodedFrame { data: f.data, keyframe: f.keyframe, codec, capture_us: f.capture_us, encode_done_us: f.encode_done_us }
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().cmd {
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
        Cmd::Serve { enc, bind, fec, fec_min } => serve(enc, bind, fec, fec_min).await,
        Cmd::Recv { addr, display, seconds, out, loss, burst, quiet } => recv(addr, display, seconds, out, LossSim::new(loss, burst), quiet).await,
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

async fn serve(enc: EncodeArgs, bind: SocketAddr, fec: u8, fec_min: usize) -> Result<()> {
    let server = transport::server(bind)?;
    println!("Aether host listening on {bind}");
    println!("certificate fingerprint {}", transport::fingerprint_hex(&server.cert_fingerprint));
    while let Some(incoming) = server.endpoint.accept().await {
        let conn = match incoming.await {
            Ok(c) => c,
            Err(e) => {
                eprintln!("handshake failed: {e}");
                continue;
            }
        };
        println!("client connected from {}", conn.remote_address());
        if let Err(e) = session(conn.clone(), enc, fec, fec_min).await {
            eprintln!("session ended: {e:#}");
        }
        conn.close(0u32.into(), b"bye");
    }
    Ok(())
}

async fn session(conn: aether_host_core::quinn::Connection, enc: EncodeArgs, fec: u8, fec_min: usize) -> Result<()> {
    let (mut send, mut recv) = conn.accept_bi().await?;
    let Msg::Hello(hello) = ctl::read(&mut recv).await? else { bail!("expected Hello") };
    let Msg::SessionStart(start) = ctl::read(&mut recv).await? else { bail!("expected SessionStart") };
    println!("  {} ({}) wants display {}", hello.device_name, hello.os, start.selected_display);

    let mut cfg = pipeline_cfg(enc);
    cfg.display = start.selected_display as usize;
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
    println!("  streaming {} {}×{} @ {} fps, {} Mbit/s, FEC {}%", enc.codec.name(), vc.width, vc.height, vc.fps, enc.bitrate, fec);
    ctl::write(&mut send, Msg::VideoConfig(vc)).await?;

    let force = pipeline.force_idr.clone();
    let control = tokio::spawn(async move {
        loop {
            match ctl::read(&mut recv).await {
                Ok(Msg::KeyframeRequest(_)) => force.store(true, Ordering::Release),
                Ok(Msg::Disconnect(_)) | Err(_) => break,
                Ok(_) => {}
            }
        }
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
        }
    }
    control.abort();
    drop(pipeline);
    println!("client disconnected");
    Ok(())
}

async fn recv(addr: SocketAddr, display: u32, seconds: u64, out: Option<PathBuf>, mut loss: Option<LossSim>, quiet: bool) -> Result<()> {
    let client = transport::client()?;
    let conn = client.endpoint.connect(addr, "aether")?.await.context("connect")?;
    let fp = client.verifier.seen.lock().unwrap().map(|f| transport::fingerprint_hex(&f)).unwrap_or_default();
    println!("connected to {addr} (host cert {fp}), path MTU → {:?} B datagrams", conn.max_datagram_size());

    let (mut send, mut recv) = conn.open_bi().await?;
    ctl::write(&mut send, Msg::Hello(pb::Hello {
        device_name: "aether-recv".into(),
        os: "Windows test receiver".into(),
        decode_codecs: vec![pb::Codec::H264 as i32],
        ..Default::default()
    }))
    .await?;
    ctl::write(&mut send, Msg::SessionStart(pb::SessionStart { selected_display: display, ..Default::default() })).await?;
    let Msg::VideoConfig(vc) = ctl::read(&mut recv).await? else { bail!("expected VideoConfig") };
    println!("stream: {}×{} @ {} fps, {} kbit/s, FEC {}%", vc.width, vc.height, vc.fps, vc.bitrate_kbps, vc.fec_percent);

    let mut file = out.as_ref().map(std::fs::File::create).transpose()?.map(std::io::BufWriter::new);
    let mut reasm = Reassembler::new(vc.stream_id as u16, 4);
    let (mut enc, mut net, mut total, mut gap) = (Stage::default(), Stage::default(), Stage::default(), Stage::default());
    let (mut all_enc, mut all_net, mut all_total, mut all_gap) = (Stage::default(), Stage::default(), Stage::default(), Stage::default());
    let (mut frames, mut bytes, mut keyframe_reqs) = (0u64, 0u64, 0u64);
    let mut got_key = false;
    let (mut total_bytes, mut stalls) = (0u64, 0u64);
    let mut prev_arrival_for_stall: Option<u64> = None;
    // A gap longer than 2 frame intervals is a visible hitch.
    let stall_us = 2_000_000 / vc.fps.max(1) as u64;
    let mut last_arrival: Option<u64> = None;
    let mut last_req = Instant::now() - Duration::from_secs(1);
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.tick().await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);

    loop {
        tokio::select! {
            d = conn.read_datagram() => {
                let d = d?;
                if loss.as_mut().is_some_and(|l| l.drop_next()) { continue; }
                let Some(f) = reasm.push(&d).unwrap_or(None) else { continue };
                let now = clock::now_us();
                if f.frames_skipped > 0 && !f.flags.keyframe && last_req.elapsed() > Duration::from_millis(50) {
                    ctl::write(&mut send, Msg::KeyframeRequest(pb::KeyframeRequest { stream_id: vc.stream_id, last_good_frame_id: f.frame_id })).await?;
                    keyframe_reqs += 1;
                    last_req = Instant::now();
                }
                got_key |= f.flags.keyframe;
                if !got_key { continue; }
                let e = f.encode_ts_us as i64 - f.capture_ts_us as i64;
                let n = now as i64 - f.encode_ts_us as i64;
                let t = now as i64 - f.capture_ts_us as i64;
                for (s, v) in [(&mut enc, e), (&mut net, n), (&mut total, t), (&mut all_enc, e), (&mut all_net, n), (&mut all_total, t)] {
                    s.record_us(v);
                }
                if let Some(prev) = last_arrival {
                    gap.record_us((now - prev) as i64);
                    all_gap.record_us((now - prev) as i64);
                }
                last_arrival = Some(now);
                frames += 1;
                bytes += f.data.len() as u64;
                total_bytes += f.data.len() as u64;
                if let Some(prev) = prev_arrival_for_stall { if now - prev > stall_us { stalls += 1; } }
                prev_arrival_for_stall = Some(now);
                if let Some(w) = file.as_mut() { w.write_all(&f.data)?; }
            }
            _ = tick.tick() => {
                let s = reasm.stats();
                if quiet { bytes = 0; for st in [&mut enc, &mut net, &mut total, &mut gap] { st.clear(); } continue; }
                println!("{:4} fps  {:5.1} Mbit/s | capture→encoded p50 {:5.2} | →received p50 {:5.2} | total p50 {:5.2} p95 {:5.2} ms | FEC saves {} lost {}",
                    total.summary().n, bytes as f64 * 8.0 / 1e6, enc.summary().p50, net.summary().p50, total.summary().p50, total.summary().p95,
                    s.recovered_frames, s.dropped_incomplete);
                bytes = 0;
                for st in [&mut enc, &mut net, &mut total, &mut gap] { st.clear(); }
            }
            _ = tokio::time::sleep_until(deadline) => break,
        }
    }
    let _ = ctl::write(&mut send, Msg::Disconnect(pb::Disconnect { reason: "done".into(), keep_session: false })).await;
    conn.close(0u32.into(), b"done");
    if let Some(mut w) = file {
        w.flush()?;
    }

    let s = reasm.stats();
    println!("\n== {frames} frames in {seconds}s ==");
    println!("capture→encoded   {}", all_enc.summary());
    println!("encoded→received  {}", all_net.summary());
    println!("capture→received  {}", all_total.summary());
    println!("frame interval    {}", all_gap.summary());
    println!(
        "datagrams {}  late {}  unused parity {}  dup {}  FEC-recovered frames {}  dropped frames {}  keyframe requests {}",
        s.datagrams, s.late, s.parity_unused, s.duplicate, s.recovered_frames, s.dropped_incomplete, keyframe_reqs
    );
    let sim_drop = loss.as_ref().map_or(0, |l| l.dropped);
    if sim_drop > 0 {
        println!("simulated loss: dropped {} of {} datagrams ({:.2}%)", sim_drop, s.datagrams + sim_drop, sim_drop as f64 * 100.0 / (s.datagrams + sim_drop) as f64);
    }
    println!("stalls (gap > 2 frames) {stalls}");
    let t = all_total.summary();
    println!(
        "RESULT fps={:.1} mbps={:.1} p50={:.2} p95={:.2} p99={:.2} recovered={} dropped={} kf_req={} stalls={} simloss={:.2}",
        frames as f64 / seconds as f64, total_bytes as f64 * 8.0 / seconds as f64 / 1e6, t.p50, t.p95, t.p99,
        s.recovered_frames, s.dropped_incomplete, keyframe_reqs, stalls,
        sim_drop as f64 * 100.0 / (s.datagrams + sim_drop).max(1) as f64
    );
    if let Some(p) = out {
        println!("saved {}", p.display());
    }
    Ok(())
}
