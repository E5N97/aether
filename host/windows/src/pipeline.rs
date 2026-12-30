//! The media thread: capture → convert → encode, one dedicated high-priority OS thread. Its
//! threads are pinned (see [`first_l3_mask`]): to one L3's cores on a multi-CCD Ryzen, so capture,
//! encode and collect share a cache and never hop CCDs; to the first 12 logical CPUs elsewhere, as
//! in 1.0. Never touches the async runtime; hands finished access units over a bounded channel
//! (newest wins when full).

use crate::{amf, capture, clock, convert, cursor, display};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::System::Threading::{
    AvSetMmThreadCharacteristicsW, GetCurrentThread, SetThreadAffinityMask, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
};

#[derive(Clone, Copy, Debug)]
pub struct PipelineConfig {
    pub display: usize,
    pub codec: amf::Codec,
    pub bitrate_bps: u64,
    /// Re-send the last image at least this often when the desktop is static (keeps the client's
    /// stats alive and recovers quickly from loss). 0 = never.
    pub idle_refresh_ms: u64,
    /// Pin the media threads (see [`first_l3_mask`] for which CPUs).
    pub pin_ccd0: bool,
    /// 4:4:4 colour: not on AMD's encoder, which has none for HEVC.
    pub full_chroma: bool,
}

/// The CPUs the media threads are pinned to.
/// - CPUs with more than one L3 (Ryzen 5900X/5950X/7950X, 7945HX: one per CCD; Strix Point: one
///   per core cluster): one L3's processors, so capture, convert and encode hand frames over inside
///   one cache instead of across the Infinity Fabric.
/// - Other CPUs with more than 12 logical processors (Ryzen 5900HX/6900HX laptops, single-CCD
///   desktops, Intel): the first 12, as Aether 1.0 did on every PC. Measured on a 5900HX laptop
///   with an RTX 3070: pinned had the better p95 (45 ms against 52 ms unpinned).
/// - Not pinned with 12 or fewer logical processors (the first 12 are all of them) or on machines
///   with more than one processor group.
///
/// `AETHER_PIN=off|auto|<mask>` overrides it. Detected once from the cache topology.
pub fn first_l3_mask() -> Option<usize> {
    static MASK: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    *MASK.get_or_init(|| {
        let (l3s, groups) = cache_topology();
        // AETHER_PIN=off | auto | <CPU mask, e.g. 0xfff>: for A/B runs (the service reads it
        // from its Environment registry value).
        if let Ok(v) = std::env::var("AETHER_PIN") {
            let v = v.trim().to_ascii_lowercase();
            let forced = match v.as_str() {
                "auto" | "" => None,
                "off" | "0" | "none" => Some(None),
                hex => usize::from_str_radix(hex.trim_start_matches("0x"), 16).ok().filter(|&m| m != 0).map(Some),
            };
            if let Some(m) = forced {
                eprintln!("pipeline: AETHER_PIN={v}: media threads {}", m.map_or("not pinned".into(), |m| format!("pinned to CPU mask {m:#x}")));
                return m;
            }
        }
        let cpus = unsafe { windows::Win32::System::Threading::GetActiveProcessorCount(0) };
        let m = choose_l3(&l3s, groups, cpus);
        match m {
            Some(FIRST_12) if !multi_l3(&l3s) => eprintln!("pipeline: pinning media threads to the first 12 logical CPUs (CPU mask 0xfff, as in 1.0)"),
            Some(m) => eprintln!("pipeline: pinning media threads to one L3 cache (CPU mask {m:#x})"),
            None if groups > 1 => eprintln!("pipeline: {groups} processor groups, media threads not pinned"),
            None => eprintln!("pipeline: {cpus} logical CPUs, media threads not pinned"),
        }
        m
    })
}

/// Aether 1.0's mask: logical processors 0–11.
const FIRST_12: usize = 0xfff;

#[derive(Debug, Clone, Copy, PartialEq)]
struct L3 {
    group: u16,
    mask: usize,
    bytes: u32,
}

fn multi_l3(l3s: &[L3]) -> bool {
    l3s.iter().filter(|c| c.group == 0 && c.mask != 0).count() >= 2
}

