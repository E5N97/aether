//! `aether-host` — serve this PC's desktop to Aether clients.
//!
//!   aether-host displays                 list capturable displays
//!   aether-host bench  -d 0 -s 10        capture+encode locally, print per-stage latency
//!   aether-host serve  -d 0              wait for a client (port 9777)
//!   aether-host recv   127.0.0.1:9777    test receiver: stats + optional .h264 dump
//!   aether-host service install          run as a Windows service (UAC prompts work remotely)
//!   aether-host sessions                 performance of recent sessions

mod files;
mod sessions;
#[cfg(windows)]
mod update;

use aether_host_core::control as ctl;
use aether_host_core::stats::Stage;
use aether_host_core::{adapt, sender::VideoSender, transport, video_out::VideoOut, EncodedFrame, DEFAULT_PORT};
use aether_host_core::addrs;
use aether_host_core::clipboard::{self as clip, ClipItem, EchoGuard, HostClipboard};
/// The platform half of the host: Windows (DXGI, AMF/NVENC, SendInput, service, tray) or macOS
/// (ScreenCaptureKit, VideoToolbox, CGEvent). Same API, so the session code below serves both.
#[cfg(windows)]
pub(crate) use aether_host_windows as host_platform;
#[cfg(target_os = "macos")]
pub(crate) use aether_host_macos as host_platform;
use host_platform::config::{auto_bitrate_mbps, Config};
use host_platform::{clock, display, input, pairing, paths, service, sign_in, tray, vdd, wake, Pipeline, PipelineConfig};
use aether_protocol::control::{pb, Msg};
use aether_client::LossSim;
use aether_protocol::Codec;
use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
    /// Target bitrate in Mbit/s. `serve` default: the tray setting (Auto = from resolution and
    /// refresh rate); `bench` default: 60.
    #[arg(short, long)]
    bitrate: Option<u64>,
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
    fn amf(self) -> host_platform::amf::Codec {
        match self {
            CodecArg::H264 => host_platform::amf::Codec::H264,
            CodecArg::Hevc => host_platform::amf::Codec::Hevc,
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
    /// Show the tray's About window (preview).
    #[command(hide = true)]
    About,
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
        /// Started by the Windows service (as SYSTEM).
        #[arg(long, hide = true)]
        service: bool,
    },
    /// Run the host as a Windows service (LocalSystem), so UAC prompts, the lock screen and the
    /// sign-in screen can be seen and used remotely.
    Service {
        #[command(subcommand)]
        action: ServiceCmd,
    },
    /// Performance of recent sessions (from the per-session logs).
    Sessions {
        /// How many sessions to list.
        #[arg(long, default_value_t = 20)]
        last: usize,
        /// Show one session second by second (path, file name or part of it).
        #[arg(long)]
        detail: Option<String>,
    },
    /// Check whether a host is online (what the iPad/iPhone library does), without starting a session.
    Probe {
        addr: String,
        #[command(flatten)]
        device: DeviceArgs,
    },
    /// End whatever session a host is running (what the library's "End session" does).
    EndSession {
        addr: String,
        #[command(flatten)]
        device: DeviceArgs,
    },
    /// Test receiver: connect, reassemble, report latency, optionally save the H.264 stream.
    Recv {
        addr: SocketAddr,
        #[command(flatten)]
        device: DeviceArgs,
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
        /// Ask for a virtual display of this size, e.g. 2752x2064@120 (what an iPad sends).
        #[arg(long)]
        virtual_display: Option<String>,
        /// With --virtual-display: turn the physical monitors off while streaming.
        #[arg(long)]
        only: bool,
        /// Move the host pointer to the centre of the stream (input path check).
        #[arg(long, hide = true)]
        test_input: bool,
        /// Draw strokes with a pen that presses harder and harder, and move a controller's stick.
        #[arg(long, hide = true)]
        test_pen: bool,
        /// Ask every second where the text cursor is.
        #[arg(long, hide = true)]
        ask_caret: bool,
        /// Ask for the picture as 4:4:4.
        #[arg(long, hide = true)]
        full_chroma: bool,
        /// Write the received audio to this WAV file (48 kHz stereo s16), and report its level.
        #[arg(long, hide = true)]
        audio_out: Option<PathBuf>,
        /// Check the shared clipboard both ways against this PC's clipboard (restored afterwards).
        #[arg(long, hide = true)]
        test_clipboard: bool,
        /// Send this file while streaming (may be given several times).
        #[arg(long, hide = true)]
        send: Vec<PathBuf>,
        /// Fetch files copied on the host while streaming into this folder.
        #[arg(long, hide = true)]
        fetch: Option<PathBuf>,
    },
    /// Send files to a host's Downloads folder, as a paired device does.
    Send {
        addr: SocketAddr,
        files: Vec<PathBuf>,
        #[command(flatten)]
        device: DeviceArgs,
    },
}

/// How the test receiver and `probe` present themselves to a host, as a device would.
#[derive(clap::Args, Clone)]
struct DeviceArgs {
    /// This test device's key (PKCS#8 DER), created if missing. Default: test-device-key.der in
    /// the data directory.
    #[arg(long)]
    identity: Option<PathBuf>,
    /// Connect without a key, as an old app would (the host refuses to pair it).
    #[arg(long)]
    anonymous: bool,
    /// The host's key fingerprint (hex) to insist on, as a paired device does.
    #[arg(long)]
    pin: Option<String>,
}

impl DeviceArgs {
    fn identity(&self) -> Result<Option<Arc<transport::Identity>>> {
        if self.anonymous {
            return Ok(None);
        }
        let path = self.identity.clone().unwrap_or_else(|| paths::data_dir().join("test-device-key.der"));
        let key = match std::fs::read(&path) {
            Ok(k) => k,
            Err(_) => {
                let k = transport::Identity::generate_key()?;
                std::fs::write(&path, &k)?;
                k
            }
        };
        let id = transport::Identity::from_pkcs8(&key, "aether-device")?;
        println!("device key {} ({})", &transport::fingerprint_hex(&id.fingerprint)[..16], path.display());
        Ok(Some(Arc::new(id)))
    }

    fn pin(&self) -> Result<Option<[u8; 32]>> {
        self.pin.as_deref().map(|p| transport::parse_fingerprint(p).ok_or_else(|| anyhow::anyhow!("--pin: 64 hex characters"))).transpose()
    }
}

#[derive(Subcommand)]
enum ServiceCmd {
    /// Install (or update) the service and start it. Copies this exe to
    /// %ProgramFiles%\Aether. Arguments after `--` go to `serve`, e.g. `-- --bind [::]:9778`.
    Install {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        serve_args: Vec<String>,
    },
    /// Stop and remove the service.
    Uninstall {
        /// Afterwards, start the user's copy of the host again (used by the tray menu).
        #[arg(long, hide = true)]
        relaunch_user: bool,
    },
    Start,
    Stop,
    Status,
    /// The service process itself (started by Windows).
    #[command(hide = true)]
    Run {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        serve_args: Vec<String>,
    },
}

fn pipeline_cfg(e: EncodeArgs, bitrate_mbps: u64) -> PipelineConfig {
    PipelineConfig { display: e.display, codec: e.codec.amf(), bitrate_bps: bitrate_mbps * 1_000_000, idle_refresh_ms: 0, pin_ccd0: !e.no_pin, full_chroma: false }
}

fn to_core(f: host_platform::EncodedFrame, codec: Codec) -> EncodedFrame {
    EncodedFrame { data: f.data, keyframe: f.keyframe, codec, capture_us: f.capture_us, encode_done_us: f.encode_done_us }
}

fn main() -> Result<()> {
    display::set_dpi_aware();
    let double_clicked = std::env::args().len() == 1;
    let cmd = Cli::parse().cmd.unwrap_or(Cmd::Serve {
        enc: EncodeArgs { display: 0, bitrate: None, no_pin: false, codec: CodecArg::Hevc },
        bind: SocketAddr::new(std::net::Ipv6Addr::UNSPECIFIED.into(), DEFAULT_PORT),
        fec: 30,
        fec_min: 4,
        service: false,
    });
    // The service process belongs to the service control manager, not to an async runtime.
    if let Cmd::Service { action: ServiceCmd::Run { serve_args } } = cmd {
        return service::run_dispatcher(serve_args).map_err(anyhow::Error::msg);
    }
    if double_clicked && service::running() {
        tray::info_box(
            "Aether host is already running as a Windows service.\n\nUse its icon in the notification area; turn \"Run as service\" off there to run it as a normal program.",
        );
        return Ok(());
    }
    if double_clicked && service::installed() {
        // Quit in the tray stops the service until the next restart; opening Aether again (Start
        // menu, taskbar pin, the exe) brings it back. Starting it needs administrator rights.
        match service::start() {
            Ok(()) => return Ok(()),
            Err(_) if !tray::is_elevated() && tray::relaunch_elevated() => return Ok(()),
            Err(e) if tray::is_elevated() => {
                tray::info_box(&format!("Aether host could not start its service.\n\n{e}"));
                return Ok(());
            }
            Err(_) => {
                tray::info_box("Starting the Aether service needs administrator approval.");
                return Ok(());
            }
        }
    }
    if double_clicked && !tray::is_elevated() {
        // The device-sized virtual display needs administrator rights (as Sunshine's service has).
        // If the user declines the UAC prompt, carry on without it.
        if tray::relaunch_elevated() {
            return Ok(());
        }
    }
    let service_host = matches!(cmd, Cmd::Serve { service: true, .. });
    if double_clicked || service_host {
        // No console (double-click closes it; the service has none): log to a file, live in the tray.
        let log = paths::log_file();
        if tray::log_to_file(&log) {
            println!("Aether host {} log, {} ({})", env!("CARGO_PKG_VERSION"), host_platform::sys::local_time_string(), log.display());
        }
    }
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    // On the Mac the menu-bar icon needs the main thread: the host runs beside it.
    #[cfg(target_os = "macos")]
    if matches!(cmd, Cmd::Serve { .. }) {
        std::thread::spawn(move || {
            let result = rt.block_on(run(cmd));
            if let Err(e) = &result {
                eprintln!("error: {e:#}");
                if double_clicked {
                    let busy = format!("{e:#}").contains("in use");
                    tray::error_box(&if busy {
                        "Aether Host is already running: its icon is in the menu bar.".to_string()
                    } else {
                        format!("Aether host could not start:\n\n{e:#}")
                    });
                }
            }
            std::process::exit(if result.is_ok() { 0 } else { 1 });
        });
        tray::run_main_loop();
    }
    let result = rt.block_on(run(cmd));
    if let Err(e) = &result {
        if double_clicked || service_host {
            eprintln!("error: {e:#}");
        }
        if double_clicked {
            tray::error_box(&format!("Aether host could not start:\n\n{e:#}"));
        }
    }
    result
}

async fn run(cmd: Cmd) -> Result<()> {
    match cmd {
        Cmd::Service { action } => service_cmd(action),
        Cmd::Sessions { last, detail } => {
            let dirs = paths::sessions_dirs();
            match detail {
                Some(name) => match sessions::find(&dirs, &name) {
                    Some(p) => sessions::print_detail(&p),
                    None => bail!("no session log matching \"{name}\""),
                },
                None => {
                    sessions::print_table(&dirs, last);
                    Ok(())
                }
            }
        }
        Cmd::About => {
            let all: Vec<String> = aether_host_core::addrs::list().iter().map(|a| a.ip.to_string()).collect();
            tray::about(false, host_platform::service::installed(), &all);
            Ok(())
        }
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
        Cmd::EndSession { addr, device } => {
            let (id, pin) = (device.identity()?, device.pin()?);
            let r = tokio::task::spawn_blocking(move || aether_client::end_session(&addr, Duration::from_secs(3), id.as_deref(), pin, "aether-recv (Windows test receiver)")).await?;
            println!("{}", r?);
            Ok(())
        }
        Cmd::Probe { addr, device } => {
            let (id, pin) = (device.identity()?, device.pin()?);
            match tokio::task::spawn_blocking(move || aether_client::probe(&addr, Duration::from_secs(2), id.as_deref(), pin)).await? {
                Ok(p) => {
                    let key = p.fingerprint.map(|f| transport::fingerprint_hex(&f)).unwrap_or_default();
                    println!("online, rtt {:.2} ms, host key {key}", p.rtt.as_secs_f64() * 1000.0);
                    if let Some(i) = p.info {
                        println!("{}", if i.paired { "paired: full details" } else { "not paired: the host sent only its name" });
                        println!("{} ({}), virtual display {}", i.name, i.os, if i.virtual_display { "available" } else { "unavailable" });
                        if !i.session_device.is_empty() {
                            println!("in use: a session is running on {}", i.session_device);
                        }
                        for a in i.addresses {
                            println!("  {:<9} {:<40} {}", a.kind, a.ip, a.interface);
                        }
                    }
                }
                Err(e) => println!("offline ({e:#})"),
            }
            Ok(())
        }
        Cmd::Serve { enc, bind, fec, fec_min, service } => serve(enc, bind, fec, fec_min, service).await,
        Cmd::Recv { addr, device, display, seconds, out, loss, burst, quiet, virtual_display, only, test_input, test_pen, ask_caret, full_chroma, audio_out, test_clipboard, send, fetch } => {
            let mut mode = aether_client::Mode::default();
            if let Some(v) = virtual_display {
                let (wh, hz) = v.split_once('@').unwrap_or((&v, "60"));
                let (w, h) = wh.split_once('x').ok_or_else(|| anyhow::anyhow!("use WxH@Hz"))?;
                mode = aether_client::Mode { width: w.parse()?, height: h.parse()?, refresh_hz: hz.parse()?, virtual_display: true, only_display: only, ..mode };
            }
            mode.full_chroma = full_chroma;
            recv(addr, device, display, seconds, out, LossSim::new(loss, burst), quiet, mode, (test_input, test_pen, ask_caret), audio_out, test_clipboard, send, fetch)
        }
        Cmd::Send { addr, files, device } => send_files(addr, device, files),
    }
}

