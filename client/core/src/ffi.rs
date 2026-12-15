//! C API for the iPad app (header: `client/core/include/aether_client.h`).
//!
//! Callbacks run on the session's network thread. Frame data is valid only during the callback.
//! `aether_disconnect` blocks until that thread has exited, so no callback runs after it returns.

use crate::{Config, Event, Frame, Handler, Session, Stats};
use std::ffi::{c_char, c_void, CStr, CString};

#[repr(C)]
pub struct AetherFrame {
    pub data: *const u8,
    pub len: usize,
    pub frame_id: u32,
    /// 0 = H.264, 1 = HEVC, 2 = AV1.
    pub codec: u8,
    pub keyframe: bool,
    pub capture_us: u64,
    pub encode_us: u64,
}

pub const AETHER_EVENT_CONNECTED: i32 = 1; // text = host certificate SHA-256 (hex)
pub const AETHER_EVENT_VIDEO: i32 = 2; //     text = codec name; stats has width/height/fps
pub const AETHER_EVENT_STATS: i32 = 3; //     once a second
pub const AETHER_EVENT_CLOSED: i32 = 4; //    text = reason; final event
pub const AETHER_EVENT_ERROR: i32 = 5; //     text = error; final event

pub type FrameCb = extern "C" fn(ctx: *mut c_void, frame: *const AetherFrame);
pub type EventCb = extern "C" fn(ctx: *mut c_void, kind: i32, text: *const c_char, stats: *const Stats);

struct Ctx(*mut c_void);
// The context pointer is owned by the caller, who promises it outlives the session.
unsafe impl Send for Ctx {}

struct FfiHandler {
    ctx: Ctx,
    on_frame: FrameCb,
    on_event: EventCb,
    last: Stats,
}

impl FfiHandler {
    fn emit(&self, kind: i32, text: &str, stats: &Stats) {
        let c = CString::new(text.replace('\0', " ")).unwrap_or_default();
        (self.on_event)(self.ctx.0, kind, c.as_ptr(), stats);
    }
}

impl Handler for FfiHandler {
    fn frame(&mut self, f: Frame<'_>) {
        let af = AetherFrame {
            data: f.data.as_ptr(),
            len: f.data.len(),
            frame_id: f.frame_id,
            codec: f.codec as u8,
            keyframe: f.keyframe,
            capture_us: f.capture_us,
            encode_us: f.encode_us,
        };
        (self.on_frame)(self.ctx.0, &af);
    }

    fn event(&mut self, e: Event<'_>) {
        match e {
            Event::Connected { fingerprint, .. } => self.emit(AETHER_EVENT_CONNECTED, &fingerprint, &self.last.clone()),
            Event::Video(vc) => {
                self.last.width = vc.width;
                self.last.height = vc.height;
                self.last.stream_fps = vc.fps;
                let codec = match vc.codec {
                    1 => "HEVC",
                    2 => "AV1",
                    _ => "H.264",
                };
                self.emit(AETHER_EVENT_VIDEO, codec, &self.last.clone());
            }
            Event::Stats(s) => {
                self.last = s;
                self.emit(AETHER_EVENT_STATS, "", &s);
            }
            Event::Closed { reason, error } => {
                let kind = if error { AETHER_EVENT_ERROR } else { AETHER_EVENT_CLOSED };
                self.emit(kind, &reason, &self.last.clone());
            }
        }
    }
}

/// Opaque session handle.
pub struct AetherSession(Session);

/// Start connecting. Never blocks; progress and failure arrive as events. Returns NULL only for
/// invalid arguments.
///
/// # Safety
/// `addr` and `device_name` must be valid NUL-terminated strings. `ctx` must stay valid until
/// `aether_disconnect` returns.
#[no_mangle]
pub unsafe extern "C" fn aether_connect(
    addr: *const c_char,
    display: u32,
    device_name: *const c_char,
    ctx: *mut c_void,
    on_frame: FrameCb,
    on_event: EventCb,
) -> *mut AetherSession {
    if addr.is_null() {
        return std::ptr::null_mut();
    }
    let addr = CStr::from_ptr(addr).to_string_lossy().into_owned();
    let device_name =
        if device_name.is_null() { "iPad".to_string() } else { CStr::from_ptr(device_name).to_string_lossy().into_owned() };
    let cfg = Config { addr, display, device_name, os: "iPadOS".into(), loss: None };
    let h = FfiHandler { ctx: Ctx(ctx), on_frame, on_event, last: Stats::default() };
    Box::into_raw(Box::new(AetherSession(Session::start(cfg, h))))
}

/// Ask the host for an IDR (e.g. after the decoder reported an error).
///
/// # Safety
/// `s` must come from `aether_connect` and not yet be disconnected.
#[no_mangle]
pub unsafe extern "C" fn aether_request_keyframe(s: *mut AetherSession) {
    if let Some(s) = s.as_ref() {
        s.0.request_keyframe();
    }
}

/// Disconnect and free the session. Blocks until the network thread has exited; after it returns
/// no callback will run. Do not call it from inside a callback.
///
/// # Safety
/// `s` must come from `aether_connect`; it is invalid afterwards.
#[no_mangle]
pub unsafe extern "C" fn aether_disconnect(s: *mut AetherSession) {
    if !s.is_null() {
        let _ = Box::from_raw(s).0.stop();
    }
}

/// Is the host at `addr` online? Blocks up to `timeout_ms`. Returns the round-trip time in µs,
/// or -1 if it did not answer. Safe to call while a session to the same host is streaming.
///
/// # Safety
/// `addr` must be a valid NUL-terminated string.
#[no_mangle]
pub unsafe extern "C" fn aether_probe(addr: *const c_char, timeout_ms: u32) -> i64 {
    if addr.is_null() {
        return -1;
    }
    let addr = CStr::from_ptr(addr).to_string_lossy();
    match crate::probe(&addr, std::time::Duration::from_millis(timeout_ms as u64)) {
        Ok(rtt) => rtt.as_micros().min(i64::MAX as u128) as i64,
        Err(_) => -1,
    }
}