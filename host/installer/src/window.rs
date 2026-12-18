//! The setup window: a Mica-backed Win32 window (dark/light with the system, per-monitor DPI)
//! filled by a transparent WebView2 that draws the pages (`ui/index.html`).
//!
//! The page talks to us with `window.ipc.postMessage(json)`; the handler only posts the text to
//! the window procedure, which does the work, so nothing re-enters the webview. We answer with
//! `aether.receive(json)` through `evaluate_script`.

use crate::sys::{self, Elevation};
use raw_window_handle::{HandleError, HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle};
use serde_json::{json, Value};
use std::borrow::Cow;
use std::cell::RefCell;
use std::num::NonZeroIsize;
use std::path::PathBuf;
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMSBT_MAINWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWINDOWATTRIBUTE,
};
use windows::Win32::Graphics::Gdi::{GetStockObject, MonitorFromPoint, GetMonitorInfoW, BLACK_BRUSH, HBRUSH, MONITORINFO, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForSystem};
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Install,
    Uninstall,
    About,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Mode::Install => "install",
            Mode::Uninstall => "uninstall",
            Mode::About => "about",
        }
    }
}

/// Logical size of the window's client area.
const WIDTH: i32 = 760;
const HEIGHT: i32 = 540;
const WM_APP_IPC: u32 = WM_APP + 1;
const TIMER_JOB: usize = 1;
const TIMER_SHOW: usize = 2;

/// The elevated worker we're following.
struct Job {
    process: HANDLE,
    progress: PathBuf,
    read: usize,
    finished: bool,
}

struct Ui {
    hwnd: HWND,
    mode: Mode,
    webview: Option<wry::WebView>,
    job: Option<Job>,
    shown: bool,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

struct Parent(HWND);
impl HasWindowHandle for Parent {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let h = Win32WindowHandle::new(NonZeroIsize::new(self.0 .0 as isize).ok_or(HandleError::Unavailable)?);
        Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(h)) })
    }
}

const INDEX: &str = include_str!("ui/index.html");
static ICON: &[u8] = include_bytes!("../assets/aether-320.png");

pub fn run(mode: Mode) -> Result<(), String> {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        let instance = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let class = w!("AetherSetupWindow");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            hIcon: LoadIconW(Some(instance.into()), PCWSTR(1 as _)).unwrap_or_default(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            // Black is "glass" once the frame is extended over the client area: Mica shows.
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        // Centre on the primary monitor's work area, sized for its DPI.
        let dpi = GetDpiForSystem();
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let mut r = RECT { left: 0, top: 0, right: WIDTH * dpi as i32 / 96, bottom: HEIGHT * dpi as i32 / 96 };
        let _ = AdjustWindowRectExForDpi(&mut r, style, false, WINDOW_EX_STYLE(0), dpi);
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let mon = MonitorFromPoint(Default::default(), MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let work = mi.rcWork;
        let (x, y) = (work.left + (work.right - work.left - w) / 2, work.top + (work.bottom - work.top - h) / 2);

        let title = match mode {
            Mode::Install => w!("Aether Setup"),
            Mode::Uninstall => w!("Uninstall Aether"),
            Mode::About => w!("Aether"),
        };
        let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), class, title, style, x, y, w, h, None, None, Some(instance.into()), None)
            .map_err(|e| e.to_string())?;
        apply_backdrop(hwnd);
        UI.with(|u| *u.borrow_mut() = Some(Ui { hwnd, mode, webview: None, job: None, shown: false }));

        // WebView2 keeps its profile in the temp folder: nothing next to the exe (Downloads,
        // Program Files) and nothing left in the user's profile.
        let mut ctx = wry::WebContext::new(Some(std::env::temp_dir().join("Aether Setup.WebView2")));
        let parent = Parent(hwnd);
        let post_to = hwnd.0 as isize;
        let webview = wry::WebViewBuilder::new_with_web_context(&mut ctx)
            .with_transparent(true)
            .with_background_color((0, 0, 0, 0))
            .with_devtools(cfg!(debug_assertions))
            .with_custom_protocol("aether".into(), |_id, req| {
                let (body, mime): (Cow<'static, [u8]>, &str) = match req.uri().path() {
                    "/" | "/index.html" => (Cow::Borrowed(INDEX.as_bytes()), "text/html; charset=utf-8"),
                    "/icon.png" => (Cow::Borrowed(ICON), "image/png"),
                    _ => (Cow::Borrowed(b"".as_slice()), "text/plain"),
                };
                wry::http::Response::builder().header("Content-Type", mime).body(body).unwrap()
            })
            .with_url("aether://localhost/index.html")
            .with_ipc_handler(move |req| {
                let text = Box::new(req.into_body());
                let hwnd = HWND(post_to as *mut _);
                let _ = PostMessageW(Some(hwnd), WM_APP_IPC, WPARAM(0), LPARAM(Box::into_raw(text) as isize));
            })
            .build(&parent)
            .map_err(|e| e.to_string())?;
        UI.with(|u| u.borrow_mut().as_mut().unwrap().webview = Some(webview));
        // Shown when the page says it's ready (no white flash); this is the fallback.
        SetTimer(Some(hwnd), TIMER_SHOW, 2500, None);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).into() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        UI.with(|u| u.borrow_mut().take());
        drop(ctx);
    }
    Ok(())
}