fn service_cmd(action: ServiceCmd) -> Result<()> {
    let r = match action {
        ServiceCmd::Install { serve_args } => service::install(&serve_args).map(|_| {
            println!("Service \"{}\" installed and running ({}).", service::SERVICE_NAME, service::installed_exe().display());
            println!("The host now runs as SYSTEM in the signed-in session; UAC prompts and the lock screen work remotely.");
        }),
        ServiceCmd::Uninstall { relaunch_user } => service::uninstall(relaunch_user).map(|_| {
            println!("Service removed.");
            if relaunch_user {
                // Turned off from the tray: start the user's own copy again, as a double-click would.
                // Setup's own copy is gone by then: the one in Program Files (kept) does.
                let exe = Config::load().installed_from.filter(|p| std::path::Path::new(p).exists());
                let exe = exe.unwrap_or_else(|| std::env::current_exe().unwrap_or_default().to_string_lossy().into_owned());
                if let Err(e) = host_platform::sys::spawn_as_console_user(&format!("\"{exe}\"")) {
                    println!("could not start {exe} for the signed-in user: {e}");
                }
            }
        }),
        ServiceCmd::Start => service::start().map(|_| println!("Service started.")),
        ServiceCmd::Stop => service::stop().map(|_| println!("Service stopped.")),
        ServiceCmd::Status => {
            println!("{}: {}", service::SERVICE_NAME, service::status_text());
            Ok(())
        }
        ServiceCmd::Run { .. } => unreachable!("handled in main"),
    };
    r.map_err(anyhow::Error::msg)
}

async fn bench(enc: EncodeArgs, seconds: u64) -> Result<()> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let bitrate = enc.bitrate.unwrap_or(60);
    let p = tokio::task::spawn_blocking(move || {
        Pipeline::start(pipeline_cfg(enc, bitrate), Box::new(move |f| {
            let _ = tx.send(f);
        }))
    })
    .await?
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    println!("AMF {} {}×{} @ {} fps, {} Mbit/s — move something on that display…", enc.codec.name(), p.info.width, p.info.height, p.info.fps, bitrate);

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
    let (dwm, merged) = (p.dwm_frames.load(Ordering::Relaxed), p.dwm_merged.load(Ordering::Relaxed));
    drop(p);
    println!("\nDWM frames {dwm}, merged away before encode {merged} ({:.1}%)", merged as f64 * 100.0 / dwm.max(1) as f64);
    println!("{frames} frames ({:.1} fps), {keys} keyframes, {:.1} Mbit/s", frames as f64 / seconds as f64, bytes as f64 * 8.0 / seconds as f64 / 1e6);
    println!("present→converted  {}", cap.summary());
    println!("converted→encoded  {}", encd.summary());
    println!("present→encoded    {}", total.summary());
    Ok(())
}

/// Ends a session from outside: a newer connection, the tray's Disconnect, host shutdown.
struct Cancel {
    notify: tokio::sync::Notify,
    reason: Mutex<String>,
    /// The device streaming (its key fingerprint), so unpairing it ends its session.
    device: Option<[u8; 32]>,
    /// Its name, for other devices' libraries ("in use by …").
    name: String,
}

impl Cancel {
    fn new(device: Option<[u8; 32]>, name: &str) -> Arc<Cancel> {
        Arc::new(Cancel { notify: tokio::sync::Notify::new(), reason: Mutex::new(String::new()), device, name: name.to_string() })
    }

    fn cancel(&self, reason: &str) {
        *self.reason.lock().unwrap() = reason.to_string();
        self.notify.notify_one();
    }
}

/// Why a Mac turns a device down, or ends its session, while another account has the screen.
const ELSEWHERE: &str = "this Mac's screen is on another account or the login window. Switch to yours on the Mac, then connect again.";

/// End the session once another account takes the Mac's screen: the picture would stand still, and
/// typing could reach the other account. Two looks, so a moment in between does not count.
async fn watch_screen(cancel: Arc<Cancel>) {
    let mut gone = 0;
    while cfg!(target_os = "macos") {
        tokio::time::sleep(Duration::from_millis(300)).await;
        gone = if host_platform::desktop::elsewhere() { gone + 1 } else { 0 };
        if gone == 2 {
            return cancel.cancel(ELSEWHERE);
        }
    }
}

/// Shared by every connection the host accepts.
struct Host {
    enc: EncodeArgs,
    fec: u8,
    fec_min: usize,
    tray: tray::Tray,
    service_host: bool,
    /// The session currently streaming; a new client takes over from it.
    current: Mutex<Option<Arc<Cancel>>>,
    /// One encoder pipeline at a time.
    pipeline: tokio::sync::Mutex<()>,
    /// The PC clipboard (shared with clients that turn it on); None if it could not be watched.
    clipboard: Option<Arc<dyn HostClipboard>>,
    /// Files to and from paired devices.
    files: Arc<files::Files>,
    /// Quitting / restarting: refuse new sessions.
    shutting_down: AtomicBool,
    /// This host's key fingerprint (what paired devices pin).
    fingerprint: [u8; 32],
    /// A pairing prompt is on screen: one at a time.
    pairing: AtomicBool,
    /// Devices denied recently (no new prompt for them for a while).
    denied: Mutex<std::collections::HashMap<[u8; 32], Instant>>,
    /// Same, by source address: a device rotating its key must not get a fresh prompt each time.
    denied_ips: Mutex<std::collections::HashMap<std::net::IpAddr, Instant>>,
    /// Denied or unanswered prompts lately, and the end of the silent refusal they can trigger.
    strikes: Mutex<PairStrikes>,
}

#[derive(Default)]
struct PairStrikes {
    recent: Vec<Instant>,
    locked_until: Option<Instant>,
}

impl Host {
    fn cancel_current(&self, reason: &str) {
        if let Some(c) = self.current.lock().unwrap().as_ref() {
            c.cancel(reason);
        }
    }

    /// End the session (the virtual display is removed and the user's monitors restored) and
    /// take the icon away, before the process exits.
    async fn shutdown(&self, reason: &str) {
        self.shutting_down.store(true, Ordering::SeqCst);
        host_platform::announce::stop();
        self.cancel_current(reason);
        let _ = tokio::time::timeout(Duration::from_secs(8), self.pipeline.lock()).await;
        tray::remove();
    }
}

/// The addresses to announce on the local network (IPv4 first), with the port unless it is the
/// usual one. As many as fit in the announcement's 255 bytes.
fn local_addresses(all: &[addrs::HostAddr], port: u16) -> String {
    let mut out = String::new();
    for a in all.iter().filter(|a| a.kind == addrs::Kind::Lan) {
        let ip = if port == 9777 { a.ip.to_string() } else { format!("{}:{port}", addrs::display(&a.ip)) };
        if out.len() + ip.len() + 1 > 240 {
            break;
        }
        if !out.is_empty() {
            out.push(',');
        }
        out.push_str(&ip);
    }
    out
}

/// Bind the port, retrying for a few seconds: a host that is restarting, or that the service is
/// taking over from, may still hold it.
async fn bind_server(bind: SocketAddr, identity: &transport::Identity) -> Result<transport::Server> {
    let mut tries = 0;
    loop {
        match transport::server(bind, identity) {
            Ok(s) => return Ok(s),
            Err(e) if tries < 20 => {
                if tries == 0 {
                    println!("port {} busy ({e:#}); retrying", bind.port());
                }
                tries += 1;
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            Err(e) => return Err(e),
        }
    }
}

async fn serve(enc: EncodeArgs, bind: SocketAddr, fec: u8, fec_min: usize, service_host: bool) -> Result<()> {
    let identity = pairing::host_identity()?;
    let server = bind_server(bind, &identity).await?;
    // Monitors left off by a session that crashed. Only once the port is ours: a second copy
    // started by mistake must not pull the display out from under a live session.
    vdd::recover();
    host_platform::audio::recover();
    let all = addrs::list();
    let mut shown: Vec<String> = all.iter().map(|a| a.ip.to_string()).collect();
    if shown.is_empty() {
        shown.extend(tailscale_ip().map(|ip| ip.to_string()));
    }
    let address = shown.first().cloned();
    if service_host {
        println!("Aether host is running as a service (SYSTEM, session {}) on port {}.", host_platform::sys::session_id(), bind.port());
    } else {
        println!("Aether host is running on port {}. Leave this window open.", bind.port());
    }
    match &address {
        Some(ip) => println!("On the iPad or iPhone, add this host with the address  {ip}"),
        None => println!("No Tailscale or LAN address found; devices will not be able to reach this {COMPUTER}."),
    }
    for a in &all {
        println!("  {:<9} {:<40} {}", a.kind.as_str(), a.ip, a.interface);
    }
    match vdd::check() {
        Ok(()) => println!("Virtual display (device resolution): available"),
        Err(e) => println!("Virtual display (device resolution): not available: {e:#}"),
    }
    println!("Settings and session logs: {}", paths::data_dir().display());
    let paired = pairing::Allowlist::host().list();
    println!("Host key {} (devices pin it at pairing)", transport::fingerprint_hex(&server.cert_fingerprint));
    println!("Paired devices: {} ({}); a new device must be approved on this {COMPUTER}", paired.len(), pairing::Allowlist::host().path().display());
    println!("Waiting for a device to connect...");
    let (act_tx, mut actions) = tokio::sync::mpsc::unbounded_channel::<tray::Action>();
    let tx = act_tx.clone();
    let tray = tray::Tray::spawn(shown, service_host, move |a| {
        let _ = tx.send(a);
    });
    let host = Arc::new(Host {
        enc,
        fec,
        fec_min,
        files: files::Files::new(tray.clone()),
        tray,
        service_host,
        current: Default::default(),
        pipeline: Default::default(),
        clipboard: start_clipboard(),
        shutting_down: AtomicBool::new(false),
        fingerprint: server.cert_fingerprint,
        pairing: AtomicBool::new(false),
        denied: Default::default(),
        denied_ips: Default::default(),
        strikes: Default::default(),
    });
    if service_host {
        // The service is stopping (or moving to another session): end cleanly.
        service::watch_stop_event(move || {
            println!("service asked the host to stop");
            let _ = act_tx.send(tray::Action::Quit);
        });
    }
    // Not for a test host on this computer only.
    #[cfg(windows)]
    if !bind.ip().is_loopback() {
        update::watch(host.tray.clone());
    }
    // The menu shows where devices can reach this computer: networks come and go.
    {
        let tray = host.tray.clone();
        let open = !bind.ip().is_loopback();
        tokio::spawn(async move {
            // Devices on the local network are told where it is, too.
            let mut said = String::new();
            let mut announce = move |list: &[addrs::HostAddr]| {
                let now = local_addresses(list, bind.port());
                if open && now != said {
                    if now.is_empty() { host_platform::announce::stop() } else { host_platform::announce::set(&host_name(), bind.port(), &now) }
                    said = now;
                }
            };
            announce(&all);
            let mut public: Vec<String> = Vec::new();
            let mut now = all;
            loop {
                let lan: Vec<String> = now.iter().filter(|a| a.kind == addrs::Kind::Lan).map(|a| a.interface.clone()).collect();
                if let Ok(p) = tokio::task::spawn_blocking(move || host_platform::network::public(&lan)).await {
                    if p != public {
                        if p.is_empty() {
                            println!("network: no longer set to Public");
                        } else {
                            println!("network: set to Public in Windows, so its firewall may keep local devices out: {}", p.join(", "));
                        }
                        tray.set_public_networks(p.clone());
                        public = p;
                    }
                }
                tokio::time::sleep(Duration::from_secs(30)).await;
                let Ok(list) = tokio::task::spawn_blocking(addrs::list).await else { continue };
                now = list;
                announce(&now);
                if !now.is_empty() {
                    tray.set_addresses(now.iter().map(|a| a.ip.to_string()).collect());
                }
            }
        });
    }
    // Every connection gets its own task, so online checks are answered even mid-stream.
    loop {
        tokio::select! {
            incoming = server.endpoint.accept() => {
                let Some(incoming) = incoming else { break };
                let host = host.clone();
                tokio::spawn(async move {
                    let Ok(conn) = incoming.await else { return };
                    handle(conn, host).await;
                });
            }
            Some(a) = actions.recv() => {
                // Own task: an action waiting on a UAC prompt must not stop new connections.
                let host = host.clone();
                tokio::spawn(async move { tray_action(&host, a).await });
            }
        }
    }
    Ok(())
}

/// A command from the tray menu (or the service's stop event).
async fn tray_action(host: &Arc<Host>, a: tray::Action) {
    use tray::Action;
    match a {
        Action::Disconnect => host.cancel_current(&format!("disconnected from the {COMPUTER}'s menu")),
        Action::Unpaired(fp) => {
            host.files.unpaired(&fp);
            if let Some(c) = host.current.lock().unwrap().as_ref() {
                if c.device.is_some_and(|d| transport::fingerprint_hex(&d) == fp) {
                    c.cancel(&format!("this device was removed from the {COMPUTER}'s paired devices"));
                }
            }
        }
        #[cfg(windows)]
        Action::Update => update::install_found(host.tray.clone()),
        #[cfg(windows)]
        Action::CheckUpdates => update::check_now(host.tray.clone()),
        Action::Quit => {
            println!("quitting");
            host.shutdown("the host is restarting (update or restart): reconnect in a few seconds").await;
            std::process::exit(if host.service_host { service::EXIT_QUIT as i32 } else { 0 });
        }
        Action::Restart => {
            println!("restarting");
            host.shutdown("the host is restarting").await;
            if host.service_host {
                std::process::exit(service::EXIT_RESTART as i32); // the service starts it again
            }
            let exe = std::env::current_exe().unwrap_or_default();
            if let Err(e) = std::process::Command::new(&exe).args(std::env::args_os().skip(1)).spawn() {
                eprintln!("restart: {e}");
            }
            std::process::exit(0);
        }
        Action::Service(true) => {
            // Install elevated (UAC prompt unless already administrator). The service starts a
            // SYSTEM host that takes the port over as soon as this one exits.
            let r = tokio::task::spawn_blocking(|| host_platform::sys::run_self_elevated(&["service", "install"])).await;
            match r {
                Ok(Ok(0)) => {
                    println!("service installed; handing over to it");
                    host.shutdown("the host is switching to service mode").await;
                    std::process::exit(0);
                }
                Ok(Ok(code)) => error_box_async(format!("Could not install the Aether host service (exit code {code}).\n\nRun `aether-host service install` in an administrator terminal to see why.")),
                Ok(Err(e)) => error_box_async(format!("Could not install the Aether host service: {e}")),
                Err(e) => error_box_async(format!("Could not install the Aether host service: {e}")),
            }
        }
        Action::Service(false) => {
            if host.service_host {
                // The uninstaller stops the service, which stops this host (cleanly, via the stop
                // event), then starts the user's own copy of the host again. Always this exe, from
                // Program Files: this process is SYSTEM, and the copy the service was installed
                // from may sit in a folder any program can write to.
                let exe = std::env::current_exe().unwrap_or_default();
                let mut cmd = std::process::Command::new(&exe);
                cmd.args(["service", "uninstall", "--relaunch-user"]);
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                    cmd.creation_flags(CREATE_NO_WINDOW);
                }
                if let Err(e) = cmd.spawn() {
                    error_box_async(format!("Could not remove the service: {e}"));
                }
            } else {
                match tokio::task::spawn_blocking(|| host_platform::sys::run_self_elevated(&["service", "uninstall"])).await {
                    Ok(Ok(0)) => {}
                    Ok(Ok(code)) => error_box_async(format!("Could not remove the Aether host service (exit code {code}).")),
                    Ok(Err(e)) => error_box_async(format!("Could not remove the Aether host service: {e}")),
                    Err(e) => error_box_async(format!("Could not remove the Aether host service: {e}")),
                }
            }
        }
    }
}

