//! Aether host for macOS. Mirrors the API `aether-host` uses from the Windows crate, so the same
//! session code (QUIC, FEC, adaptive bitrate, pairing, stats) serves a Mac:
//! - capture + encode: ScreenCaptureKit → VideoToolbox HEVC (low-latency rate control), in Swift
//!   (`native/`), called through a small C API;
//! - input: CGEvent (Accessibility); sound: ScreenCaptureKit's system audio;
//! - Windows-only parts (service, tray icon, virtual display driver, Ctrl+Alt+Del) are inert.
#![cfg(target_os = "macos")]

pub mod config;
pub mod pairing;

pub use pipeline::{EncodedFrame, Pipeline, PipelineConfig};

mod ffi {
    use std::ffi::{c_char, c_void};
    pub type FrameCb = extern "C" fn(*mut c_void, *const u8, usize, bool, u64, u64);
    pub type AudioCb = extern "C" fn(*mut c_void, *const f32, isize);
    extern "C" {
        pub fn aether_mac_display_count() -> u32;
        pub fn aether_mac_display_peek(i: u32, w: *mut u32, h: *mut u32, hz: *mut u32, id: *mut u32) -> bool;
        pub fn aether_mac_display_info(i: u32, w: *mut u32, h: *mut u32, hz: *mut u32, id: *mut u32) -> bool;
        #[allow(clippy::too_many_arguments)]
        pub fn aether_mac_capture_start(index: u32, w: u32, h: u32, fps: u32, bitrate: u64, idle_ms: u64, cursor: bool, full_chroma: bool,
                                        ctx: *mut c_void, on_frame: FrameCb, actx: *mut c_void, on_audio: Option<AudioCb>,
                                        err: *mut c_char, err_len: isize) -> i32;
        pub fn aether_mac_capture_stop();
        pub fn aether_mac_capture_alive() -> bool;
        pub fn aether_mac_request_keyframe();
        pub fn aether_mac_show_cursor(on: bool);
        pub fn aether_mac_set_bitrate(bps: u64);
        pub fn aether_mac_now_us() -> u64;
        pub fn aether_mac_input_display(id: u32);
        pub fn aether_mac_move_abs(x: f32, y: f32);
        pub fn aether_mac_move_rel(dx: f32, dy: f32);
        pub fn aether_mac_button(b: u32, down: bool);
        pub fn aether_mac_pen(step: u32, x: f32, y: f32, pressure: f32, tilt_x: f32, tilt_y: f32, rotation: f32);
        pub fn aether_mac_scroll(dx: i32, dy: i32);
        pub fn aether_mac_scroll_points(dx: f32, dy: f32, momentum: bool, fingers: u32);
        pub fn aether_mac_pinch(phase: i32, magnification: f32);
        pub fn aether_mac_key(usage: u32, down: bool);
        pub fn aether_mac_text(utf8: *const c_char);
        pub fn aether_mac_locked() -> bool;
        pub fn aether_mac_elsewhere() -> bool;
        pub fn aether_mac_sign_in(utf8: *const c_char) -> bool;
        pub fn aether_mac_release_all();
        pub fn aether_mac_input_allowed() -> bool;
        pub fn aether_mac_text_focus(secure: *mut bool, caret: *mut f32) -> bool;
        pub fn aether_mac_full_chroma() -> bool;
        pub fn aether_mac_vd_create(w: u32, h: u32, hz: u32, only: bool, err: *mut c_char, err_len: isize) -> u32;
        pub fn aether_mac_vd_destroy();
        pub fn aether_mac_announce(name: *const c_char, port: u16, addresses: *const c_char);
        pub fn aether_mac_speakers_mute() -> u32;
        pub fn aether_mac_speakers_unmute(id: u32) -> bool;
        pub fn aether_mac_tray_settings(scale: u32, bitrate: u32, device_size: bool, mute: bool, files: bool);
        pub fn aether_mac_file_received(path: *const c_char);
        pub fn aether_mac_app_run();
        pub fn aether_mac_tray_create(addresses: *const c_char, on_action: extern "C" fn(i32), on_remove: extern "C" fn(*const c_char));
        pub fn aether_mac_tray_addresses(text: *const c_char);
        pub fn aether_mac_tray_devices(text: *const c_char);
        pub fn aether_mac_tray_status(client: *const c_char, detail: *const c_char);
        pub fn aether_mac_tray_live(figures: *const c_char, rate: *const c_char);
        pub fn aether_mac_alert(title: *const c_char, text: *const c_char);
    }
}

pub mod amf {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Codec {
        H264,
        Hevc,
    }
}

pub mod announce {
    //! Bonjour, so devices on the local network can offer this Mac (`native/Announce.swift`).
    use std::ffi::CString;
    pub fn set(name: &str, port: u16, addresses: &str) {
        let (Ok(n), Ok(a)) = (CString::new(name), CString::new(addresses)) else { return };
        unsafe { super::ffi::aether_mac_announce(n.as_ptr(), port, a.as_ptr()) };
    }
    pub fn stop() {
        set("", 0, "");
    }
}

pub mod clock {
    /// Microseconds on mach_absolute_time: the clock ScreenCaptureKit stamps frames with.
    pub fn now_us() -> u64 {
        unsafe { super::ffi::aether_mac_now_us() }
    }
}

pub mod paths {
    use std::path::PathBuf;

