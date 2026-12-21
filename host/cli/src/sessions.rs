//! Per-session performance logs: one JSONL file per session in `<data dir>\sessions`
//! (`%ProgramData%\Aether\sessions` for the service / elevated host), named
//! `YYYYMMDD-HHMMSS-<device>.jsonl`:
//!
//! * `{"type":"session",…}`  header: time, device, client address, requested and actual mode,
//!   codec, bitrate, FEC, virtual display
//! * `{"type":"stats",…}`    once a second: the client's `StatsReport` (`client`, absent if the
//!   client sends none) merged with the host's own figures for the same second (`host`)
//! * `{"type":"summary",…}`  on disconnect: duration, median / p95 of the main figures, drops,
//!   why it ended
//!
//! `aether-host sessions` prints a table of recent sessions from these files.

use aether_protocol::control::pb;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Newest session files kept.
const KEEP: usize = 10;

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct Header {
    pub time: String,
    pub device: String,
    pub os: String,
    pub client: String,
    pub requested: Requested,
    pub actual: Actual,
    pub codec: String,
    pub bitrate_mbps: u64,
    pub bitrate_auto: bool,
    pub fec_percent: u32,
    pub fec_min: usize,
    pub host_version: String,
    pub service: bool,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct Requested {
    pub display: u32,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub virtual_display: bool,
    pub only_display: bool,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct Actual {
    pub display: usize,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub virtual_display: bool,
    pub only_display: bool,
}

/// The client's report for one second (milliseconds unless noted).
#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct Client {
    pub total_p50: f32,
    pub total_p95: f32,
    pub host_p50: f32,
    pub host_p95: f32,
    pub network_p50: f32,
    pub network_p95: f32,
    pub decode_p50: f32,
    pub decode_p95: f32,
    pub queue_p50: f32,
    pub queue_p95: f32,
    pub render_p50: f32,
    pub render_p95: f32,
    pub rtt_ms: f32,
    pub rtt_var_ms: f32,
    pub fps: f32,
    pub mbps: f32,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub frames_delivered: u64,
    pub frames_dropped: u64,
    pub frames_recovered: u64,
    pub loss_percent: f32,
    pub audio_buffer_ms: f32,
    pub audio_underruns: u32,
    pub path: String,
}

impl From<&pb::StatsReport> for Client {
    fn from(r: &pb::StatsReport) -> Client {
        let t = |s: &Option<pb::StageTiming>| s.as_ref().map(|s| (s.p50_ms, s.p95_ms)).unwrap_or_default();
        let (total_p50, total_p95) = t(&r.end_to_end);
        let (host_p50, host_p95) = t(&r.host);
        let (network_p50, network_p95) = t(&r.network);
        let (decode_p50, decode_p95) = t(&r.decode);
        let (queue_p50, queue_p95) = t(&r.queue);
        let (render_p50, render_p95) = t(&r.render);
        Client {
            total_p50,
            total_p95,
            host_p50,
            host_p95,
            network_p50,
            network_p95,
            decode_p50,
            decode_p95,
            queue_p50,
            queue_p95,
            render_p50,
            render_p95,
            rtt_ms: r.rtt_ms,
            rtt_var_ms: r.rtt_var_ms,
            fps: r.fps,
            mbps: r.mbps,
            width: r.width,
            height: r.height,
            refresh_hz: r.refresh_hz,
            frames_delivered: r.frames_delivered,
            frames_dropped: r.frames_dropped,
            frames_recovered: r.frames_recovered,
            loss_percent: r.loss_percent,
            audio_buffer_ms: r.audio_buffer_ms,
            audio_underruns: r.audio_underruns,
            path: r.path.clone(),
        }
    }
}

/// The host's own figures over the same window (normally one second).
#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct HostSecond {
    /// Window length, seconds.
    pub secs: f32,
    pub frames_encoded: u64,
    pub keyframes: u64,
    /// Converted → encoded (AMF), ms.
    pub encode_p50: f32,
    pub encode_p95: f32,
    /// Presented → encoded (capture + convert + encode), ms.
    pub capture_to_encoded_p50: f32,
    pub capture_to_encoded_p95: f32,
    /// Packetize + FEC + hand to QUIC, ms.
    pub send_p50: f32,
    /// Encoded video, Mbit/s (before FEC and packet overhead).
    pub video_mbps: f32,
    pub keyframe_requests: u64,
    pub audio_frames: u64,
    /// Adaptive bitrate and FEC at the end of the window.
    pub target_mbps: f32,
    pub fec_percent: u32,
    /// Frames not sent because the send queue was too deep (until the next keyframe).
    pub frames_skipped: u64,
    /// The QUIC path as the host sees it: smoothed round trip, packets sent and lost.
    pub rtt_ms: f32,
    pub sent_packets: u64,
    pub lost_packets: u64,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct StatsLine {
    /// Seconds since the session started.
    pub t: f32,
    pub client: Option<Client>,
    pub host: HostSecond,
}

#[derive(Serialize, Deserialize, Default, Clone, Copy, Debug)]
pub struct Spread {
    pub median: f32,
    pub p95: f32,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct Summary {
    pub duration_s: f32,
    pub reason: String,
    pub seconds_reported: usize,
    pub path: String,
    /// Median and p95 over the per-second values: fps, mbps, total (end-to-end p50), total_p95,
    /// host, network, decode, queue, render, rtt (client); encode, capture_to_encoded, host_fps
    /// (host).
    pub figures: BTreeMap<String, Spread>,
    pub frames_encoded: u64,
    pub frames_delivered: u64,
    pub frames_dropped: u64,
    pub frames_recovered: u64,
    pub keyframe_requests: u64,
    pub audio_underruns: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Line {
    Session(Header),
    Stats(StatsLine),
    Summary(Summary),
}

fn spread(mut v: Vec<f32>) -> Option<Spread> {
    v.retain(|x| x.is_finite());
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let at = |p: f32| v[((v.len() - 1) as f32 * p).round() as usize];
    Some(Spread { median: at(0.5), p95: at(0.95) })
}

/// A counter reported every second: cumulative (never decreases) → last value, else the sum.
fn total(v: impl Iterator<Item = u64> + Clone) -> u64 {
    let cumulative = v.clone().zip(v.clone().skip(1)).all(|(a, b)| b >= a);
    if cumulative { v.last().unwrap_or(0) } else { v.sum() }
}

pub fn summarize(lines: &[StatsLine], duration_s: f32, reason: &str) -> Summary {
    let clients: Vec<&Client> = lines.iter().filter_map(|l| l.client.as_ref()).collect();
    let mut figures = BTreeMap::new();
    // Seconds where the client saw no frames say nothing about latency.
    let live: Vec<&Client> = clients.iter().copied().filter(|c| c.fps > 0.0).collect();
    let c = |f: fn(&Client) -> f32| live.iter().map(|c| f(c)).filter(|v| *v > 0.0).collect::<Vec<_>>();
    for (name, v) in [
        ("fps", clients.iter().map(|c| c.fps).collect::<Vec<_>>()),
        ("mbps", clients.iter().map(|c| c.mbps).collect()),
        ("total", c(|c| c.total_p50)),
        ("total_p95", c(|c| c.total_p95)),
        ("host", c(|c| c.host_p50)),
        ("network", c(|c| c.network_p50)),
        ("decode", c(|c| c.decode_p50)),
        ("queue", c(|c| c.queue_p50)),
        ("render", c(|c| c.render_p50)),
        ("rtt", c(|c| c.rtt_ms)),
        ("encode", lines.iter().filter(|l| l.host.frames_encoded > 0).map(|l| l.host.encode_p50).collect()),
        ("capture_to_encoded", lines.iter().filter(|l| l.host.frames_encoded > 0).map(|l| l.host.capture_to_encoded_p50).collect()),
        ("host_fps", lines.iter().filter(|l| l.host.secs > 0.0).map(|l| l.host.frames_encoded as f32 / l.host.secs).collect()),
    ] {
        if let Some(s) = spread(v) {
            figures.insert(name.to_string(), s);
        }
    }
    Summary {
        duration_s,
        reason: reason.to_string(),
        seconds_reported: clients.len(),
        path: clients.iter().rev().map(|c| c.path.clone()).find(|p| !p.is_empty()).unwrap_or_default(),
        figures,
        frames_encoded: lines.iter().map(|l| l.host.frames_encoded).sum(),
        frames_delivered: total(clients.iter().map(|c| c.frames_delivered)),
        frames_dropped: total(clients.iter().map(|c| c.frames_dropped)),
        frames_recovered: total(clients.iter().map(|c| c.frames_recovered)),
        keyframe_requests: lines.iter().map(|l| l.host.keyframe_requests).sum(),
        audio_underruns: total(clients.iter().map(|c| c.audio_underruns as u64)),
    }
}

/// `iPad Pro (M4)` → `iPad-Pro-M4`
fn file_safe(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out: String = out.trim_matches('-').chars().take(40).collect();
    if out.is_empty() { "device".into() } else { out }
}

/// Writes one session's log. Never fails the session: on I/O errors it reports once and stops.
///
/// The file is written by a dedicated thread, so disk I/O never stalls the task that sends video.
pub struct SessionLog {
    /// Lines for the writer thread; None once the log is being closed.
    tx: Option<std::sync::mpsc::Sender<Line>>,
    /// The writer thread signals here when it has flushed and exited.
    done: std::sync::mpsc::Receiver<()>,
    pub path: PathBuf,
    start: Instant,
    lines: Vec<StatsLine>,
}

impl SessionLog {
    pub fn create(dir: &Path, header: &Header) -> SessionLog {
        let (y, mo, d, h, mi, s) = crate::host_platform::sys::local_time();
        let name = format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}-{}.jsonl", file_safe(&header.device));
        let path = dir.join(name);
        let (tx, rx) = std::sync::mpsc::channel::<Line>();
        let (done_tx, done) = std::sync::mpsc::channel::<()>();
        let (wdir, wpath) = (dir.to_path_buf(), path.clone());
        let spawned = std::thread::Builder::new().name("session-log".into()).spawn(move || {
            writer_thread(&wdir, &wpath, rx);
            let _ = done_tx.send(());
        });
        if let Err(e) = spawned {
            println!("  session log {}: {e}", path.display());
        }
        let log = SessionLog { tx: Some(tx), done, path, start: Instant::now(), lines: Vec::new() };
        log.write(Line::Session(header.clone()));
        log
    }

    fn write(&self, line: Line) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(line); // the writer is gone after an I/O error: nothing to do
        }
    }

    pub fn stats(&mut self, client: Option<Client>, host: HostSecond) {
        let line = StatsLine { t: (self.start.elapsed().as_secs_f32() * 10.0).round() / 10.0, client, host };
        self.write(Line::Stats(line.clone()));
        self.lines.push(line);
    }

    pub fn finish(self, reason: &str) -> Summary {
        let s = summarize(&self.lines, self.start.elapsed().as_secs_f32(), reason);
        self.write(Line::Summary(s.clone()));
        s // dropping `self` waits for the writer to flush
    }
}

