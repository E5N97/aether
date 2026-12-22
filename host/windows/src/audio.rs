//! WASAPI loopback capture of the default render endpoint ("what you hear"), converted to the
//! wire format: 48 kHz stereo signed 16-bit, delivered in 5 ms frames (240 × 2 samples).
//!
//! Runs on its own thread registered with MMCSS as "Pro Audio". Event-driven when the system
//! supports it for loopback (Windows 10+), otherwise polled every 2 ms. The mix format (usually
//! 32-bit float, any rate, 2+ channels) is downmixed to stereo and, if it is not 48 kHz, resampled
//! (linear interpolation).
//!
//! The output is continuous: silent packets become zeros, and when nothing is playing at all (a
//! loopback stream then delivers no packets) silence is synthesised from the QPC clock, so the
//! client's playout stays clocked. If the default device changes or disappears, capture reopens
//! the new default device and fills the gap with silence.

use crate::clock;
use anyhow::{bail, Context, Result};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_LOOPBACK, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW, CreateWaitableTimerExW,
    SetWaitableTimer, WaitForMultipleObjects, WaitForSingleObject, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
    TIMER_ALL_ACCESS,
};

pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;
/// Sample frames per 5 ms packet.
pub const FRAME_SAMPLES: usize = 240;
/// Interleaved i16 values per packet.
pub const FRAME_LEN: usize = FRAME_SAMPLES * CHANNELS;
const FRAME_US: u64 = 5_000;

/// Receives every 5 ms frame: host capture time (µs, QPC timebase like [`clock::now_us`]) of
/// its first sample, and `FRAME_LEN` interleaved stereo samples. Runs on the capture thread.
pub type FrameSink = Box<dyn FnMut(u64, &[i16]) + Send>;

/// A running capture; stops (and joins its thread) on drop.
pub struct AudioCapture {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    /// Human-readable source format, for logs.
    pub description: String,
}

impl AudioCapture {
    /// Open the default render endpoint in loopback and start delivering frames to `sink`.
    /// Fails if no endpoint can be opened now (later device changes are handled internally).
    pub fn start(sink: FrameSink) -> Result<AudioCapture> {
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<String>>(1);
        let st = stop.clone();
        let thread = std::thread::Builder::new()
            .name("aether-audio".into())
            .spawn(move || run(sink, st, ready_tx))
            .context("spawn audio thread")?;
        match ready_rx.recv() {
            Ok(Ok(description)) => Ok(AudioCapture { stop, thread: Some(thread), description }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                bail!("audio thread exited during start")
            }
        }
    }
}

impl Drop for AudioCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(sink: FrameSink, stop: Arc<AtomicBool>, ready: mpsc::SyncSender<Result<String>>) {
    unsafe {
        if let Err(e) = CoInitializeEx(None, COINIT_MULTITHREADED).ok() {
            let _ = ready.send(Err(anyhow::anyhow!("CoInitializeEx: {e}")));
            return;
        }
        let mut task = 0u32;
        let mmcss = AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task).ok();
        capture_loop(sink, &stop, ready);
        if let Some(h) = mmcss {
            let _ = AvRevertMmThreadCharacteristics(h);
        }
        CoUninitialize();
    }
}