    /// `~/Library/Application Support/Aether` (`AETHER_DATA_DIR` overrides it).
    pub fn data_dir() -> PathBuf {
        let dir = match std::env::var_os("AETHER_DATA_DIR") {
            Some(d) => PathBuf::from(d),
            None => PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/tmp".into())).join("Library/Application Support/Aether"),
        };
        let _ = std::fs::create_dir_all(&dir);
        dir
    }
    pub fn data_dirs() -> Vec<PathBuf> {
        vec![data_dir()]
    }
    pub fn config_file() -> PathBuf {
        data_dir().join("config.json")
    }
    pub fn log_file() -> PathBuf {
        data_dir().join("host.log")
    }
    pub fn sessions_dir() -> PathBuf {
        data_dir().join("sessions")
    }
    pub fn sessions_dirs() -> Vec<PathBuf> {
        vec![sessions_dir()]
    }
}

pub mod display {
    #[derive(Clone, Debug)]
    pub struct DisplayInfo {
        pub index: usize,
        pub adapter_index: u32,
        pub output_index: u32,
        pub adapter_name: String,
        pub device_name: String,
        pub width: u32,
        pub height: u32,
        pub refresh_hz: u32,
        pub x: i32,
        pub y: i32,
        /// CGDirectDisplayID.
        pub id: u32,
    }

    pub fn set_dpi_aware() {}

    /// Active displays, the main one first (index 0), sizes in pixels. Wakes a sleeping screen.
    pub fn list() -> anyhow::Result<Vec<DisplayInfo>> {
        let n = unsafe { super::ffi::aether_mac_display_count() };
        Ok(collect(n, |i, w, h, hz, id| unsafe { super::ffi::aether_mac_display_info(i, w, h, hz, id) }))
    }

    /// The same, leaving a sleeping screen asleep (then there may be none).
    pub fn peek() -> anyhow::Result<Vec<DisplayInfo>> {
        Ok(collect(16, |i, w, h, hz, id| unsafe { super::ffi::aether_mac_display_peek(i, w, h, hz, id) }))
    }

    fn collect(n: u32, info: impl Fn(u32, &mut u32, &mut u32, &mut u32, &mut u32) -> bool) -> Vec<DisplayInfo> {
        let mut v = Vec::new();
        for i in 0..n {
            let (mut w, mut h, mut hz, mut id) = (0, 0, 0, 0);
            if info(i, &mut w, &mut h, &mut hz, &mut id) {
                v.push(DisplayInfo {
                    index: i as usize,
                    adapter_index: 0,
                    output_index: i,
                    adapter_name: "Apple".into(),
                    device_name: if i == 0 { "Main display".into() } else { format!("Display {}", i + 1) },
                    width: w,
                    height: h,
                    refresh_hz: hz,
                    x: if i == 0 { 0 } else { 1 },
                    y: 0,
                    id,
                });
            }
        }
        v
    }
}

pub mod pipeline {
    use super::{amf, display, ffi};
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;
    use std::time::Duration;

    #[derive(Clone, Copy, Debug)]
    pub struct PipelineConfig {
        pub display: usize,
        pub codec: amf::Codec,
        pub bitrate_bps: u64,
        pub idle_refresh_ms: u64,
        pub pin_ccd0: bool,
        /// 4:4:4 colour, where the encoder has it.
        pub full_chroma: bool,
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

    pub type FrameSink = Box<dyn FnMut(EncodedFrame) + Send>;

    pub struct Pipeline {
        pub info: VideoInfo,
        pub force_idr: Arc<AtomicBool>,
        pub bitrate_bps: Arc<AtomicU64>,
        pub draw_cursor: Arc<AtomicBool>,
        pub dwm_frames: Arc<AtomicU64>,
        pub dwm_merged: Arc<AtomicU64>,
        pub windows_cursor: Arc<AtomicBool>,
        stop: Arc<AtomicBool>,
        watcher: Option<JoinHandle<()>>,
        sink: *mut Mutex<FrameSink>,
    }

    // The raw sink pointer is only touched by the encoder callback and freed after capture stops.
    unsafe impl Send for Pipeline {}

    extern "C" fn on_frame(ctx: *mut c_void, data: *const u8, len: usize, key: bool, capture_us: u64, done_us: u64) {
        if ctx.is_null() || data.is_null() {
            return;
        }
        let sink = unsafe { &*(ctx as *const Mutex<FrameSink>) };
        let bytes = unsafe { std::slice::from_raw_parts(data, len) }.to_vec();
        let capture_us = capture_us.min(done_us);
        if let Ok(mut s) = sink.lock() {
            s(EncodedFrame { data: bytes, keyframe: key, capture_us, convert_done_us: capture_us, encode_done_us: done_us });
        }
    }

    /// This Mac's encoder has 4:4:4 (Apple silicon).
    pub fn full_chroma() -> bool {
        static CAN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *CAN.get_or_init(|| unsafe { ffi::aether_mac_full_chroma() })
    }

