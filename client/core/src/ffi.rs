//! C API for the iPad app (header: `client/core/include/aether_client.h`).
//!
//! Callbacks run on the session's network thread. Frame data is valid only during the callback.
//! `aether_disconnect` blocks until that thread has exited, so no callback runs after it returns.

use crate::{Config, Event, Frame, Handler, Mode, Session, Stats};
use aether_host_core::transport::{fingerprint_hex, parse_fingerprint, HostKeyChanged, Identity};
use aether_protocol::control::{pb, Msg};
use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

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

pub const AETHER_EVENT_CONNECTED: i32 = 1; // text = host key fingerprint, SHA-256 of its public key (hex)
pub const AETHER_EVENT_VIDEO: i32 = 2; //     text = codec name; stats has width/height/fps
pub const AETHER_EVENT_STATS: i32 = 3; //     once a second
pub const AETHER_EVENT_CLOSED: i32 = 4; //    text = reason; final event
pub const AETHER_EVENT_ERROR: i32 = 5; //     text = error; final event
pub const AETHER_EVENT_PAIRING: i32 = 6; //   text = pairing code ("123 456"): the PC is asking for approval
pub const AETHER_EVENT_HOST_CHANGED: i32 = 7; // text = the key fingerprint the host presented (hex); final event
pub const AETHER_EVENT_WINDOWS_CURSOR: i32 = 8; // text = "1" while Windows paints the cursor into the video, "0" after
pub const AETHER_EVENT_TEXT_FOCUS: i32 = 10; // what has the focus (answer to aether_ask_text_focus and aether_ask_caret)
pub const AETHER_EVENT_STALLED: i32 = 11; // "1": nothing arrives from the host any more; "0": it is back
pub const AETHER_EVENT_POINTER_TOP_EDGE: i32 = 9; // the captured pointer was pushed past the top of the PC screen: release it

/// Files were copied on the computer. text: the offer's number, then a line "size<tab>modified<tab>name" for each.
pub const AETHER_EVENT_FILES_OFFER: i32 = 12;
pub const AETHER_EVENT_LOCK_SCREEN: i32 = 14; // "locked refused", each 0 or 1 (after aether_watch_lock_screen)
pub const AETHER_EVENT_RUMBLE: i32 = 13; // "index strong weak": a game shakes a controller (motors 0..1)

pub type FrameCb = extern "C" fn(ctx: *mut c_void, frame: *const AetherFrame);
pub type EventCb = extern "C" fn(ctx: *mut c_void, kind: i32, text: *const c_char, stats: *const Stats);
/// `pcm` holds `frames` × 2 interleaved s16 samples (stereo, 48 kHz).
pub type AudioCb = extern "C" fn(ctx: *mut c_void, seq: u32, capture_us: u64, pcm: *const i16, frames: usize);

pub const AETHER_CLIPBOARD_CONTENT: i32 = 1; //  the PC clipboard: count items
pub const AETHER_CLIPBOARD_ACK: i32 = 2; //      the host put our clipboard `seq` on the PC (count 0)
pub const AETHER_CLIPBOARD_FAILED: i32 = 3; //   the host could not (count 0)
/// Clipboard from the host, or an ack. Item i: `mimes[i]` (NUL-terminated), `data[i]` of `lens[i]`
/// bytes. All valid only during the call.
pub type ClipboardCb = extern "C" fn(
    ctx: *mut c_void,
    kind: i32,
    seq: u64,
    mimes: *const *const c_char,
    data: *const *const u8,
    lens: *const usize,
    count: usize,
);

struct Ctx(*mut c_void);
// The context pointer is owned by the caller, who promises it outlives the session.
unsafe impl Send for Ctx {}

/// A callback (audio, clipboard), settable at any time from any thread (0 = none).
type CbSlot = Arc<AtomicUsize>;

struct FfiHandler {
    ctx: Ctx,
    on_frame: FrameCb,
    on_event: EventCb,
    on_audio: CbSlot,
    on_clipboard: CbSlot,
    last: Stats,
}

impl FfiHandler {
    fn emit(&self, kind: i32, text: &str, stats: &Stats) {
        let c = CString::new(text.replace('\0', " ")).unwrap_or_default();
        (self.on_event)(self.ctx.0, kind, c.as_ptr(), stats);
    }
}

