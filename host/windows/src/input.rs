//! Input injection with `SendInput`.
//!
//! Keys arrive as USB HID usages (page 0x07) and are sent as hardware scancodes, so Windows
//! applies its own keyboard layout exactly as for a physical keyboard. The pointer is absolute in
//! the streamed display (the iPad draws the cursor locally and sends where it is), buttons and
//! high-resolution wheel deltas are passed through. Everything held is released on drop.

use aether_host_core::pen::{self, Sample, Step, Tracker};
use aether_host_core::touch;
use std::collections::HashSet;
use std::time::{Duration, Instant};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN};

/// Rectangle of the streamed display in virtual-desktop pixels.
#[derive(Clone, Copy, Debug)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Default)]
pub struct Injector {
    rect: Option<Rect>,
    keys: HashSet<u32>,
    buttons: HashSet<u32>,
    /// Sub-pixel remainder of relative moves, so slow trackpad motion is not rounded away.
    frac: (f32, f32),
    /// Pushes past the top of the display, and whether one just handed the pointer back to the device.
    edge: TopEdge,
    top_edge: bool,
    last_rel: Option<Instant>,
    /// Where the last absolute move put the cursor (pixels), to turn absolute moves into relative
    /// ones while a game has hidden the cursor.
    last_abs: Option<(f32, f32)>,
    /// The last move was a relative one: an absolute one that lands far away now is a jump.
    moved_rel: bool,
    /// Last answer of [`game_has_mouse`], for logging changes.
    game_logged: bool,
    pen: Option<crate::pen::Device>,
    pen_steps: Tracker,
    /// When the pen was last sent.
    pen_sent: Option<Instant>,
    /// Windows refused to make a pen: not asked again for every sample.
    pen_refused: Option<Instant>,
    /// Windows took no pen: this stroke is made with the mouse.
    pen_is_mouse: bool,
    touch: Option<crate::touch::Device>,
    fingers: touch::Tracker,
    touch_sent: Option<Instant>,
    /// Windows takes no fingers here (or refused to, a moment ago): the first one is the mouse.
    touch_is_mouse: bool,
    touch_refused: Option<Instant>,
    pads: Option<crate::pads::Pads>,
    rumble: Option<crate::pads::Rumble>,
}

/// An app (a game, in mouse-look) has hidden the Windows cursor and reads the mouse itself.
/// False when Windows can't tell.
fn game_has_mouse() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetCursorInfo, CURSORINFO, CURSOR_SHOWING, CURSOR_SUPPRESSED};
    let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
    if unsafe { GetCursorInfo(&mut ci) }.is_err() {
        return false;
    }
    // Suppressed: Windows itself hides it on a PC with no mouse, or after touch. No game there.
    if ci.flags.0 & CURSOR_SUPPRESSED.0 != 0 {
        return false;
    }
    ci.flags.0 & CURSOR_SHOWING.0 == 0 || ci.hCursor.is_invalid()
}