    impl Pipeline {
        pub fn start(cfg: PipelineConfig, sink: FrameSink) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
            let displays = display::list()?;
            let d = displays.get(cfg.display).ok_or("no such display")?.clone();
            let scale = crate::config::Config::load().stream_scale.clamp(50, 100);
            let info = VideoInfo {
                width: (d.width * scale / 100) & !1,
                height: (d.height * scale / 100) & !1,
                fps: d.refresh_hz.clamp(30, 120),
            };
            unsafe { ffi::aether_mac_input_display(d.id) };
            let sink = Box::into_raw(Box::new(Mutex::new(sink)));
            let mut err = [0 as std::ffi::c_char; 512];
            // A still screen sends nothing; re-send the last image every 50 ms so the media engine
            // stays clocked up (a cold encoder took ~15 ms longer on the next real frame).
            let idle = std::env::var("AETHER_IDLE_MS").ok().and_then(|v| v.parse().ok())
                .unwrap_or(if cfg.idle_refresh_ms == 0 { 50 } else { cfg.idle_refresh_ms });
            let r = unsafe {
                ffi::aether_mac_capture_start(cfg.display as u32, info.width, info.height, info.fps, cfg.bitrate_bps, idle, false, cfg.full_chroma,
                                              sink as *mut c_void, on_frame, std::ptr::null_mut(), Some(super::audio::on_audio),
                                              err.as_mut_ptr(), err.len() as isize)
            };
            if r != 0 {
                drop(unsafe { Box::from_raw(sink) });
                let msg = unsafe { std::ffi::CStr::from_ptr(err.as_ptr()) }.to_string_lossy().into_owned();
                return Err(msg.into());
            }
            let force_idr = Arc::new(AtomicBool::new(true));
            let bitrate_bps = Arc::new(AtomicU64::new(cfg.bitrate_bps));
            let stop = Arc::new(AtomicBool::new(false));
            // The device's pointer is shown on the device; the video carries it only when the
            // device locks its pointer (games) and asks for it.
            let draw_cursor = Arc::new(AtomicBool::new(false));
            // Keyframe requests, bitrate and cursor changes go to the capture as soon as they're made.
            let watcher = {
                let (force, rate, stop, cursor) = (force_idr.clone(), bitrate_bps.clone(), stop.clone(), draw_cursor.clone());
                let mut applied = cfg.bitrate_bps;
                let mut shown = false;
                let frames = sink as usize; // freed only after this thread has been joined
                let mut turns = 0u32;
                std::thread::Builder::new().name("aether-encoder-control".into()).spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        if force.swap(false, Ordering::AcqRel) {
                            unsafe { ffi::aether_mac_request_keyframe() };
                        }
                        let c = cursor.load(Ordering::Relaxed);
                        if c != shown {
                            shown = c;
                            unsafe { ffi::aether_mac_show_cursor(c) };
                        }
                        let b = rate.load(Ordering::Relaxed);
                        if b != applied && b > 0 {
                            applied = b;
                            unsafe { ffi::aether_mac_set_bitrate(b) };
                        }
                        // The capture stopped by itself: let go of the session's end, so it ends
                        // and the device reconnects, instead of watching a picture that never moves.
                        turns = turns.wrapping_add(1);
                        if turns % 100 == 0 && !unsafe { ffi::aether_mac_capture_alive() } {
                            eprintln!("capture: stopped by macOS; ending the stream");
                            if let Ok(mut s) = unsafe { &*(frames as *const Mutex<FrameSink>) }.lock() {
                                *s = Box::new(|_| {});
                            }
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(2));
                    }
                })?
            };
            Ok(Pipeline {
                info,
                force_idr,
                bitrate_bps,
                draw_cursor,
                dwm_frames: Arc::new(AtomicU64::new(0)),
                dwm_merged: Arc::new(AtomicU64::new(0)),
                windows_cursor: Arc::new(AtomicBool::new(false)),
                stop,
                watcher: Some(watcher),
                sink,
            })
        }

        pub fn request_keyframe(&self) {
            self.force_idr.store(true, Ordering::Release);
        }
    }

    impl Drop for Pipeline {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(t) = self.watcher.take() {
                let _ = t.join();
            }
            unsafe { ffi::aether_mac_capture_stop() };
            // The encoder has delivered its last frame: the sink can go.
            drop(unsafe { Box::from_raw(self.sink) });
        }
    }
}

pub mod audio {
    //! The Mac's sound from ScreenCaptureKit (started with the video), cut into the 5 ms packets
    //! of 48 kHz stereo i16 that the session announces.
    use std::ffi::c_void;
    use std::sync::Mutex;

    pub const SAMPLE_RATE: u32 = 48_000;
    pub const CHANNELS: usize = 2;
    pub const FRAME_SAMPLES: usize = 240;
    pub const FRAME_LEN: usize = FRAME_SAMPLES * CHANNELS;
    pub type FrameSink = Box<dyn FnMut(u64, &[i16]) + Send>;

    static SINK: Mutex<Option<(FrameSink, Vec<i16>)>> = Mutex::new(None);

    pub(crate) extern "C" fn on_audio(_ctx: *mut c_void, data: *const f32, frames: isize) {
        if data.is_null() || frames <= 0 {
            return;
        }
        let pcm = unsafe { std::slice::from_raw_parts(data, frames as usize * CHANNELS) };
        let Ok(mut g) = SINK.lock() else { return };
        let Some((sink, buf)) = g.as_mut() else {
            if std::env::var_os("AETHER_TIMING").is_some() {
                eprintln!("audio: {frames} frames before the sink was set");
            }
            return;
        };
        buf.extend(pcm.iter().map(|s| (s.clamp(-1.0, 1.0) * 32767.0) as i16));
        let now = super::clock::now_us();
        while buf.len() >= FRAME_LEN {
            sink(now, &buf[..FRAME_LEN]);
            buf.drain(..FRAME_LEN);
        }
    }

    /// The output muted for this session ("Silence Speakers While Connected"); 0: none.
    static MUTED: Mutex<u32> = Mutex::new(0);

    fn muted_file() -> std::path::PathBuf {
        crate::paths::data_dir().join("speakers-muted.txt")
    }

    fn silence() {
        let mut m = MUTED.lock().unwrap();
        // Written first: after a crash the next start turns the sound back on.
        if *m != 0 || std::fs::write(muted_file(), "").is_err() {
            return;
        }
        *m = unsafe { super::ffi::aether_mac_speakers_mute() };
        let _ = if *m == 0 { std::fs::remove_file(muted_file()) } else { std::fs::write(muted_file(), m.to_string()) };
        if *m != 0 {
            println!("  audio: the Mac's speakers are silent while the device is connected");
        }
    }

    fn unsilence() {
        let mut m = MUTED.lock().unwrap();
        if *m != 0 && unsafe { super::ffi::aether_mac_speakers_unmute(*m) } {
            let _ = std::fs::remove_file(muted_file());
        }
        *m = 0;
    }