fn error_box_async(msg: String) {
    eprintln!("{msg}");
    std::thread::spawn(move || tray::error_box(&msg));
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
    let hello = match tokio::time::timeout(Duration::from_secs(5), ctl::read_max(&mut recv, 64 * 1024)).await {
        Ok(Ok(Msg::Hello(h))) => h,
        _ => return conn.close(0u32.into(), b"bad hello"),
    };
    // Who is this? A device that presented a key on the paired list; anyone else may only check
    // that the host is up, or ask to be paired.
    let device = transport::peer_fingerprint(&conn);
    let paired = device.and_then(|fp| pairing::Allowlist::host().find(&fp));
    if hello.probe {
        // Online check from the device's library. A paired device learns who and where we are;
        // others only the PC's name (enough to show it online), nothing about its network.
        let info = if paired.is_some() {
            let session_device = host.current.lock().unwrap().as_ref().map(|c| c.name.clone()).unwrap_or_default();
            pb::HostInfo { paired: true, session_device, ..host_info() }
        } else {
            pb::HostInfo { name: host_name(), ..Default::default() }
        };
        let _ = ctl::write(&mut send, Msg::HostInfo(info)).await;
        let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
        return;
    }
    let start = match tokio::time::timeout(Duration::from_secs(5), ctl::read_max(&mut recv, 64 * 1024)).await {
        Ok(Ok(Msg::SessionStart(s))) => s,
        // Files, on a connection of their own beside any session.
        Ok(Ok(Msg::FilesOpen(open))) => {
            let Some(fp) = device.filter(|_| paired.is_some()) else {
                return files::Files::refuse(&conn, send, format!("Connect to this {COMPUTER} once to pair, then send files")).await;
            };
            if host.shutting_down.load(Ordering::SeqCst) {
                return conn.close(0u32.into(), b"host shutting down");
            }
            return host.files.serve(conn, send, recv, open, fp).await;
        }
        // "End session" from a paired device's library, instead of starting one: stop whatever is
        // streaming, so the PC's own displays come back.
        Ok(Ok(Msg::Disconnect(_))) if paired.is_some() => {
            let who: String = hello.device_name.chars().filter(|c| !c.is_control()).take(48).collect();
            let current = host.current.lock().unwrap().clone();
            let reason = match current {
                Some(c) => {
                    println!("{} {who} ended the session of {}", host_platform::sys::local_time_string(), c.name);
                    c.cancel(&format!("session ended from {who}"));
                    "session ended"
                }
                None => "no session was running",
            };
            let _ = ctl::write(&mut send, Msg::Disconnect(pb::Disconnect { reason: reason.into(), keep_session: false })).await;
            let _ = send.finish();
            let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
            return;
        }
        _ => return conn.close(0u32.into(), b"bad hello"),
    };
    if host.shutting_down.load(Ordering::SeqCst) {
        return conn.close(0u32.into(), b"host shutting down");
    }
    // Shown in the approval prompt and the tray: printable, and not too long.
    let name: String = hello.device_name.chars().filter(|c| !c.is_control()).take(48).collect();
    let name = if name.trim().is_empty() { "Device".to_string() } else { name };
    let os: String = hello.os.chars().filter(|c| !c.is_control()).take(48).collect();
    // Before the approval prompt, too: nobody could see it.
    if host_platform::desktop::elsewhere() {
        println!("{} {name} ({os}) from {}: turned down: another account has the screen", host_platform::sys::local_time_string(), conn.remote_address());
        let _ = ctl::write(&mut send, Msg::Disconnect(pb::Disconnect { reason: ELSEWHERE.into(), keep_session: false })).await;
        let _ = send.finish();
        let _ = tokio::time::timeout(Duration::from_secs(1), conn.closed()).await;
        return conn.close(0u32.into(), b"another account has the screen");
    }
    match (device, paired) {
        (Some(fp), Some(_)) => pairing::Allowlist::host().touch(&fp),
        _ => {
            // Not paired: ask at the PC. An unknown device never takes over a running session.
            if let Err(reason) = pair(&conn, &mut send, &mut recv, &host, device.filter(|_| hello.pair_nonce), &name, &os).await {
                println!("{} {name} ({os}) from {}: not paired: {reason}", host_platform::sys::local_time_string(), conn.remote_address());
                let _ = ctl::write(&mut send, Msg::Disconnect(pb::Disconnect { reason, keep_session: false })).await;
                let _ = send.finish();
                let _ = tokio::time::timeout(Duration::from_secs(1), conn.closed()).await;
                return conn.close(0u32.into(), b"not paired");
            }
        }
    }
    println!(
        "{} {name} ({os}) connected from {}, display {}, wants {}x{}@{} virtual={} only={}",
        host_platform::sys::local_time_string(), conn.remote_address(), start.selected_display, start.width, start.height,
        start.refresh_hz, start.virtual_display, start.only_display
    );

    // Take over from any session still running (e.g. the same device reconnecting after a blip).
    let cancel = Cancel::new(device, &name);
    if let Some(old) = host.current.lock().unwrap().replace(cancel.clone()) {
        old.cancel(&format!("replaced by a new connection from {name}"));
    }
    let _pipeline = host.pipeline.lock().await;
    if host.current.lock().unwrap().as_ref().is_some_and(|c| !Arc::ptr_eq(c, &cancel)) {
        return conn.close(0u32.into(), b"superseded"); // an even newer client arrived meanwhile
    }
    // A client that already gave up while waiting must not cause a display switch.
    if conn.close_reason().is_some() {
        return;
    }

    let watch = tokio::spawn(watch_screen(cancel.clone()));
    match session(&conn, send, recv, start, &hello, &host, &name, cancel.clone()).await {
        Ok(reason) => println!("{name} disconnected: {reason}"),
        Err(e) => println!("session ended: {e:#}"),
    }
    watch.abort();
    conn.close(0u32.into(), b"bye");
    let mut cur = host.current.lock().unwrap();
    if cur.as_ref().is_some_and(|c| Arc::ptr_eq(c, &cancel)) {
        *cur = None;
        host.tray.set_status(tray::Status::Waiting);
        drop(cur);
        lock_when_gone(host.clone());
    }
}

/// "Lock when a device disconnects": not at once, as a device that lost its network comes back by
/// itself within seconds and should find the desktop as it left it.
fn lock_when_gone(host: Arc<Host>) {
    if !(host.service_host || cfg!(target_os = "macos")) || host.shutting_down.load(Ordering::SeqCst) {
        return;
    }
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(20)).await;
        let away = host.current.lock().unwrap().is_none() && !host.shutting_down.load(Ordering::SeqCst);
        if away && host_platform::config::Config::load().lock_on_disconnect {
            let locked = tokio::task::spawn_blocking(host_platform::sys::lock).await;
            match locked.unwrap_or_else(|e| Err(e.to_string())) {
                Ok(()) => println!("locked: the device has disconnected"),
                Err(e) => eprintln!("could not lock after the device disconnected: {e}"),
            }
        }
    });
}

/// What the control stream tells the session loop.
enum ControlEvent {
    Stats(pb::StatsReport),
    /// The client said goodbye (`Disconnect`): end now.
    Bye(String),
    /// The control stream failed; the connection is probably closing.
    Lost(String),
}

/// The host's own figures since the last stats line.
struct HostWindow {
    since: Instant,
    frames: u64,
    keyframes: u64,
    bytes: u64,
    encode: Stage,
    capture_to_encoded: Stage,
    send: Stage,
    kf_requests_seen: u64,
    audio_frames_seen: u64,
    skipped: u64,
    rtt_ms: f32,
    sent_packets: u64,
    lost_packets: u64,
}

impl HostWindow {
    fn new() -> HostWindow {
        HostWindow {
            since: Instant::now(),
            frames: 0,
            keyframes: 0,
            bytes: 0,
            encode: Stage::default(),
            capture_to_encoded: Stage::default(),
            send: Stage::default(),
            kf_requests_seen: 0,
            audio_frames_seen: 0,
            skipped: 0,
            rtt_ms: 0.0,
            sent_packets: 0,
            lost_packets: 0,
        }
    }