/// Which processors to pin to, if any (`cpus`: logical processors in group 0).
/// - Only on a single processor group: `SetThreadAffinityMask` applies the mask within whatever
///   group the thread runs in, and on 65+ CPU machines that need not be group 0.
/// - With two or more L3s: the largest (the V-cache CCD on X3D parts; the full-size Zen 5 cluster
///   on Strix Point); on equal sizes the one holding CPU 0, Windows' first CCD. It needs at least
///   4 logical processors, so the media threads aren't squeezed.
/// - Otherwise, with more than 12 logical processors: the first 12 (Aether 1.0's mask).
fn choose_l3(l3s: &[L3], groups: u16, cpus: u32) -> Option<usize> {
    if groups != 1 {
        return None;
    }
    let g0: Vec<L3> = l3s.iter().copied().filter(|c| c.group == 0 && c.mask != 0).collect();
    if g0.len() >= 2 {
        let best = g0.iter().max_by_key(|c| (c.bytes, c.mask & 1, std::cmp::Reverse(c.mask)))?;
        if best.mask.count_ones() >= 4 {
            return Some(best.mask);
        }
    }
    (cpus > 12).then_some(FIRST_12)
}

fn cache_topology() -> (Vec<L3>, u16) {
    use windows::Win32::System::SystemInformation::{
        GetLogicalProcessorInformationEx, RelationCache, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
    };
    let mut l3 = Vec::new();
    unsafe {
        let groups = windows::Win32::System::Threading::GetActiveProcessorGroupCount();
        let mut len = 0u32;
        let _ = GetLogicalProcessorInformationEx(RelationCache, None, &mut len);
        if len == 0 {
            return (l3, groups);
        }
        let mut buf = vec![0u8; len as usize];
        if GetLogicalProcessorInformationEx(RelationCache, Some(buf.as_mut_ptr().cast()), &mut len).is_err() {
            return (l3, groups);
        }
        let mut off = 0usize;
        while off + std::mem::size_of::<u32>() * 2 <= len as usize {
            let rec = &*(buf.as_ptr().add(off) as *const SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX);
            if rec.Size == 0 {
                break;
            }
            if rec.Relationship == RelationCache {
                let c = &rec.Anonymous.Cache;
                if c.Level == 3 {
                    let g = c.Anonymous.GroupMask;
                    l3.push(L3 { group: g.Group, mask: g.Mask, bytes: c.CacheSize });
                }
            }
            off += rec.Size as usize;
        }
        (l3, groups)
    }
}

#[derive(Debug, Clone)]
pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub keyframe: bool,
    pub capture_us: u64,
    pub convert_done_us: u64,
    pub encode_done_us: u64,
}

pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

pub struct Pipeline {
    pub info: VideoInfo,
    pub force_idr: Arc<AtomicBool>,
    /// Target bitrate: the media thread applies a change to the encoder before its next frame.
    pub bitrate_bps: Arc<AtomicU64>,
    /// Draw the PC cursor into the video (the client has locked its pointer and shows none).
    pub draw_cursor: Arc<AtomicBool>,
    /// Desktop frames DWM presented (as Desktop Duplication counted them) and how many of them
    /// were merged into a later one because the media thread was busy: frames lost before encode.
    pub dwm_frames: Arc<AtomicU64>,
    pub dwm_merged: Arc<AtomicU64>,
    /// Windows itself is painting the cursor into the frames (window drag on a virtual display).
    pub windows_cursor: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

pub type FrameSink = Box<dyn FnMut(EncodedFrame) + Send>;

/// Keep Windows from slowing the host down to save power (EcoQoS on laptops, coarse timers for
/// background processes): it decides how soon a frame goes out.
fn opt_out_of_power_throttling() {
    use windows::Win32::System::Threading::{
        GetCurrentProcess, ProcessPowerThrottling, SetProcessInformation, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, PROCESS_POWER_THROTTLING_STATE,
    };
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
            StateMask: 0, // control both, enable neither: never throttle
        };
        let _ = SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            &state as *const _ as *const _,
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
    });
}