    /// Turn the speakers back on after a session that never ended (crash, power).
    pub fn recover() {
        let Ok(id) = std::fs::read_to_string(muted_file()) else { return };
        if let Ok(id) = id.trim().parse::<u32>() {
            unsafe { super::ffi::aether_mac_speakers_unmute(id) };
        }
        let _ = std::fs::remove_file(muted_file());
    }

    pub struct AudioCapture {
        pub description: String,
    }

    impl AudioCapture {
        pub fn start(sink: FrameSink) -> anyhow::Result<AudioCapture> {
            *SINK.lock().unwrap() = Some((sink, Vec::with_capacity(FRAME_LEN * 4)));
            if crate::config::Config::load().mute_speakers {
                silence();
            }
            Ok(AudioCapture { description: "system audio (ScreenCaptureKit), 48 kHz stereo".into() })
        }
    }

    impl Drop for AudioCapture {
        fn drop(&mut self) {
            *SINK.lock().unwrap() = None;
            unsilence();
        }
    }
}

pub mod pads {
    /// macOS only lets apps with a special permission from Apple make a virtual controller.
    pub fn available() -> bool {
        false
    }
}

pub mod input {
    use super::ffi;
    use aether_host_core::pen::{self, Sample, Step, Tracker};
    use std::time::{Duration, Instant};
    use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
    use std::thread::JoinHandle;

    #[derive(Clone, Copy, Debug)]
    pub struct Rect {
        pub x: i32,
        pub y: i32,
        pub width: i32,
        pub height: i32,
    }

    /// CGEvent injection into the display being streamed (set when the pipeline starts).
    #[derive(Default)]
    pub struct Injector {
        pen: Tracker,
    }

    impl Injector {
        pub fn key(&mut self, usage: u32, down: bool) {
            unsafe { ffi::aether_mac_key(usage, down) }
        }
        /// Type characters, whatever the Mac's keyboard layout.
        pub fn text(&mut self, text: &str) {
            let clean: String = text.chars().filter(|c| !c.is_control()).take(4096).collect();
            if let Ok(c) = std::ffi::CString::new(clean) {
                unsafe { ffi::aether_mac_text(c.as_ptr()) }
            }
        }
        pub fn move_abs(&mut self, x: f32, y: f32) {
            // One bad number must not bring the host down (Swift traps on converting it).
            if x.is_finite() && y.is_finite() {
                unsafe { ffi::aether_mac_move_abs(x, y) }
            }
        }
        pub fn move_rel(&mut self, dx: f32, dy: f32) {
            if dx.is_finite() && dy.is_finite() {
                unsafe { ffi::aether_mac_move_rel(dx.clamp(-1e5, 1e5), dy.clamp(-1e5, 1e5)) }
            }
        }
        /// The device's pencil, as a tablet's pen.
        pub fn pen(&mut self, p: &pen::Message) {
            for (step, s) in self.pen.event(p, Instant::now()) {
                Self::pen_step(step, &s);
            }
        }
        fn pen_tick(&mut self) {
            if let Some((step, s)) = self.pen.tick(Instant::now()) {
                Self::pen_step(step, &s);
            }
        }
        fn pen_step(step: Step, s: &Sample) {
            let step = match step {
                Step::Hover => 0,
                Step::Down => 1,
                Step::Move => 2,
                Step::Up => 3,
                Step::Leave => 4,
            };
            unsafe { ffi::aether_mac_pen(step, s.x, s.y, s.pressure, s.tilt_x, s.tilt_y, s.rotation) }
        }
        pub fn on_rumble(&mut self, _: impl Fn(u32, f32, f32) + Send + Sync + 'static) {}
        pub fn gamepad(&mut self, _: aether_host_core::pads::Message) {}
        /// macOS has no touch screens.
        pub fn touch(&mut self, _: &aether_host_core::touch::Message) {}
        pub fn take_top_edge(&mut self) -> bool {
            false
        }
        pub fn button(&mut self, button: u32, down: bool) {
            unsafe { ffi::aether_mac_button(button, down) }
        }
        pub fn scroll(&mut self, dx: i32, dy: i32) {
            unsafe { ffi::aether_mac_scroll(dx, dy) }
        }
        /// Trackpad scroll in points; `momentum` = the device's coasting after lift-off, `fingers`
        /// as in the protocol.
        pub fn scroll_points(&mut self, dx: f32, dy: f32, momentum: bool, fingers: u32) {
            if dx.is_finite() && dy.is_finite() {
                unsafe { ffi::aether_mac_scroll_points(dx.clamp(-1e5, 1e5), dy.clamp(-1e5, 1e5), momentum, fingers) }
            }
        }
        /// Two fingers closing or opening on the device's trackpad.
        pub fn pinch(&mut self, phase: i32, magnification: f32) {
            if magnification.is_finite() {
                unsafe { ffi::aether_mac_pinch(phase, magnification.clamp(-1.0, 1.0)) }
            }
        }
        pub fn release_all(&mut self) {
            for (step, s) in self.pen.lift() {
                Self::pen_step(step, &s);
            }
            unsafe { ffi::aether_mac_release_all() }
        }
    }

    impl Drop for Injector {
        fn drop(&mut self) {
            self.release_all();
        }
    }

    type Job = Box<dyn FnOnce(&mut Injector) + Send>;

    pub struct InputThread {
        tx: Option<Sender<Job>>,
        thread: Option<JoinHandle<()>>,
    }