    fn take(&mut self, kf_requests: u64, audio_frames: u64, adapt: &adapt::Adapt) -> sessions::HostSecond {
        let secs = self.since.elapsed().as_secs_f32();
        let (e, c, s) = (self.encode.summary(), self.capture_to_encoded.summary(), self.send.summary());
        let out = sessions::HostSecond {
            secs: (secs * 100.0).round() / 100.0,
            frames_encoded: self.frames,
            keyframes: self.keyframes,
            encode_p50: e.p50 as f32,
            encode_p95: e.p95 as f32,
            capture_to_encoded_p50: c.p50 as f32,
            capture_to_encoded_p95: c.p95 as f32,
            send_p50: s.p50 as f32,
            video_mbps: if secs > 0.0 { self.bytes as f32 * 8.0 / secs / 1e6 } else { 0.0 },
            keyframe_requests: kf_requests - self.kf_requests_seen,
            audio_frames: audio_frames - self.audio_frames_seen,
            target_mbps: (adapt.bps() as f64 / 1e5).round() as f32 / 10.0,
            fec_percent: adapt.fec() as u32,
            frames_skipped: self.skipped,
            rtt_ms: (self.rtt_ms * 10.0).round() / 10.0,
            sent_packets: self.sent_packets,
            lost_packets: self.lost_packets,
        };
        let (kr, af) = (kf_requests, audio_frames);
        *self = HostWindow::new();
        self.kf_requests_seen = kr;
        self.audio_frames_seen = af;
        out
    }
}

/// Hand an adaptation decision to the encoder (bitrate, applied before its next frame) and the
/// packetizer (FEC, from the next frame), and log it.
fn apply_adapt(c: &adapt::Change, old_bps: u64, old_fec: u8, pipeline: &Pipeline, sender: &mut VideoSender) {
    let mut what = Vec::new();
    if let Some(b) = c.bps {
        pipeline.bitrate_bps.store(b, Ordering::Relaxed);
        what.push(format!("bitrate {:.1} → {:.1} Mbit/s", old_bps as f64 / 1e6, b as f64 / 1e6));
    }
    if let Some(f) = c.fec {
        sender.set_fec_percent(f);
        what.push(format!("FEC {old_fec}% → {f}%"));
    }
    println!("  adapt: {} ({})", what.join(", "), c.why);
}