/// Whether Windows itself shows a cursor: None when it can't tell (another desktop, say). Desktop
/// Duplication can go on reporting the last cursor as visible after a game hides it to draw its
/// own (SetCursor(NULL)), which put a second, stale arrow into the video.
fn os_cursor_shown() -> Option<bool> {
    use windows::Win32::UI::WindowsAndMessaging::{GetCursorInfo, CURSORINFO, CURSOR_SHOWING, CURSOR_SUPPRESSED};
    let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
    unsafe { GetCursorInfo(&mut ci) }.ok()?;
    // Suppressed: hidden by Windows itself on a PC without a mouse; the device still wants one.
    Some(ci.flags.0 & (CURSOR_SHOWING.0 | CURSOR_SUPPRESSED.0) != 0 && !ci.hCursor.is_invalid())
}

/// Draw our cursor only where Windows would show one. `os_shows`: the last answer, for logging.
fn cursor_shown(draw: bool, pointer_visible: bool, os_shows: &mut bool) -> bool {
    if !(draw && pointer_visible) {
        return false;
    }
    let os = os_cursor_shown().unwrap_or(true);
    if os != *os_shows {
        *os_shows = os;
        eprintln!("cursor: {}", if os { "Windows shows the cursor again" } else { "the app hid the cursor (it draws its own); leaving ours out" });
    }
    os
}

/// Sharpens a still picture. A big change (a page scrolling, a full picture after a resume) is
/// squeezed into one frame's bits; Desktop Duplication then goes quiet, and the device would keep
/// that rough picture until something moved. So the last picture is encoded again a few times.
///
/// It must never cost a real frame its latency: it only starts after a frame that filled a good
/// part of its budget (typing, clicks and the pointer don't), once the desktop has been still for
/// longer than a 24 fps video's frame gap, with nothing else in the encoder, one frame at a time.
/// `AETHER_SETTLE=off` turns it off (for A/B runs).
#[derive(Default)]
struct Settle {
    /// Repeats still owed to the picture on the device.
    left: AtomicU32,
}

impl Settle {
    const REPEATS: u32 = 8;
    /// Still for this long before the first repeat.
    const STILL: Duration = Duration::from_millis(80);
    /// Between repeats: leaves the encoder free most of the time.
    const GAP: Duration = Duration::from_millis(30);

    /// The encoder finished a frame of `bytes`; `budget` is one frame's share of the bitrate.
    fn encoded(&self, bytes: u64, budget: u64, repeat: bool) {
        if !repeat {
            // A small change leaves what is owed as it was: the rest of the picture is still rough.
            if bytes * 3 >= budget {
                self.left.store(Self::REPEATS, Ordering::Relaxed);
            }
        } else if bytes * 12 < budget {
            self.left.store(0, Ordering::Relaxed); // nothing left to improve
        } else {
            let left = self.left.load(Ordering::Relaxed);
            self.left.store(left.saturating_sub(1), Ordering::Relaxed);
        }
    }

    fn due(&self, still: Duration, since_sent: Duration, encoder_empty: bool) -> bool {
        encoder_empty && self.left.load(Ordering::Relaxed) > 0 && still >= Self::STILL && since_sent >= Self::GAP
    }
}

/// While it lives, the PC neither goes to sleep for lack of input nor turns its screen off:
/// someone may be watching a film from another room. For the thread that creates it.
struct StayAwake;

impl StayAwake {
    fn new() -> StayAwake {
        use windows::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED};
        unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED) };
        StayAwake
    }
}

impl Drop for StayAwake {
    fn drop(&mut self) {
        use windows::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS};
        unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
    }
}

fn boost_current_thread(pin_ccd0: bool) {
    unsafe {
        let mut task = 0u32;
        // MMCSS "Pro Audio" class: the scheduler's most latency-sensitive tier.
        let _ = AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task);
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        if pin_ccd0 {
            if let Some(mask) = first_l3_mask() {
                SetThreadAffinityMask(GetCurrentThread(), mask);
            }
        }
    }
}