    impl InputThread {
        pub fn spawn(_rect: Option<Rect>) -> InputThread {
            if !unsafe { ffi::aether_mac_input_allowed() } {
                eprintln!("input: Accessibility is not allowed for Aether Host: the device can watch but not control");
            }
            let (tx, rx) = channel::<Job>();
            let thread = std::thread::Builder::new()
                .name("aether-input".into())
                .spawn(move || {
                    let mut inj = Injector::default();
                    loop {
                        let wait = Duration::from_millis(if inj.pen.near() { 50 } else { 60_000 });
                        match rx.recv_timeout(wait) {
                            Ok(job) => job(&mut inj),
                            Err(RecvTimeoutError::Timeout) => {}
                            Err(RecvTimeoutError::Disconnected) => break,
                        }
                        inj.pen_tick();
                    }
                })
                .ok();
            InputThread { tx: Some(tx), thread }
        }

        pub fn run(&self, f: impl FnOnce(&mut Injector) + Send + 'static) {
            if let Some(tx) = &self.tx {
                let _ = tx.send(Box::new(f));
            }
        }
    }

    impl Drop for InputThread {
        fn drop(&mut self) {
            self.tx.take();
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }
}

pub mod text_focus {
    pub use aether_host_core::text_focus::Focus;

    /// What has the keyboard focus. Blocking; nothing when unknown. The Mac knows by itself which
    /// display is streamed.
    pub fn look(_: Option<super::input::Rect>) -> Focus {
        let (mut secure, mut c) = (false, [0f32; 4]);
        let editable = unsafe { super::ffi::aether_mac_text_focus(&mut secure, c.as_mut_ptr()) };
        Focus { editable, secure, caret: (editable && c[3] > 0.0).then_some(c) }
    }
}

pub mod clipboard {
    //! The shared clipboard on the Mac: NSPasteboard (`native/Pasteboard.swift`), watched by
    //! polling its change count (macOS has no change notification), ignoring our own writes.
    use aether_host_core::clipboard::{ChangeListener, ClipItem, HostClipboard, MIME_PNG, MIME_TEXT};
    use std::ffi::{c_char, c_void, CStr};
    use std::sync::atomic::{AtomicIsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    type ItemCb = extern "C" fn(*mut c_void, *const c_char, *const u8, usize);
    extern "C" {
        fn aether_mac_clip_change_count() -> isize;
        fn aether_mac_clip_files(ctx: *mut c_void, cb: ItemCb);
        fn aether_mac_clip_read(ctx: *mut c_void, cb: ItemCb);
        fn aether_mac_clip_write(text: *const u8, text_len: usize, png: *const u8, png_len: usize) -> isize;
    }

    extern "C" fn collect(ctx: *mut c_void, mime: *const c_char, data: *const u8, len: usize) {
        let items = unsafe { &mut *(ctx as *mut Vec<ClipItem>) };
        if mime.is_null() || data.is_null() {
            return;
        }
        let mime = unsafe { CStr::from_ptr(mime) }.to_string_lossy().into_owned();
        items.push(ClipItem { mime, data: unsafe { std::slice::from_raw_parts(data, len) }.to_vec() });
    }

    fn read_now() -> Vec<ClipItem> {
        let mut items: Vec<ClipItem> = Vec::new();
        unsafe { aether_mac_clip_read(&mut items as *mut _ as *mut c_void, collect) };
        items
    }

    pub struct WinClipboard {
        listener: Arc<Mutex<Option<ChangeListener>>>,
        /// The change count our last write produced: that change is not reported.
        own: Arc<AtomicIsize>,
    }

    impl WinClipboard {
        pub fn start() -> anyhow::Result<Arc<WinClipboard>> {
            let listener: Arc<Mutex<Option<ChangeListener>>> = Arc::new(Mutex::new(None));
            let own = Arc::new(AtomicIsize::new(-1));
            let (l, o) = (listener.clone(), own.clone());
            std::thread::Builder::new().name("aether-clipboard".into()).spawn(move || {
                let mut seen = unsafe { aether_mac_clip_change_count() };
                loop {
                    std::thread::sleep(Duration::from_millis(250));
                    let now = unsafe { aether_mac_clip_change_count() };
                    if now == seen {
                        continue;
                    }
                    seen = now;
                    if now == o.load(Ordering::Acquire) {
                        continue; // our own write
                    }
                    let guard = l.lock().unwrap();
                    if let Some(f) = guard.as_ref() {
                        f(read_now());
                    }
                }
            })?;
            Ok(Arc::new(WinClipboard { listener, own }))
        }
    }

    impl HostClipboard for WinClipboard {
        fn read(&self) -> anyhow::Result<Vec<ClipItem>> {
            Ok(read_now())
        }
        fn files(&self) -> Vec<std::path::PathBuf> {
            let mut items: Vec<ClipItem> = Vec::new();
            unsafe { aether_mac_clip_files(&mut items as *mut _ as *mut c_void, collect) };
            use std::os::unix::ffi::OsStringExt;
            items.into_iter().map(|i| std::ffi::OsString::from_vec(i.data).into()).collect()
        }
        fn write(&self, items: &[ClipItem]) -> anyhow::Result<()> {
            let text = items.iter().find(|i| i.mime == MIME_TEXT);
            let png = items.iter().find(|i| i.mime == MIME_PNG);
            if text.is_none() && png.is_none() {
                anyhow::bail!("nothing the Mac's clipboard can hold");
            }
            let (t, tl) = text.map_or((std::ptr::null(), 0), |i| (i.data.as_ptr(), i.data.len()));
            let (p, pl) = png.map_or((std::ptr::null(), 0), |i| (i.data.as_ptr(), i.data.len()));
            let count = unsafe { aether_mac_clip_write(t, tl, p, pl) };
            self.own.store(count, Ordering::Release);
            Ok(())
        }
        fn set_listener(&self, listener: Option<ChangeListener>) {
            *self.listener.lock().unwrap() = listener;
        }
    }

    // The Windows clipboard self-test's helpers: not needed on the Mac.
    pub fn has_bitmap() -> bool {
        false
    }
    pub fn encode_png(_w: u32, _h: u32, _rgba: &[u8], _opaque: bool) -> anyhow::Result<Vec<u8>> {
        anyhow::bail!("not on the Mac")
    }
    pub fn decode_png(_data: &[u8]) -> anyhow::Result<(u32, u32, Vec<u8>)> {
        anyhow::bail!("not on the Mac")
    }
}

/// File work as the person whose Mac this is: the host is their own app.
pub mod user_files {
    use std::path::{Path, PathBuf};
    pub use aether_host_core::files::as_self as as_user;