unsafe fn capture_loop(mut sink: FrameSink, stop: &AtomicBool, ready: mpsc::SyncSender<Result<String>>) {
    // No output now (none connected, or a monitor's speakers going away as it is switched off):
    // silence until there is one.
    let mut stream = match Stream::open() {
        Ok(s) => {
            let _ = ready.send(Ok(s.describe()));
            Some(s)
        }
        Err(e) => {
            let _ = ready.send(Ok(format!("silence until this PC has an output ({e:#})")));
            None
        }
    };
    let devices: Option<IMMDeviceEnumerator> = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok();
    let mut checked = Instant::now();
    drop(ready);

    let mut framer = Framer::default();
    let mut last_data = Instant::now();
    // Next synthetic-silence frame time while the endpoint delivers nothing.
    let mut synth_next: Option<u64> = None;
    let mut retry_at = Instant::now();
    // Plain timed waits and sleeps round up to the 15.6 ms system tick; a high-resolution
    // waitable timer wakes us every 2 ms (polling, silence synthesis) without changing the
    // system-wide timer resolution.
    let ticker = Ticker::new(2);

    while !stop.load(Ordering::Acquire) {
        let event = stream.as_ref().and_then(|s| s.event);
        match (event, &ticker) {
            (Some(ev), Some(t)) => {
                let _ = WaitForMultipleObjects(&[ev, t.0], false, 20);
            }
            (Some(ev), None) => {
                let _ = WaitForSingleObject(ev, 5);
            }
            (None, Some(t)) => {
                let _ = WaitForSingleObject(t.0, 20);
            }
            (None, None) => std::thread::sleep(Duration::from_millis(2)),
        }
        match stream.as_mut() {
            Some(s) => {
                match s.drain(&mut framer, &mut sink) {
                    Ok(true) => {
                        last_data = Instant::now();
                        synth_next = None;
                    }
                    Ok(false) => {}
                    Err(e) => {
                        eprintln!("  audio: capture lost ({e}); reopening the default output device");
                        stream = None;
                        retry_at = Instant::now() + Duration::from_millis(200);
                    }
                }
            }
            None => {
                if Instant::now() >= retry_at {
                    match Stream::open() {
                        Ok(s) => {
                            eprintln!("  audio: capturing {}", s.describe());
                            stream = Some(s);
                        }
                        Err(_) => retry_at = Instant::now() + Duration::from_secs(1),
                    }
                }
            }
        }

        // Sound now goes to another output (headphones chosen in the taskbar): follow it. The old
        // one stays valid and silent, so nothing else would tell.
        if checked.elapsed() >= Duration::from_secs(1) {
            checked = Instant::now();
            if let (Some(s), Some(now)) = (&stream, devices.as_ref().and_then(|d| default_output(d))) {
                if s.id != now {
                    eprintln!("  audio: the default output changed; following it");
                    stream = None;
                    retry_at = Instant::now();
                }
            }
        }

        // Nothing playing (or no device): keep the stream clocked with silence.
        let idle = last_data.elapsed();
        if idle > Duration::from_millis(20) {
            let now = clock::now_us();
            // Start where the real audio ended, so the client sees no hole in the stream.
            let next = synth_next.get_or_insert(now.saturating_sub(idle.as_micros() as u64));
            // The PC slept: don't send hours of silence at once.
            if now.saturating_sub(*next) > 1_000_000 {
                *next = now;
            }
            while *next + FRAME_US <= now {
                framer.push_silence(FRAME_SAMPLES, *next, &mut sink);
                *next += FRAME_US;
            }
        }
    }
}

/// Periodic high-resolution waitable timer.
struct Ticker(HANDLE);

impl Ticker {
    unsafe fn new(period_ms: i32) -> Option<Ticker> {
        let access = TIMER_ALL_ACCESS.0;
        let h = CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, access)
            .or_else(|_| CreateWaitableTimerExW(None, PCWSTR::null(), 0, access))
            .ok()?;
        let due = -(period_ms as i64 * 10_000); // relative, 100 ns units
        if SetWaitableTimer(h, &due, period_ms, None, None, false).is_err() {
            let _ = CloseHandle(h);
            return None;
        }
        Some(Ticker(h))
    }
}