impl Drop for SessionLog {
    fn drop(&mut self) {
        // Closing the channel ends the writer once it has written everything queued; wait briefly
        // for that so the last lines are on disk, but never hold up the session for long.
        self.tx = None;
        let _ = self.done.recv_timeout(std::time::Duration::from_secs(2));
    }
}

/// Create the file, prune old ones, then write lines as they arrive until the channel closes.
/// On an I/O error it reports once and keeps draining, so senders never block or fail.
fn writer_thread(dir: &Path, path: &Path, rx: std::sync::mpsc::Receiver<Line>) {
    let file = std::fs::create_dir_all(dir).and_then(|_| std::fs::File::create(path)).map(std::io::BufWriter::new);
    let mut file = match file {
        Ok(f) => {
            prune(dir);
            Some(f)
        }
        Err(e) => {
            println!("  session log {}: {e}", path.display());
            None
        }
    };
    for line in rx {
        let Some(f) = file.as_mut() else { continue };
        let r = serde_json::to_writer(&mut *f, &line).map_err(std::io::Error::from).and_then(|_| f.write_all(b"\n")).and_then(|_| f.flush());
        if let Err(e) = r {
            println!("  session log {}: {e}", path.display());
            file = None;
        }
    }
}

/// Keep the newest [`KEEP`] files.
fn prune(dir: &Path) {
    let mut files = list(dir);
    if files.len() > KEEP {
        files.sort();
        for f in &files[..files.len() - KEEP] {
            let _ = std::fs::remove_file(f);
        }
    }
}

