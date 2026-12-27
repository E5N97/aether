//! Does the thing with keyboard focus accept typed text, and where is its caret? Asked after a tap
//! from an iPhone or iPad, to decide whether to bring up the on-screen keyboard, and while typing,
//! so the picture can follow.
//!
//! Two sources, cheap one first: the Win32 caret of the foreground thread, then UI Automation's
//! focused element (browsers, Electron, WinUI and most modern apps have no Win32 caret).
//!
//! One long-lived thread owns the COM apartment and the UI Automation object, and moves itself
//! to the input desktop (`desktop::follow_input_desktop`), so callers may be on any thread.
//! Every cross-process call has a timeout, and callers stop waiting after `ANSWER_WITHIN` anyway.
//!
//! Only basic element properties are requested: Chromium turns on more of its accessibility
//! engine when a client asks for ARIA or other extended ones.

use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use windows::core::Interface;
use aether_host_core::text_focus::on_display;
pub use aether_host_core::text_focus::Focus;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{ClientToScreen, MonitorFromWindow, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Ole::SafeArrayDestroy;
use windows::Win32::System::Variant::{VARIANT, VT_BOOL};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetGUIThreadInfo, GetWindowLongW, GUITHREADINFO, GUI_CARETBLINKING, GWL_STYLE,
};

use crate::desktop;
use crate::input::Rect;

/// Longest a single UI Automation call may wait for the app that has the focus.
const UIA_TIMEOUT_MS: u32 = 250;
/// Longest `look` blocks, whatever the worker is doing.
const ANSWER_WITHIN: Duration = Duration::from_millis(400);
/// Edit control style: read-only (same bit for Edit and RichEdit).
const ES_READONLY: u32 = 0x0800;
/// Edit control style: shows dots.
const ES_PASSWORD: u32 = 0x0020;

/// What has the keyboard focus, and where its caret is on the display `on`. Blocking; nothing when unknown.
pub fn look(on: Option<Rect>) -> Focus {
    static WORKER: Mutex<Option<SyncSender<Request>>> = Mutex::new(None);

    let (reply, answer) = sync_channel(2); // both answers fit: the worker never waits here
    let mut request = Request { on, reply, asked: Instant::now() };
    {
        let mut worker = WORKER.lock().unwrap_or_else(PoisonError::into_inner);
        // Twice: the worker ends itself when it cannot follow a desktop switch.
        for _ in 0..2 {
            if worker.is_none() {
                *worker = spawn_worker();
            }
            let Some(tx) = worker.as_ref() else { return Focus::default() };
            match tx.try_send(request) {
                Ok(()) => break,
                Err(TrySendError::Full(_)) => return Focus::default(), // still stuck on earlier questions
                Err(TrySendError::Disconnected(r)) => {
                    request = r;
                    *worker = None;
                }
            }
        }
    }
    // If neither attempt was delivered the reply sender is gone and this returns at once.
    let until = Instant::now() + ANSWER_WITHIN;
    let mut focus = Focus::default();
    while let Ok((f, more)) = answer.recv_timeout(until.saturating_duration_since(Instant::now())) {
        focus = f;
        if !more {
            break;
        }
    }
    focus
}

struct Request {
    on: Option<Rect>,
    /// What is known, and whether more follows.
    reply: SyncSender<(Focus, bool)>,
    asked: Instant,
}

fn spawn_worker() -> Option<SyncSender<Request>> {
    let (tx, rx) = sync_channel(1);
    std::thread::Builder::new().name("text-focus".into()).spawn(move || work(rx)).ok()?;
    Some(tx)
}

fn work(requests: Receiver<Request>) {
    let _com = Com::init(); // dropped after `uia`
    let mut uia: Option<Uia> = None;
    for r in requests {
        if r.asked.elapsed() >= ANSWER_WITHIN {
            continue; // the caller gave up while this waited
        }
        match desktop::follow_input_desktop() {
            Ok(None) => {}
            // UI Automation may have tied itself to the old desktop.
            Ok(Some(_)) => uia = None,
            // The secure desktop is up and we are not SYSTEM, or this thread cannot move. A new
            // thread gets a clean try next time.
            Err(_) => {
                let _ = r.reply.send((Focus::default(), false));
                return;
            }
        }
        let place = |c: RECT| r.on.and_then(|d| on_display((c.left, c.top, c.right, c.bottom), (d.x, d.y, d.width, d.height)));
        let mut focus = Focus::default();
        let mut password = None;
        if let Some(w) = win32_focus().filter(|w| w.accepts_text()) {
            password = w.is_password();
            focus = Focus { editable: true, secure: password.unwrap_or(true), caret: w.caret.and_then(place) };
            let _ = r.reply.send((focus, true)); // in case the app is slow to answer the rest
        }
        // Terminals and the like say that they take text, but not where; and only Windows' own edit
        // controls say whether it is a password (Firefox and WPF have a caret too).
        if !focus.editable || focus.caret.is_none() || password.is_none() {
            if uia.is_none() {
                uia = Uia::new().ok();
            }
            if let Some((u, (e, el))) = uia.as_ref().and_then(|u| Some((u, u.focused().ok()?))) {
                if focus.editable || e.accepts_text() {
                    let caret = focus.caret.or_else(|| u.caret(&el).and_then(place));
                    focus = Focus { editable: true, secure: password == Some(true) || e.password, caret };
                }
            }
        }
        let _ = r.reply.send((focus, false));
    }
}