fn set_attr<T>(hwnd: HWND, attr: DWMWINDOWATTRIBUTE, v: &T) {
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, attr, v as *const T as *const _, std::mem::size_of::<T>() as u32);
    }
}

/// Mica behind everything, title bar in the system's light or dark.
fn apply_backdrop(hwnd: HWND) {
    set_attr(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &BOOL::from(sys::dark_mode()));
    set_attr(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &DWMSBT_MAINWINDOW);
    let m = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
    unsafe {
        let _ = DwmExtendFrameIntoClientArea(hwnd, &m);
    }
}

fn send(ui: &Ui, v: Value) {
    if let Some(wv) = &ui.webview {
        let _ = wv.evaluate_script(&format!("window.aether && aether.receive({v})"));
    }
}

/// What the page needs to draw itself.
fn state(ui: &Ui) -> Value {
    let installed = aether_host_windows::service::installed();
    json!({
        "mode": ui.mode.name(),
        "version": sys::VERSION,
        "installed": installed,
        "installedVersion": sys::installed_version(),
        "service": aether_host_windows::service::status_text(),
        "live": installed && sys::live_session(),
        "vdd": aether_host_windows::vdd::installed(),
        // The uninstaller offers to remove the virtual display only if Aether's installer added it.
        "vddOwned": !aether_host_windows::vdd_setup::Ownership::load(&aether_host_windows::vdd_setup::ownership_file()).is_empty(),
        "payload": crate::worker::has_payload(),
        "pc": sys::computer_name(),
        "addresses": sys::addresses_json(),
        "dark": sys::dark_mode(),
        // `--demo` / `--demo-fail`: the page plays the steps itself, nothing is installed (screenshots, design work).
        "demo": std::env::args().find(|a| a.starts_with("--demo")).map(|a| a.trim_start_matches("--").to_string()),
    })
}

fn show(ui: &mut Ui) {
    if !ui.shown {
        ui.shown = true;
        unsafe {
            let _ = ShowWindow(ui.hwnd, SW_SHOW);
            let _ = SetForegroundWindow(ui.hwnd);
        }
    }
}

fn start_job(ui: &mut Ui, args: &[&str]) {
    let progress = std::env::temp_dir().join(format!("aether-setup-{}-{}.jsonl", std::process::id(), unique()));
    let _ = std::fs::write(&progress, b"");
    let p = progress.to_string_lossy().into_owned();
    let mut all: Vec<&str> = args.to_vec();
    all.extend(["--progress", &p]);
    match sys::spawn_elevated(&all) {
        Elevation::Started(process) => {
            ui.job = Some(Job { process, progress, read: 0, finished: false });
            unsafe {
                SetTimer(Some(ui.hwnd), TIMER_JOB, 60, None);
            }
        }
        Elevation::Declined => send(ui, json!({ "event": "declined" })),
        Elevation::Failed(e) => send(ui, json!({ "event": "finished", "ok": false, "error": e })),
    }
}

fn unique() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
}