/// Stream until the client leaves or something ends the session; returns why it ended.
#[allow(clippy::too_many_arguments)]
async fn session(
    conn: &aether_host_core::quinn::Connection,
    mut send: aether_host_core::quinn::SendStream,
    mut recv: aether_host_core::quinn::RecvStream,
    start: pb::SessionStart,
    hello: &pb::Hello,
    host: &Host,
    name: &str,
    cancel: Arc<Cancel>,
) -> Result<String> {
    let _live = aether_host_core::pace::Live::new(); // files give way from here on
    let settings = Config::load();
    let (enc, fec, fec_min) = (host.enc, host.fec, host.fec_min);
    let mut cfg = pipeline_cfg(enc, 0);
    cfg.display = start.selected_display as usize;
    cfg.full_chroma = start.full_chroma && full_chroma();

    // First, so the lock screen is awake when its display changes: asleep, it stays blank.
    tokio::task::spawn_blocking(wake::screen).await?;

    // A display of the device's own size and refresh rate, so Windows lays out for it 1:1.
    let mut virtual_display = None;
    let mut only_display: Option<String> = None; // the virtual display's name, if it's to be the only one
    let mut beside_prompt = false; // showing the main monitor until a UAC prompt or the sign-in screen is gone
    let device = name.to_string();
    let wants_vd = start.virtual_display && start.width > 0 && start.height > 0;
    if wants_vd && !settings.virtual_display {
        println!("  virtual display switched off in the host's settings; streaming display {}", cfg.display);
    } else if wants_vd {
        let (w, h, hz, only, scale) = (start.width.clamp(64, 16384), start.height.clamp(64, 16384), start.refresh_hz.clamp(30, 240), start.only_display, start.scale);
        match tokio::task::spawn_blocking(move || vdd::VirtualDisplay::create(w, h, hz, only, scale, &device).and_then(|vd| vd.info().map(|i| (vd, i)))).await? {
            Ok((vd, _)) if vd.beside_prompt => {
                println!("  a prompt or the sign-in screen is on the main monitor: showing that one until it is gone");
                beside_prompt = true;
                tokio::task::spawn_blocking(move || drop(vd)).await?;
                // The main monitor is the one at the corner.
                cfg.display = display::list()?.into_iter().find(|d| (d.x, d.y) == (0, 0)).map_or(cfg.display, |d| d.index);
            }
            Ok((vd, info)) => {
                println!("  virtual display {} {}x{} @ {} Hz{}", info.device_name, info.width, info.height, info.refresh_hz, if vd.alone { ", other monitors off" } else { "" });
                cfg.display = info.index;
                if only {
                    only_display = Some(info.device_name.clone());
                }
                virtual_display = Some(vd);
            }
            Err(e) => println!("  virtual display unavailable, streaming display {}: {e:#}", cfg.display),
        }
    }
    let shown = display::list()?.into_iter().find(|d| d.index == cfg.display);
    let rect = shown.as_ref().map(|d| input::Rect { x: d.x, y: d.y, width: d.width as i32, height: d.height as i32 });
    // Bitrate: the command line, else the tray setting, else automatic for this mode.
    let (bitrate, bitrate_auto) = match (enc.bitrate, settings.bitrate_mbps) {
        (Some(b), _) => (b, false),
        (None, Some(b)) => (b as u64, false),
        (None, None) => {
            let (w, h, hz) = shown.as_ref().map(|d| (d.width, d.height, d.refresh_hz)).unwrap_or((1920, 1080, 60));
            // Same network: Wi-Fi 6/7 carries far more, and whole-screen motion (a window shaken
            // about) at the base rate starves the encoder: the cursor leaves a faint trail.
            let lan = !aether_host_core::addrs::is_tailscale(&conn.remote_address().ip().to_canonical());
            let base = auto_bitrate_mbps(w, h, hz) as u64;
            // Colour at full size is more to say.
            let base = if cfg.full_chroma { base * 5 / 4 } else { base };
            (if lan { (base * 2).min(250) } else { base }, true)
        }
    };
    cfg.bitrate_bps = bitrate * 1_000_000;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<(EncodedFrame, u64)>(8);
    let overflowed = Arc::new(AtomicBool::new(false));
    let of = overflowed.clone();
    let wire_codec = enc.codec.wire();
    let started = tokio::task::spawn_blocking(move || {
        Pipeline::start(cfg, Box::new(move |f| {
            let convert_done = f.convert_done_us;
            if tx.try_send((to_core(f, wire_codec), convert_done)).is_err() {
                of.store(true, Ordering::Relaxed); // a dropped AU breaks references → resync
            }
        }))
    })
    .await?;
    let pipeline = match started {
        Ok(p) => p,
        Err(e) => {
            // Say why on the device too, rather than just hanging up.
            let reason = format!("this computer could not start the video stream ({e})");
            let _ = ctl::write(&mut send, Msg::Disconnect(pb::Disconnect { reason, keep_session: false })).await;
            let _ = send.finish();
            let _ = tokio::time::timeout(Duration::from_secs(1), conn.closed()).await;
            bail!("{e}");
        }
    };

    // Only now: with the sign-in box up, a new display would have had to wait for it to go.
    tokio::task::spawn_blocking(wake::show_sign_in);

    let vc = pb::VideoConfig {
        codec: enc.codec.pb() as i32,
        width: pipeline.info.width,
        height: pipeline.info.height,
        fps: pipeline.info.fps,
        bitrate_kbps: (bitrate * 1000) as u32,
        hdr: false,
        fec_percent: fec as u32,
        stream_id: 1,
        full_chroma: cfg.full_chroma,
    };
    println!(
        "  streaming {}{} {}x{} @ {} fps, {} Mbit/s{}, FEC {}%",
        enc.codec.name(), if vc.full_chroma { " 4:4:4" } else { "" }, vc.width, vc.height, vc.fps, bitrate, if bitrate_auto { " (auto-negotiated)" } else { "" }, fec
    );
    host.tray.set_status(tray::Status::Streaming {
        client: name.to_string(),
        detail: format!("{}×{} @ {} Hz · {}", vc.width, vc.height, vc.fps, enc.codec.name()),
    });
    ctl::write(&mut send, Msg::VideoConfig(vc)).await?;
    let mut log = sessions::SessionLog::create(
        &paths::sessions_dir(),
        &sessions::Header {
            time: host_platform::sys::local_time_string(),
            device: name.to_string(),
            os: hello.os.clone(),
            client: conn.remote_address().to_string(),
            requested: sessions::Requested {
                display: start.selected_display,
                width: start.width,
                height: start.height,
                refresh_hz: start.refresh_hz,
                virtual_display: start.virtual_display,
                only_display: start.only_display,
            },
            actual: sessions::Actual {
                display: cfg.display,
                width: vc.width,
                height: vc.height,
                fps: vc.fps,
                virtual_display: virtual_display.is_some(),
                only_display: virtual_display.as_ref().is_some_and(|vd| vd.alone),
            },
            codec: enc.codec.name().into(),
            bitrate_mbps: bitrate,
            bitrate_auto,
            fec_percent: fec as u32,
            fec_min,
            host_version: env!("CARGO_PKG_VERSION").into(),
            service: host.service_host,
        },
    );
    // Before any task is spawned below: if this fails, nothing is left running.
    let mut out = VideoOut::new(VideoSender::new(conn.clone(), 1, fec, fec_min)?);
    let audio_frames = Arc::new(AtomicU64::new(0));
    let audio = start_audio(&mut send, conn, audio_frames.clone()).await; // PC sound → audio datagrams; None if unavailable

    // From here on one task writes the control stream, so the clipboard can send acks too.
    let (out_tx, mut out_rx) = tokio::sync::mpsc::unbounded_channel::<Msg>();
    let writer = tokio::spawn(async move {
        while let Some(m) = out_rx.recv().await {
            if ctl::write(&mut send, m).await.is_err() {
                break;
            }
        }
        let _ = send.finish();
    });
    let (clip_tx, clip_rx) = tokio::sync::mpsc::unbounded_channel::<ClipEvent>();
    let clipboard = host.clipboard.clone().map(|cb| tokio::spawn(clipboard_sync(cb, host.files.clone(), cancel.device, conn.clone(), out_tx.clone(), clip_tx.clone(), clip_rx)));
    let uni_conn = conn.clone();
    let uni_tx = clip_tx.clone();
    let uni = tokio::spawn(async move {
        // The device's clipboard arrives on unidirectional streams, one per copy.
        while let Ok(mut s) = uni_conn.accept_uni().await {
            let tx = uni_tx.clone();
            tokio::spawn(async move {
                match ctl::read_uni(&mut s).await {
                    Ok(Msg::Clipboard(c)) => {
                        let _ = tx.send(ClipEvent::Remote(c));
                    }
                    Ok(_) => {}
                    Err(e) => println!("  clipboard from the device not received: {e:#}"),
                }
            });
        }
    });

    let force = pipeline.force_idr.clone();
    let draw_cursor = pipeline.draw_cursor.clone();
    // Tell the device while Windows paints the cursor itself, so it hides any cursor of its own.
    let windows_cursor = pipeline.windows_cursor.clone();
    let wc_out = out_tx.clone();
    let wc_task = tokio::spawn(async move {
        let mut last = false;
        while !wc_out.is_closed() {
            let now = windows_cursor.load(Ordering::Relaxed);
            if now != last {
                last = now;
                let _ = wc_out.send(Msg::CursorMode(pb::CursorMode { host_draws: false, windows_draws: now }));
            }
            tokio::time::sleep(Duration::from_millis(4)).await;
        }
    });
    let kf_requests = Arc::new(AtomicU64::new(0));
    let kf = kf_requests.clone();
    // Frame id of the last keyframe sent (u64::MAX: none yet), so a request for a loss that
    // keyframe already repairs doesn't cost another one.
    let last_idr = Arc::new(AtomicU64::new(u64::MAX));
    let idr_seen = last_idr.clone();
    let (ev_tx, mut events) = tokio::sync::mpsc::unbounded_channel::<ControlEvent>();
    let edge_out = out_tx.clone();
    let own_display = virtual_display.as_ref().map(|v| v.device_name.clone());
    let control = tokio::spawn(async move {
        // Injection runs on its own thread, which follows the input desktop (UAC prompts).
        let input = input::InputThread::spawn(rect);
        let shake = edge_out.clone();
        input.run(move |inj| {
            inj.on_rumble(move |index, strong, weak| {
                let _ = shake.send(Msg::GamepadRumble(pb::GamepadRumble { index, strong, weak }));
            })
        });
        let mut last_host_draws = None;
        // The newest text-focus question; older ones still being worked on give up.
        let focus_asked = Arc::new(AtomicU64::new(0));
        let caret_asked = Arc::new(AtomicU64::new(0));
        let (mut lock_watched, signing_in) = (false, Arc::new(AtomicBool::new(false)));
        let (scale_asked, scale_turn) = (Arc::new(AtomicU64::new(0)), Arc::new(std::sync::Mutex::new(())));
        loop {
            match ctl::read(&mut recv).await {
                Ok(Msg::KeyframeRequest(r)) => {
                    kf.fetch_add(1, Ordering::Relaxed);
                    // last_good_frame_id: the first frame the device got after a gap (0: it just
                    // wants one). A keyframe sent after that frame is already on its way.
                    let sent = idr_seen.load(Ordering::Acquire);
                    let covered = r.last_good_frame_id != 0 && sent != u64::MAX && (sent as u32).wrapping_sub(r.last_good_frame_id) as i32 > 0;
                    if !covered {
                        force.store(true, Ordering::Release);
                    }
                }
                Ok(Msg::CursorMode(m)) => {
                    draw_cursor.store(m.host_draws, Ordering::Relaxed);
                    // Log changes only (the device may repeat the same mode).
                    if last_host_draws != Some(m.host_draws) {
                        last_host_draws = Some(m.host_draws);
                        if m.host_draws {
                            eprintln!("cursor: the device locked its pointer; the {COMPUTER} draws the cursor");
                        } else {
                            eprintln!("cursor: the device released its pointer lock; it draws its own pointer");
                        }
                    }
                }
                Ok(Msg::TextFocus(t)) if t.caret_only => {
                    let (asked, out) = (caret_asked.clone(), edge_out.clone());
                    let mine = asked.fetch_add(1, Ordering::AcqRel) + 1;
                    tokio::task::spawn_blocking(move || {
                        // The app is still at work on the key that made the device ask.
                        std::thread::sleep(Duration::from_millis(60));
                        if asked.load(Ordering::Acquire) == mine {
                            let _ = out.send(Msg::TextFocus(focus_message(host_platform::text_focus::look(rect), true)));
                        }
                    });
                }
                Ok(Msg::TextFocus(_)) => {
                    let (asked, out) = (focus_asked.clone(), edge_out.clone());
                    let mine = asked.fetch_add(1, Ordering::AcqRel) + 1;
                    tokio::task::spawn_blocking(move || {
                        // The app needs a moment to act on the click before the focus is where it
                        // will be; browsers a little longer the first time.
                        for wait in [80, 100, 120, 150] {
                            std::thread::sleep(Duration::from_millis(wait));
                            if asked.load(Ordering::Acquire) != mine {
                                return;
                            }
                            let focus = host_platform::text_focus::look(rect);
                            if focus.editable {
                                let _ = out.send(Msg::TextFocus(focus_message(focus, false)));
                                return;
                            }
                        }
                        let _ = out.send(Msg::TextFocus(pb::TextFocus::default()));
                    });
                }
                // Only on the display made for the device: the computer's own monitors stay as they are.
                Ok(Msg::DisplayScale(d)) => {
                    if let (Some(name), 100..=500) = (own_display.clone(), d.percent) {
                        let (asked, turn) = (scale_asked.clone(), scale_turn.clone());
                        let mine = asked.fetch_add(1, Ordering::AcqRel) + 1;
                        tokio::task::spawn_blocking(move || {
                            // One at a time, and of several only the last.
                            let _turn = turn.lock().unwrap_or_else(|e| e.into_inner());
                            if asked.load(Ordering::Acquire) == mine {
                                match vdd::set_scale(&name, d.percent) {
                                    Ok((now, _)) => println!("  things are shown at {now}% from now on"),
                                    Err(e) => println!("  could not set the display's scale to {}%: {e:#}", d.percent),
                                }
                            }
                        });
                    }
                }
                Ok(Msg::LockScreen(_)) => {
                    if !std::mem::replace(&mut lock_watched, true) {
                        let out = edge_out.clone();
                        tokio::spawn(async move {
                            let mut told = None;
                            while !out.is_closed() {
                                let locked = tokio::task::spawn_blocking(sign_in::wanted).await.unwrap_or(false);
                                if told.replace(locked) != Some(locked) {
                                    let _ = out.send(Msg::LockScreen(pb::LockScreen { locked, refused: false }));
                                }
                                tokio::time::sleep(Duration::from_millis(700)).await;
                            }
                        });
                    }
                }
                // Never logged, and only typed where a PIN or password is wanted.
                Ok(Msg::SignIn(s)) => {
                    if !signing_in.swap(true, Ordering::AcqRel) {
                        let (out, busy) = (edge_out.clone(), signing_in.clone());
                        tokio::task::spawn_blocking(move || {
                            let typed = sign_in::sign_in(&s.secret);
                            drop(s);
                            // Signing in can take a few seconds.
                            let done = typed.is_ok() && (0..80).any(|_| {
                                std::thread::sleep(Duration::from_millis(100));
                                !sign_in::wanted()
                            });
                            match typed {
                                Ok(()) if done => println!("  signed in from the device"),
                                Ok(()) => println!("  sign-in from the device: the PIN or password was not taken"),
                                Err(e) => println!("  sign-in from the device: {e}"),
                            }
                            if !done {
                                let _ = out.send(Msg::LockScreen(pb::LockScreen { locked: sign_in::wanted(), refused: true }));
                            }
                            busy.store(false, Ordering::Release);
                        });
                    }
                }
                Ok(Msg::SecureAttention(_)) => match host_platform::sas::send() {
                    Ok(()) => println!("Ctrl+Alt+Del from the device"),
                    Err(e) => println!("Ctrl+Alt+Del refused: {e}"),
                },
                Ok(Msg::Input(ev)) => {
                    if let Some(e) = ev.event {
                        let edge = edge_out.clone();
                        input.run(move |inj| {
                            inject(inj, e);
                            if inj.take_top_edge() {
                                let _ = edge.send(Msg::PointerEdge(pb::PointerEdge {}));
                            }
                        });
                    }
                }
                Ok(Msg::Stats(r)) => {
                    let _ = ev_tx.send(ControlEvent::Stats(r));
                }
                Ok(Msg::ClipboardMode(m)) => {
                    let _ = clip_tx.send(ClipEvent::Mode { on: m.enabled, files: m.files });
                }
                Ok(Msg::Clipboard(c)) => {
                    let _ = clip_tx.send(ClipEvent::Remote(c));
                }
                Ok(Msg::Disconnect(d)) => {
                    let why = if d.reason.is_empty() { "the client disconnected".to_string() } else { format!("the client disconnected: {}", d.reason) };
                    let _ = ev_tx.send(ControlEvent::Bye(why));
                    break;
                }
                Err(e) => {
                    let _ = ev_tx.send(ControlEvent::Lost(format!("control stream closed: {e:#}")));
                    break;
                }
                Ok(_) => {}
            }
        }
        drop(input); // releases held keys/buttons
    });

    let mut send_time = Stage::default();
    let mut last_report = Instant::now();
    let mut window = HostWindow::new();
    let mut last_line = Instant::now();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut lost: Option<String> = None;
    // Adaptive bitrate and FEC (AETHER_ADAPTIVE=off keeps both fixed); see aether_host_core::adapt.
    let adaptive = std::env::var("AETHER_ADAPTIVE").map_or(true, |v| !v.trim().eq_ignore_ascii_case("off"));
    let mut adapt = adapt::Adapt::new(adapt::Limits::for_session(bitrate * 1_000_000, fec));
    let adapt_start = Instant::now();
    let mut adapt_tick = tokio::time::interval(Duration::from_millis(adapt::TICK_MS));
    adapt_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_path = conn.stats().path;
    let mut queue_min: Option<u64> = None;
    let mut last_client: Option<(u64, u64, u64)> = None;
    let mut last_idr_at: Option<Instant> = None;
    let mut only_fixes = 0u32; // monitors turned back off this session
    let mut only_errors = 0u32;
    let mut prompt_gone = 0u32; // seconds
    if !adaptive {
        println!("  adaptive bitrate and FEC off (AETHER_ADAPTIVE=off)");
    }
    let reason = loop {
        tokio::select! {
            f = rx.recv() => {
                let Some((f, convert_done)) = f else {
                    let reason = "the video stream on this computer stopped".to_string();
                    let _ = out_tx.send(Msg::Disconnect(pb::Disconnect { reason: reason.clone(), keep_session: false }));
                    break reason;
                };
                if overflowed.swap(false, Ordering::Relaxed) {
                    out.gate.resync();
                }
                // A queue that isn't draining means the link can't carry this rate: skip frames
                // (whole ones, until a keyframe) rather than let the delay build up. Adaptation
                // brings the rate down meanwhile.
                let queued = out.sender.queued_bytes();
                queue_min = Some(queue_min.map_or(queued, |q| q.min(queued)));
                let id = out.sender.next_frame_id();
                let t0 = clock::now_us();
                let r = match out.offer(&f, adapt.bps()) {
                    Ok(r) => r,
                    Err(e) => {
                        eprintln!("send: {e}");
                        break format!("send failed: {e}");
                    }
                };
                if r.began_skipping {
                    eprintln!("send: {:.0} ms of video still queued; skipping frames until the next keyframe", queued as f64 * 8000.0 / adapt.bps() as f64);
                }
                if r.too_large {
                    eprintln!("send: datagram too large for the path now; resyncing with a keyframe");
                }
                if r.ask_keyframe {
                    pipeline.request_keyframe();
                }
                if !r.sent {
                    window.skipped += 1;
                    continue;
                }
                if f.keyframe {
                    last_idr.store(id as u64, Ordering::Release);
                    last_idr_at = Some(Instant::now());
                }
                let dt = (clock::now_us() - t0) as i64;
                send_time.record_us(dt);
                window.send.record_us(dt);
                window.frames += 1;
                window.keyframes += f.keyframe as u64;
                window.bytes += f.data.len() as u64;
                window.encode.record_us(f.encode_done_us as i64 - convert_done as i64);
                window.capture_to_encoded.record_us(f.encode_done_us as i64 - f.capture_us as i64);
                if last_report.elapsed() >= Duration::from_secs(5) {
                    println!("  packetize+send {}", send_time.summary());
                    send_time.clear();
                    last_report = Instant::now();
                }
            }
            Some(ev) = events.recv() => match ev {
                ControlEvent::Stats(r) => {
                    host.tray.set_live(tray::Live {
                        mbps: r.mbps,
                        fps: r.fps,
                        latency_ms: r.end_to_end.as_ref().map(|t| t.p50_ms).unwrap_or(0.0),
                        target_mbps: adapt.bps() as f32 / 1e6,
                        max_mbps: bitrate as f32,
                        adaptive,
                    });
                    let counts = (r.frames_delivered, r.frames_recovered, r.frames_dropped);
                    if let Some((d, rc, dr)) = last_client {
                        let c = adapt::ClientSample {
                            delivered: counts.0.saturating_sub(d),
                            recovered: counts.1.saturating_sub(rc),
                            dropped: counts.2.saturating_sub(dr),
                        };
                        if adaptive {
                            let (b, f) = (adapt.bps(), adapt.fec());
                            if let Some(ch) = adapt.on_client(adapt_start.elapsed().as_millis() as u64, c) {
                                apply_adapt(&ch, b, f, &pipeline, &mut out.sender);
                            }
                        }
                        // Safety net: frames were lost and no keyframe went out for a second, so a
                        // request may have gone missing (older apps drop one sent within 50 ms of
                        // the last). Without one the picture stays broken.
                        if c.dropped > 0 && last_idr_at.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) {
                            println!("  {} frames lost on the device and no keyframe since: sending one", c.dropped);
                            pipeline.request_keyframe();
                        }
                    }
                    last_client = Some(counts);
                    let h = window.take(kf_requests.load(Ordering::Relaxed), audio_frames.load(Ordering::Relaxed), &adapt);
                    log.stats(Some(sessions::Client::from(&r)), h);
                    last_line = Instant::now();
                }
                ControlEvent::Bye(why) => break why,
                ControlEvent::Lost(why) => lost = Some(why),
            },
            _ = tick.tick() => {
                // The prompt was answered: start again on the device's own display (the app
                // reconnects by itself). Twice in a row, as prompts can follow each other.
                prompt_gone = if beside_prompt && host_platform::desktop::is_users() { prompt_gone + 1 } else { 0 };
                if prompt_gone >= 2 {
                    println!("  the prompt is gone: starting again on the device's own display");
                    let reason = "the video stream on this computer stopped".to_string();
                    let _ = out_tx.send(Msg::Disconnect(pb::Disconnect { reason: reason.clone(), keep_session: false }));
                    break reason;
                }
                // "Only this display": a game or app that reset the display layout can bring the
                // other monitors back. Turn them off again (a few times at most, then leave it).
                if let Some(name) = only_display.clone() {
                    // Off this task: it can take a moment, and video is waiting.
                    let checked = tokio::task::spawn_blocking(move || vdd::keep_only(&name)).await;
                    match checked.unwrap_or_else(|e| Err(e.into())) {
                        Ok(true) => {
                            only_errors = 0;
                            only_fixes += 1;
                            println!("  display: another monitor came back on; turned it off again");
                            if only_fixes >= 5 {
                                println!("  display: it keeps coming back; leaving the layout as it is");
                                only_display = None;
                            }
                        }
                        Ok(false) => only_errors = 0,
                        // Mid-change, or Windows refuses for now: keep looking, say so once.
                        Err(e) => {
                            only_errors += 1;
                            if only_errors == 4 {
                                println!("  display: can't turn the other monitors off yet ({e:#}); still trying");
                            }
                        }
                    }
                }
                // A client that sends no stats (older app): still log the host's side.
                if last_line.elapsed() >= Duration::from_millis(2500) {
                    let h = window.take(kf_requests.load(Ordering::Relaxed), audio_frames.load(Ordering::Relaxed), &adapt);
                    log.stats(None, h);
                    last_line = Instant::now();
                }
            }
            _ = adapt_tick.tick() => {
                let p = conn.stats().path;
                let s = adapt::PathSample {
                    queued_bytes: queue_min.take().unwrap_or_else(|| out.sender.queued_bytes()),
                    rtt_ms: p.rtt.as_secs_f64() * 1000.0,
                    min_rtt_ms: p.min_rtt.as_secs_f64() * 1000.0,
                    sent_packets: p.sent_packets.saturating_sub(last_path.sent_packets),
                    lost_packets: p.lost_packets.saturating_sub(last_path.lost_packets),
                };
                last_path = p;
                window.rtt_ms = s.rtt_ms as f32;
                window.sent_packets += s.sent_packets;
                window.lost_packets += s.lost_packets;
                if adaptive {
                    let (b, f) = (adapt.bps(), adapt.fec());
                    if let Some(ch) = adapt.on_path(adapt_start.elapsed().as_millis() as u64, s) {
                        apply_adapt(&ch, b, f, &pipeline, &mut out.sender);
                    }
                }
                // Frames were skipped and the screen has gone still since: no next frame will
                // ask for the keyframe that repairs the picture.
                if overflowed.swap(false, Ordering::Relaxed) {
                    out.gate.resync();
                }
                if out.tick(adapt.bps()) {
                    pipeline.request_keyframe();
                }
            }
            // The screen went still: send its last frame again, in case it was lost.
            _ = tokio::time::sleep_until(out.repeat_at().unwrap_or_else(Instant::now).into()), if out.repeat_at().is_some() => out.repeat(),
            e = conn.closed() => break lost.take().unwrap_or_else(|| format!("connection closed: {e}")),
            _ = cancel.notify.notified() => {
                let why = cancel.reason.lock().unwrap().clone();
                println!("  {name}: {why}");
                let _ = out_tx.send(Msg::Disconnect(pb::Disconnect { reason: why.clone(), keep_session: false }));
                break why;
            }
        }
    };
    control.abort();
    wc_task.abort();
    uni.abort();
    if let Some(c) = clipboard {
        c.abort();
    }
    if let Some(cb) = &host.clipboard {
        cb.set_listener(None);
    }
    drop(out_tx);
    let _ = tokio::time::timeout(Duration::from_millis(500), writer).await; // the goodbye goes out
    drop(audio);
    drop(pipeline);
    if let Some(vd) = virtual_display {
        // Restoring the user's monitors blocks for a moment.
        let _ = tokio::task::spawn_blocking(move || drop(vd)).await;
    }
    let log_path = log.path.clone();
    let s = log.finish(&reason);
    let f = |k: &str| s.figures.get(k).map(|v| format!("{:.1}", v.median)).unwrap_or_else(|| "-".into());
    println!(
        "  session {:.0} s: fps {} | total {} ms (host {}, network {}, decode {}, queue {}, render {}) | dropped {} | log {}",
        s.duration_s, f("fps"), f("total"), f("host"), f("network"), f("decode"), f("queue"), f("render"), s.frames_dropped, log_path.display()
    );
    Ok(reason)
}