struct Com(bool);

impl Com {
    fn init() -> Self {
        Com(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

// ---- the decision, over plain facts ----

/// What Win32 knows about the foreground thread.
#[derive(Debug, Default, Clone)]
struct Win32Focus {
    foreground_class: String,
    focus_class: String,
    focus_style: u32,
    caret_visible: bool,
    /// In pixels of the desktop.
    caret: Option<RECT>,
}

impl Win32Focus {
    /// None: not an edit control, so its style says nothing about it.
    fn is_password(&self) -> Option<bool> {
        self.focus_class.to_ascii_lowercase().contains("edit").then_some(self.focus_style & ES_PASSWORD != 0)
    }

    /// True is certain; false only means "ask UI Automation".
    fn accepts_text(&self) -> bool {
        // Terminals whose whole window is the text area. (Windows Terminal has tabs and settings
        // too, so there the focused element decides.)
        const TERMINALS: [&str; 4] = ["ConsoleWindowClass", "mintty", "PuTTY", "org.wezfurlong.wezterm"];
        if TERMINALS.contains(&self.foreground_class.as_str()) {
            return true;
        }
        // Read-only edit controls show a caret too. Class names vary: Edit, RichEdit20W,
        // RICHEDIT50W, WindowsForms10.EDIT.app.0...
        let edit = self.focus_class.to_ascii_lowercase().contains("edit");
        self.caret_visible && !(edit && self.focus_style & ES_READONLY != 0)
    }
}

/// What UI Automation knows about the focused element.
#[derive(Debug, Default, Clone)]
struct Element {
    control_type: UIA_CONTROLTYPE_ID,
    enabled: bool,
    password: bool,
    class: String,
    framework: String,
    has_text: bool,
    /// From the value pattern; `None` without one.
    value_read_only: Option<bool>,
    /// From the text at the selection; `None` if not asked, unsupported or mixed.
    text_read_only: Option<bool>,
}

impl Element {
    fn is_web(&self) -> bool {
        matches!(self.framework.as_str(), "Chrome" | "Gecko")
    }

    /// Types that are text only sometimes: a contenteditable is a Group (or whatever its tag is),
    /// `<input type=number>` a Spinner, Word's page and a web page are both Documents.
    fn maybe_text(&self) -> bool {
        self.has_text
            && [
                UIA_DocumentControlTypeId,
                UIA_GroupControlTypeId,
                UIA_CustomControlTypeId,
                UIA_PaneControlTypeId,
                UIA_TextControlTypeId,
                UIA_SpinnerControlTypeId,
            ]
            .contains(&self.control_type)
    }

    /// Is `text_read_only` (two or three more calls into the app) needed to decide?
    fn needs_text_check(&self) -> bool {
        self.enabled
            && self.maybe_text()
            && match self.value_read_only {
                Some(false) => false,
                Some(true) => !self.is_web(), // browsers are right about it; others may not be
                None => true,
            }
    }

    #[allow(non_upper_case_globals)] // the crate's names for the control types
    fn accepts_text(&self) -> bool {
        if !self.enabled {
            return false;
        }
        if !self.is_web() && self.class.starts_with("TermControl") {
            return true; // Windows Terminal, whatever it says about its text
        }
        match self.control_type {
            UIA_EditControlTypeId => self.value_read_only != Some(true),
            // A plain <select> is a ComboBox with a writable value, but has no text pattern.
            UIA_ComboBoxControlTypeId => self.has_text && self.value_read_only != Some(true),
            // Only on positive evidence that it can be edited.
            _ => self.maybe_text() && self.text_read_only.or(self.value_read_only) == Some(false),
        }
    }
}

// ---- gathering the facts ----

fn class_of(w: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = if w.is_invalid() { 0 } else { unsafe { GetClassNameW(w, &mut buf) } };
    String::from_utf16_lossy(buf.get(..n.max(0) as usize).unwrap_or_default())
}

fn win32_focus() -> Option<Win32Focus> {
    unsafe {
        let mut g = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        GetGUIThreadInfo(0, &mut g).ok()?; // 0: the foreground thread
        let caret_visible = !g.hwndCaret.is_invalid() && g.flags.0 & GUI_CARETBLINKING.0 != 0;
        Some(Win32Focus {
            caret: if caret_visible { on_desktop(g.hwndCaret, g.rcCaret) } else { None },
            foreground_class: class_of(GetForegroundWindow()),
            focus_class: class_of(g.hwndFocus),
            focus_style: if g.hwndFocus.is_invalid() { 0 } else { GetWindowLongW(g.hwndFocus, GWL_STYLE) as u32 },
            caret_visible,
        })
    }
}

/// `r` in `w`'s own coordinates, as pixels of the desktop.
fn on_desktop(w: HWND, r: RECT) -> Option<RECT> {
    let mut p = POINT::default();
    unsafe {
        if !ClientToScreen(w, &mut p).as_bool() {
            return None;
        }
        // An app that Windows enlarges counts in its own, smaller pixels.
        let (own, mut real, mut y) = (GetDpiForWindow(w).max(1), 0, 0);
        if GetDpiForMonitor(MonitorFromWindow(w, MONITOR_DEFAULTTONEAREST), MDT_EFFECTIVE_DPI, &mut real, &mut y).is_err() || real < own {
            real = own;
        }
        let k = |v: i32| (v as i64 * real as i64 / own as i64) as i32;
        Some(RECT { left: p.x + k(r.left), top: p.y + k(r.top), right: p.x + k(r.right), bottom: p.y + k(r.bottom) })
    }
}

fn as_bool(v: &VARIANT) -> Option<bool> {
    // Checked by hand: "mixed" and "not supported" come back as objects.
    (v.vt() == VT_BOOL).then(|| unsafe { v.Anonymous.Anonymous.Anonymous.boolVal.as_bool() })
}

struct Uia {
    automation: IUIAutomation2,
    /// Everything needed from the focused element, fetched in one round trip.
    wanted: IUIAutomationCacheRequest,
}

impl Uia {
    fn new() -> windows::core::Result<Self> {
        unsafe {
            let automation: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            automation.SetConnectionTimeout(UIA_TIMEOUT_MS)?;
            automation.SetTransactionTimeout(UIA_TIMEOUT_MS)?;
            automation.SetAutoSetFocus(false)?; // only look, never move the focus
            let wanted = automation.CreateCacheRequest()?;
            for p in [
                UIA_ControlTypePropertyId,
                UIA_IsEnabledPropertyId,
                UIA_IsPasswordPropertyId,
                UIA_ClassNamePropertyId,
                UIA_FrameworkIdPropertyId,
                UIA_IsTextPatternAvailablePropertyId,
                UIA_IsValuePatternAvailablePropertyId,
                UIA_ValueIsReadOnlyPropertyId,
            ] {
                wanted.AddProperty(p)?;
            }
            Ok(Self { automation, wanted })
        }
    }

    fn focused(&self) -> windows::core::Result<(Element, IUIAutomationElement)> {
        unsafe {
            let e = self.automation.GetFocusedElementBuildCache(&self.wanted)?;
            let flag = |p| e.GetCachedPropertyValue(p).ok().and_then(|v| as_bool(&v));
            let mut facts = Element {
                control_type: e.CachedControlType()?,
                enabled: e.CachedIsEnabled()?.as_bool(),
                password: flag(UIA_IsPasswordPropertyId) == Some(true),
                class: e.CachedClassName().map(|s| s.to_string()).unwrap_or_default(),
                framework: e.CachedFrameworkId().map(|s| s.to_string()).unwrap_or_default(),
                has_text: flag(UIA_IsTextPatternAvailablePropertyId) == Some(true),
                // Without the pattern the property reads as its default, which means nothing.
                value_read_only: (flag(UIA_IsValuePatternAvailablePropertyId) == Some(true))
                    .then(|| flag(UIA_ValueIsReadOnlyPropertyId))
                    .flatten(),
                text_read_only: None,
            };
            if facts.needs_text_check() {
                facts.text_read_only = text_read_only(&e);
            }
            Ok((facts, e))
        }
    }

    /// Where the caret is, in pixels of the desktop; a one-line field whose app doesn't say, whole.
    fn caret(&self, e: &IUIAutomationElement) -> Option<RECT> {
        unsafe {
            let field = || e.CurrentBoundingRectangle().ok().filter(|r| (1..=100).contains(&(r.bottom - r.top)));
            let Some(range) = caret_range(e) else { return field() };
            if let Some(r) = self.last_rect(&range) {
                return Some(RECT { left: r.right, ..r }); // the end of what is selected
            }
            // A bare caret has no area: the character it stands at has. At the end of the text there
            // is none, but one before it.
            let before = range.Clone().ok()?;
            let next = range.ExpandToEnclosingUnit(TextUnit_Character).ok().and_then(|_| self.last_rect(&range));
            next.map(|r| RECT { right: r.left, ..r })
                .or_else(|| {
                    before.MoveEndpointByUnit(TextPatternRangeEndpoint_Start, TextUnit_Character, -1).ok().filter(|n| *n != 0)?;
                    self.last_rect(&before).map(|r| RECT { left: r.right, ..r })
                })
                .or_else(field)
        }
    }

    unsafe fn last_rect(&self, range: &IUIAutomationTextRange) -> Option<RECT> {
        let array = range.GetBoundingRectangles().ok().filter(|a| !a.is_null())?;
        let mut rects = std::ptr::null_mut();
        let n = self.automation.SafeArrayToRectNativeArray(array, &mut rects).unwrap_or(0);
        let last = (n > 0 && !rects.is_null()).then(|| *rects.add(n as usize - 1)).filter(|r| r.bottom > r.top);
        CoTaskMemFree(Some(rects as *const _));
        let _ = SafeArrayDestroy(array);
        last
    }
}

unsafe fn caret_range(e: &IUIAutomationElement) -> Option<IUIAutomationTextRange> {
    if let Ok(text) = e.GetCurrentPattern(UIA_TextPattern2Id).and_then(|p| p.cast::<IUIAutomationTextPattern2>()) {
        let mut active = windows::core::BOOL::default();
        if let Ok(r) = text.GetCaretRange(&mut active) {
            return Some(r);
        }
    }
    let text: IUIAutomationTextPattern = e.GetCurrentPattern(UIA_TextPatternId).ok()?.cast().ok()?;
    text.GetSelection().and_then(|s| s.GetElement(0)).ok()
}

/// Is the text at the caret (or, without one, the whole text) read-only?
fn text_read_only(e: &IUIAutomationElement) -> Option<bool> {
    unsafe {
        let text: IUIAutomationTextPattern = e.GetCurrentPattern(UIA_TextPatternId).ok()?.cast().ok()?;
        let at_caret = text.GetSelection().and_then(|s| s.GetElement(0));
        let range = at_caret.or_else(|_| text.DocumentRange()).ok()?;
        as_bool(&range.GetAttributeValue(UIA_IsReadOnlyAttributeId).ok()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(control_type: UIA_CONTROLTYPE_ID) -> Element {
        Element { control_type, enabled: true, ..Default::default() }
    }

    fn web(control_type: UIA_CONTROLTYPE_ID) -> Element {
        Element { framework: "Chrome".into(), ..el(control_type) }
    }

    #[test]
    fn edits() {
        assert!(el(UIA_EditControlTypeId).accepts_text());
        assert!(Element { value_read_only: Some(false), ..web(UIA_EditControlTypeId) }.accepts_text());
        assert!(!Element { value_read_only: Some(true), ..el(UIA_EditControlTypeId) }.accepts_text());
        assert!(!Element { enabled: false, ..el(UIA_EditControlTypeId) }.accepts_text());
    }

    #[test]
    fn documents() {
        let doc = Element { has_text: true, ..el(UIA_DocumentControlTypeId) };
        // Unknown means no; so does a document without text.
        assert!(doc.needs_text_check() && !doc.accepts_text());
        assert!(!Element { value_read_only: Some(false), has_text: false, ..doc.clone() }.accepts_text());
        assert!(Element { value_read_only: Some(false), ..doc.clone() }.accepts_text());
        assert!(Element { text_read_only: Some(false), ..doc.clone() }.accepts_text());
        assert!(!Element { text_read_only: Some(true), ..doc.clone() }.accepts_text());
        // A desktop app's text overrides its value pattern.
        let odd = Element { value_read_only: Some(true), text_read_only: Some(false), ..doc };
        assert!(odd.needs_text_check() && odd.accepts_text());
    }

    #[test]
    fn web_pages() {
        let page = Element { has_text: true, value_read_only: Some(true), ..web(UIA_DocumentControlTypeId) };
        assert!(!page.needs_text_check() && !page.accepts_text());
        // contenteditable: a Group with a text pattern
        let ce = Element { has_text: true, ..web(UIA_GroupControlTypeId) };
        assert!(ce.needs_text_check() && !ce.accepts_text());
        assert!(Element { text_read_only: Some(false), ..ce.clone() }.accepts_text());
        assert!(Element { value_read_only: Some(false), ..ce }.accepts_text());
        // a focusable div
        assert!(!web(UIA_GroupControlTypeId).needs_text_check());
        assert!(!web(UIA_GroupControlTypeId).accepts_text());
        // <input type=number>
        assert!(Element { has_text: true, value_read_only: Some(false), ..web(UIA_SpinnerControlTypeId) }.accepts_text());
    }

    #[test]
    fn controls_never_count() {
        for t in [
            UIA_ButtonControlTypeId,
            UIA_HyperlinkControlTypeId,
            UIA_CheckBoxControlTypeId,
            UIA_ListItemControlTypeId,
            UIA_TabItemControlTypeId,
            UIA_MenuItemControlTypeId,
            UIA_SliderControlTypeId,
        ] {
            let e = Element { has_text: true, value_read_only: Some(false), text_read_only: Some(false), ..web(t) };
            assert!(!e.needs_text_check() && !e.accepts_text(), "{t:?}");
        }
    }

    #[test]
    fn combo_boxes() {
        let select = Element { value_read_only: Some(false), ..web(UIA_ComboBoxControlTypeId) };
        assert!(!select.accepts_text());
        assert!(Element { has_text: true, ..select.clone() }.accepts_text());
        assert!(!Element { has_text: true, value_read_only: Some(true), ..select }.accepts_text());
    }

    #[test]
    fn terminals() {
        let wt = Element { class: "TermControl".into(), has_text: true, text_read_only: Some(true), ..el(UIA_TextControlTypeId) };
        assert!(wt.accepts_text());
        // A page may use any class name it likes.
        assert!(!Element { framework: "Chrome".into(), ..wt }.accepts_text());
        assert!(Win32Focus { foreground_class: "ConsoleWindowClass".into(), ..Default::default() }.accepts_text());
        // Its tabs and settings are not text.
        assert!(!Win32Focus { foreground_class: "CASCADIA_HOSTING_WINDOW_CLASS".into(), ..Default::default() }.accepts_text());
    }

    #[test]
    fn carets() {
        let edit = Win32Focus { focus_class: "WindowsForms10.EDIT.app.0.1".into(), caret_visible: true, ..Default::default() };
        assert!(edit.accepts_text());
        assert_eq!(edit.is_password(), Some(false));
        assert_eq!(Win32Focus { focus_style: ES_PASSWORD, ..edit.clone() }.is_password(), Some(true));
        // A caret alone doesn't say.
        assert_eq!(Win32Focus { focus_class: "MozillaWindowClass".into(), ..edit.clone() }.is_password(), None);
        assert!(!Win32Focus { caret_visible: false, ..edit.clone() }.accepts_text());
        assert!(!Win32Focus { focus_style: ES_READONLY, ..edit }.accepts_text());
        // The bit means something else on other classes.
        let other = Win32Focus { focus_class: "Scintilla".into(), focus_style: ES_READONLY, caret_visible: true, ..Default::default() };
        assert!(other.accepts_text());
    }

    /// `cargo test --release -p aether-host-windows text_focus -- --ignored --nocapture`
    /// Only looks at whatever has the focus.
    #[test]
    #[ignore]
    fn show_current_focus() {
        for i in 1..=3 {
            let t = Instant::now();
            let on = crate::display::list().ok().and_then(|l| l.into_iter().find(|d| (d.x, d.y) == (0, 0)));
            let f = look(on.map(|d| Rect { x: d.x, y: d.y, width: d.width as i32, height: d.height as i32 }));
            println!("look() call {i}: {f:?} in {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
        }
        std::thread::spawn(|| {
            let _com = Com::init();
            println!("desktop: {:?}", desktop::input_desktop_name());
            let t = Instant::now();
            let w = win32_focus();
            println!("{w:#?}\n  in {:.3} ms, accepts: {:?}", t.elapsed().as_secs_f64() * 1e3, w.as_ref().map(|w| w.accepts_text()));
            let t = Instant::now();
            let uia = Uia::new();
            println!("UI Automation set up in {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
            let Ok(uia) = uia else { return println!("  failed: {:?}", uia.err()) };
            let t = Instant::now();
            let e = uia.focused();
            println!("{:#?}\n  in {:.1} ms, accepts: {:?}", e.as_ref().map(|e| &e.0), t.elapsed().as_secs_f64() * 1e3, e.as_ref().map(|e| e.0.accepts_text()));
        })
        .join()
        .unwrap();
    }
}