/// HID usage → (set-1 scancode, extended). `None` for usages handled as virtual keys or unknown.
fn scancode(usage: u32) -> Option<(u16, bool)> {
    const LETTERS: [u16; 26] = [
        0x1E, 0x30, 0x2E, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18, 0x19, 0x10, 0x13, 0x1F,
        0x14, 0x16, 0x2F, 0x11, 0x2D, 0x15, 0x2C,
    ];
    const F1_12: [u16; 12] = [0x3B, 0x3C, 0x3D, 0x3E, 0x3F, 0x40, 0x41, 0x42, 0x43, 0x44, 0x57, 0x58];
    const F13_24: [u16; 12] = [0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6A, 0x6B, 0x6C, 0x6D, 0x6E, 0x76];
    Some(match usage {
        0x04..=0x1D => (LETTERS[(usage - 0x04) as usize], false),
        0x1E..=0x26 => ((usage - 0x1E + 0x02) as u16, false), // 1..9
        0x27 => (0x0B, false),                                  // 0
        0x28 => (0x1C, false),
        0x29 => (0x01, false),
        0x2A => (0x0E, false),
        0x2B => (0x0F, false),
        0x2C => (0x39, false),
        0x2D => (0x0C, false),
        0x2E => (0x0D, false),
        0x2F => (0x1A, false),
        0x30 => (0x1B, false),
        0x31 | 0x32 => (0x2B, false),
        0x33 => (0x27, false),
        0x34 => (0x28, false),
        0x35 => (0x29, false),
        0x36 => (0x33, false),
        0x37 => (0x34, false),
        0x38 => (0x35, false),
        0x39 => (0x3A, false),
        0x3A..=0x45 => (F1_12[(usage - 0x3A) as usize], false),
        0x46 => (0x37, true), // Print Screen
        0x47 => (0x46, false),
        0x49 => (0x52, true),
        0x4A => (0x47, true),
        0x4B => (0x49, true),
        0x4C => (0x53, true),
        0x4D => (0x4F, true),
        0x4E => (0x51, true),
        0x4F => (0x4D, true),
        0x50 => (0x4B, true),
        0x51 => (0x50, true),
        0x52 => (0x48, true),
        0x53 => (0x45, false),
        0x54 => (0x35, true),
        0x55 => (0x37, false),
        0x56 => (0x4A, false),
        0x57 => (0x4E, false),
        0x58 => (0x1C, true),
        0x59 => (0x4F, false),
        0x5A => (0x50, false),
        0x5B => (0x51, false),
        0x5C => (0x4B, false),
        0x5D => (0x4C, false),
        0x5E => (0x4D, false),
        0x5F => (0x47, false),
        0x60 => (0x48, false),
        0x61 => (0x49, false),
        0x62 => (0x52, false),
        0x63 => (0x53, false),
        0x64 => (0x56, false),
        0x65 => (0x5D, true), // Menu
        // Brazilian and Japanese keyboards.
        0x85 => (0x7E, false), // keypad . (ABNT)
        0x87 => (0x73, false), // / ? (ABNT), ro (Japanese)
        0x88 => (0x70, false), // kana
        0x89 => (0x7D, false), // yen
        0x8A => (0x79, false), // henkan
        0x8B => (0x7B, false), // muhenkan
        0x68..=0x73 => (F13_24[(usage - 0x68) as usize], false),
        0xE0 => (0x1D, false),
        0xE1 => (0x2A, false),
        0xE2 => (0x38, false),
        0xE3 => (0x5B, true),
        0xE4 => (0x1D, true),
        0xE5 => (0x36, false),
        0xE6 => (0x38, true),
        0xE7 => (0x5C, true),
        _ => return None,
    })
}

/// Usages Windows wants as virtual keys (no plain scancode).
fn virtual_key(usage: u32) -> Option<VIRTUAL_KEY> {
    Some(match usage {
        0x48 => VK_PAUSE,
        0x7F => VK_VOLUME_MUTE,
        0x80 => VK_VOLUME_UP,
        0x81 => VK_VOLUME_DOWN,
        _ => return None,
    })
}

/// `SendInput` only reaches the desktop that has input. When it fails (a UAC prompt or the lock
/// screen switched to the secure desktop), move this thread to the input desktop and retry once,
/// as Sunshine does. Only a SYSTEM host may enter the secure desktop.
fn send(inputs: &[INPUT]) {
    let n = || unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) } as usize;
    if n() == inputs.len() {
        return;
    }
    if let Ok(Some(name)) = crate::desktop::follow_input_desktop() {
        eprintln!("input: now on the {name} desktop");
        n();
    }
}