/// Announce the audio stream and start WASAPI loopback capture; every 5 ms frame goes out as an
/// audio datagram straight from the capture thread. Audio is optional: on failure, log and stream
/// video only.
async fn start_audio(
    send: &mut aether_host_core::quinn::SendStream,
    conn: &aether_host_core::quinn::Connection,
    frames: Arc<AtomicU64>,
) -> Option<host_platform::audio::AudioCapture> {
    use host_platform::audio::AudioCapture;
    let ac = pb::AudioConfig { sample_rate: 48_000, channels: 2, frame_ms: 5 };
    if let Err(e) = ctl::write(send, Msg::AudioConfig(ac)).await {
        println!("  audio off: {e:#}");
        return None;
    }
    let mut sender = aether_host_core::sender::AudioSender::new(conn.clone());
    let sink: host_platform::audio::FrameSink = Box::new(move |ts, pcm| {
        if sender.send(ts, pcm).is_ok() {
            frames.fetch_add(1, Ordering::Relaxed);
        } // only fails once the connection is gone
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

/// Start watching the PC clipboard (once per host process). Clipboard sharing is optional.
fn start_clipboard() -> Option<Arc<dyn HostClipboard>> {
    match host_platform::clipboard::WinClipboard::start() {
        Ok(c) => Some(c),
        Err(e) => {
            println!("clipboard sharing unavailable: {e:#}");
            None
        }
    }
}

/// Clipboard traffic for one session.
enum ClipEvent {
    /// The device turned sharing on or off (`ClipboardMode`).
    Mode { on: bool, files: bool },
    /// Another app on the PC changed the clipboard (empty: to something we cannot share).
    Local(Vec<ClipItem>),
    /// The device's clipboard.
    Remote(pb::Clipboard),
}

/// Moves clipboard content between the PC and the device for one session. Clipboard reads and
/// writes run on the clipboard thread (via blocking tasks), never on the media or input paths.
async fn clipboard_sync(
    cb: Arc<dyn HostClipboard>,
    files: Arc<files::Files>,
    device: Option<[u8; 32]>,
    conn: aether_host_core::quinn::Connection,
    out: tokio::sync::mpsc::UnboundedSender<Msg>,
    tx: tokio::sync::mpsc::UnboundedSender<ClipEvent>,
    mut rx: tokio::sync::mpsc::UnboundedReceiver<ClipEvent>,
) {
    let mut guard = EchoGuard::default();
    let mut enabled = false;
    let mut wants_files = false;
    let mut seq = 0u64;
    let mut newest_remote = 0u64;
    let send = |items: Vec<ClipItem>, seq: &mut u64| {
        if !clip::sendable(&items) {
            println!("  clipboard → device skipped: {} is over the 32 MB limit", clip::describe(&items));
            return;
        }
        *seq += 1;
        println!("  clipboard → device: {}", clip::describe(&items));
        let (conn, msg) = (conn.clone(), Msg::Clipboard(clip::message(*seq, items)));
        // Own stream per copy; a big image takes as long as it takes without holding anything up.
        tokio::spawn(async move {
            if let Err(e) = ctl::write_uni(&conn, msg).await {
                println!("  clipboard → device failed: {e:#}");
            }
        });
    };
    while let Some(ev) = rx.recv().await {
        match ev {
            ClipEvent::Mode { on, files } if on == enabled => wants_files = files,
            ClipEvent::Mode { on, files } => {
                wants_files = files;
                enabled = on;
                guard.forget();
                if !on {
                    cb.set_listener(None);
                    println!("  clipboard sharing off");
                    continue;
                }
                let t = tx.clone();
                cb.set_listener(Some(Box::new(move |items| {
                    let _ = t.send(ClipEvent::Local(items));
                })));
                // What is on the clipboard now, so the device's first paste already has it.
                let c = cb.clone();
                match tokio::task::spawn_blocking(move || c.read()).await {
                    Ok(Ok(items)) if !items.is_empty() => {
                        guard.should_send(&items);
                        send(items, &mut seq);
                    }
                    Ok(Err(e)) => println!("  clipboard sharing on; PC clipboard not readable now: {e:#}"),
                    _ => println!("  clipboard sharing on"),
                }
            }
            ClipEvent::Local(items) if !enabled => drop(items),
            ClipEvent::Local(items) => {
                // Files are only offered: the device fetches those its owner wants.
                if let Some(device) = device.filter(|_| wants_files) {
                    let (cb, files) = (cb.clone(), files.clone());
                    if let Ok(Some(o)) = tokio::task::spawn_blocking(move || files.copied(device, &cb.files())).await {
                        println!("  {} copied file(s) offered to the device", o.items.len());
                        let _ = out.send(Msg::FilesOffer(o));
                    }
                }
                if items.is_empty() {
                    guard.forget(); // something unshareable
                    continue;
                }
                if guard.should_send(&items) {
                    send(items, &mut seq);
                }
            }
            ClipEvent::Remote(c) => {
                if c.seq <= newest_remote && newest_remote != 0 {
                    continue; // a newer copy already arrived
                }
                newest_remote = c.seq;
                let ok = if !enabled || !clip::sendable(&c.items) {
                    println!("  clipboard from device ignored ({})", if enabled { "too large" } else { "sharing is off" });
                    false
                } else if !guard.is_new(&c.items) {
                    true // the PC clipboard holds exactly this already
                } else {
                    let (c2, items) = (cb.clone(), c.items.clone());
                    match tokio::task::spawn_blocking(move || c2.write(&items)).await {
                        Ok(Ok(())) => {
                            println!("  clipboard ← device: {}", clip::describe(&c.items));
                            guard.remember(&c.items);
                            true
                        }
                        Ok(Err(e)) => {
                            println!("  clipboard ← device not set: {e:#}");
                            false
                        }
                        Err(_) => false,
                    }
                };
                let _ = out.send(Msg::ClipboardAck(pb::ClipboardAck { seq: c.seq, ok }));
            }
        }
    }
}

fn inject(inj: &mut input::Injector, e: pb::input_event::Event) {
    use pb::input_event::Event as E;
    match e {
        E::Key(k) if !k.text.is_empty() => inj.text(&k.text),
        E::Key(k) => inj.key(k.hid_usage, k.down),
        E::PointerMove(m) if m.relative => inj.move_rel(m.x, m.y),
        E::PointerMove(m) => inj.move_abs(m.x, m.y),
        E::PointerButton(b) => inj.button(b.button, b.down),
        // Points → wheel units (120 per notch ≈ 40 pt of scrolling).
        // The Mac takes points and the momentum flag (trackpad phases); Windows wheel units.
        #[cfg(target_os = "macos")]
        E::Scroll(s) => inj.scroll_points(s.dx, s.dy, s.momentum, s.fingers),
        #[cfg(not(target_os = "macos"))]
        E::Scroll(s) => inj.scroll((s.dx * 3.0).round() as i32, (s.dy * 3.0).round() as i32),
        E::Pencil(p) => inj.pen(&p),
        E::Gamepad(g) => inj.gamepad(g),
        E::Touch(t) => inj.touch(&t),
        #[cfg(target_os = "macos")]
        E::Pinch(p) => inj.pinch(p.phase, p.magnification),
        #[cfg(not(target_os = "macos"))]
        E::Pinch(_) => {}
    }
}

fn focus_message(f: host_platform::text_focus::Focus, caret_only: bool) -> pb::TextFocus {
    let caret = f.caret.map(|[x, y, width, height]| pb::Caret { x, y, width, height });
    pb::TextFocus { editable: f.editable, caret_only, secure: f.secure, caret }
}

/// Can this computer stream 4:4:4? AMD's HEVC encoder has none.
fn full_chroma() -> bool {
    #[cfg(target_os = "macos")]
    return host_platform::pipeline::full_chroma();
    #[cfg(not(target_os = "macos"))]
    false
}

#[cfg(windows)]
fn host_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows PC".into())
}

/// The Mac's name as Sharing settings show it ("Alex's MacBook Air").
#[cfg(target_os = "macos")]
fn host_name() -> String {
    std::process::Command::new("/usr/sbin/scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "Mac".into())
}

#[cfg(windows)]
const HOST_OS: &str = "Windows";
#[cfg(windows)]
const COMPUTER: &str = "PC";
#[cfg(target_os = "macos")]
const HOST_OS: &str = "macOS";
#[cfg(target_os = "macos")]
const COMPUTER: &str = "Mac";

/// How long a denied device waits before it may ask again (no prompt spam).
const DENIED_COOLDOWN: Duration = Duration::from_secs(30);
/// How long the PC's prompt waits for an answer.
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(120);
/// This many denied or unanswered prompts within `STRIKE_WINDOW` stop new pairing requests for
/// `STRIKE_WINDOW`, so a stranger cannot keep a prompt on the PC's screen.
const STRIKE_LIMIT: usize = 3;
const STRIKE_WINDOW: Duration = Duration::from_secs(600);

impl Host {
    /// Record a denied or unanswered prompt; the third within the window starts the lockout.
    fn pair_strike(&self) {
        let mut s = self.strikes.lock().unwrap();
        s.recent.retain(|at| at.elapsed() < STRIKE_WINDOW);
        s.recent.push(Instant::now());
        if s.recent.len() >= STRIKE_LIMIT {
            s.recent.clear();
            s.locked_until = Some(Instant::now() + STRIKE_WINDOW);
            println!("pairing: too many denied or unanswered requests; refusing new ones for 10 minutes");
        }
    }
}

/// Ask someone at the PC to approve a device that is not paired yet. `Ok` once approved (the
/// device is on the list and has been told); `Err(reason for the device)` otherwise.
async fn pair(
    conn: &aether_host_core::quinn::Connection,
    send: &mut aether_host_core::quinn::SendStream,
    recv: &mut aether_host_core::quinn::RecvStream,
    host: &Host,
    device: Option<[u8; 32]>,
    name: &str,
    os: &str,
) -> std::result::Result<(), String> {
    let Some(fp) = device else {
        return Err(format!("This version of Zephyr is too old to pair safely with this {COMPUTER}. Update Zephyr, then connect again."));
    };
    let ip = conn.remote_address().ip().to_canonical();
    {
        let mut s = host.strikes.lock().unwrap();
        if s.locked_until.is_some_and(|t| Instant::now() < t) {
            return Err("This PC is not accepting new pairing requests right now. Try again later.".into());
        }
        s.locked_until = None;
    }
    {
        let mut denied = host.denied.lock().unwrap();
        denied.retain(|_, at| at.elapsed() < DENIED_COOLDOWN);
        let mut denied_ips = host.denied_ips.lock().unwrap();
        denied_ips.retain(|_, at| at.elapsed() < DENIED_COOLDOWN);
        if denied.contains_key(&fp) || denied_ips.contains_key(&ip) {
            return Err("The PC denied this device a moment ago. Try again in half a minute.".into());
        }
    }
    if host.pairing.swap(true, Ordering::SeqCst) {
        return Err(format!("Another device is waiting for approval on the {COMPUTER}. Try again in a moment."));
    }
    struct Busy<'a>(&'a AtomicBool);
    impl Drop for Busy<'_> {
        fn drop(&mut self) {
            self.0.store(false, Ordering::SeqCst);
        }
    }
    let _busy = Busy(&host.pairing);

    let code = aether_host_core::pairing::as_host(send, recv, &host.fingerprint, &fp).await.map_err(|e| e.to_string())?;
    println!(
        "{} {name} ({os}) from {} asks to pair: code {code}, device key {}",
        host_platform::sys::local_time_string(),
        conn.remote_address(),
        &transport::fingerprint_hex(&fp)[..16]
    );
    host.tray.toast(&format!("{name} wants to connect"), &format!("Pairing code {code}. Approve or deny it on this {COMPUTER}."));

    let (tx, rx) = tokio::sync::oneshot::channel();
    let from = conn.remote_address().ip().to_canonical().to_string();
    let prompt = pairing::ApprovalPrompt::show(name, os, &from, &code, move |yes| {
        let _ = tx.send(yes);
    });
    let approved = tokio::select! {
        a = rx => a.unwrap_or(false),
        _ = conn.closed() => {
            println!("{name} gave up waiting for approval");
            prompt.close();
            return Err("cancelled".into());
        }
        _ = tokio::time::sleep(APPROVAL_TIMEOUT) => {
            prompt.close();
            host.pair_strike();
            return Err(format!("Nobody approved this device on the {COMPUTER} in time."));
        }
    };
    if !approved {
        host.denied.lock().unwrap().insert(fp, Instant::now());
        host.denied_ips.lock().unwrap().insert(ip, Instant::now());
        host.pair_strike();
        return Err("The PC denied this device.".into());
    }
    pairing::Allowlist::host().add(&fp, name, os).map_err(|e| format!("The PC could not save the pairing: {e}"))?;
    println!("{name} paired (key {})", &transport::fingerprint_hex(&fp)[..16]);
    let accepted = pb::PairResponse { accepted: true, host_spki_sha256: host.fingerprint.to_vec(), ..Default::default() };
    ctl::write(send, Msg::PairResponse(accepted)).await.map_err(|e| e.to_string())
}

fn host_info() -> pb::HostInfo {
    pb::HostInfo {
        name: host_name(),
        os: HOST_OS.into(),
        addresses: addrs::list()
            .into_iter()
            .map(|a| pb::HostAddress { ip: a.ip.to_string(), kind: a.kind.as_str().into(), interface: a.interface, mac: a.mac.unwrap_or_default() })
            .collect(),
        displays: display::peek()
            .unwrap_or_default()
            .into_iter()
            .map(|d| pb::Display { id: d.index as u32, name: d.device_name, width: d.width, height: d.height, refresh_hz: d.refresh_hz, primary: d.x == 0 && d.y == 0, is_virtual: false })
            .collect(),
        text_input: true,
        text_focus: true,
        files: true,
        pen: true,
        touch: cfg!(windows),
        caret: true,
        full_chroma: full_chroma(),
        scale: cfg!(windows),
        live_scale: cfg!(windows),
        sign_in: sign_in::available(),
        gamepads: if host_platform::pads::available() { aether_host_core::pads::MOST } else { 0 },
        virtual_display: vdd::available(),
        paired: false,
        session_device: String::new(),
    }
}

/// Test receiver state, filled on the client core's network thread.
#[derive(Default)]
struct RecvState {
    offer: Option<pb::FilesOffer>,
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
    /// Since the last synthetic StatsReport sent to the host.
    rep_enc: Stage,
    rep_net: Stage,
    rep_total: Stage,
    quiet: bool,
    write_error: Option<String>,
    audio: RecvAudio,
    /// Clipboard messages and acks from the host (--test-clipboard).
    clips: Vec<pb::Clipboard>,
    acks: Vec<(u64, bool)>,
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
                0 => { s.enc.record_us(v); s.all_enc.record_us(v); s.rep_enc.record_us(v) }
                1 => { s.net.record_us(v); s.all_net.record_us(v); s.rep_net.record_us(v) }
                _ => { s.total.record_us(v); s.all_total.record_us(v); s.rep_total.record_us(v) }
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

    fn clipboard(&mut self, clip: pb::Clipboard) {
        self.0.lock().unwrap().clips.push(clip);
    }

    fn clipboard_ack(&mut self, seq: u64, ok: bool) {
        self.0.lock().unwrap().acks.push((seq, ok));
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
                println!("stream: {}×{} @ {} fps{}, {} kbit/s, FEC {}%", vc.width, vc.height, vc.fps, if vc.full_chroma { " 4:4:4" } else { "" }, vc.bitrate_kbps, vc.fec_percent);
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
            aether_client::Event::Rumble(i, strong, weak) => println!("controller {} shakes: {strong:.2} {weak:.2}", i + 1),
            aether_client::Event::WindowsCursor(on) => {
                if !s.quiet { println!("windows draws the cursor: {on}"); }
            }
            aether_client::Event::FilesOffer(o) => {
                println!("{} file(s) copied on the host", o.items.len());
                s.offer = Some(o);
            }
            aether_client::Event::Stalled(on) => println!("{}", if on { "nothing arrives from the host any more" } else { "the host is back" }),
            aether_client::Event::PointerTopEdge => {
                if !s.quiet { println!("pointer pushed past the top edge"); }
            }
            aether_client::Event::LockScreen(l) => println!("lock screen: locked {}, refused {}", l.locked, l.refused),
            aether_client::Event::TextFocus(t) => {
                if !s.quiet { println!("text field focused: {t:?}"); }
            }
            aether_client::Event::Pairing { code } => {
                println!("not paired yet: the computer is asking for approval. Pairing code {code}");
            }
            aether_client::Event::Closed { host_key_changed: Some(seen), reason, .. } => {
                println!("HOST KEY CHANGED: {}", transport::fingerprint_hex(&seen));
                s.closed = Some(reason);
            }
            aether_client::Event::Closed { reason, error, .. } => {
                if error { s.closed = Some(reason); }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn recv(addr: SocketAddr, device: DeviceArgs, display: u32, seconds: u64, out: Option<PathBuf>, loss: Option<LossSim>, quiet: bool, mode: aether_client::Mode, test_input: (bool, bool, bool), audio_out: Option<PathBuf>, test_clipboard: bool, send: Vec<PathBuf>, fetch: Option<PathBuf>) -> Result<()> {
    let transfers = if send.is_empty() && fetch.is_none() { None } else { Some(open_files(addr, &device)?) };
    let file = out.as_ref().map(std::fs::File::create).transpose()?.map(std::io::BufWriter::new);
    let state = Arc::new(Mutex::new(RecvState { file, quiet, stall_us: u64::MAX, audio: RecvAudio { keep: audio_out.is_some(), ..Default::default() }, ..Default::default() }));
    let cfg = aether_client::Config {
        addr: addr.to_string(),
        display,
        device_name: "aether-recv".into(),
        os: "Windows test receiver".into(),
        loss,
        mode,
        identity: device.identity()?,
        pin: device.pin()?,
    };
    let session = aether_client::Session::start(cfg, RecvHandler(state.clone()));
    let stop_reports = AtomicBool::new(false);
    let mut clip_result = None;
    std::thread::scope(|scope| -> Result<()> {
        // A synthetic StatsReport every second, as the iPad and iPhone apps send, so the host's
        // per-session log can be tested without a device. Decode/queue/render are 0 (nothing is
        // decoded here); "total" is capture → received.
        scope.spawn(|| {
            let mut prev = aether_client::Stats::default();
            let mut at = Instant::now();
            while !stop_reports.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(50));
                if at.elapsed() < Duration::from_secs(1) {
                    continue;
                }
                let secs = at.elapsed().as_secs_f32();
                at = Instant::now();
                let report = {
                    let mut s = state.lock().unwrap();
                    let st = s.last_stats;
                    let t = |x: &mut Stage| {
                        let m = x.summary();
                        x.clear();
                        Some(pb::StageTiming { p50_ms: m.p50 as f32, p95_ms: m.p95 as f32 })
                    };
                    let r = pb::StatsReport {
                        host: t(&mut s.rep_enc),
                        network: t(&mut s.rep_net),
                        end_to_end: t(&mut s.rep_total),
                        decode: Some(pb::StageTiming::default()),
                        queue: Some(pb::StageTiming::default()),
                        render: Some(pb::StageTiming::default()),
                        rtt_ms: st.rtt_us as f32 / 1000.0,
                        fps: st.frames.saturating_sub(prev.frames) as f32 / secs,
                        mbps: st.bytes.saturating_sub(prev.bytes) as f32 * 8.0 / secs / 1e6,
                        width: st.width,
                        height: st.height,
                        refresh_hz: st.stream_fps,
                        frames_delivered: st.frames,
                        frames_dropped: st.dropped_frames,
                        frames_recovered: st.recovered_frames,
                        loss_percent: if st.datagrams > prev.datagrams {
                            st.sim_dropped.saturating_sub(prev.sim_dropped) as f32 * 100.0 / (st.datagrams - prev.datagrams) as f32
                        } else {
                            0.0
                        },
                        path: "test receiver".into(),
                        ..Default::default()
                    };
                    prev = st;
                    r
                };
                session.send(Msg::Stats(report));
            }
        });
        if test_clipboard {
            clip_result = Some(test_clipboard_both_ways(&session, &state));
        }
        if let Some((files, updates)) = &transfers {
            session.set_clipboard_enabled(fetch.is_some());
            scope.spawn(|| {
                std::thread::sleep(Duration::from_secs(3)); // the stream first
                start_sending(files, &send);
                let mut left = send.len();
                while !stop_reports.load(Ordering::Relaxed) {
                    if let (Some(dir), Some(o)) = (&fetch, state.lock().unwrap().offer.take()) {
                        for (i, item) in o.items.into_iter().enumerate() {
                            left += 1;
                            files.start(1000 + i as u64, aether_client::files::Job::Fetch { offer: o.seq, index: i as u32, item, dir: dir.clone() });
                        }
                    }
                    if let Ok(u) = updates.lock().unwrap().recv_timeout(Duration::from_millis(100)) {
                        left -= file_update(&u) as usize;
                    }
                    if left == 0 && fetch.is_none() {
                        break;
                    }
                }
            });
        }
        recv_body(&session, &state, seconds, test_input);
        stop_reports.store(true, Ordering::Relaxed);
        Ok(())
    })?;
    let st = session.stop();
    recv_report(st, &state, seconds, out, audio_out)?;
    match clip_result {
        Some(Err(e)) => bail!("clipboard test failed: {e:#}"),
        Some(Ok(())) => println!("CLIPBOARD ok"),
        None => {}
    }
    Ok(())
}

type FileUpdates = Mutex<std::sync::mpsc::Receiver<aether_client::files::Update>>;

fn open_files(addr: SocketAddr, device: &DeviceArgs) -> Result<(aether_client::files::Files, FileUpdates)> {
    let (tx, rx) = std::sync::mpsc::channel();
    let cfg = aether_client::files::Config { addr: addr.to_string(), device_name: "aether-recv".into(), identity: device.identity()?, pin: device.pin()? };
    let files = aether_client::files::Files::new(cfg, move |u| {
        let _ = tx.send(u);
    })?;
    Ok((files, Mutex::new(rx)))
}

fn start_sending(files: &aether_client::files::Files, paths: &[PathBuf]) {
    for (i, p) in paths.iter().enumerate() {
        let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
        files.start(i as u64, aether_client::files::Job::Send { path: p.clone(), name });
    }
}

/// Print it; true if that transfer is over.
fn file_update(u: &aether_client::files::Update) -> bool {
    use aether_client::files::State;
    static START: Mutex<Option<std::collections::HashMap<u64, Instant>>> = Mutex::new(None);
    let since = START.lock().unwrap().get_or_insert_default().entry(u.id).or_insert_with(Instant::now).elapsed().as_secs_f64();
    match u.state {
        State::Running => return false,
        State::Waiting => {
            println!("file {}: waiting at {} of {}: {}", u.id, u.done, u.total, u.text);
            return false;
        }
        State::Done => println!("file {}: done in {since:.2} s, {:.0} Mbit/s: {}", u.id, u.total as f64 * 8e-6 / since.max(1e-6), u.text),
        State::Failed => println!("file {}: FAILED at {} of {}: {}", u.id, u.done, u.total, u.text),
        State::Cancelled => println!("file {}: cancelled", u.id),
    }
    true
}

fn send_files(addr: SocketAddr, device: DeviceArgs, paths: Vec<PathBuf>) -> Result<()> {
    let (files, updates) = open_files(addr, &device)?;
    start_sending(&files, &paths);
    let (mut left, updates) = (paths.len(), updates.into_inner().unwrap());
    while left > 0 {
        left -= file_update(&updates.recv()?) as usize;
    }
    Ok(())
}

/// `--test-clipboard`: run against a host on this PC. Saves this PC's clipboard (text / image),
/// checks PC → device (set here, must arrive), device → PC (text, a PNG, 5 MB of text: each
/// acked and then on the clipboard, never echoed back), and restores the saved clipboard.
fn test_clipboard_both_ways(session: &aether_client::Session, state: &Arc<Mutex<RecvState>>) -> Result<()> {
    use host_platform::clipboard::{decode_png, encode_png, has_bitmap, WinClipboard};
    let pc = WinClipboard::start()?;
    let saved = pc.read()?;
    println!("clipboard test: saved this PC's clipboard ({})", clip::describe(&saved));
    let result = (|| -> Result<()> {
        let wait = |what: &str, ms: u64, f: &dyn Fn(&RecvState) -> bool| -> Result<()> {
            let until = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < until {
                if f(&state.lock().unwrap()) {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            bail!("timed out waiting for {what}")
        };
        let text_of = |c: &pb::Clipboard| clip::item(&c.items, clip::MIME_TEXT).map(|i| String::from_utf8_lossy(&i.data).into_owned());
        let nonce = clock::now_us();

        // Turning sharing on brings the PC's current clipboard (if there is anything shareable).
        wait("the stream to start", 5000, &|s| s.last_stats.width > 0 || s.stall_us != u64::MAX)?;
        session.set_clipboard_enabled(true);
        let initial = wait("the initial clipboard", 1500, &|s| !s.clips.is_empty());
        println!("clipboard test: on connect: {}", if initial.is_ok() { clip::describe(&state.lock().unwrap().clips[0].items) } else { "nothing (empty or unshareable)".into() });

        // PC → device: another app (this process) copies text.
        let t0 = Instant::now();
        let pc_text = format!("Aether PC → iPad {nonce}\r\nline two ✓");
        pc.write(&[clip::text(pc_text.clone())])?;
        wait("the PC's copy on the device", 3000, &|s| s.clips.iter().any(|c| text_of(c).as_deref() == Some(&pc_text.replace("\r\n", "\n"))))?;
        println!("clipboard test: PC → device text OK ({:.0} ms incl. 60 ms debounce)", t0.elapsed().as_secs_f64() * 1000.0);

        // PC → device: an image.
        let rgba: Vec<u8> = (0..32 * 24).flat_map(|i| [(i * 7) as u8, (i / 3) as u8, 200, 255]).collect();
        let png = encode_png(32, 24, &rgba, true)?;
        pc.write(&[clip::png(png.clone())])?;
        wait("the PC's image on the device", 3000, &|s| s.clips.iter().any(|c| clip::item(&c.items, clip::MIME_PNG).is_some_and(|i| i.data == png)))?;
        println!("clipboard test: PC → device image OK");

        let mut seq = 1000u64;
        let mut device_to_pc = |items: Vec<ClipItem>, what: &str| -> Result<Duration> {
            seq += 1;
            let s = seq;
            let n = state.lock().unwrap().clips.len();
            let t0 = Instant::now();
            if !session.send_clipboard(pb::Clipboard { seq: s, items }) {
                bail!("{what}: refused by the client core");
            }
            wait(&format!("the host's ack for {what}"), 5000, &|st| st.acks.iter().any(|a| a.0 == s))?;
            let rtt = t0.elapsed();
            if !state.lock().unwrap().acks.iter().any(|a| *a == (s, true)) {
                bail!("{what}: host could not set the clipboard");
            }
            // The host's own write must not come back as a "PC change".
            std::thread::sleep(Duration::from_millis(400));
            if state.lock().unwrap().clips.len() != n {
                bail!("{what}: echoed back to the device");
            }
            Ok(rtt)
        };

        // Device → PC: text.
        let dev_text = format!("Aether iPad → PC {nonce}\nGrüße 👋");
        let rtt = device_to_pc(vec![clip::text(dev_text.clone())], "text")?;
        let now = pc.read()?;
        let got = clip::item(&now, clip::MIME_TEXT).map(|i| String::from_utf8_lossy(&i.data).into_owned());
        if got.as_deref() != Some(dev_text.as_str()) {
            bail!("device text not on the PC clipboard (found {got:?})");
        }
        println!("clipboard test: device → PC text OK (ack after {:.1} ms)", rtt.as_secs_f64() * 1000.0);

        // Device → PC: a PNG, which must be on the clipboard as PNG (and CF_DIB for other apps).
        let rgba: Vec<u8> = (0..16 * 16).flat_map(|i| [255, (i * 16) as u8, 0, 255]).collect();
        let png = encode_png(16, 16, &rgba, true)?;
        let rtt = device_to_pc(vec![clip::png(png.clone())], "image")?;
        let now = pc.read()?;
        let img = clip::item(&now, clip::MIME_PNG).ok_or_else(|| anyhow::anyhow!("no image on the PC clipboard"))?;
        if decode_png(&img.data)?.2 != rgba {
            bail!("the PC clipboard image differs");
        }
        if !has_bitmap() {
            bail!("the image is not on the clipboard as a bitmap (CF_DIB) too");
        }
        println!("clipboard test: device → PC image OK (ack after {:.1} ms)", rtt.as_secs_f64() * 1000.0);

        // Device → PC: 5 MB of text (big transfers must not need anything special).
        let big: String = (0..5 * 1024 * 1024 / 64).map(|i| format!("{i:08} the quick brown fox jumps over the lazy dog, Aether\n")).collect();
        let rtt = device_to_pc(vec![clip::text(big.clone())], "5 MB of text")?;
        let now = pc.read()?;
        if clip::item(&now, clip::MIME_TEXT).map(|i| i.data.len()) != Some(big.len()) {
            bail!("the 5 MB text did not arrive whole");
        }
        println!("clipboard test: device → PC {:.1} MB text OK (ack after {:.0} ms)", big.len() as f64 / 1048576.0, rtt.as_secs_f64() * 1000.0);

        // Over the cap: refused locally, never sent.
        if session.send_clipboard(pb::Clipboard { seq: 99_999, items: vec![clip::png(vec![0; clip::MAX_CLIPBOARD_BYTES + 1])] }) {
            bail!("a 32 MB+ clipboard was accepted");
        }
        println!("clipboard test: over 32 MB refused OK");
        Ok(())
    })();
    // Put the user's clipboard back (what can be shared: text and image).
    if !saved.is_empty() {
        pc.write(&saved)?;
        println!("clipboard test: restored the PC's clipboard");
    }
    result
}

/// Optional input test, then wait out the session (or until it fails).
fn recv_body(session: &aether_client::Session, state: &Arc<Mutex<RecvState>>, seconds: u64, (test_input, test_pen, ask_caret): (bool, bool, bool)) {
    if test_pen {
        use aether_protocol::control::pb::input_event::Event as E;
        let send = |e| {
            session.send(Msg::Input(pb::InputEvent { client_ts_us: 0, event: Some(e) }));
            std::thread::sleep(Duration::from_millis(4));
        };
        std::thread::sleep(Duration::from_secs(2));
        for stroke in 0..3 {
            for i in 0..=250 {
                let t = i as f32 / 250.0;
                // A quarter of the way hovering, then drawing, leaning further and further right.
                let hovering = i < 50;
                let phase = if i == 50 { 0 } else if i == 250 { 2 } else { 1 };
                send(E::Pencil(pb::Pencil { phase, hovering, x: 0.4 + 0.2 * t, y: 0.4 + 0.1 * stroke as f32, pressure: if hovering { 0.0 } else { t }, altitude: 1.5 - t, azimuth: 0.0, roll: t, hover_z: 0.5 }));
                if i % 10 == 0 {
                    send(E::Gamepad(pb::Gamepad { buttons: 0x1000, lx: t, rt: t, ..Default::default() }));
                }
            }
        }
        send(E::Gamepad(pb::Gamepad { gone: true, ..Default::default() }));
    }
    if test_input {
        std::thread::sleep(Duration::from_secs(2));
        use aether_protocol::control::pb::input_event::Event as E;
        session.send(Msg::Input(pb::InputEvent { client_ts_us: 0, event: Some(E::PointerMove(pb::PointerMove { relative: false, x: 0.5, y: 0.5 })) }));
        // Host-drawn cursor, swept fast in a circle (cursor ghosting / latency test).
        session.send(Msg::CursorMode(pb::CursorMode { host_draws: true, windows_draws: false }));
        std::thread::sleep(Duration::from_millis(500));
        let until = Instant::now() + Duration::from_secs(seconds.saturating_sub(4));
        let t0 = Instant::now();
        while Instant::now() < until {
            let a = t0.elapsed().as_secs_f32() * std::f32::consts::TAU * 1.5;
            let (x, y) = (0.5 + 0.3 * a.cos(), 0.5 + 0.3 * a.sin());
            session.send(Msg::Input(pb::InputEvent { client_ts_us: 0, event: Some(E::PointerMove(pb::PointerMove { relative: false, x, y })) }));
            std::thread::sleep(Duration::from_millis(4));
        }
    }
    // Stop early if the session dies (host gone, connect failure).
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut asked = Instant::now();
    while Instant::now() < deadline && state.lock().unwrap().closed.is_none() {
        std::thread::sleep(Duration::from_millis(50));
        if ask_caret && asked.elapsed() > Duration::from_secs(1) {
            asked = Instant::now();
            session.send(Msg::TextFocus(pb::TextFocus { caret_only: true, ..Default::default() }));
        }
    }
}

fn recv_report(st: aether_client::Stats, state: &Arc<Mutex<RecvState>>, seconds: u64, out: Option<PathBuf>, audio_out: Option<PathBuf>) -> Result<()> {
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
    let sound = s.audio.latency.summary();
    println!(
        "RESULT fps={:.1} mbps={:.1} p50={:.2} p95={:.2} p99={:.2} recovered={} dropped={} kf_req={} stalls={} simloss={:.2} sound_lost={} sound_late={:.2}",
        st.frames as f64 / seconds as f64, st.bytes as f64 * 8.0 / seconds as f64 / 1e6, t.p50, t.p95, t.p99,
        st.recovered_frames, st.dropped_frames, st.keyframe_requests, s.stalls,
        st.sim_dropped as f64 * 100.0 / (st.datagrams + st.sim_dropped).max(1) as f64,
        s.audio.lost, sound.max - sound.p50 // how much later than usual the latest piece came: what a buffer has to bridge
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