impl Drop for Ticker {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// The id of the output Windows plays through now.
unsafe fn default_output(en: &IMMDeviceEnumerator) -> Option<String> {
    device_id(&en.GetDefaultAudioEndpoint(eRender, eConsole).ok()?)
}

unsafe fn device_id(dev: &windows::Win32::Media::Audio::IMMDevice) -> Option<String> {
    let p = dev.GetId().ok()?;
    let id = p.to_string().ok();
    CoTaskMemFree(Some(p.0 as *const _));
    id
}

/// One open loopback stream on the current default render device.
struct Stream {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    event: Option<HANDLE>,
    conv: Converter,
    /// The output it listens to.
    id: String,
    _quiet: Option<Quiet>,
}

/// This PC's speakers muted while a device plays the sound ("Silence this PC's speakers"). Loopback
/// listens before the output's own volume, so the device still hears everything.
struct Quiet(IAudioEndpointVolume);

impl Quiet {
    /// `None` if they were muted already: then that is how they stay afterwards.
    unsafe fn new(dev: &windows::Win32::Media::Audio::IMMDevice, id: &str) -> Option<Quiet> {
        let v: IAudioEndpointVolume = dev.Activate(CLSCTX_ALL, None).ok()?;
        if v.GetMute().ok()?.as_bool() {
            return None;
        }
        // Written first: after a crash the next start turns the sound back on.
        if let Err(e) = std::fs::write(muted_file(), id) {
            eprintln!("  audio: the speakers stay on (no note could be left to turn them back on: {e})");
            return None;
        }
        v.SetMute(true, std::ptr::null()).ok()?;
        eprintln!("  audio: this PC's speakers are silent while the device is connected");
        Some(Quiet(v))
    }
}

impl Drop for Quiet {
    fn drop(&mut self) {
        if unsafe { self.0.SetMute(false, std::ptr::null()) }.is_ok() {
            let _ = std::fs::remove_file(muted_file());
        }
    }
}

fn muted_file() -> std::path::PathBuf {
    crate::paths::data_dir().join("speakers-muted.txt")
}

/// Turn the speakers back on after a session that never ended (crash, power).
pub fn recover() {
    let Ok(id) = std::fs::read_to_string(muted_file()) else { return };
    // Its own thread: COM is set up and taken down with it.
    let _ = std::thread::spawn(move || unsafe {
        if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
            return;
        }
        let r = (|| -> windows::core::Result<()> {
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let v: IAudioEndpointVolume = en.GetDevice(&windows::core::HSTRING::from(id.trim()))?.Activate(CLSCTX_ALL, None)?;
            v.SetMute(false, std::ptr::null())
        })();
        match r {
            Ok(()) => eprintln!("speakers: turned back on after an interrupted session"),
            Err(e) => eprintln!("speakers: could not be turned back on after an interrupted session: {e}"),
        }
        CoUninitialize();
    })
    .join();
    let _ = std::fs::remove_file(muted_file());
}

/// Frees a `GetMixFormat` allocation.
struct MixFormat(*mut WAVEFORMATEX);
impl Drop for MixFormat {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0 as *const _)) }
    }
}