impl FfiHandler {
    fn clipboard_cb(&self) -> Option<ClipboardCb> {
        let p = self.on_clipboard.load(Ordering::Acquire);
        // SAFETY: only ever stored from a valid `ClipboardCb` in `aether_set_clipboard_callback`.
        (p != 0).then(|| unsafe { std::mem::transmute::<usize, ClipboardCb>(p) })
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

    fn audio(&mut self, seq: u32, capture_us: u64, pcm: &[i16]) {
        let p = self.on_audio.load(Ordering::Acquire);
        if p != 0 {
            // SAFETY: only ever stored from a valid `AudioCb` in `aether_set_audio_callback`.
            let cb: AudioCb = unsafe { std::mem::transmute::<usize, AudioCb>(p) };
            cb(self.ctx.0, seq, capture_us, pcm.as_ptr(), pcm.len() / 2);
        }
    }

    fn clipboard(&mut self, clip: pb::Clipboard) {
        let Some(cb) = self.clipboard_cb() else { return };
        let mimes: Vec<CString> = clip.items.iter().map(|i| CString::new(i.mime.replace('\0', "")).unwrap_or_default()).collect();
        let mime_ptrs: Vec<*const c_char> = mimes.iter().map(|m| m.as_ptr()).collect();
        let data: Vec<*const u8> = clip.items.iter().map(|i| i.data.as_ptr()).collect();
        let lens: Vec<usize> = clip.items.iter().map(|i| i.data.len()).collect();
        cb(self.ctx.0, AETHER_CLIPBOARD_CONTENT, clip.seq, mime_ptrs.as_ptr(), data.as_ptr(), lens.as_ptr(), clip.items.len());
    }

    fn clipboard_ack(&mut self, seq: u64, ok: bool) {
        if let Some(cb) = self.clipboard_cb() {
            let kind = if ok { AETHER_CLIPBOARD_ACK } else { AETHER_CLIPBOARD_FAILED };
            cb(self.ctx.0, kind, seq, std::ptr::null(), std::ptr::null(), std::ptr::null(), 0);
        }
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
            Event::Pairing { code } => self.emit(AETHER_EVENT_PAIRING, &code, &self.last.clone()),
            Event::WindowsCursor(on) => self.emit(AETHER_EVENT_WINDOWS_CURSOR, if on { "1" } else { "0" }, &self.last.clone()),
            Event::TextFocus(t) => {
                let mut s = format!("{} {} {}", t.editable as u8, t.caret_only as u8, t.secure as u8);
                if let Some(c) = t.caret {
                    s += &format!(" {} {} {} {}", c.x, c.y, c.width, c.height);
                }
                self.emit(AETHER_EVENT_TEXT_FOCUS, &s, &self.last.clone())
            }
            Event::LockScreen(l) => self.emit(AETHER_EVENT_LOCK_SCREEN, &format!("{} {}", l.locked as u8, l.refused as u8), &self.last.clone()),
            Event::Rumble(i, strong, weak) => self.emit(AETHER_EVENT_RUMBLE, &format!("{i} {strong} {weak}"), &self.last.clone()),
            Event::FilesOffer(o) => {
                let mut t = o.seq.to_string();
                for i in &o.items {
                    t.push_str(&format!("\n{}\t{}\t{}", i.size, i.modified, i.name.replace(|c: char| c.is_control(), "_")));
                }
                self.emit(AETHER_EVENT_FILES_OFFER, &t, &self.last.clone());
            }
            Event::Stalled(on) => self.emit(AETHER_EVENT_STALLED, if on { "1" } else { "0" }, &self.last.clone()),
            Event::PointerTopEdge => self.emit(AETHER_EVENT_POINTER_TOP_EDGE, "", &self.last.clone()),
            Event::Closed { host_key_changed: Some(seen), .. } => {
                self.emit(AETHER_EVENT_HOST_CHANGED, &fingerprint_hex(&seen), &self.last.clone())
            }
            Event::Closed { reason, error, .. } => {
                let kind = if error { AETHER_EVENT_ERROR } else { AETHER_EVENT_CLOSED };
                self.emit(kind, &reason, &self.last.clone());
            }
        }
    }
}

/// Opaque session handle.
pub struct AetherSession(Session, CbSlot, CbSlot);

/// What to stream. Zero width/height = the host display as it is.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct AetherOptions {
    pub display: u32,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    /// Host creates a virtual display at width×height@refresh_hz.
    pub virtual_display: bool,
    /// Host turns its physical monitors off while streaming.
    pub only_display: bool,
    /// 4:4:4 colour from hosts that can (their info says `full_chroma`): this device decodes it.
    pub full_chroma: bool,
    /// How big things are on the virtual display, in percent (Windows' "Scale"). 0: as set there.
    pub scale: u32,
    /// The host's key fingerprint saved at pairing (64 hex characters, NUL-terminated), or NULL
    /// for a host not paired yet. Another key ends the session with AETHER_EVENT_HOST_CHANGED.
    pub host_pin: *const c_char,
}

/// Connect and start streaming. Returns NULL only if `addr` is NULL; connection failures arrive
/// as an `AETHER_EVENT_ERROR`. `ctx` must stay valid until `aether_disconnect` returns.
///
/// # Safety
/// `addr`/`device_name` must be NUL-terminated (device_name may be NULL); `options` may be NULL.
#[no_mangle]
pub unsafe extern "C" fn aether_connect(
    addr: *const c_char,
    options: *const AetherOptions,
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
    let o = options.as_ref().copied().unwrap_or(AetherOptions {
        display: 0,
        width: 0,
        height: 0,
        refresh_hz: 0,
        virtual_display: false,
        only_display: false,
        full_chroma: false,
        scale: 0,
        host_pin: std::ptr::null(),
    });
    let pin = pin_arg(o.host_pin);
    let mode = Mode {
        width: o.width,
        height: o.height,
        refresh_hz: o.refresh_hz,
        virtual_display: o.virtual_display,
        only_display: o.only_display,
        full_chroma: o.full_chroma,
        scale: o.scale,
    };
    let cfg = Config { addr, display: o.display, device_name, os: "iPadOS".into(), loss: None, mode, identity: identity(), pin };
    let on_audio = CbSlot::default();
    let on_clipboard = CbSlot::default();
    let h = FfiHandler { ctx: Ctx(ctx), on_frame, on_event, on_audio: on_audio.clone(), on_clipboard: on_clipboard.clone(), last: Stats::default() };
    Box::into_raw(Box::new(AetherSession(Session::start(cfg, h), on_audio, on_clipboard)))
}