/// Every injector call runs on one dedicated thread, which can follow the input desktop with
/// `SetThreadDesktop` (async tasks hop between runtime threads, so they cannot).
pub struct InputThread {
    tx: Option<std::sync::mpsc::Sender<Box<dyn FnOnce(&mut Injector) + Send>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl InputThread {
    pub fn spawn(rect: Option<Rect>) -> InputThread {
        let (tx, rx) = std::sync::mpsc::channel::<Box<dyn FnOnce(&mut Injector) + Send>>();
        let thread = std::thread::Builder::new()
            .name("aether-input".into())
            .spawn(move || {
                let _ = crate::desktop::follow_input_desktop();
                let mut inj = Injector::default();
                inj.rect = rect;
                let mut checked = std::time::Instant::now();
                let mut placed = std::time::Instant::now();
                loop {
                    let wait = if inj.pen_steps.near() || inj.fingers.touching() { 20 } else { 250 };
                    match rx.recv_timeout(std::time::Duration::from_millis(wait)) {
                        Ok(f) => f(&mut inj),
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                    inj.pen_tick();
                    inj.touch_tick();
                    // The streamed display moved or changed its mode: aim where it is now.
                    if placed.elapsed() >= std::time::Duration::from_secs(1) {
                        placed = std::time::Instant::now();
                        let name = crate::display::STREAMED.lock().unwrap().clone();
                        if let (Some((x, y, width, height)), Some(old)) = (name.and_then(|n| crate::display::rect_of(&n)), inj.rect) {
                            if (x, y, width, height) != (old.x, old.y, old.width, old.height) {
                                eprintln!("input: the streamed display is now {width}×{height} at ({x}, {y})");
                                inj.rect = Some(Rect { x, y, width, height });
                            }
                        }
                    }
                    // Cheap periodic check, so the first event after a desktop switch is not lost.
                    if checked.elapsed() >= std::time::Duration::from_millis(250) {
                        checked = std::time::Instant::now();
                        if crate::desktop::switched() {
                            if let Ok(Some(name)) = crate::desktop::follow_input_desktop() {
                                eprintln!("input: now on the {name} desktop");
                            }
                        }
                    }
                }
                drop(inj); // releases held keys/buttons on this thread's desktop
            })
            .expect("input thread");
        InputThread { tx: Some(tx), thread: Some(thread) }
    }

    /// Queue `f` on the input thread.
    pub fn run(&self, f: impl FnOnce(&mut Injector) + Send + 'static) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Box::new(f));
        }
    }
}

impl Drop for InputThread {
    fn drop(&mut self) {
        self.tx = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Longest text typed from one message.
const MAX_TEXT: usize = 4096;

/// Win+L and nothing else held: the shortcut that locks.
fn is_win_l(usage: u32, held: &HashSet<u32>) -> bool {
    usage == 0x0F && held.iter().all(|k| [0x0F, 0xE3, 0xE7].contains(k)) && held.len() > 1
}

fn key_input(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

/// The scancode (and whether Shift is needed) that types `c` on `layout`, for letters, digits and
/// space only: other keys may be dead keys, which wait for a second character.
fn plain_key(c: char, layout: HKL) -> Option<(u16, bool)> {
    if !c.is_ascii_alphanumeric() && c != ' ' {
        return None;
    }
    let k = unsafe { VkKeyScanExW(c as u16, layout) };
    let (vk, state) = ((k as u16) & 0xFF, (k as u16) >> 8);
    if k == -1 || state > 1 {
        return None;
    }
    let sc = unsafe { MapVirtualKeyExW(vk as u32, MAPVK_VK_TO_VSC, Some(layout)) } as u16;
    (sc != 0).then_some((sc, state == 1))
}

/// The key presses that type `text` in the app in front, on this thread's desktop.
pub(crate) fn typing(text: &str) -> Vec<INPUT> {
    let layout = unsafe {
        GetKeyboardLayout(windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(
            windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow(),
            None,
        ))
    };
    // Caps Lock on at the PC would turn every letter's case around.
    let caps = caps_lock();
    let mut out = Vec::new();
    for c in text.chars().filter(|c| !c.is_control()).take(MAX_TEXT) {
        match plain_key(c, layout) {
            Some((sc, shift)) => push_key(&mut out, sc, shift != (caps && c.is_ascii_alphabetic())),
            None => push_unicode(&mut out, c),
        }
    }
    out
}

/// One key pressed and let go, by its scancode.
pub(crate) fn tap(scan: u16) -> [INPUT; 2] {
    [key_input(0, scan, KEYEVENTF_SCANCODE), key_input(0, scan, KEYEVENTF_SCANCODE | KEYEVENTF_KEYUP)]
}

fn caps_lock() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CAPITAL};
    unsafe { GetKeyState(VK_CAPITAL.0 as i32) & 1 != 0 }
}

fn push_key(out: &mut Vec<INPUT>, sc: u16, shift: bool) {
    const SHIFT: u16 = 0x2A;
    if shift {
        out.push(key_input(0, SHIFT, KEYEVENTF_SCANCODE));
    }
    out.push(key_input(0, sc, KEYEVENTF_SCANCODE));
    out.push(key_input(0, sc, KEYEVENTF_SCANCODE | KEYEVENTF_KEYUP));
    if shift {
        out.push(key_input(0, SHIFT, KEYEVENTF_SCANCODE | KEYEVENTF_KEYUP));
    }
}

fn push_unicode(out: &mut Vec<INPUT>, c: char) {
    let mut buf = [0u16; 2];
    let units = c.encode_utf16(&mut buf);
    for &mut u in units.iter_mut() {
        out.push(key_input(0, u, KEYEVENTF_UNICODE));
    }
    for &mut u in units.iter_mut() {
        out.push(key_input(0, u, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
    }
}

fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

impl Injector {
    pub fn new(rect: Rect) -> Self {
        let mut i = Injector::default();
        i.rect = Some(rect);
        i
    }

    pub fn set_rect(&mut self, rect: Rect) {
        self.rect = Some(rect);
    }

    pub fn key(&mut self, usage: u32, down: bool) {
        let up = if down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP };
        let ki = if let Some((sc, ext)) = scancode(usage) {
            let mut flags = KEYEVENTF_SCANCODE | up;
            if ext {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: sc, dwFlags: flags, time: 0, dwExtraInfo: 0 }
        } else if let Some(vk) = virtual_key(usage) {
            KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: up, time: 0, dwExtraInfo: 0 }
        } else {
            return;
        };
        let pressed = if down {
            self.keys.insert(usage)
        } else {
            self.keys.remove(&usage);
            false
        };
        send(&[INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki } }]);
        // Windows doesn't lock for a Win+L that a program sent. The keys still go in, so that letting
        // go of Win doesn't open Start.
        if pressed && is_win_l(usage, &self.keys) {
            std::thread::spawn(|| {
                std::thread::sleep(Duration::from_millis(150)); // both keys come up on this desktop first
                match crate::sys::lock() {
                    Ok(()) => println!("  locked from the device"),
                    Err(e) => println!("  could not lock from the device: {e}"),
                }
            });
        }
    }