fn list(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "jsonl")).collect())
        .unwrap_or_default()
}

/// One parsed session file.
pub struct Parsed {
    pub header: Header,
    pub lines: Vec<StatsLine>,
    pub summary: Summary,
    /// No summary line: the host died (or is still streaming).
    pub open: bool,
}

pub fn parse(path: &Path) -> std::io::Result<Parsed> {
    let f = std::io::BufReader::new(std::fs::File::open(path)?);
    let (mut header, mut lines, mut summary) = (Header::default(), Vec::new(), None);
    for l in f.lines() {
        match serde_json::from_str::<Line>(&l?) {
            Ok(Line::Session(h)) => header = h,
            Ok(Line::Stats(s)) => lines.push(s),
            Ok(Line::Summary(s)) => summary = Some(s),
            Err(_) => {} // a line cut short by a crash
        }
    }
    let open = summary.is_none();
    let summary = summary.unwrap_or_else(|| {
        let dur = lines.last().map(|l: &StatsLine| l.t).unwrap_or(0.0);
        summarize(&lines, dur, "(no summary: still running or the host stopped)")
    });
    Ok(Parsed { header, lines, summary, open })
}

fn duration(s: f32) -> String {
    let s = s.max(0.0) as u64;
    if s >= 3600 { format!("{}h{:02}", s / 3600, s / 60 % 60) } else { format!("{}m{:02}", s / 60, s % 60) }
}