impl Pipeline {
    pub fn start(cfg: PipelineConfig, mut sink: FrameSink) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let displays = display::list()?;
        let d = displays.get(cfg.display).ok_or("no such display")?.clone();
        let info = VideoInfo { width: d.width & !1, height: d.height & !1, fps: d.refresh_hz.max(30) };
        *display::STREAMED.lock().unwrap() = Some(d.device_name.clone());
        let force_idr = Arc::new(AtomicBool::new(true));
        let bitrate_bps = Arc::new(AtomicU64::new(cfg.bitrate_bps));
        let target_bps = bitrate_bps.clone();
        let draw_cursor = Arc::new(AtomicBool::new(false));
        let windows_cursor = Arc::new(AtomicBool::new(false));
        let wc = windows_cursor.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let dwm_frames = Arc::new(AtomicU64::new(0));
        let dwm_merged = Arc::new(AtomicU64::new(0));
        let (df, dm) = (dwm_frames.clone(), dwm_merged.clone());
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();

        let (fi, st, w, h, fps) = (force_idr.clone(), stop.clone(), info.width, info.height, info.fps);
        let dc = draw_cursor.clone();
        let thread = std::thread::Builder::new()
            .name("aether-media".into())
            .spawn(move || {
                boost_current_thread(cfg.pin_ccd0);
                opt_out_of_power_throttling();
                // 1 ms timer ticks while streaming: capture's frame waits and the held-back cursor
                // timeout are kernel waits, which otherwise round up to 15.6 ms.
                unsafe { windows::Win32::Media::timeBeginPeriod(1) };
                struct EndPeriod;
                impl Drop for EndPeriod {
                    fn drop(&mut self) {
                        unsafe { windows::Win32::Media::timeEndPeriod(1) };
                    }
                }
                let _end_period = EndPeriod;
                let _awake = StayAwake::new();
                let setup = || -> Result<_, Box<dyn std::error::Error + Send + Sync>> {
                    let gpu = display::open(&d)?;
                    let cap = capture::Capture::new(&gpu.device, &gpu.output)?;
                    let conv = convert::Converter::new(&gpu.device, &gpu.context, w, h, fps, 3)?;
                    let enc = crate::encoder::Encoder::new(&gpu.device, amf::EncoderConfig { codec: cfg.codec, width: w, height: h, fps, bitrate_bps: cfg.bitrate_bps })?;
                    Ok((gpu, cap, conv, enc))
                };
                let (gpu, mut cap, mut conv, enc) = match setup() {
                    Ok(v) => {
                        let _ = ready_tx.send(Ok(()));
                        v
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e.to_string()));
                        return;
                    }
                };