    pub fn downloads() -> anyhow::Result<PathBuf> {
        let home = std::env::var_os("HOME").ok_or_else(|| anyhow::anyhow!("no home folder"))?;
        Ok(PathBuf::from(home).join("Downloads"))
    }

    /// The Downloads stack in the Dock bounces, as after any download.
    pub fn received(path: &Path) {
        if let Ok(p) = std::ffi::CString::new(path.to_string_lossy().as_bytes()) {
            unsafe { super::ffi::aether_mac_file_received(p.as_ptr()) };
        }
    }
}

pub mod sys {
    pub fn is_elevated() -> bool {
        true // nothing to elevate for on the Mac
    }
    /// Not offered on the Mac yet.
    pub fn lock() -> Result<(), String> {
        Err("not on the Mac yet".into())
    }
    pub fn session_id() -> u32 {
        0
    }
    pub fn local_time() -> (u16, u16, u16, u16, u16, u16) {
        unsafe {
            let t = libc::time(std::ptr::null_mut());
            let mut tm: libc::tm = std::mem::zeroed();
            libc::localtime_r(&t, &mut tm);
            ((tm.tm_year + 1900) as u16, (tm.tm_mon + 1) as u16, tm.tm_mday as u16, tm.tm_hour as u16, tm.tm_min as u16, tm.tm_sec as u16)
        }
    }
    pub fn local_time_string() -> String {
        let (y, mo, d, h, mi, s) = local_time();
        format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
    }
    pub fn spawn_as_console_user(_command_line: &str) -> Result<(), String> {
        Err("not on the Mac".into())
    }
    pub fn run_self_elevated(_args: &[&str]) -> Result<u32, String> {
        Err("not on the Mac".into())
    }
}

pub mod sas {
    pub fn send() -> Result<(), String> {
        Err("Ctrl+Alt+Del is a Windows key".into())
    }
}

pub mod service {
    //! Windows service: none on the Mac (the host is an app in the signed-in session).
    use std::path::PathBuf;
    pub const SERVICE_NAME: &str = "Aether Host";
    pub const EXIT_QUIT: u32 = 0x51;
    pub const EXIT_RESTART: u32 = 0x52;
    pub fn installed() -> bool {
        false
    }
    pub fn running() -> bool {
        false
    }
    pub fn status_text() -> String {
        "not available on the Mac".into()
    }
    pub fn start() -> Result<(), String> {
        Err("no service on the Mac".into())
    }
    pub fn stop() -> Result<(), String> {
        Err("no service on the Mac".into())
    }
    pub fn installed_exe() -> PathBuf {
        std::env::current_exe().unwrap_or_default()
    }
    pub fn install(_serve_args: &[String]) -> Result<(), String> {
        Err("no service on the Mac".into())
    }
    pub fn uninstall(_keep_exe: bool) -> Result<(), String> {
        Err("no service on the Mac".into())
    }
    pub fn run_dispatcher(_child_args: Vec<String>) -> Result<(), String> {
        Err("no service on the Mac".into())
    }
    pub fn watch_stop_event(_on_stop: impl FnOnce() + Send + 'static) {}
}

pub mod tray {
    //! The menu-bar icon: status, addresses, live figures, Disconnect and Quit.
    use std::ffi::CString;
    use std::path::Path;
    use std::sync::OnceLock;

    pub use crate::sys::is_elevated;