fn ms(s: &Summary, k: &str) -> String {
    s.figures.get(k).map(|f| format!("{:.1}", f.median)).unwrap_or_else(|| "-".into())
}

/// `aether-host sessions`: the newest `last` sessions across every data directory.
pub fn print_table(dirs: &[PathBuf], last: usize) {
    let mut files: Vec<PathBuf> = dirs.iter().flat_map(|d| list(d)).collect();
    files.sort_by_key(|p| p.file_name().map(|n| n.to_os_string()));
    files.dedup();
    if files.is_empty() {
        println!("No session logs yet in {}", dirs.iter().map(|d| d.display().to_string()).collect::<Vec<_>>().join(" or "));
        return;
    }
    let start = files.len().saturating_sub(last);
    println!(
        "{:<16}  {:<20} {:<10} {:<15} {:>6} {:>6} {:>11} {:>5} {:>5} {:>5} {:>5} {:>5} {:>6}  file",
        "date", "device", "path", "mode", "dur", "fps", "total p50/95", "host", "net", "dec", "queue", "rend", "drops"
    );
    for p in &files[start..] {
        let Ok(s) = parse(p) else { continue };
        let (h, m) = (&s.header, &s.summary);
        let mode = format!("{}x{}@{}", h.actual.width, h.actual.height, h.actual.fps);
        let total = match (m.figures.get("total"), m.figures.get("total_p95")) {
            (Some(a), Some(b)) => format!("{:.1}/{:.1}", a.median, b.median),
            _ => "-".into(),
        };
        let fps = m.figures.get("fps").or(m.figures.get("host_fps")).map(|f| format!("{:.1}", f.median)).unwrap_or_else(|| "-".into());
        let path = if m.path.is_empty() { "-".to_string() } else { m.path.clone() };
        println!(
            "{:<16}  {:<20} {:<10} {:<15} {:>6} {:>6} {:>11} {:>5} {:>5} {:>5} {:>5} {:>5} {:>6}  {}{}",
            h.time.get(..16).unwrap_or(&h.time),
            h.device.chars().take(20).collect::<String>(),
            path.chars().take(10).collect::<String>(),
            mode,
            duration(m.duration_s),
            fps,
            total,
            ms(m, "host"),
            ms(m, "network"),
            ms(m, "decode"),
            ms(m, "queue"),
            ms(m, "render"),
            m.frames_dropped,
            p.file_name().unwrap().to_string_lossy(),
            if s.open { " (open)" } else { "" }
        );
    }
    println!("\nms, medians over the per-second reports. `aether-host sessions --detail <file>` for one session second by second.");
}

/// Find a session file by path, file name or a unique part of it (the newest match).
pub fn find(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    let p = PathBuf::from(name);
    if p.is_file() {
        return Some(p);
    }
    let mut hits: Vec<PathBuf> = dirs.iter().flat_map(|d| list(d)).filter(|f| f.file_name().is_some_and(|n| n.to_string_lossy().contains(name))).collect();
    hits.sort_by_key(|p| p.file_name().map(|n| n.to_os_string()));
    hits.pop()
}