    /// Type characters. Letters, digits and space are pressed as real keys of the layout the app in
    /// front uses, so shortcuts, games and password screens see ordinary typing; everything else
    /// goes in as Unicode, which no layout can turn into another character.
    pub fn text(&mut self, text: &str) {
        // In small batches: some apps drop input that arrives thousands of events at once.
        for batch in typing(text).chunks(64) {
            send(batch);
        }
    }

    /// `x`, `y` in 0..1 of the streamed display.
    pub fn move_abs(&mut self, x: f32, y: f32) {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        let Some(r) = self.rect else { return };
        let (vx, vy, vw, vh) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN).max(2),
                GetSystemMetrics(SM_CYVIRTUALSCREEN).max(2),
            )
        };
        let px = r.x as f32 + x.clamp(0.0, 1.0) * (r.width - 1) as f32;
        let py = r.y as f32 + y.clamp(0.0, 1.0) * (r.height - 1) as f32;
        // A game in mouse-look reads raw mouse input, where an absolute position reads as a huge
        // jump: the camera spins. Send the movement instead (the device lost its pointer lock).
        let last = self.last_abs.replace((px, py));
        if self.game_mouse() {
            if let Some((lx, ly)) = last {
                self.send_rel(px - lx, py - ly);
            }
            return;
        }
        if std::mem::take(&mut self.moved_rel) {
            log_jump(px, py);
        }
        let nx = ((px - vx as f32) * 65535.0 / (vw - 1) as f32).round() as i32;
        let ny = ((py - vy as f32) * 65535.0 / (vh - 1) as f32).round() as i32;
        send(&[mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, nx, ny, 0)]);
    }

    /// The device's pencil, as a pen of this PC.
    pub fn pen(&mut self, p: &pen::Message) {
        for (step, s) in self.pen_steps.event(p, Instant::now()) {
            self.pen_step(step, &s);
        }
    }

    /// Windows lets go of a pen it hears nothing of for a while, even one that is held still.
    fn pen_tick(&mut self) {
        if let Some((step, s)) = self.pen_steps.tick(Instant::now()) {
            self.pen_step(step, &s);
        } else if self.pen_steps.near() && !self.pen_is_mouse && self.pen_sent.is_some_and(|t| t.elapsed() > Duration::from_millis(40)) {
            let (step, s) = self.pen_steps.last();
            self.pen_step(step, &s);
        }
    }

    fn pen_step(&mut self, step: Step, s: &Sample) {
        let Some(r) = self.rect else { return };
        let at = windows::Win32::Foundation::POINT {
            x: r.x + (s.x * (r.width - 1) as f32).round() as i32,
            y: r.y + (s.y * (r.height - 1) as f32).round() as i32,
        };
        self.pen_sent = Some(Instant::now());
        if !self.pen_is_mouse {
            if self.pen_try(step, s, at) {
                return;
            }
            // Another desktop (a UAC prompt, the lock screen): a new pen there, or the mouse.
            self.pen = None;
            if let Ok(Some(name)) = crate::desktop::follow_input_desktop() {
                eprintln!("input: now on the {name} desktop");
            }
            if matches!(step, Step::Hover | Step::Down) && self.pen_try(Step::Hover, s, at) && (step == Step::Hover || self.pen_try(step, s, at)) {
                return;
            }
        }
        match step {
            Step::Hover => {
                self.pen_is_mouse = false; // try the pen again with the next stroke
                self.move_abs(s.x, s.y);
            }
            Step::Down => {
                self.pen_is_mouse = true;
                self.move_abs(s.x, s.y);
                self.button(0, true);
            }
            Step::Move => self.move_abs(s.x, s.y),
            Step::Up | Step::Leave => {
                if self.buttons.contains(&0) && self.pen_is_mouse {
                    self.button(0, false);
                }
                self.pen_is_mouse = false;
            }
        }
    }

    fn pen_try(&mut self, step: Step, s: &Sample, at: windows::Win32::Foundation::POINT) -> bool {
        if self.pen.is_none() {
            if self.pen_refused.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
                return false;
            }
            match crate::pen::Device::new() {
                Ok(d) => self.pen = Some(d),
                Err(e) => {
                    eprintln!("input: no pen: {e}");
                    self.pen_refused = Some(Instant::now());
                    return false;
                }
            }
        }
        self.pen.as_ref().is_some_and(|d| d.send(step, s, at).is_ok())
    }

    /// A finger on the device's glass, as one on a touch screen.
    pub fn touch(&mut self, t: &touch::Message) {
        let report = self.fingers.event(t);
        self.touch_report(report);
    }

    /// Windows lets go of fingers it hears nothing of for a while, even ones that are held still.
    pub(crate) fn touch_tick(&mut self) {
        if self.fingers.touching() && !self.touch_is_mouse && self.touch_sent.is_some_and(|t| t.elapsed() > Duration::from_millis(40)) {
            let report = self.fingers.report();
            self.touch_report(report);
        }
    }

    fn touch_report(&mut self, fingers: Vec<touch::Contact>) {
        if fingers.is_empty() {
            return;
        }
        self.touch_sent = Some(Instant::now());
        // Windows has no way to take a finger back: lifting one is a tap, whatever it is told. So the
        // whole touch screen goes, and with it every finger; the next touch gets a new one.
        if !self.touch_is_mouse && fingers.iter().any(|f| f.step == touch::Step::Cancel) {
            self.touch = None;
            self.fingers = touch::Tracker::default();
            return;
        }
        if !self.touch_is_mouse {
            if self.touch_try(&fingers) {
                return;
            }
            // Another desktop (a UAC prompt, the lock screen): a new touch screen there. It only
            // knows fingers that go down on it.
            self.touch = None;
            if let Ok(Some(name)) = crate::desktop::follow_input_desktop() {
                eprintln!("input: now on the {name} desktop");
            }
            let fresh = fingers.len() == 1 && fingers[0].step == touch::Step::Down;
            if fresh && self.touch_try(&fingers) {
                return;
            }
            if !fresh {
                self.fingers = touch::Tracker::default();
                return;
            }
            self.touch_is_mouse = true;
        }
        if let Some(f) = fingers.iter().find(|f| f.slot == 0) {
            match f.step {
                touch::Step::Down => {
                    self.move_abs(f.x, f.y);
                    self.button(0, true);
                }
                touch::Step::Move => self.move_abs(f.x, f.y),
                touch::Step::Up | touch::Step::Cancel => self.button(0, false),
            }
        }
        // The next touch tries the touch screen again.
        self.touch_is_mouse = self.fingers.touching();
    }

    fn touch_try(&mut self, fingers: &[touch::Contact]) -> bool {
        let Some(r) = self.rect else { return false };
        if self.touch.is_none() {
            if self.touch_refused.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
                return false;
            }
            match crate::touch::Device::new() {
                Ok(d) => self.touch = Some(d),
                Err(e) => {
                    eprintln!("input: no touch screen: {e}");
                    self.touch_refused = Some(Instant::now());
                    return false;
                }
            }
        }
        let at = |c: &touch::Contact| windows::Win32::Foundation::POINT {
            x: r.x + (c.x * (r.width - 1) as f32).round() as i32,
            y: r.y + (c.y * (r.height - 1) as f32).round() as i32,
        };
        let placed: Vec<_> = fingers.iter().map(|c| (*c, at(c))).collect();
        self.touch.as_ref().is_some_and(|d| d.send(&placed).is_ok())
    }

    /// Who to tell when a game shakes a controller.
    pub fn on_rumble(&mut self, f: impl Fn(u32, f32, f32) + Send + Sync + 'static) {
        self.rumble = Some(std::sync::Arc::new(f));
    }

    pub fn gamepad(&mut self, g: aether_host_core::pads::Message) {
        let rumble = &self.rumble;
        self.pads.get_or_insert_with(|| crate::pads::Pads::new(rumble.clone())).send(g);
    }

    pub fn move_rel(&mut self, dx: f32, dy: f32) {
        // One NaN would poison the sub-pixel remainder for the rest of the session.
        if !dx.is_finite() || !dy.is_finite() {
            return;
        }
        self.send_rel(dx, dy);
        self.moved_rel = true;
        self.track_top_edge(dx, dy);
    }

    /// Relative moves go through Windows' own pointer speed and acceleration, like a real mouse.
    fn send_rel(&mut self, dx: f32, dy: f32) {
        let (x, y) = (self.frac.0 + dx, self.frac.1 + dy);
        let (ix, iy) = (x.trunc(), y.trunc());
        self.frac = (x - ix, y - iy);
        if ix != 0.0 || iy != 0.0 {
            send(&[mouse(MOUSEEVENTF_MOVE, ix as i32, iy as i32, 0)]);
        }
    }

    /// [`game_has_mouse`], logging changes.
    fn game_mouse(&mut self) -> bool {
        let now = game_has_mouse();
        if now != self.game_logged {
            self.game_logged = now;
            eprintln!("{}", if now { "input: a game hid the cursor (mouse-look); the top edge won't release the pointer" } else { "input: the cursor is back" });
        }
        now
    }

    /// Pushing on up while the cursor sits on the top row (no button held) lets the device take its
    /// pointer back, to reach its menu bar. Read with [`Injector::take_top_edge`].
    fn track_top_edge(&mut self, dx: f32, dy: f32) {
        let gap = self.last_rel.replace(Instant::now()).map_or(Duration::MAX, |t| t.elapsed());
        if dy > 0.0 || !self.buttons.is_empty() { self.edge = TopEdge::default(); return; }
        if dy == 0.0 {
            // A push may well begin sideways.
            if self.edge.there { self.edge.up(dx, dy, gap); }
            return;
        }
        let top = self.rect.map_or_else(|| unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) }, |r| r.y);
        let mut p = windows::Win32::Foundation::POINT::default();
        if unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) }.is_err() { return; }
        if p.y > top { self.edge = TopEdge::default(); return; }
        // Looking up in a game pushes its hidden cursor against the top: that must not hand the
        // pointer back (the device would then send positions, and the camera would spin).
        if self.game_mouse() { self.edge = TopEdge::default(); return; }
        if self.edge.up(dx, dy, gap) {
            self.top_edge = true;
            eprintln!("input: pushed past the top edge at x {}: the device has its pointer back", p.x);
        }
    }

    pub fn take_top_edge(&mut self) -> bool { std::mem::take(&mut self.top_edge) }

    /// 0 left, 1 right, 2 middle, 3 back, 4 forward.
    pub fn button(&mut self, button: u32, down: bool) {
        let (flags, data) = match (button, down) {
            (0, true) => (MOUSEEVENTF_LEFTDOWN, 0),
            (0, false) => (MOUSEEVENTF_LEFTUP, 0),
            (1, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
            (1, false) => (MOUSEEVENTF_RIGHTUP, 0),
            (2, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
            (2, false) => (MOUSEEVENTF_MIDDLEUP, 0),
            (3, d) => (if d { MOUSEEVENTF_XDOWN } else { MOUSEEVENTF_XUP }, 1), // XBUTTON1
            (4, d) => (if d { MOUSEEVENTF_XDOWN } else { MOUSEEVENTF_XUP }, 2), // XBUTTON2
            _ => return,
        };
        if button == 0 && down && self.buttons.is_empty() {
            snap_to_resize_zone(self.moved_rel);
        }
        if down {
            self.buttons.insert(button);
        } else {
            self.buttons.remove(&button);
        }
        send(&[mouse(flags, 0, 0, data)]);
    }

    /// Wheel units: 120 = one notch. Trackpads send fractions of a notch for smooth scrolling.
    pub fn scroll(&mut self, dx: i32, dy: i32) {
        let mut v = Vec::with_capacity(2);
        if dy != 0 {
            v.push(mouse(MOUSEEVENTF_WHEEL, 0, 0, dy));
        }
        if dx != 0 {
            v.push(mouse(MOUSEEVENTF_HWHEEL, 0, 0, dx));
        }
        if !v.is_empty() {
            send(&v);
        }
    }

    /// Release everything still held (session ended mid-press).
    pub fn release_all(&mut self) {
        for (step, s) in self.pen_steps.lift() {
            self.pen_step(step, &s);
        }
        let fingers = self.fingers.lift();
        self.touch_report(fingers);
        self.pads = None;
        for k in self.keys.clone() {
            self.key(k, false);
        }
        for b in self.buttons.clone() {
            self.button(b, false);
        }
    }
}

/// Tells a push past the top edge from a flick that merely ends there (at a tab, a title bar, the
/// close button): only a new push, made after the pointer came to rest at the top, counts.
#[derive(Default)]
struct TopEdge {
    /// The pointer is at the top already.
    there: bool,
    /// It rested there, and this is a new movement.
    again: bool,
    pushed: f32,
}

impl TopEdge {
    /// An upward move with the pointer on the top row, `gap` after the move before it. True when
    /// the push went far enough.
    fn up(&mut self, dx: f32, dy: f32, gap: Duration) -> bool {
        if gap >= Duration::from_millis(250) {
            self.again = self.there;
            self.pushed = 0.0;
        }
        self.there = true;
        // Going along the tabs drifts upwards too: that isn't a push.
        if self.again && -dy > dx.abs() {
            self.pushed += -dy;
        }
        let done = self.pushed >= 150.0;
        if done {
            *self = TopEdge::default();
        }
        done
    }
}

/// The device went from moving the pointer to placing it: say so if that is a visible jump.
fn log_jump(x: f32, y: f32) {
    let mut p = windows::Win32::Foundation::POINT::default();
    if unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) }.is_ok() && (x - p.x as f32).hypot(y - p.y as f32) > 100.0 {
        eprintln!("input: the device placed the pointer at ({x:.0}, {y:.0}), from ({}, {})", p.x, p.y);
    }
}