impl Stream {
    unsafe fn open() -> Result<Stream> {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).context("MMDeviceEnumerator")?;
        let dev = en.GetDefaultAudioEndpoint(eRender, eConsole).context("no default audio output device")?;
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None).context("activate IAudioClient")?;
        let mix = MixFormat(client.GetMixFormat().context("GetMixFormat")?);
        let format = Format::parse(mix.0)?;
        const BUFFER_100NS: i64 = 200_000; // 20 ms engine-side buffer

        // Event-driven loopback works on Windows 10+; older systems fall back to polling.
        let event = CreateEventW(None, false, false, None).context("CreateEvent")?;
        let evented = client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                BUFFER_100NS,
                0,
                mix.0,
                None,
            )
            .and_then(|_| client.SetEventHandle(event));
        let (client, event) = match evented {
            Ok(()) => (client, Some(event)),
            Err(_) => {
                let _ = CloseHandle(event);
                // An IAudioClient can be initialised once; take a fresh one.
                let c: IAudioClient = dev.Activate(CLSCTX_ALL, None).context("activate IAudioClient")?;
                c.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, BUFFER_100NS, 0, mix.0, None)
                    .context("IAudioClient::Initialize (loopback)")?;
                (c, None)
            }
        };
        let id = device_id(&dev).unwrap_or_default();
        let quiet = if crate::config::Config::load().mute_speakers { Quiet::new(&dev, &id) } else { None };
        let s = Stream {
            capture: client.GetService::<IAudioCaptureClient>().context("IAudioCaptureClient")?,
            client,
            event,
            conv: Converter::new(format),
            id,
            _quiet: quiet,
        };
        s.client.Start().context("IAudioClient::Start")?;
        Ok(s)
    }

    fn describe(&self) -> String {
        let f = &self.conv.format;
        format!(
            "{} Hz {} ch {:?} → 48000 Hz stereo s16, {}",
            f.rate,
            f.channels,
            f.kind,
            if self.event.is_some() { "event-driven" } else { "polled" }
        )
    }

    /// Read every packet available. `Ok(true)` if any arrived.
    unsafe fn drain(&mut self, framer: &mut Framer, sink: &mut FrameSink) -> windows::core::Result<bool> {
        let mut got = false;
        loop {
            if self.capture.GetNextPacketSize()? == 0 {
                return Ok(got);
            }
            let mut data: *mut u8 = std::ptr::null_mut();
            let mut frames = 0u32;
            let mut flags = 0u32;
            self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
            let n = frames as usize;
            // Capture time of the packet's first sample: the engine hands a packet over as soon as
            // it has mixed it, so that is now minus the packet's duration. (The QPC position
            // GetBuffer can report is, for loopback, the *playout* time at the device, ~25 ms in
            // the future, which would make every latency figure look negative.)
            let ts = clock::now_us().saturating_sub(n as u64 * 1_000_000 / self.conv.format.rate as u64);            let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null();
            let bytes = if silent { None } else { Some(std::slice::from_raw_parts(data, n * self.conv.format.block)) };
            self.conv.process(bytes, n, ts, framer, sink);
            self.capture.ReleaseBuffer(frames)?;
            got = true;
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
            if let Some(e) = self.event {
                let _ = CloseHandle(e);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SampleKind {
    F32,
    I16,
    I24,
    I32,
}

#[derive(Clone, Debug)]
struct Format {
    rate: u32,
    channels: usize,
    kind: SampleKind,
    /// Bytes per sample frame (all channels).
    block: usize,
    /// (left, right) gain of each source channel.
    weights: Vec<(f32, f32)>,
}

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

impl Format {
    unsafe fn parse(p: *const WAVEFORMATEX) -> Result<Format> {
        let wf: WAVEFORMATEX = std::ptr::read_unaligned(p);
        let (tag, channels, rate, block, bits) = (wf.wFormatTag, wf.nChannels as usize, wf.nSamplesPerSec, wf.nBlockAlign as usize, wf.wBitsPerSample);
        let (float, mask) = match tag {
            WAVE_FORMAT_IEEE_FLOAT => (true, 0),
            WAVE_FORMAT_PCM => (false, 0),
            WAVE_FORMAT_EXTENSIBLE if wf.cbSize >= 22 => {
                let ext: WAVEFORMATEXTENSIBLE = std::ptr::read_unaligned(p as *const WAVEFORMATEXTENSIBLE);
                let sub = ext.SubFormat;
                let mask = ext.dwChannelMask;
                match sub.data1 {
                    3 => (true, mask),
                    1 => (false, mask),
                    other => bail!("unsupported mix subformat {other:#x}"),
                }
            }
            other => bail!("unsupported mix format tag {other:#x}"),
        };
        let kind = match (float, bits) {
            (true, 32) => SampleKind::F32,
            (false, 16) => SampleKind::I16,
            (false, 24) => SampleKind::I24,
            (false, 32) => SampleKind::I32,
            _ => bail!("unsupported mix format: {bits}-bit {}", if float { "float" } else { "PCM" }),
        };
        if channels == 0 || rate == 0 || block < channels * (bits as usize / 8) {
            bail!("bad mix format: {channels} ch {rate} Hz block {block}");
        }
        Ok(Format { rate, channels, kind, block, weights: downmix_weights(channels, mask) })
    }
}

/// Stereo gains per source channel, from the WAVEFORMATEXTENSIBLE speaker mask (ITU-style:
/// centre and surrounds at -3 dB, LFE dropped). No mask: first two channels are L/R.
fn downmix_weights(channels: usize, mask: u32) -> Vec<(f32, f32)> {
    const H: f32 = std::f32::consts::FRAC_1_SQRT_2;
    if channels == 1 {
        return vec![(1.0, 1.0)];
    }
    if mask == 0 {
        return (0..channels).map(|c| match c { 0 => (1.0, 0.0), 1 => (0.0, 1.0), _ => (0.0, 0.0) }).collect();
    }
    let mut out = Vec::with_capacity(channels);
    let mut bit = 0u32;
    for _ in 0..channels {
        while bit < 32 && mask & (1 << bit) == 0 {
            bit += 1;
        }
        let w = match 1u32.checked_shl(bit).unwrap_or(0) {
            0x1 | 0x40 => (1.0, 0.0),      // front left, front left of centre
            0x2 | 0x80 => (0.0, 1.0),      // front right, front right of centre
            0x4 => (H, H),                 // front centre
            0x10 | 0x200 => (H, 0.0),      // back left, side left
            0x20 | 0x400 => (0.0, H),      // back right, side right
            0x100 => (0.5, 0.5),           // back centre
            _ => (0.0, 0.0),               // LFE, top speakers, unknown
        };
        out.push(w);
        bit += 1;
    }
    out
}

/// Source format → 48 kHz stereo f32 → [`Framer`].
struct Converter {
    format: Format,
    resampler: Option<Resampler>,
    stereo: Vec<[f32; 2]>,
    resampled: Vec<[f32; 2]>,
}

impl Converter {
    fn new(format: Format) -> Converter {
        let resampler = (format.rate != SAMPLE_RATE).then(|| Resampler::new(format.rate, SAMPLE_RATE));
        Converter { format, resampler, stereo: Vec::new(), resampled: Vec::new() }
    }

    /// `data` = `frames` source frames, or `None` for silence. `ts` = capture time of the first.
    fn process(&mut self, data: Option<&[u8]>, frames: usize, ts: u64, framer: &mut Framer, sink: &mut FrameSink) {
        self.stereo.clear();
        match data {
            None => self.stereo.resize(frames, [0.0; 2]),
            Some(bytes) => {
                let f = &self.format;
                for frame in bytes.chunks_exact(f.block).take(frames) {
                    let (mut l, mut r) = (0.0f32, 0.0f32);
                    for (c, &(wl, wr)) in f.weights.iter().enumerate() {
                        if wl == 0.0 && wr == 0.0 {
                            continue;
                        }
                        let x = read_sample(frame, c, f.kind);
                        l += x * wl;
                        r += x * wr;
                    }
                    self.stereo.push([l, r]);
                }
            }
        }
        match self.resampler.as_mut() {
            None => framer.push(&self.stereo, ts, sink),
            Some(rs) => {
                self.resampled.clear();
                rs.process(&self.stereo, &mut self.resampled);
                framer.push(&self.resampled, ts, sink);
            }
        }
    }
}

#[inline]
fn read_sample(frame: &[u8], channel: usize, kind: SampleKind) -> f32 {
    match kind {
        SampleKind::F32 => {
            let o = channel * 4;
            f32::from_le_bytes([frame[o], frame[o + 1], frame[o + 2], frame[o + 3]])
        }
        SampleKind::I16 => {
            let o = channel * 2;
            i16::from_le_bytes([frame[o], frame[o + 1]]) as f32 / 32768.0
        }
        SampleKind::I24 => {
            let o = channel * 3;
            (i32::from_le_bytes([0, frame[o], frame[o + 1], frame[o + 2]]) >> 8) as f32 / 8_388_608.0
        }
        SampleKind::I32 => {
            let o = channel * 4;
            i32::from_le_bytes([frame[o], frame[o + 1], frame[o + 2], frame[o + 3]]) as f32 / 2_147_483_648.0
        }
    }
}

/// Streaming linear-interpolation resampler, stateful across packets.
struct Resampler {
    /// Input samples per output sample.
    step: f64,
    /// Position of the next output sample, in input samples, where 0 = `prev`, 1 = input[0].
    pos: f64,
    prev: [f32; 2],
}

impl Resampler {
    fn new(from: u32, to: u32) -> Resampler {
        Resampler { step: from as f64 / to as f64, pos: 1.0, prev: [0.0; 2] }
    }

    fn process(&mut self, input: &[[f32; 2]], out: &mut Vec<[f32; 2]>) {
        let n = input.len();
        if n == 0 {
            return;
        }
        let at = |i: usize| if i == 0 { self.prev } else { input[i - 1] };
        while self.pos < n as f64 {
            let i = self.pos as usize;
            let t = (self.pos - i as f64) as f32;
            let (a, b) = (at(i), at(i + 1));
            out.push([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]);
            self.pos += self.step;
        }
        self.pos -= n as f64;
        self.prev = input[n - 1];
    }
}

/// Cuts the continuous 48 kHz stereo stream into 5 ms s16 frames.
#[derive(Default)]
struct Framer {
    acc: Vec<i16>,
    /// Capture time of `acc[0]`.
    start_us: u64,
    zeros: Vec<[f32; 2]>,
}

impl Framer {
    fn push(&mut self, samples: &[[f32; 2]], ts: u64, sink: &mut FrameSink) {
        if samples.is_empty() {
            return;
        }
        // Anchor to the newest packet's timestamp: what is already buffered came just before it.
        let buffered = (self.acc.len() / CHANNELS) as u64;
        self.start_us = ts.saturating_sub(buffered * 1_000_000 / SAMPLE_RATE as u64);
        self.acc.reserve(samples.len() * CHANNELS);
        for s in samples {
            self.acc.push(to_i16(s[0]));
            self.acc.push(to_i16(s[1]));
        }
        let mut off = 0;
        while self.acc.len() - off >= FRAME_LEN {
            sink(self.start_us, &self.acc[off..off + FRAME_LEN]);
            off += FRAME_LEN;
            self.start_us += FRAME_US;
        }
        self.acc.drain(..off);
    }

    fn push_silence(&mut self, frames: usize, ts: u64, sink: &mut FrameSink) {
        let mut z = std::mem::take(&mut self.zeros);
        z.resize(frames, [0.0; 2]);
        self.push(&z, ts, sink);
        self.zeros = z;
    }
}

#[inline]
fn to_i16(x: f32) -> i16 {
    (x.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn collect() -> (Arc<Mutex<Vec<(u64, Vec<i16>)>>>, FrameSink) {
        let out = Arc::new(Mutex::new(Vec::new()));
        let o = out.clone();
        (out, Box::new(move |ts, pcm: &[i16]| o.lock().unwrap().push((ts, pcm.to_vec()))))
    }

    #[test]
    #[ignore = "plays a second of sound with this PC's speakers silent: run with AETHER_DATA_DIR set to a scratch folder"]
    fn silent_speakers_still_reach_the_device() {
        assert!(std::env::var_os("AETHER_DATA_DIR").is_some());
        crate::config::Config::update(|c| c.mute_speakers = true).unwrap();
        let muted = || unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).unwrap();
            let v: IAudioEndpointVolume = en.GetDefaultAudioEndpoint(eRender, eConsole).unwrap().Activate(CLSCTX_ALL, None).unwrap();
            v.GetMute().unwrap().as_bool()
        };
        let before = muted();
        let (out, sink) = collect();
        let cap = AudioCapture::start(sink).unwrap();
        let during = muted();
        let play = "$m=New-Object IO.MemoryStream;$w=New-Object IO.BinaryWriter $m;$n=48000;\
            $w.Write([Text.Encoding]::ASCII.GetBytes('RIFF'));$w.Write(36+$n*2);$w.Write([Text.Encoding]::ASCII.GetBytes('WAVEfmt '));\
            $w.Write(16);$w.Write([int16]1);$w.Write([int16]1);$w.Write(48000);$w.Write(96000);$w.Write([int16]2);$w.Write([int16]16);\
            $w.Write([Text.Encoding]::ASCII.GetBytes('data'));$w.Write($n*2);\
            for($i=0;$i -lt $n;$i++){$w.Write([int16](8000*[Math]::Sin($i*0.0576)))};$m.Position=0;(New-Object Media.SoundPlayer $m).PlaySync()";
        assert!(std::process::Command::new("powershell").args(["-NoProfile", "-Command", play]).status().unwrap().success());
        drop(cap);
        let after = muted();
        let peak = out.lock().unwrap().iter().flat_map(|(_, p)| p.iter()).map(|s| s.unsigned_abs()).max().unwrap_or(0);
        eprintln!("muted before {before}, during {during}, after {after}; loudest sample sent {peak}");
        assert!(during && after == before && peak > 1000);
        assert!(!muted_file().exists());
    }

    #[test]
    fn framer_cuts_5ms_frames() {
        let (out, mut sink) = collect();
        let mut f = Framer::default();
        let tone: Vec<[f32; 2]> = (0..480).map(|i| [(i as f32 / 480.0), -0.5]).collect(); // 10 ms
        f.push(&tone[..100], 1_000_000, &mut sink);
        assert!(out.lock().unwrap().is_empty());
        f.push(&tone[100..], 1_000_000 + 100 * 1_000_000 / 48_000, &mut sink);
        let o = out.lock().unwrap();
        assert_eq!(o.len(), 2);
        assert!(o.iter().all(|(_, p)| p.len() == FRAME_LEN));
        assert_eq!(o[0].0 + 5000, o[1].0);
        assert!((o[0].0 as i64 - 1_000_000).abs() <= 1);
        assert_eq!(o[0].1[1], to_i16(-0.5));
    }

    #[test]
    fn resampler_rate_and_continuity() {
        let mut rs = Resampler::new(44_100, 48_000);
        let mut out = Vec::new();
        // One second in odd-sized chunks of a ramp; output must be ~48000 samples and monotonic.
        let input: Vec<[f32; 2]> = (0..44_100).map(|i| [i as f32 / 44_100.0; 2]).collect();
        for c in input.chunks(441 + 7) {
            rs.process(c, &mut out);
        }
        assert!((out.len() as i64 - 48_000).abs() <= 2, "{}", out.len());
        assert!(out.windows(2).all(|w| w[1][0] >= w[0][0]));
        let mut same = Resampler::new(48_000, 48_000);
        let mut o2 = Vec::new();
        same.process(&input[..100], &mut o2);
        assert_eq!(o2.len(), 99); // the last input sample is emitted with the next chunk
        assert_eq!(o2[5], input[5]);
    }

    #[test]
    fn downmix_51() {
        // 5.1 (FL FR FC LFE BL BR)
        let w = downmix_weights(6, 0x3F);
        assert_eq!(w[0], (1.0, 0.0));
        assert_eq!(w[1], (0.0, 1.0));
        assert_eq!(w[3], (0.0, 0.0));
        assert!(w[2].0 > 0.7 && w[2].1 > 0.7);
        assert_eq!(downmix_weights(1, 0x4), vec![(1.0, 1.0)]);
        assert_eq!(downmix_weights(2, 0), vec![(1.0, 0.0), (0.0, 1.0)]);
    }

    #[test]
    fn converter_float_stereo() {
        let (out, mut sink) = collect();
        let fmt = Format { rate: 48_000, channels: 2, kind: SampleKind::F32, block: 8, weights: downmix_weights(2, 0x3) };
        let mut c = Converter::new(fmt);
        let mut f = Framer::default();
        let mut bytes = Vec::new();
        for _ in 0..240 {
            bytes.extend_from_slice(&0.25f32.to_le_bytes());
            bytes.extend_from_slice(&(-1.5f32).to_le_bytes());
        }
        c.process(Some(&bytes), 240, 42, &mut f, &mut sink);
        c.process(None, 240, 5042, &mut f, &mut sink);
        let o = out.lock().unwrap();
        assert_eq!(o.len(), 2);
        assert_eq!(o[0].1[0], to_i16(0.25));
        assert_eq!(o[0].1[1], -32767); // clipped
        assert!(o[1].1.iter().all(|&s| s == 0));
    }
}