/// Receive audio frames (48 kHz stereo s16, 5 ms each) through `cb`, called on the network
/// thread with the `ctx` given to `aether_connect`. NULL turns audio delivery off. Thread-safe;
/// call it right after `aether_connect`, before audio can arrive.
///
/// # Safety
/// `s` must come from `aether_connect` and not yet be disconnected.
#[no_mangle]
pub unsafe extern "C" fn aether_set_audio_callback(s: *mut AetherSession, cb: Option<AudioCb>) {
    if let Some(s) = s.as_ref() {
        s.1.store(cb.map_or(0, |f| f as usize), Ordering::Release);
    }
}

/// Receive the PC's clipboard, and acks for `aether_send_clipboard`, through `cb` (network
/// thread, `ctx` from `aether_connect`). NULL turns it off. Thread-safe; set it right after
/// `aether_connect`.
///
/// # Safety
/// `s` must come from `aether_connect` and not yet be disconnected.
#[no_mangle]
pub unsafe extern "C" fn aether_set_clipboard_callback(s: *mut AetherSession, cb: Option<ClipboardCb>) {
    if let Some(s) = s.as_ref() {
        s.2.store(cb.map_or(0, |f| f as usize), Ordering::Release);
    }
}

/// Share the clipboard with the host or stop. Call it after `aether_connect` (the host sends
/// nothing until it is on, then its current clipboard at once) and whenever the setting changes.
///
/// # Safety
/// `s` must come from `aether_connect` and not yet be disconnected.
#[no_mangle]
pub unsafe extern "C" fn aether_set_clipboard_enabled(s: *mut AetherSession, enabled: bool) {
    if let Some(s) = s.as_ref() {
        s.0.set_clipboard_enabled(enabled);
    }
}

