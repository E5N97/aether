//! The media thread: capture → convert → encode, one dedicated high-priority OS thread. On a CPU
//! with more than one L3 (a multi-CCD Ryzen) it is pinned to the first L3's cores, so capture,
//! encode and collect share a cache and never hop CCDs; other CPUs are left unpinned. Never touches the async
//! runtime; hands finished access units over a bounded channel (newest wins when full).

use crate::{amf, capture, clock, convert, cursor, display};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
    /// Pin the media threads to the first L3 cache domain when the CPU has several (see
    /// [`first_l3_mask`]). Does nothing on single-L3 CPUs.
    pub pin_ccd0: bool,
}

/// Logical processors (group 0) sharing the first L3 cache, when the CPU has more than one L3
/// (Ryzen 5900X/5950X/7950X…: one per CCD). `None` on a single-L3 CPU (most laptops, Intel), where
/// pinning would only take cores away. Detected once from the processor's cache topology.
pub fn first_l3_mask() -> Option<usize> {
    static MASK: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    *MASK.get_or_init(|| {
        let m = detect_first_l3_mask();
        match m {
            Some(m) => eprintln!("pipeline: pinning media threads to the first L3 (CPU mask {m:#x})"),
            None => eprintln!("pipeline: one L3 cache domain, media threads not pinned"),
        }
        m
    })
}

fn detect_first_l3_mask() -> Option<usize> {
    use windows::Win32::System::SystemInformation::{
        GetLogicalProcessorInformationEx, RelationCache, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
    };
    unsafe {
        let mut len = 0u32;
        let _ = GetLogicalProcessorInformationEx(RelationCache, None, &mut len);
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        GetLogicalProcessorInformationEx(RelationCache, Some(buf.as_mut_ptr().cast()), &mut len).ok()?;
        let mut l3 = Vec::new();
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
                    if g.Group == 0 && g.Mask != 0 {
                        l3.push(g.Mask);
                    }
                }
            }
            off += rec.Size as usize;
        }
        if l3.len() < 2 {
            return None;
        }
        // The L3 that holds CPU 0 (the first CCD).
        l3.iter().copied().find(|m| m & 1 == 1).or(l3.first().copied())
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
        let force_idr = Arc::new(AtomicBool::new(true));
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
                let (meta_tx, meta_rx) = std::sync::mpsc::sync_channel::<(u64, u64, bool)>(1);
                let collector = {
                    let (enc, fi, done) = (enc.clone(), fi.clone(), done.clone());
                    let pin = cfg.pin_ccd0;
                    let mut bits = Vec::with_capacity(1 << 20);
                    std::thread::Builder::new().name("aether-collect".into()).spawn(move || {
                        boost_current_thread(pin);
                        for (capture_us, convert_done_us, idr) in meta_rx {
                            match enc.collect(idr, &mut bits) {
                                Ok(keyframe) => sink(EncodedFrame {
                                    data: bits.clone(),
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
                    let (nv12, capture_us) = match cap.next(wait_ms) {
                        Ok(capture::Next::Frame { texture, present_qpc, pointer, accumulated }) => {
                            df.fetch_add(accumulated.max(1) as u64, Ordering::Relaxed);
                            dm.fetch_add(accumulated.saturating_sub(1) as u64, Ordering::Relaxed);
                            let t = match overlay.as_mut() {
                                Some(ov) => {
                                    apply(&pointer, ov);
                                    ov.visible = draw && pointer_visible && !dragging;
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
                            ov.visible = draw && pointer_visible && !dragging;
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
                            ov.visible = draw && pointer_visible && !dragging;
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
                            ov.visible = draw && pointer_visible;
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
                            ov.visible = draw && pointer_visible && !dragging;
                            drag_hidden = draw && dragging;
                            drawn = draw;
                            match ov.compose().and_then(|c| conv.convert(&c)) {
                                Ok(t) => (t, clock::now_us()),
                                Err(_) => continue,
                            }
                        }
                        Ok(capture::Next::Idle) => {
                            let due = cfg.idle_refresh_ms > 0 && last_sent.elapsed() >= Duration::from_millis(cfg.idle_refresh_ms);
                            match (&last_nv12, due || fi.load(Ordering::Relaxed)) {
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
                            std::thread::sleep(Duration::from_millis(100));
                            continue;
                        }
                    };
                    if last_capture_error.take().is_some() {
                        eprintln!("capture: recovered");
                    }
                    let convert_done_us = clock::now_us();
                    let idr = fi.swap(false, Ordering::AcqRel);
                    match enc.submit(&nv12, idr) {
                        Ok(()) => {
                            last_sent = Instant::now();
                            // Blocks while two frames are already in flight.
                            if meta_tx.send((capture_us, convert_done_us, idr)).is_err() {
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
            Ok(Ok(())) => Ok(Pipeline { info, force_idr, draw_cursor, dwm_frames, dwm_merged, windows_cursor, stop, thread: Some(thread) }),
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
    #[test]
    fn first_l3_mask_is_a_subset_of_this_cpu() {
        let m = super::detect_first_l3_mask();
        let n = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
        eprintln!("first L3 mask: {m:?} ({n} logical CPUs)");
        if let Some(m) = m {
            assert!(m & 1 == 1, "contains CPU 0");
            assert!(m.count_ones() as usize > 0 && (m.count_ones() as usize) < n, "a strict subset");
        }
    }
}