/// `aether-host sessions --detail FILE`
pub fn print_detail(path: &Path) -> anyhow::Result<()> {
    let s = parse(path)?;
    let (h, m) = (&s.header, &s.summary);
    println!("{}", path.display());
    println!("{}  {} ({}) from {}", h.time, h.device, h.os, h.client);
    println!(
        "requested {}x{}@{} virtual={} only={}  →  streamed display {} {}x{} @ {} fps{}",
        h.requested.width, h.requested.height, h.requested.refresh_hz, h.requested.virtual_display, h.requested.only_display,
        h.actual.display, h.actual.width, h.actual.height, h.actual.fps, if h.actual.virtual_display { " (virtual)" } else { "" }
    );
    println!(
        "{} {} Mbit/s{}, FEC {}% (min {}), host {}{}",
        h.codec, h.bitrate_mbps, if h.bitrate_auto { " (auto-negotiated)" } else { "" }, h.fec_percent, h.fec_min, h.host_version, if h.service { ", service" } else { "" }
    );
    println!(
        "\n{:>6} {:>6} {:>6} {:>11} {:>5} {:>5} {:>5} {:>5} {:>5} {:>6} {:>5} {:>7} | {:>5} {:>9} {:>6} {:>4} {:>4}",
        "t", "fps", "Mbps", "total 50/95", "host", "net", "dec", "queue", "rend", "rtt", "loss", "drop", "h.fps", "enc 50/95", "h.Mbps", "kf", "kreq"
    );
    for l in &s.lines {
        let c = l.client.clone().unwrap_or_default();
        let hs = &l.host;
        let has = l.client.is_some();
        let f = |v: f32| if has { format!("{v:.1}") } else { "-".into() };
        println!(
            "{:>6.1} {:>6} {:>6} {:>11} {:>5} {:>5} {:>5} {:>5} {:>5} {:>6} {:>5} {:>7} | {:>5.0} {:>9} {:>6.1} {:>4} {:>4}",
            l.t,
            f(c.fps),
            f(c.mbps),
            if has { format!("{:.1}/{:.1}", c.total_p50, c.total_p95) } else { "-".into() },
            f(c.host_p50),
            f(c.network_p50),
            f(c.decode_p50),
            f(c.queue_p50),
            f(c.render_p50),
            f(c.rtt_ms),
            f(c.loss_percent),
            if has { c.frames_dropped.to_string() } else { "-".into() },
            if hs.secs > 0.0 { hs.frames_encoded as f32 / hs.secs } else { 0.0 },
            format!("{:.1}/{:.1}", hs.encode_p50, hs.encode_p95),
            hs.video_mbps,
            hs.keyframes,
            hs.keyframe_requests
        );
    }
    println!("\nsummary: {} over {}, {} client reports, ended: {}", if m.path.is_empty() { "-" } else { &m.path }, duration(m.duration_s), m.seconds_reported, m.reason);
    for (k, v) in &m.figures {
        println!("  {k:<20} median {:>7.2}  p95 {:>7.2}", v.median, v.p95);
    }
    println!(
        "  frames encoded {}  delivered {}  dropped {}  FEC-recovered {}  keyframe requests {}  audio underruns {}",
        m.frames_encoded, m.frames_delivered, m.frames_dropped, m.frames_recovered, m.keyframe_requests, m.audio_underruns
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_summary() {
        let dir = std::env::temp_dir().join(format!("aether-sessions-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut log = SessionLog::create(&dir, &Header { device: "iPad Pro (M4)".into(), ..Default::default() });
        for i in 0..10u64 {
            let c = Client { fps: 120.0, total_p50: 10.0 + i as f32, total_p95: 20.0, frames_dropped: i / 3, path: "LAN".into(), ..Default::default() };
            log.stats(Some(c), HostSecond { secs: 1.0, frames_encoded: 120, encode_p50: 2.0, ..Default::default() });
        }
        log.stats(None, HostSecond { secs: 2.5, ..Default::default() });
        let path = log.path.clone();
        assert!(path.file_name().unwrap().to_string_lossy().ends_with("-iPad-Pro-M4.jsonl"));
        log.finish("test");
        let p = parse(&path).unwrap();
        assert!(!p.open);
        assert_eq!(p.header.device, "iPad Pro (M4)");
        assert_eq!(p.lines.len(), 11);
        assert_eq!(p.summary.frames_dropped, 3); // cumulative counter → last value
        assert_eq!(p.summary.frames_encoded, 1200);
        assert_eq!(p.summary.path, "LAN");
        let t = p.summary.figures["total"];
        assert!((t.median - 15.0).abs() < 1.01 && t.p95 >= 18.0);
        assert_eq!(find(std::slice::from_ref(&dir), "iPad-Pro").unwrap(), path);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn per_second_counters_are_summed() {
        assert_eq!(total([3u64, 0, 2].into_iter()), 5);
        assert_eq!(total([1u64, 1, 4].into_iter()), 4);
    }
}