/// Send the device's clipboard: `count` items, item i = `mimes[i]` ("text/plain" UTF-8,
/// "image/png", …) with `lens[i]` bytes at `data[i]`. Copied before returning; it travels on its
/// own stream, so input is never delayed. The host answers with AETHER_CLIPBOARD_ACK (or _FAILED)
/// carrying `seq` once the PC's clipboard holds it. Returns false (nothing sent) when the items
/// total more than 32 MiB, or there are none.
///
/// # Safety
/// `s` must come from `aether_connect`; the arrays must hold `count` valid entries.
#[no_mangle]
pub unsafe extern "C" fn aether_send_clipboard(
    s: *mut AetherSession,
    seq: u64,
    mimes: *const *const c_char,
    data: *const *const u8,
    lens: *const usize,
    count: usize,
) -> bool {
    let Some(s) = s.as_ref() else { return false };
    if count == 0 || mimes.is_null() || data.is_null() || lens.is_null() {
        return false;
    }
    let (mimes, data, lens) = (std::slice::from_raw_parts(mimes, count), std::slice::from_raw_parts(data, count), std::slice::from_raw_parts(lens, count));
    if lens.iter().sum::<usize>() > aether_protocol::clipboard::MAX_CLIPBOARD_BYTES {
        return false; // don't copy 100 MB only to refuse it
    }
    let mut items = Vec::with_capacity(count);
    for i in 0..count {
        if mimes[i].is_null() || (data[i].is_null() && lens[i] > 0) {
            return false;
        }
        let bytes = if lens[i] == 0 { Vec::new() } else { std::slice::from_raw_parts(data[i], lens[i]).to_vec() };
        items.push(pb::ClipItem { mime: CStr::from_ptr(mimes[i]).to_string_lossy().into_owned(), data: bytes });
    }
    s.0.send_clipboard(pb::Clipboard { seq, items })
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

/// `false` while the app is in the background (iPadOS allows no GPU work there): video is dropped
/// and audio keeps playing. `true` on return asks for a keyframe and shows video from it.
///
/// # Safety
/// `s` must come from `aether_connect` and not yet be disconnected.
#[no_mangle]
pub unsafe extern "C" fn aether_set_video_active(s: *mut AetherSession, active: bool) {
    if let Some(s) = s.as_ref() {
        s.0.set_video_active(active);
    }
}

unsafe fn input(s: *mut AetherSession, event: pb::input_event::Event) {
    if let Some(s) = s.as_ref() {
        s.0.send(Msg::Input(pb::InputEvent { client_ts_us: 0, event: Some(event) }));
    }
}

/// One second of client-side statistics (milliseconds unless noted), reported to the host,
/// which logs them per session. Mirrors `StatsReport`.
#[repr(C)]
pub struct AetherClientStats {
    pub host_ms: f32,
    pub host_p95_ms: f32,
    pub network_ms: f32,
    pub decode_ms: f32,
    pub decode_p95_ms: f32,
    pub queue_ms: f32,
    pub queue_p95_ms: f32,
    pub render_ms: f32,
    pub render_p95_ms: f32,
    pub total_ms: f32,
    pub total_p95_ms: f32,
    pub rtt_ms: f32,
    pub rtt_var_ms: f32,
    pub fps: f32,
    pub mbps: f32,
    pub loss_percent: f32,
    pub audio_buffer_ms: f32,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub audio_underruns: u32,
    pub frames_delivered: u64,
    pub frames_dropped: u64,
    pub frames_recovered: u64,
    /// "LAN", "Tailscale", … (NUL-terminated, may be NULL).
    pub path: *const c_char,
    pub network_p95_ms: f32,
}

/// # Safety
/// `s` must come from `aether_connect`; `st` must point to a valid `AetherClientStats`.
#[no_mangle]
pub unsafe extern "C" fn aether_send_stats(s: *mut AetherSession, st: *const AetherClientStats) {
    let (Some(s), Some(st)) = (s.as_ref(), st.as_ref()) else { return };
    let t = |p50: f32, p95: f32| Some(pb::StageTiming { p50_ms: p50, p95_ms: p95 });
    let path = if st.path.is_null() { String::new() } else { std::ffi::CStr::from_ptr(st.path).to_string_lossy().into_owned() };
    s.0.send(Msg::Stats(pb::StatsReport {
        host: t(st.host_ms, st.host_p95_ms),
        network: t(st.network_ms, st.network_p95_ms),
        decode: t(st.decode_ms, st.decode_p95_ms),
        queue: t(st.queue_ms, st.queue_p95_ms),
        render: t(st.render_ms, st.render_p95_ms),
        end_to_end: t(st.total_ms, st.total_p95_ms),
        rtt_ms: st.rtt_ms,
        rtt_var_ms: st.rtt_var_ms,
        fps: st.fps,
        mbps: st.mbps,
        loss_percent: st.loss_percent,
        width: st.width,
        height: st.height,
        refresh_hz: st.refresh_hz,
        frames_delivered: st.frames_delivered,
        frames_dropped: st.frames_dropped,
        frames_recovered: st.frames_recovered,
        audio_buffer_ms: st.audio_buffer_ms,
        audio_underruns: st.audio_underruns,
        path,
        ..Default::default()
    }));
}

/// Who draws the cursor: `true` when the iPad has locked its pointer and shows none, so the
/// host draws the PC cursor into the video.
///
/// # Safety
/// `s` must come from `aether_connect` and not yet be disconnected.
#[no_mangle]
pub unsafe extern "C" fn aether_set_host_cursor(s: *mut AetherSession, host_draws: bool) {
    if let Some(s) = s.as_ref() {
        s.0.send(Msg::CursorMode(pb::CursorMode { host_draws, windows_draws: false }));
    }
}

/// Ctrl+Alt+Del on the host (the secure attention sequence).
///
/// # Safety
/// `s` must come from `aether_connect` and not yet be disconnected.
#[no_mangle]
pub unsafe extern "C" fn aether_send_secure_attention(s: *mut AetherSession) {
    if let Some(s) = s.as_ref() {
        s.0.send(Msg::SecureAttention(pb::SecureAttention {}));
    }
}

/// How big things are on the display made for this device, in percent, from now on. Only for hosts
/// whose info says `live_scale`; older ones would close the session.
///
/// # Safety
/// `s` must come from `aether_connect` and not yet be disconnected.
#[no_mangle]
pub unsafe extern "C" fn aether_set_scale(s: *mut AetherSession, percent: u32) {
    if let Some(s) = s.as_ref() {
        s.0.send(Msg::DisplayScale(pb::DisplayScale { percent }));
    }
}

/// Tell me when the lock screen comes and goes: `AETHER_EVENT_LOCK_SCREEN`, the first at once. Only for
/// hosts whose info says `sign_in`; older ones would close the session.
///
/// # Safety
/// `s` must come from `aether_connect` and not yet be disconnected.
#[no_mangle]
pub unsafe extern "C" fn aether_watch_lock_screen(s: *mut AetherSession) {
    if let Some(s) = s.as_ref() {
        s.0.send(Msg::LockScreen(pb::LockScreen::default()));
    }
}

/// Type the PIN or password at the lock screen, and nowhere else, and press Enter. Same hosts. Whether
/// it worked comes as `AETHER_EVENT_LOCK_SCREEN`.
///
/// # Safety
/// `s` must come from `aether_connect` and not yet be disconnected; `secret` is NUL-terminated UTF-8.
#[no_mangle]
pub unsafe extern "C" fn aether_sign_in(s: *mut AetherSession, secret: *const c_char) {
    if let (Some(s), false) = (s.as_ref(), secret.is_null()) {
        if let Ok(secret) = CStr::from_ptr(secret).to_str() {
            s.0.send(Msg::SignIn(pb::SignIn { secret: secret.into() }));
        }
    }
}

/// After a tap: is a text field focused now? Answered with `AETHER_EVENT_TEXT_FOCUS`. Only for hosts
/// whose info says `text_focus`; older ones would close the session.
///
/// # Safety
/// `s` must come from `aether_connect` and not yet be disconnected.
#[no_mangle]
pub unsafe extern "C" fn aether_ask_text_focus(s: *mut AetherSession) {
    if let Some(s) = s.as_ref() {
        s.0.send(Msg::TextFocus(pb::TextFocus::default()));
    }
}

/// While typing: where is the caret now? Answered with `AETHER_EVENT_TEXT_FOCUS` too. Only for hosts
/// whose info says `caret`.
///
/// # Safety
/// `s` must come from `aether_connect` and not yet be disconnected.
#[no_mangle]
pub unsafe extern "C" fn aether_ask_caret(s: *mut AetherSession) {
    if let Some(s) = s.as_ref() {
        s.0.send(Msg::TextFocus(pb::TextFocus { caret_only: true, ..Default::default() }));
    }
}

/// A finger as one on a touch screen (hosts whose info says `touch`). `id`: the same for as long as
/// it is down. Phase: 0 begin, 1 move, 2 end, 3 cancel; position 0..1 of the streamed display.
///
/// # Safety
/// `s` must come from `aether_connect` and not yet be disconnected.
#[no_mangle]
pub unsafe extern "C" fn aether_send_touch(s: *mut AetherSession, id: u32, phase: i32, x: f32, y: f32) {
    input(s, pb::input_event::Event::Touch(pb::Touch { id, phase, x, y, ..Default::default() }));
}

/// Keyboard: USB HID usage (page 0x07), modifiers bitmask shift 1, ctrl 2, alt 4, cmd 8, caps 16.
///
/// # Safety
/// `s` must come from `aether_connect` and not yet be disconnected.
#[no_mangle]
pub unsafe extern "C" fn aether_send_key(s: *mut AetherSession, hid_usage: u32, down: bool, modifiers: u32) {
    input(s, pb::input_event::Event::Key(pb::Key { hid_usage, down, modifiers, text: String::new() }));
}

/// Type `text` (UTF-8) as characters, whatever the host's keyboard layout. Only for hosts whose
/// info says `text_input`; older ones ignore it.
///
/// # Safety
/// `s` must come from `aether_connect` and not yet be disconnected; `text` is NUL-terminated.
#[no_mangle]
pub unsafe extern "C" fn aether_send_text(s: *mut AetherSession, text: *const c_char) {
    if text.is_null() {
        return;
    }
    let text = CStr::from_ptr(text).to_string_lossy().into_owned();
    if !text.is_empty() {
        input(s, pb::input_event::Event::Key(pb::Key { hid_usage: 0, down: true, modifiers: 0, text }));
    }
}

/// Pointer position, 0..1 of the streamed display.
///
/// # Safety
/// `s` must come from `aether_connect` and not yet be disconnected.
#[no_mangle]
pub unsafe extern "C" fn aether_send_pointer(s: *mut AetherSession, x: f32, y: f32) {
    input(s, pb::input_event::Event::PointerMove(pb::PointerMove { relative: false, x, y }));
}

/// Relative pointer motion in host pixels (pointer lock / games).
///
/// # Safety
/// `s` must come from `aether_connect` and not yet be disconnected.
#[no_mangle]
pub unsafe extern "C" fn aether_send_pointer_delta(s: *mut AetherSession, dx: f32, dy: f32) {
    input(s, pb::input_event::Event::PointerMove(pb::PointerMove { relative: true, x: dx, y: dy }));
}

/// Mouse button: 0 left, 1 right, 2 middle, 3 back, 4 forward.
///
/// # Safety
/// `s` must come from `aether_connect` and not yet be disconnected.
#[no_mangle]
pub unsafe extern "C" fn aether_send_button(s: *mut AetherSession, button: u32, down: bool) {
    input(s, pb::input_event::Event::PointerButton(pb::PointerButton { button, down }));
}

/// Scroll in points (positive dy = content moves down, i.e. scroll up like a wheel notch away).
/// `precise` = trackpad (smooth), otherwise wheel notches.
///
/// # Safety
/// `s` must come from `aether_connect` and not yet be disconnected.
#[no_mangle]
pub unsafe extern "C" fn aether_send_scroll(s: *mut AetherSession, dx: f32, dy: f32, precise: bool) {
    input(s, pb::input_event::Event::Scroll(pb::Scroll { dx, dy, momentum: false, precise, fingers: 1 }));
}

/// The fingers left the trackpad and nothing coasts on: the gesture is over. Until then (or the
/// momentum) the host keeps it open, however slowly they move.
///
/// # Safety
/// `s` must come from `aether_connect` and not yet be disconnected.
#[no_mangle]
pub unsafe extern "C" fn aether_send_scroll_end(s: *mut AetherSession) {
    input(s, pb::input_event::Event::Scroll(pb::Scroll { precise: true, fingers: 2, ..Default::default() }));
}

/// Two fingers closing or opening on a trackpad. Phase: 0 begin, 1 move, 2 end, 3 cancel;
/// `magnification`: what the size grows by since the last call. Hosts that don't know it skip it.
///
/// # Safety
/// `s` must come from `aether_connect` and not yet be disconnected.
#[no_mangle]
pub unsafe extern "C" fn aether_send_pinch(s: *mut AetherSession, phase: i32, magnification: f32) {
    input(s, pb::input_event::Event::Pinch(pb::Pinch { phase, magnification }));
}

/// A trackpad scroll that is the device's own momentum after the fingers lifted (a Mac host
/// turns these into momentum-phase events, as its trackpad would).
///
/// # Safety
/// `s` must come from `aether_connect` and not yet be disconnected.
#[no_mangle]
pub unsafe extern "C" fn aether_send_scroll_momentum(s: *mut AetherSession, dx: f32, dy: f32) {
    input(s, pb::input_event::Event::Scroll(pb::Scroll { dx, dy, momentum: true, precise: true, fingers: 0 }));
}

/// One sample of a pencil (hosts whose info says `pen`). Phase: 0 begin, 1 move, 2 end, 3 cancel;
/// position 0..1 of the streamed display, pressure 0..1, angles in radians.
///
/// # Safety
/// `s` must come from `aether_connect` and not yet be disconnected.
#[no_mangle]
pub unsafe extern "C" fn aether_send_pencil(s: *mut AetherSession, phase: i32, hovering: bool, x: f32, y: f32, pressure: f32, altitude: f32, azimuth: f32, roll: f32, hover_z: f32) {
    input(s, pb::input_event::Event::Pencil(pb::Pencil { phase, hovering, x, y, pressure, altitude, azimuth, roll, hover_z }));
}

/// The whole state of controller `index` (hosts whose info has `gamepads`): buttons as XInput's
/// bits, sticks -1..1 (up and right positive), triggers 0..1; `gone`: it was disconnected.
///
/// # Safety
/// `s` must come from `aether_connect` and not yet be disconnected.
#[no_mangle]
pub unsafe extern "C" fn aether_send_gamepad(s: *mut AetherSession, index: u32, buttons: u32, lx: f32, ly: f32, rx: f32, ry: f32, lt: f32, rt: f32, gone: bool) {
    input(s, pb::input_event::Event::Gamepad(pb::Gamepad { index, buttons, lx, ly, rx, ry, lt, rt, gone }));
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

fn json_str(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// This device's identity, set once by the app ([`aether_set_identity`]) and used by every
/// connection and probe after that.
static IDENTITY: Mutex<Option<Arc<Identity>>> = Mutex::new(None);

fn identity() -> Option<Arc<Identity>> {
    IDENTITY.lock().unwrap().clone()
}

/// A malformed pin matches no key (fails closed), it never means "not paired".
unsafe fn pin_arg(p: *const c_char) -> Option<[u8; 32]> {
    if p.is_null() {
        return None;
    }
    Some(parse_fingerprint(&CStr::from_ptr(p).to_string_lossy()).unwrap_or([0; 32]))
}

/// Write `s` NUL-terminated into `out` if it fits.
unsafe fn write_c(s: &str, out: *mut c_char, len: usize) -> bool {
    if out.is_null() || s.len() >= len {
        return false;
    }
    std::ptr::copy_nonoverlapping(s.as_ptr(), out as *mut u8, s.len());
    *out.add(s.len()) = 0;
    true
}

/// A new device key (PKCS#8 DER, ECDSA P-256) for the app to keep in the Keychain. Returns its
/// length, or 0 if `out` (of `cap` bytes; 256 is plenty) is too small or generation failed.
///
/// # Safety
/// `out` must point to `cap` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn aether_generate_identity(out: *mut u8, cap: usize) -> usize {
    match Identity::generate_key() {
        Ok(k) if !out.is_null() && k.len() <= cap => {
            std::ptr::copy_nonoverlapping(k.as_ptr(), out, k.len());
            k.len()
        }
        _ => 0,
    }
}

/// Use this key (from [`aether_generate_identity`]) as the device's identity for every later
/// connection and probe. Writes the device's fingerprint (64 hex characters, NUL-terminated)
/// to `fingerprint` if it is not NULL (65 bytes). False if the key cannot be loaded.
///
/// # Safety
/// `key` must point to `len` bytes; `fingerprint` to `fingerprint_len` writable bytes or be NULL.
#[no_mangle]
pub unsafe extern "C" fn aether_set_identity(key: *const u8, len: usize, fingerprint: *mut c_char, fingerprint_len: usize) -> bool {
    if key.is_null() {
        return false;
    }
    match Identity::from_pkcs8(std::slice::from_raw_parts(key, len), "aether-device") {
        Ok(id) => {
            write_c(&fingerprint_hex(&id.fingerprint), fingerprint, fingerprint_len);
            *IDENTITY.lock().unwrap() = Some(Arc::new(id));
            true
        }
        Err(_) => false,
    }
}

/// Is the host at `addr` online? Blocks up to `timeout_ms`. Returns the round-trip time in µs,
/// -1 if it did not answer, or -2 if it answered with a key other than `host_pin` (its
/// fingerprint saved at pairing; NULL for a host not paired yet). If `info` is not NULL, writes
/// NUL-terminated JSON there (truncated to `info_len`):
/// `{"name":…,"os":…,"virtual_display":bool,"paired":bool,"fingerprint":…,"addresses":[{"ip":…,"kind":"tailscale"|"lan","interface":…,"mac":…}]}`.
/// A host that does not know this device sends only its name (`paired` false, nothing else).
/// On -2, `{"fingerprint":…}` is the key the host presented.
/// Safe to call while a session to the same host is streaming.
///
/// # Safety
/// `addr` must be NUL-terminated, `host_pin` too or NULL; `info` must point to `info_len`
/// writable bytes or be NULL.
#[no_mangle]
pub unsafe extern "C" fn aether_probe(addr: *const c_char, host_pin: *const c_char, timeout_ms: u32, info: *mut c_char, info_len: usize) -> i64 {
    if addr.is_null() {
        return -1;
    }
    if !info.is_null() && info_len > 0 {
        *info = 0;
    }
    let addr = CStr::from_ptr(addr).to_string_lossy();
    let id = identity();
    let p = match crate::probe(&addr, std::time::Duration::from_millis(timeout_ms as u64), id.as_deref(), pin_arg(host_pin)) {
        Ok(p) => p,
        Err(e) => {
            return match e.downcast_ref::<HostKeyChanged>() {
                Some(k) => {
                    write_c(&format!("{{\"fingerprint\":\"{}\"}}", fingerprint_hex(&k.seen)), info, info_len);
                    -2
                }
                None => -1,
            }
        }
    };
    if let Some(i) = &p.info {
        let addrs: Vec<String> = i
            .addresses
            .iter()
            .map(|a| format!("{{\"ip\":{},\"kind\":{},\"interface\":{},\"mac\":{}}}", json_str(&a.ip), json_str(&a.kind), json_str(&a.interface), json_str(&a.mac)))
            .collect();
        let j = format!(
            "{{\"name\":{},\"os\":{},\"virtual_display\":{},\"paired\":{},\"text_input\":{},\"text_focus\":{},\"pen\":{},\"touch\":{},\"caret\":{},\"full_chroma\":{},\"scale\":{},\"live_scale\":{},\"sign_in\":{},\"gamepads\":{},\"session_device\":{},\"fingerprint\":{},\"addresses\":[{}]}}",
            json_str(&i.name),
            json_str(&i.os),
            i.virtual_display,
            i.paired,
            i.text_input,
            i.text_focus,
            i.pen,
            i.touch,
            i.caret,
            i.full_chroma,
            i.scale,
            i.live_scale,
            i.sign_in,
            i.gamepads,
            json_str(&i.session_device),
            json_str(&p.fingerprint.map(|f| fingerprint_hex(&f)).unwrap_or_default()),
            addrs.join(",")
        );
        write_c(&j, info, info_len);
    }
    p.rtt.as_micros().min(i64::MAX as u128) as i64
}

/// End whatever session the host is running ("End session" on a PC's card: someone at the PC
/// whose monitors are still off). This device must be paired. Returns 0 and the host's answer in
/// `out` ("session ended", "no session was running"), or -1 and the error.
///
/// # Safety
/// `addr` and `device_name` must be NUL-terminated, `host_pin` too or NULL; `out` must point to
/// `out_len` writable bytes or be NULL.
#[no_mangle]
pub unsafe extern "C" fn aether_end_session(addr: *const c_char, host_pin: *const c_char, device_name: *const c_char, timeout_ms: u32, out: *mut c_char, out_len: usize) -> i32 {
    if !out.is_null() && out_len > 0 {
        *out = 0;
    }
    if addr.is_null() {
        return -1;
    }
    let addr = CStr::from_ptr(addr).to_string_lossy();
    let name = if device_name.is_null() { String::new() } else { CStr::from_ptr(device_name).to_string_lossy().into_owned() };
    let id = identity();
    match crate::end_session(&addr, std::time::Duration::from_millis(timeout_ms as u64), id.as_deref(), pin_arg(host_pin), &name) {
        Ok(answer) => {
            write_c(&answer, out, out_len);
            0
        }
        Err(e) => {
            write_c(&format!("{e:#}"), out, out_len);
            -1
        }
    }
}

// ---- files ----

/// State: 1 running, 2 waiting for the connection, 3 done (text: the name on the computer, or the
/// path of a fetched file), 4 failed (text: why), 5 cancelled. Runs on a network thread.
pub type FilesCb = extern "C" fn(ctx: *mut c_void, id: u64, state: i32, done: u64, total: u64, text: *const c_char);

/// Opaque: transfers with one computer.
pub struct AetherFiles(crate::files::Files);

struct FilesCtx(*mut c_void);
// The caller promises the context outlives the transfers and takes calls from any thread.
unsafe impl Send for FilesCtx {}
unsafe impl Sync for FilesCtx {}

/// Transfers with the computer at `addr`, reported through `cb`. Connects only when there is
/// something to move. NULL if `addr` or `cb` is, or nothing could be started.
///
/// # Safety
/// Strings NUL-terminated (`host_pin` and `device_name` may be NULL); `ctx` valid until
/// `aether_files_close` returns.
#[no_mangle]
pub unsafe extern "C" fn aether_files_open(addr: *const c_char, host_pin: *const c_char, device_name: *const c_char, ctx: *mut c_void, cb: Option<FilesCb>) -> *mut AetherFiles {
    let (Some(addr), Some(cb)) = (str_arg(addr), cb) else { return std::ptr::null_mut() };
    let cfg = crate::files::Config { addr, device_name: str_arg(device_name).unwrap_or_else(|| "iPad".into()), identity: identity(), pin: pin_arg(host_pin) };
    let ctx = FilesCtx(ctx);
    let files = crate::files::Files::new(cfg, move |u| {
        let ctx = &ctx;
        let text = CString::new(u.text.replace('\0', " ")).unwrap_or_default();
        cb(ctx.0, u.id, u.state as i32, u.done, u.total, text.as_ptr());
    });
    files.map_or(std::ptr::null_mut(), |f| Box::into_raw(Box::new(AetherFiles(f))))
}

/// Send the file at `path` to the computer's Downloads folder as `name`. `id` names it in `cb`.
///
/// # Safety
/// `f` from `aether_files_open`; strings NUL-terminated.
#[no_mangle]
pub unsafe extern "C" fn aether_files_send(f: *mut AetherFiles, id: u64, path: *const c_char, name: *const c_char) {
    if let (Some(f), Some(path), Some(name)) = (f.as_ref(), str_arg(path), str_arg(name)) {
        f.0.start(id, crate::files::Job::Send { path: path.into(), name });
    }
}

/// Fetch file `index` of offer `offer` (AETHER_EVENT_FILES_OFFER, with its size, date and name)
/// into the folder `dir`.
///
/// # Safety
/// `f` from `aether_files_open`; strings NUL-terminated.
#[no_mangle]
pub unsafe extern "C" fn aether_files_fetch(f: *mut AetherFiles, id: u64, offer: u64, index: u32, size: u64, modified: i64, name: *const c_char, dir: *const c_char) {
    if let (Some(f), Some(name), Some(dir)) = (f.as_ref(), str_arg(name), str_arg(dir)) {
        f.0.start(id, crate::files::Job::Fetch { offer, index, item: pb::FileItem { name, size, modified }, dir: dir.into() });
    }
}

/// Stop a transfer and delete what has arrived of it. The callback says so.
///
/// # Safety
/// `f` from `aether_files_open`.
#[no_mangle]
pub unsafe extern "C" fn aether_files_cancel(f: *mut AetherFiles, id: u64) {
    if let Some(f) = f.as_ref() {
        f.0.cancel(id);
    }
}

/// Stop everything; no callback runs after it returns. Not from a callback.
///
/// # Safety
/// `f` from `aether_files_open` (or NULL), not used again.
#[no_mangle]
pub unsafe extern "C" fn aether_files_close(f: *mut AetherFiles) {
    if !f.is_null() {
        drop(Box::from_raw(f));
    }
}

unsafe fn str_arg(p: *const c_char) -> Option<String> {
    (!p.is_null()).then(|| CStr::from_ptr(p).to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_round_trip() {
        let mut key = [0u8; 256];
        let n = unsafe { aether_generate_identity(key.as_mut_ptr(), key.len()) };
        assert!(n > 0);
        assert_eq!(unsafe { aether_generate_identity(key.as_mut_ptr(), 8) }, 0, "too small");
        let mut fp = [0 as c_char; 65];
        assert!(unsafe { aether_set_identity(key.as_ptr(), n, fp.as_mut_ptr(), fp.len()) });
        let fp = unsafe { CStr::from_ptr(fp.as_ptr()) }.to_str().unwrap().to_string();
        assert_eq!(parse_fingerprint(&fp), identity().map(|i| i.fingerprint));
        assert!(!unsafe { aether_set_identity(b"junk".as_ptr(), 4, std::ptr::null_mut(), 0) });
    }

    #[test]
    fn pins() {
        let hex = CString::new("ab".repeat(32)).unwrap();
        assert_eq!(unsafe { pin_arg(hex.as_ptr()) }, Some([0xab; 32]));
        assert_eq!(unsafe { pin_arg(std::ptr::null()) }, None);
        let bad = CString::new("abc").unwrap();
        assert_eq!(unsafe { pin_arg(bad.as_ptr()) }, Some([0; 32]), "fails closed");
    }
}