    #[derive(Clone, PartialEq, Eq)]
    pub enum Status {
        Waiting,
        Streaming { client: String, detail: String },
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub struct Live {
        pub mbps: f32,
        pub fps: f32,
        pub latency_ms: f32,
        pub target_mbps: f32,
        pub max_mbps: f32,
        pub adaptive: bool,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Action {
        Disconnect,
        Restart,
        Quit,
        Service(bool),
        Unpaired(String),
    }

    type OnAction = Box<dyn Fn(Action) + Send + Sync>;
    static ON_ACTION: OnceLock<OnAction> = OnceLock::new();

    /// The menu's codes for the bitrate: this + Mbit/s (+ 0 = automatic). The others are in `TrayAction`
    /// (native/StatusItem.swift).
    const BITRATE: i32 = 1000;

    fn save(f: impl FnOnce(&mut crate::config::Config)) {
        if let Err(e) = crate::config::Config::update(f) {
            // Not here: this is the menu's thread, and the box waits for OK.
            std::thread::spawn(move || error_box(&format!("Could not save the setting:\n\n{e}")));
        }
    }

    fn show_settings(c: &crate::config::Config) {
        unsafe { super::ffi::aether_mac_tray_settings(c.stream_scale, c.bitrate_mbps.unwrap_or(0), c.virtual_display, c.mute_speakers, c.file_transfer) };
    }

    /// In Finder or the app for logs.
    fn open(path: std::path::PathBuf) {
        std::thread::spawn(move || {
            let ok = std::process::Command::new("/usr/bin/open").arg(&path).status().is_ok_and(|s| s.success());
            if !ok {
                error_box(&format!("Could not open {}", path.display()));
            }
        });
    }

    /// The first line of the bitrate menu while a device is connected.
    fn rate_note(l: &Live) -> String {
        if l.max_mbps <= 0.0 {
            return String::new();
        }
        let now = format!("Now {:.0} Mbit/s", l.mbps);
        if !l.adaptive {
            format!("{now} · adapting is off")
        } else if l.target_mbps + 0.5 < l.max_mbps {
            format!("{now} · lowered to {:.0} of {:.0}", l.target_mbps, l.max_mbps)
        } else {
            format!("{now} · full rate ({:.0})", l.max_mbps)
        }
    }

    extern "C" fn on_action(code: i32) {
        let Some(f) = ON_ACTION.get() else { return };
        match code {
            1 => f(Action::Disconnect),
            // Picture: Sharp / Balanced. Saved, then the session restarts so it applies now.
            3 | 4 => {
                let scale = if code == 3 { 100 } else { 75 };
                if let Err(e) = crate::config::Config::update(|c| c.stream_scale = scale) {
                    eprintln!("could not save the picture setting: {e}");
                }
                println!("picture: {scale}% of the display's pixels");
                f(Action::Disconnect);
            }
            // From the next connection: silence the speakers, a display in the device's size, the bitrate.
            6 => save(|c| c.mute_speakers = !c.mute_speakers),
            7 => save(|c| c.file_transfer = !c.file_transfer),
            8 => save(|c| c.virtual_display = !c.virtual_display),
            BITRATE.. => save(|c| c.bitrate_mbps = Some((code - BITRATE) as u32).filter(|b| *b > 0)),
            9 => open(crate::paths::sessions_dir()),
            10 => open(crate::paths::log_file()),
            // The menu is opening: the settings as they are now, and who is paired.
            5 => {
                show_settings(&crate::config::Config::load());
                let list: Vec<String> = crate::pairing::Allowlist::host()
                    .list()
                    .iter()
                    .map(|d| {
                        let (when, never) = if d.last_seen > 0 { (d.last_seen, 0) } else { (d.paired_at, 1) };
                        format!("{}\t{when}\t{never}\t{}", d.fingerprint, d.name.replace(['\n', '\t'], " "))
                    })
                    .collect();
                let t = c(&list.join("\n"));
                unsafe { super::ffi::aether_mac_tray_devices(t.as_ptr()) };
            }
            2 => f(Action::Quit),
            _ => {}
        }
    }

    extern "C" fn on_remove(key: *const std::ffi::c_char) {
        if key.is_null() {
            return;
        }
        let key = unsafe { std::ffi::CStr::from_ptr(key) }.to_string_lossy().into_owned();
        match crate::pairing::Allowlist::host().remove(&key) {
            Ok(_) => {
                println!("removed the paired device {}", &key[..key.len().min(16)]);
                if let Some(f) = ON_ACTION.get() {
                    f(Action::Unpaired(key));
                }
            }
            Err(e) => eprintln!("could not remove the paired device: {e}"),
        }
    }

    fn c(s: &str) -> CString {
        CString::new(s.replace('\0', "")).unwrap_or_default()
    }

    /// Run the menu bar on this (the main) thread; never returns. The session engine must be
    /// running on another thread.
    pub fn run_main_loop() -> ! {
        unsafe { super::ffi::aether_mac_app_run() };
        std::process::exit(0)
    }

    #[derive(Clone)]
    pub struct Tray;

    impl Tray {
        pub fn spawn(addresses: Vec<String>, _service_host: bool, on: impl Fn(Action) + Send + Sync + 'static) -> Tray {
            let _ = ON_ACTION.set(Box::new(on));
            let list = c(&addresses.join("\n"));
            unsafe { super::ffi::aether_mac_tray_create(list.as_ptr(), on_action, on_remove) };
            Tray
        }
        pub fn set_public_networks(&self, _: Vec<String>) {}
        pub fn set_addresses(&self, addresses: Vec<String>) {
            let t = c(&addresses.join("\n"));
            unsafe { super::ffi::aether_mac_tray_addresses(t.as_ptr()) };
        }
        pub fn set_status(&self, status: Status) {
            let (client, detail) = match status {
                Status::Waiting => (c(""), c("")),
                // A name always: without one the menu shows that nobody is connected.
                Status::Streaming { client, detail } => (c(if client.trim().is_empty() { "A device" } else { &client }), c(&detail)),
            };
            unsafe { super::ffi::aether_mac_tray_status(client.as_ptr(), detail.as_ptr()) };
        }
        pub fn toast(&self, title: &str, body: &str) {
            println!("{title}: {body}");
        }
        pub fn set_live(&self, live: Live) {
            let mut t = format!("{:.0} Mbit/s", live.mbps);
            if live.latency_ms > 0.0 {
                t.push_str(&format!(" · {:.1} ms", live.latency_ms));
            }
            let (t, rate) = (c(&t), c(&rate_note(&live)));
            unsafe { super::ffi::aether_mac_tray_live(t.as_ptr(), rate.as_ptr()) };
        }
    }

    pub fn about(_service_host: bool, _service_installed: bool, addresses: &[String]) {
        println!("Aether Host {} for macOS · {}", env!("CARGO_PKG_VERSION"), addresses.join(", "));
    }
    pub fn remove() {}

    /// Send stdout and stderr to `path` (the previous log is kept as `host.prev.log`).
    pub fn log_to_file(path: &Path) -> bool {
        use std::os::unix::io::AsRawFd;
        let _ = std::fs::rename(path, path.with_file_name("host.prev.log"));
        let Ok(f) = std::fs::OpenOptions::new().create(true).append(true).open(path) else { return false };
        unsafe {
            libc::dup2(f.as_raw_fd(), 1);
            libc::dup2(f.as_raw_fd(), 2);
        }
        std::mem::forget(f);
        true
    }
    fn alert(message: &str) {
        let (t, m) = (c("Aether Host"), c(message));
        unsafe { super::ffi::aether_mac_alert(t.as_ptr(), m.as_ptr()) };
    }
    pub fn error_box(message: &str) {
        eprintln!("{message}");
        alert(message);
    }
    pub fn info_box(message: &str) {
        println!("{message}");
        alert(message);
    }
    pub fn relaunch_elevated() -> bool {
        false
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::config::Config;
        use std::sync::Mutex;

        /// Every choice in the menu ends up in the settings file; nothing else quits the host.
        #[test]
        fn choices_are_saved() {
            let dir = std::env::temp_dir().join(format!("aether-menu-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            std::env::set_var("AETHER_DATA_DIR", &dir);
            assert!(crate::paths::config_file().starts_with(&dir), "never the real settings");
            static SAID: Mutex<Vec<Action>> = Mutex::new(Vec::new());
            let _ = ON_ACTION.set(Box::new(|a| SAID.lock().unwrap().push(a)));
            let before = Config::load();
            for code in [6, 7, 8, BITRATE + 120, 4] {
                on_action(code);
            }
            let c = Config::load();
            assert_eq!((c.mute_speakers, c.file_transfer, c.virtual_display), (!before.mute_speakers, !before.file_transfer, !before.virtual_display));
            assert_eq!((c.bitrate_mbps, c.stream_scale), (Some(120), 75));
            on_action(BITRATE);
            on_action(3);
            assert_eq!((Config::load().bitrate_mbps, Config::load().stream_scale), (None, 100));
            on_action(99);
            assert_eq!(*SAID.lock().unwrap(), [Action::Disconnect, Action::Disconnect]);
            on_action(2);
            assert_eq!(SAID.lock().unwrap().last(), Some(&Action::Quit));
            std::fs::remove_dir_all(&dir).unwrap();
        }

        #[test]
        fn bitrate_note() {
            let l = Live { mbps: 46.2, max_mbps: 80.0, target_mbps: 80.0, adaptive: true, ..Default::default() };
            assert_eq!(rate_note(&l), "Now 46 Mbit/s · full rate (80)");
            assert_eq!(rate_note(&Live { target_mbps: 40.0, ..l }), "Now 46 Mbit/s · lowered to 40 of 80");
            assert_eq!(rate_note(&Live::default()), "");
        }
    }
}

pub mod network {
    /// Windows' public and private networks have no counterpart here.
    pub fn public(_lan: &[String]) -> Vec<String> {
        Vec::new()
    }
}

pub mod wake {
    /// Turning the screen on and lifting the lock screen's picture are for Windows.
    pub fn screen() {}
    pub fn show_sign_in() {}
}

/// Sign in from the device, which keeps the password behind Face ID: typed at the lock screen only.
pub mod sign_in {
    /// The screen is locked and wants the password.
    pub fn wanted() -> bool {
        unsafe { super::ffi::aether_mac_locked() }
    }
    /// Typing needs Accessibility, like all input.
    pub fn available() -> bool {
        unsafe { super::ffi::aether_mac_input_allowed() }
    }
    pub fn sign_in(secret: &str) -> Result<(), &'static str> {
        let typed = std::ffi::CString::new(secret).is_ok_and(|s| unsafe { super::ffi::aether_mac_sign_in(s.as_ptr()) });
        if typed { Ok(()) } else { Err("the Mac is not locked") }
    }
}

pub mod desktop {
    /// Windows' secure desktop has no counterpart here.
    pub fn is_users() -> bool {
        true
    }
    /// Another account has this Mac's screen (fast user switching).
    pub fn elsewhere() -> bool {
        unsafe { super::ffi::aether_mac_elsewhere() }
    }
}

pub mod vdd {
    //! A display sized for the device (CGVirtualDisplay, `native/VirtualDisplay.swift`). Nothing to
    //! install, and nothing to recover: it goes away with the process.
    use crate::display::{self, DisplayInfo};

    pub fn available() -> bool {
        true
    }
    pub fn check() -> anyhow::Result<()> {
        Ok(())
    }
    pub fn keep_only(_device_name: &str) -> anyhow::Result<bool> {
        Ok(false) // the other screens mirror it until the session ends
    }
    pub fn recover() {}

    /// Windows only: a Mac's display has points and pixels, and no percentage.
    pub fn set_scale(_device_name: &str, _percent: u32) -> anyhow::Result<(u32, u32)> {
        anyhow::bail!("not on a Mac")
    }

    pub struct VirtualDisplay {
        pub device_name: String,
        pub alone: bool,
        pub beside_prompt: bool, // Windows only
        id: u32,
    }

    impl VirtualDisplay {
        pub fn create(width: u32, height: u32, refresh: u32, only: bool, _scale: u32, _device: &str) -> anyhow::Result<VirtualDisplay> {
            if width < 640 || height < 480 {
                anyhow::bail!("{width}x{height} is too small for a display");
            }
            let mut err = [0 as std::ffi::c_char; 512];
            let id = unsafe { super::ffi::aether_mac_vd_create(width, height, refresh, only, err.as_mut_ptr(), err.len() as isize) };
            if id == 0 {
                anyhow::bail!("{}", unsafe { std::ffi::CStr::from_ptr(err.as_ptr()) }.to_string_lossy());
            }
            Ok(VirtualDisplay { device_name: "Aether".into(), alone: only, beside_prompt: false, id })
        }

        pub fn info(&self) -> anyhow::Result<DisplayInfo> {
            let mut d = display::list()?
                .into_iter()
                .find(|d| d.id == self.id)
                .ok_or_else(|| anyhow::anyhow!("the virtual display did not come online"))?;
            d.device_name = self.device_name.clone();
            Ok(d)
        }
    }

    impl Drop for VirtualDisplay {
        fn drop(&mut self) {
            unsafe { super::ffi::aether_mac_vd_destroy() };
        }
    }
}