/// A left press just outside a resizable window's frame moves onto its resize zone first (see
/// [`crate::resize_snap`]). `AETHER_RESIZE_SNAP=off` turns this off.
fn snap_to_resize_zone(mouse: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, SetCursorPos};
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| !std::env::var("AETHER_RESIZE_SNAP").is_ok_and(|v| v.eq_ignore_ascii_case("off"))) {
        return;
    }
    let mut p = windows::Win32::Foundation::POINT::default();
    if unsafe { GetCursorPos(&mut p) }.is_err() {
        return;
    }
    let started = std::time::Instant::now();
    let target = crate::resize_snap::target(p, mouse);
    let took = started.elapsed();
    if took > std::time::Duration::from_millis(2) {
        eprintln!("input: resize snap check took {} ms", took.as_millis());
    }
    if let Some(t) = target {
        if unsafe { SetCursorPos(t.x, t.y) }.is_ok() {
            eprintln!("input: press at ({}, {}) moved onto a window's resize zone at ({}, {})", p.x, p.y, t.x, t.y);
        }
    }
}

impl Drop for Injector {
    fn drop(&mut self) {
        self.release_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout() -> HKL {
        unsafe { GetKeyboardLayout(0) }
    }

    #[test]
    fn only_win_l_locks() {
        let held = |k: &[u32]| k.iter().copied().collect::<HashSet<u32>>();
        assert!(is_win_l(0x0F, &held(&[0xE3, 0x0F])));
        assert!(is_win_l(0x0F, &held(&[0xE7, 0x0F])));
        assert!(!is_win_l(0x0F, &held(&[0x0F]))); // an ordinary L
        assert!(!is_win_l(0x0F, &held(&[0xE0, 0x0F]))); // Ctrl+L
        assert!(!is_win_l(0x0F, &held(&[0xE3, 0xE0, 0x0F]))); // Win+Ctrl+L is another shortcut
        assert!(!is_win_l(0x07, &held(&[0xE3, 0x07]))); // Win+D
        assert!(!is_win_l(0xE3, &held(&[0xE3, 0x0F]))); // L first, then Win
    }

    #[test]
    fn only_a_second_push_passes_the_top_edge() {
        let (now, rest) = (Duration::from_millis(8), Duration::from_millis(400));
        let mut e = TopEdge::default();
        assert!((0..100).all(|_| !e.up(3.0, -60.0, now)), "one flick, however hard");
        assert!(!e.up(1.0, 0.0, rest), "a new push begins, a little sideways");
        assert!(!e.up(0.0, -60.0, now));
        assert!(!e.up(0.0, -60.0, now));
        assert!(e.up(0.0, -60.0, now), "and goes far enough");
        assert!((0..100).all(|_| !e.up(0.0, -60.0, now)), "the rest of it doesn't count again");
        let mut e = TopEdge::default();
        assert!(!e.up(0.0, -400.0, rest), "arriving in a single move after a rest");
        let mut e = TopEdge { there: true, ..Default::default() };
        assert!(!e.up(40.0, -10.0, rest));
        assert!((0..100).all(|_| !e.up(40.0, -10.0, now)), "along the tabs");
        let mut e = TopEdge { there: true, ..Default::default() };
        assert!((0..20).all(|_| !e.up(0.0, -40.0, rest)), "small nudges don't add up");
    }

    #[test]
    fn symbols_never_depend_on_the_layout() {
        for c in ['@', '"', '\'', '#', '£', '€', '^', '`', '~', 'é', '日'] {
            assert_eq!(plain_key(c, layout()), None, "{c}");
        }
    }

    #[test]
    fn capitals_hold_shift() {
        let mut v = Vec::new();
        push_key(&mut v, 0x1E, true);
        let scans: Vec<u16> = v.iter().map(|i| unsafe { i.Anonymous.ki.wScan }).collect();
        assert_eq!(scans, [0x2A, 0x1E, 0x1E, 0x2A]);
    }

    #[test]
    fn emoji_is_a_surrogate_pair() {
        let mut v = Vec::new();
        push_unicode(&mut v, '😀');
        let scans: Vec<u16> = v.iter().map(|i| unsafe { i.Anonymous.ki.wScan }).collect();
        assert_eq!(scans, [0xD83D, 0xDE00, 0xD83D, 0xDE00]);
    }
}