/// Forward new progress lines to the page; notice a worker that died without finishing.
fn poll_job(ui: &mut Ui) {
    let Some(job) = ui.job.as_mut() else { return };
    let mut events = Vec::new();
    if let Ok(text) = std::fs::read_to_string(&job.progress) {
        let complete = &text[..text.rfind('\n').map(|i| i + 1).unwrap_or(0)];
        for line in complete[job.read.min(complete.len())..].lines() {
            if let Ok(v) = serde_json::from_str::<Value>(line) {
                if v.get("finished").is_some() {
                    job.finished = true;
                }
                events.push(v);
            }
        }
        job.read = complete.len();
    }
    let exited = sys::exit_code(job.process);
    let done = job.finished || exited.is_some();
    if done && !job.finished {
        events.push(json!({ "finished": true, "ok": false, "error": format!("Setup stopped unexpectedly (exit code {}).", exited.unwrap_or(1)) }));
    }
    for mut v in events {
        if v.get("finished").is_some() {
            v["event"] = "finished".into();
            v["state"] = state(ui);
        } else {
            v["event"] = "step".into();
        }
        send(ui, v);
    }
    if done {
        let job = ui.job.take().unwrap();
        sys::close(job.process);
        let _ = std::fs::remove_file(&job.progress);
        unsafe {
            let _ = KillTimer(Some(ui.hwnd), TIMER_JOB);
        }
    }
}

fn on_ipc(ui: &mut Ui, text: &str) {
    let Ok(msg) = serde_json::from_str::<Value>(text) else { return };
    let flag = |k: &str| msg.get(k).and_then(Value::as_bool).unwrap_or(false);
    match msg.get("cmd").and_then(Value::as_str).unwrap_or("") {
        "ready" => {
            send(ui, json!({ "event": "state", "state": state(ui) }));
            show(ui);
        }
        "refresh" => send(ui, json!({ "event": "state", "state": state(ui) })),
        "install" if ui.job.is_none() => {
            let mut a = vec!["--worker", "install"];
            if flag("shortcut") {
                a.push("--shortcut");
            }
            if flag("vdd") {
                a.push("--vdd");
            }
            start_job(ui, &a);
        }
        "uninstall" if ui.job.is_none() => {
            let mut a = vec!["--worker", "uninstall"];
            if flag("removeData") {
                a.push("--remove-data");
            }
            if flag("removeVdd") {
                a.push("--remove-vdd");
            }
            start_job(ui, &a);
        }
        "copy" => {
            let ok = msg.get("text").and_then(Value::as_str).is_some_and(|t| sys::set_clipboard(ui.hwnd, t));
            send(ui, json!({ "event": "copied", "ok": ok }));
        }
        "uninstallApp" => {
            // From the About window: the uninstaller is this same exe.
            if let Ok(me) = std::env::current_exe() {
                if std::process::Command::new(me).arg("--uninstall").spawn().is_ok() {
                    unsafe {
                        let _ = PostMessageW(Some(ui.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                }
            }
        }
        "open" => sys::open_link(msg.get("link").and_then(Value::as_str).unwrap_or("")),
        "close" => unsafe {
            let _ = PostMessageW(Some(ui.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        },
        _ => {}
    }
}

fn with_ui(f: impl FnOnce(&mut Ui)) {
    UI.with(|u| {
        if let Ok(mut b) = u.try_borrow_mut() {
            if let Some(ui) = b.as_mut() {
                f(ui);
            }
        }
    });
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_APP_IPC => {
            let text = Box::from_raw(lparam.0 as *mut String);
            with_ui(|ui| on_ipc(ui, &text));
            LRESULT(0)
        }
        WM_TIMER => {
            match wparam.0 {
                TIMER_JOB => with_ui(poll_job),
                TIMER_SHOW => {
                    let _ = KillTimer(Some(hwnd), TIMER_SHOW);
                    with_ui(show);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            // Move to the size Windows suggests for the new monitor; WebView2 rescales itself.
            let r = &*(lparam.0 as *const RECT);
            let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            // Light/dark switched: the title bar follows; the page follows by itself (CSS).
            apply_backdrop(hwnd);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CLOSE => {
            // Not while the elevated half is mid-way: it would carry on unseen.
            let busy = UI.with(|u| u.try_borrow().map(|b| b.as_ref().is_some_and(|ui| ui.job.is_some())).unwrap_or(false));
            if !busy {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