                // Every desktop frame passes through the overlay so the cursor can be drawn on
                // (or not) at any moment. Without it, frames go straight to the converter.
                let mut overlay = match cursor::Overlay::new(&gpu.device, &gpu.context) {
                    Ok(o) => Some(o),
                    Err(e) => {
                        eprintln!("cursor overlay unavailable: {e}");
                        None
                    }
                };
                // Windows paints the cursor into a virtual display's image while a window is dragged:
                // leave ours out then (one cursor, locked to the window, as on a local screen).
                let indirect = display::is_indirect(&d.device_name);
                let mut dragging = false; // a window drag is under way (indirect display only)
                let mut drag_hidden = false; // last encoded frame left our cursor out for a drag
                let mut pointer_visible = false;
                let mut drawn = false; // was the cursor in the last encoded frame?
                // Encoding is pipelined: this thread captures, converts and submits; a collector
                // thread waits for VCN's output and hands it on. At 2752×2064 VCN needs ~12 ms a
                // frame; waiting for each AU here (capture → convert → encode → capture …) left
                // ~1 ms of slack at 60 fps, so any frame that landed while the thread was busy
                // was merged into the next one by Desktop Duplication and lost. Now the next
                // frame is captured and converted while the previous one is still encoding.
                // The channel holds one waiting submission: at most two frames in flight, which
                // the converter's ring of three textures covers.
                let enc = Arc::new(enc);
                // AETHER_SERIAL_ENCODE=1: wait for each AU before capturing the next (the old behaviour; for A/B runs).
                let serial = std::env::var_os("AETHER_SERIAL_ENCODE").is_some();
                let done = Arc::new(AtomicU64::new(0));
                let mut submitted = 0u64;
                let (meta_tx, meta_rx) = std::sync::mpsc::sync_channel::<(u64, u64, bool, bool)>(1);
                let settle = Arc::new(Settle::default());
                let settle_on = std::env::var("AETHER_SETTLE").map_or(true, |v| v.trim() != "off");
                let collector = {
                    let (enc, fi, done) = (enc.clone(), fi.clone(), done.clone());
                    let (settle, rate) = (settle.clone(), target_bps.clone());
                    let pin = cfg.pin_ccd0;
                    let mut bits = Vec::with_capacity(1 << 20);
                    std::thread::Builder::new().name("aether-collect".into()).spawn(move || {
                        boost_current_thread(pin);
                        for (capture_us, convert_done_us, idr, repeat) in meta_rx {
                            let collected = enc.collect(idr, &mut bits);
                            if collected.is_ok() {
                                settle.encoded(bits.len() as u64, rate.load(Ordering::Relaxed) / 8 / fps.max(1) as u64, repeat);
                            }
                            match collected {
                                Ok(keyframe) => sink(EncodedFrame {
                                    // Hand the buffer over rather than copy it; the next starts at twice this size.
                                    data: {
                                        let next = Vec::with_capacity(bits.len().max(64 << 10) * 2);
                                        std::mem::replace(&mut bits, next)
                                    },
                                    keyframe,
                                    capture_us,
                                    convert_done_us,
                                    encode_done_us: clock::now_us(),
                                }),
                                Err(e) => {
                                    eprintln!("encode: {e}");
                                    fi.store(true, Ordering::Relaxed);
                                }
                            }
                            done.fetch_add(1, Ordering::Release);
                        }
                    })
                };
                let collector = match collector {
                    Ok(c) => c,
                    Err(e) => {
                        eprintln!("collector thread: {e}");
                        return;
                    }
                };
                let mut last_nv12 = None;
                let mut last_sent = Instant::now();
                let mut last_change = Instant::now(); // when the picture itself last changed
                let frame_ms = (1000 / fps).max(1);
                // Never encode faster than the refresh rate. A cursor move that comes in less than a
                // frame after the last encode waits: the next desktop frame (if the screen is
                // changing) carries it anyway; otherwise it goes out when the interval is up. Encoding
                // every cursor move on its own doubled the frame rate while dragging, halved the bits
                // per frame and left faint cursor trails behind fast-moving windows.
                let interval = Duration::from_micros(1_000_000 / fps.max(1) as u64);
                let mut cursor_pending: Option<u64> = None; // capture time of the waiting cursor move
                // Only hold cursor moves back while the desktop itself is changing (a window being
                // dragged): then the next desktop frame is due within a frame anyway. Over a still
                // desktop a cursor move goes out at once.
                let mut last_desktop = Instant::now() - Duration::from_secs(1);
                let mut last_capture_error: Option<String> = None;
                let mut failing_since: Option<Instant> = None;
                let mut applied_bps = cfg.bitrate_bps;
                let mut os_shows = true;
                while !st.load(Ordering::Relaxed) {
                    let draw = dc.load(Ordering::Relaxed);
                    let now_dragging = indirect && display::window_drag_active();
                    if now_dragging != dragging {
                        dragging = now_dragging;
                        wc.store(dragging, Ordering::Relaxed);
                        eprintln!("cursor: window drag {} (virtual display)", if dragging { "started, Windows draws the cursor" } else { "ended" });
                    }
                    let mut apply = |p: &capture::Pointer, ov: &mut cursor::Overlay| {
                        if let Some((v, x, y)) = p.position {
                            pointer_visible = v;
                            ov.pos = (x, y);
                        }
                        if let Some(s) = &p.shape {
                            if let Err(e) = ov.set_shape(s) {
                                eprintln!("cursor shape: {e}");
                            }
                        }
                    };
                    let wait_ms = match cursor_pending {
                        Some(_) => (interval.saturating_sub(last_sent.elapsed()).as_millis() as u32).max(1),
                        None => frame_ms,
                    };
                    let mut repeat = false;
                    let (nv12, capture_us) = match cap.next(wait_ms) {
                        Ok(capture::Next::Frame { texture, present_qpc, pointer, accumulated }) => {
                            df.fetch_add(accumulated.max(1) as u64, Ordering::Relaxed);
                            dm.fetch_add(accumulated.saturating_sub(1) as u64, Ordering::Relaxed);
                            conv.set_rotation(cap.rotation());
                            let t = match overlay.as_mut() {
                                Some(ov) => {
                                    apply(&pointer, ov);
                                    ov.visible = cursor_shown(draw, pointer_visible, &mut os_shows) && !dragging;
                                    drag_hidden = draw && dragging;
                                    ov.set_desktop(&texture).and_then(|_| ov.compose()).and_then(|c| conv.convert(&c))
                                }
                                None => conv.convert(&texture),
                            };
                            cap.release(); // GPU work is queued; hand the image back to DWM now
                            let t = match t {
                                Ok(t) => t,
                                Err(e) => {
                                    eprintln!("convert: {e}");
                                    continue;
                                }
                            };
                            drawn = draw;
                            cursor_pending = None;
                            last_desktop = Instant::now();
                            (t, clock::qpc_to_us(present_qpc))
                        }
                        // Cursor moved over a still desktop: redraw only if it is in the video.
                        Ok(capture::Next::Pointer(pointer)) => {
                            let Some(ov) = overlay.as_mut() else { continue };
                            apply(&pointer, ov);
                            cap.release();
                            if !(draw || drawn) || !ov.has_desktop() {
                                continue;
                            }
                            if last_sent.elapsed() < interval && last_desktop.elapsed() < interval * 2 {
                                cursor_pending.get_or_insert(clock::qpc_to_us(pointer.qpc));
                                continue;
                            }
                            cursor_pending = None;
                            ov.visible = cursor_shown(draw, pointer_visible, &mut os_shows) && !dragging;
                            drag_hidden = draw && dragging;
                            drawn = draw;
                            match ov.compose().and_then(|c| conv.convert(&c)) {
                                Ok(t) => (t, clock::qpc_to_us(pointer.qpc)),
                                Err(e) => {
                                    eprintln!("convert: {e}");
                                    continue;
                                }
                            }
                        }
                        // A cursor move held back above: its frame interval is up.
                        Ok(capture::Next::Idle) if cursor_pending.is_some() && last_sent.elapsed() >= interval && overlay.is_some() => {
                            let ov = overlay.as_mut().unwrap();
                            ov.visible = cursor_shown(draw, pointer_visible, &mut os_shows) && !dragging;
                            drag_hidden = draw && dragging;
                            drawn = draw;
                            let at = cursor_pending.take().unwrap();
                            match ov.compose().and_then(|c| conv.convert(&c)) {
                                Ok(t) => (t, at),
                                Err(_) => continue,
                            }
                        }
                        // A window drag just ended over a still desktop: put our cursor back.
                        Ok(capture::Next::Idle) if drag_hidden && !dragging && overlay.as_ref().is_some_and(|o| o.has_desktop()) => {
                            let ov = overlay.as_mut().unwrap();
                            ov.visible = cursor_shown(draw, pointer_visible, &mut os_shows);
                            drag_hidden = false;
                            drawn = draw;
                            match ov.compose().and_then(|c| conv.convert(&c)) {
                                Ok(t) => (t, clock::now_us()),
                                Err(_) => continue,
                            }
                        }
                        // Cursor drawing switched on/off over a still desktop: redraw once.
                        Ok(capture::Next::Idle) if draw != drawn && overlay.as_ref().is_some_and(|o| o.has_desktop()) => {
                            let ov = overlay.as_mut().unwrap();
                            ov.visible = cursor_shown(draw, pointer_visible, &mut os_shows) && !dragging;
                            drag_hidden = draw && dragging;
                            drawn = draw;
                            match ov.compose().and_then(|c| conv.convert(&c)) {
                                Ok(t) => (t, clock::now_us()),
                                Err(_) => continue,
                            }
                        }
                        Ok(capture::Next::Idle) => {
                            let due = cfg.idle_refresh_ms > 0 && last_sent.elapsed() >= Duration::from_millis(cfg.idle_refresh_ms);
                            repeat = settle_on && settle.due(last_change.elapsed(), last_sent.elapsed(), done.load(Ordering::Acquire) == submitted);
                            match (&last_nv12, due || repeat || fi.load(Ordering::Relaxed)) {
                                (Some(t), true) => (Clone::clone(t), clock::now_us()),
                                _ => continue,
                            }
                        }
                        Err(e) => {
                            // E.g. the secure desktop of a UAC prompt, which only a SYSTEM host
                            // may capture: keep retrying, log each distinct error once.
                            let msg = e.to_string();
                            if last_capture_error.as_ref() != Some(&msg) {
                                eprintln!("capture: {msg} (retrying)");
                                last_capture_error = Some(msg);
                            }
                            // Two things retrying can't mend: this end of the stream is over, and
                            // the device's next connection starts a fresh one.
                            if let Err(e) = unsafe { gpu.device.GetDeviceRemovedReason() } {
                                eprintln!("capture: the graphics driver restarted ({e}); ending the stream");
                                break;
                            }
                            let since = *failing_since.get_or_insert_with(Instant::now);
                            if since.elapsed() > Duration::from_secs(5) {
                                failing_since = None; // look again in 5 s
                                if display::rect_of(&d.device_name).is_none() {
                                    eprintln!("capture: {} is gone; ending the stream", d.device_name);
                                    break;
                                }
                            }
                            std::thread::sleep(Duration::from_millis(100));
                            continue;
                        }
                    };
                    failing_since = None;
                    if last_capture_error.take().is_some() {
                        eprintln!("capture: recovered");
                    }
                    let convert_done_us = clock::now_us();
                    let want_bps = target_bps.load(Ordering::Relaxed);
                    if want_bps != applied_bps {
                        match enc.set_bitrate(want_bps) {
                            Ok(()) => eprintln!("encode: bitrate now {:.1} Mbit/s", want_bps as f64 / 1e6),
                            Err(e) => eprintln!("encode: couldn't change the bitrate to {:.1} Mbit/s: {e}", want_bps as f64 / 1e6),
                        }
                        applied_bps = want_bps; // don't retry every frame if the encoder refused
                    }
                    let idr = fi.swap(false, Ordering::AcqRel);
                    repeat &= !idr; // a full picture starts over
                    match enc.submit(&nv12, idr) {
                        Ok(()) => {
                            last_sent = Instant::now();
                            if !repeat {
                                last_change = last_sent;
                            }
                            // Blocks while two frames are already in flight.
                            if meta_tx.send((capture_us, convert_done_us, idr, repeat)).is_err() {
                                break; // collector gone
                            }
                            submitted += 1;
                            while serial && done.load(Ordering::Acquire) < submitted {
                                std::hint::spin_loop();
                            }
                        }
                        Err(e) => {
                            eprintln!("encode: {e}");
                            fi.store(true, Ordering::Relaxed);
                        }
                    }
                    last_nv12 = Some(nv12);
                }
                drop(meta_tx);
                let _ = collector.join();
            })?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Pipeline { info, force_idr, bitrate_bps, draw_cursor, dwm_frames, dwm_merged, windows_cursor, stop, thread: Some(thread) }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e.into())
            }
            Err(_) => Err("media thread died during setup".into()),
        }
    }

    pub fn request_keyframe(&self) {
        self.force_idr.store(true, Ordering::Release);
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{choose_l3, Settle, L3};
    use std::time::Duration;

    #[test]
    fn a_still_picture_is_sharpened_and_then_left_alone() {
        let ms = Duration::from_millis;
        let s = Settle::default();
        const BUDGET: u64 = 85_000;
        // Typing and the pointer: small frames never start it.
        s.encoded(4_000, BUDGET, false);
        assert!(!s.due(ms(500), ms(500), true));
        // A page scrolled: wait for the stillness (longer than a 24 fps video's gaps), the gap
        // between repeats and an empty encoder.
        s.encoded(80_000, BUDGET, false);
        assert!(!s.due(ms(42), ms(42), true));
        assert!(!s.due(ms(200), ms(10), true));
        assert!(!s.due(ms(200), ms(200), false));
        assert!(s.due(ms(80), ms(80), true));
        // A small change in between doesn't cancel what the rest of the picture is owed.
        s.encoded(2_000, BUDGET, false);
        assert!(s.due(ms(80), ms(80), true));
        // It ends when a repeat has next to nothing to add…
        s.encoded(60_000, BUDGET, true);
        assert!(s.due(ms(200), ms(30), true));
        s.encoded(3_000, BUDGET, true);
        assert!(!s.due(ms(500), ms(500), true));
        // …or after a fixed number, whatever the encoder does.
        s.encoded(80_000, BUDGET, false);
        for _ in 0..Settle::REPEATS {
            assert!(s.due(ms(200), ms(30), true));
            s.encoded(80_000, BUDGET, true);
        }
        assert!(!s.due(ms(500), ms(500), true));
    }

    const MB: u32 = 1 << 20;

    fn l3(mask: usize, mb: u32) -> L3 {
        L3 { group: 0, mask, bytes: mb * MB }
    }

    #[test]
    fn this_pc() {
        let (l3s, groups) = super::cache_topology();
        let cpus = unsafe { windows::Win32::System::Threading::GetActiveProcessorCount(0) };
        let m = choose_l3(&l3s, groups, cpus);
        eprintln!("{groups} group(s), {cpus} logical CPUs, L3s {l3s:x?} -> {m:x?}");
        if let Some(m) = m {
            assert!(m.count_ones() < cpus, "a strict subset");
        }
    }

    /// Cache layouts as Windows reports them (one L3 record per cache, group-0 masks).
    #[test]
    fn topologies() {
        // Ryzen 9 5900X (this PC): two CCDs of 6 cores / 12 threads, 32 MB each.
        assert_eq!(choose_l3(&[l3(0xfff, 32), l3(0xfff000, 32)], 1, 24), Some(0xfff));
        // Ryzen 9 5950X / 7950X / 9950X: two CCDs of 8 cores.
        assert_eq!(choose_l3(&[l3(0xffff, 32), l3(0xffff_0000, 32)], 1, 32), Some(0xffff));
        // Ryzen 9 7950X3D / 9950X3D: the V-cache CCD (96 MB), whichever CCD Windows lists it as.
        assert_eq!(choose_l3(&[l3(0xffff, 96), l3(0xffff_0000, 32)], 1, 32), Some(0xffff));
        assert_eq!(choose_l3(&[l3(0xffff, 32), l3(0xffff_0000, 96)], 1, 32), Some(0xffff_0000));
        // Mobile 7945HX / 9955HX (Dragon/Fire Range, two CCDs): pinned like the desktop part.
        assert_eq!(choose_l3(&[l3(0xffff, 32), l3(0xffff_0000, 32)], 1, 32), Some(0xffff));
        // Mobile Ryzen AI 9 HX 370 (Strix Point): 4 Zen 5 cores with 16 MB, 8 Zen 5c with 8 MB.
        assert_eq!(choose_l3(&[l3(0xff, 16), l3(0xff_ff00, 8)], 1, 24), Some(0xff));

        // One L3, more than 12 threads: the first 12, as 1.0 did.
        // Mobile 5900HX / 6900HX / 7840HS (8 cores, 16 threads).
        assert_eq!(choose_l3(&[l3(0xffff, 16)], 1, 16), Some(0xfff));
        // Single-CCD desktops 5800X / 7800X3D / 9700X.
        assert_eq!(choose_l3(&[l3(0xffff, 96)], 1, 16), Some(0xfff));
        // Intel hybrid i9-13900K and Core Ultra 7 155H (P cores first).
        assert_eq!(choose_l3(&[l3(0xffff_ffff, 36)], 1, 32), Some(0xfff));
        assert_eq!(choose_l3(&[l3(0x3f_ffff, 24)], 1, 22), Some(0xfff));
        // Cache topology unreadable: same rule.
        assert_eq!(choose_l3(&[], 1, 16), Some(0xfff));

        // 12 or fewer threads: the first 12 are all of them, nothing to pin.
        assert_eq!(choose_l3(&[l3(0xfff, 32)], 1, 12), None);
        assert_eq!(choose_l3(&[l3(0xff, 16)], 1, 8), None);
        // Threadripper / EPYC with more than 64 threads: several processor groups, not pinned.
        assert_eq!(choose_l3(&[l3(0xffff, 32), l3(0xffff_0000, 32), L3 { group: 1, mask: 0xffff, bytes: 32 * MB }], 2, 64), None);
        // Two tiny clusters (2 threads each), 4 threads in all: not pinned.
        assert_eq!(choose_l3(&[l3(0b11, 4), l3(0b1100, 4)], 1, 4), None);
    }
}
