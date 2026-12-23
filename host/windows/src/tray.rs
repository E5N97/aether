//! Notification-area (system tray) icon: shows whether the host is idle or streaming (with live
//! figures from the client's stats), announces connections with a toast, and has the host's
//! menu: addresses, disconnect, bitrate, virtual display, logs, service / start-up mode, restart,
//! about, quit. Left click and right click (also from the "show hidden icons" flyout) open it.
//!
//! Runs its own thread with a hidden window and message loop. Other threads only touch the
//! shared [`Tray`] state; a 250 ms timer applies changes to the icon. Menu commands that concern
//! the host as a whole are handed to the `on_action` callback.

use crate::config::{Config, BITRATES};
use crate::sys::wstr;
use std::sync::{Arc, Mutex};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_NONE, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NIM_SETVERSION, NOTIFYICONDATAW, NOTIFYICON_VERSION_4,
};
use windows::Win32::UI::WindowsAndMessaging::*;

pub use crate::sys::is_elevated;

const WM_TRAY: u32 = WM_APP + 1;
const TIMER_ID: usize = 1;
const CMD_QUIT: usize = 1;
const CMD_STARTUP: usize = 3;
const CMD_SERVICE: usize = 4;
const CMD_DISCONNECT: usize = 5;
const CMD_VIRTUAL_DISPLAY: usize = 6;
const CMD_SESSION_LOGS: usize = 7;
const CMD_HOST_LOG: usize = 8;
const CMD_RESTART: usize = 9;
const CMD_ABOUT: usize = 10;
const CMD_MUTE: usize = 11;
const CMD_LOCK: usize = 12;
const CMD_FILES: usize = 13;
const CMD_PUBLIC: usize = 14;
const CMD_UPDATE: usize = 15;
const CMD_CHECK_NOW: usize = 16;
const CMD_CHECK_DAILY: usize = 17;
/// Bitrate: Auto = CMD_BITRATE, BITRATES[i] = CMD_BITRATE + 1 + i.
const CMD_BITRATE: usize = 20;
/// Copy address i = CMD_ADDR + i.
const CMD_ADDR: usize = 100;
/// Remove paired device i = CMD_DEVICE + i.
const CMD_DEVICE: usize = 200;
const TASK_NAME: &str = "Aether Host";
const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, PartialEq, Eq)]
pub enum Status {
    Waiting,
    /// `client`: the device's own name ("iPad Pro M4"); `detail`: "2752×2064 @ 120 Hz · HEVC".
    Streaming { client: String, detail: String },
}

/// Latest figures from the client's once-a-second stats report.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Live {
    pub mbps: f32,
    pub fps: f32,
    /// End-to-end latency (capture → on screen), p50, ms.
    pub latency_ms: f32,
    /// The rate the host is encoding at now, Mbit/s (adaptive bitrate may hold it below the max).
    pub target_mbps: f32,
    /// The session's maximum, Mbit/s (the tray setting, or the automatic choice).
    pub max_mbps: f32,
    /// Adaptive bitrate running (off only with AETHER_ADAPTIVE=off).
    pub adaptive: bool,
}

/// What the menu asks of the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Disconnect,
    Restart,
    Quit,
    /// Install (true) or remove (false) the Windows service.
    Service(bool),
    /// A device was removed from the paired devices (fingerprint, hex): end its session.
    Unpaired(String),
    /// Install the newer version that was found.
    Update,
    /// Look for a newer version now.
    CheckUpdates,
}

struct Inner {
    status: Status,
    live: Option<Live>,
    /// Every address a device can use, best first.
    addresses: Vec<String>,
    /// Adapters on a network marked Public, where the firewall keeps devices out.
    public: Vec<String>,
    /// A newer version is available.
    update: Option<String>,
    toast: Option<(String, String)>,
    /// What a click on the newest notification does.
    on_click: Option<Action>,
    dirty: bool,
    added: bool,
}

struct Shared {
    inner: Mutex<Inner>,
    on_action: Box<dyn Fn(Action) + Send + Sync>,
    /// This host was launched by the Windows service.
    service_host: bool,
}

/// Shared handle; cheap to clone.
#[derive(Clone)]
pub struct Tray(Arc<Shared>);

impl Tray {
    /// Start the tray thread. `addresses`: what a device can connect to, best first.
    pub fn spawn(addresses: Vec<String>, service_host: bool, on_action: impl Fn(Action) + Send + Sync + 'static) -> Tray {
        let inner = Inner { status: Status::Waiting, live: None, addresses, public: Vec::new(), update: None, toast: None, on_click: None, dirty: true, added: false };
        let tray = Tray(Arc::new(Shared { inner: Mutex::new(inner), on_action: Box::new(on_action), service_host }));
        let t = tray.clone();
        std::thread::Builder::new().name("aether-tray".into()).spawn(move || unsafe { run(t) }).expect("tray thread");
        tray
    }

    pub fn set_status(&self, status: Status) {
        let mut i = self.0.inner.lock().unwrap();
        if i.status == status {
            return;
        }
        i.toast = match &status {
            Status::Streaming { client, detail } => Some((format!("{client} connected"), detail.clone())),
            Status::Waiting => match &i.status {
                Status::Streaming { client, .. } => Some((format!("{client} disconnected"), "Ready for iPad or iPhone.".into())),
                Status::Waiting => None,
            },
        };
        if i.toast.is_some() {
            i.on_click = None;
        }
        i.status = status;
        i.live = None;
        i.dirty = true;
    }

    /// The addresses changed: another network, Tailscale turned on or off.
    pub fn set_addresses(&self, addresses: Vec<String>) {
        let mut i = self.0.inner.lock().unwrap();
        if i.addresses != addresses {
            i.addresses = addresses;
            i.dirty = true;
        }
    }

    /// Local networks Windows has marked Public (adapter names): the menu warns about them.
    pub fn set_public_networks(&self, adapters: Vec<String>) {
        self.0.inner.lock().unwrap().public = adapters;
    }

    /// A notification balloon (for example a device asking to pair).
    pub fn toast(&self, title: &str, body: &str) {
        let mut i = self.0.inner.lock().unwrap();
        i.toast = Some((title.to_string(), body.to_string()));
        i.on_click = None;
        i.dirty = true;
    }

    /// A notification that does something when it is clicked.
    pub fn toast_for(&self, title: &str, body: &str, click: Action) {
        let mut i = self.0.inner.lock().unwrap();
        i.toast = Some((title.to_string(), body.to_string()));
        i.on_click = Some(click);
        i.dirty = true;
    }

    /// The newer version the menu offers.
    pub fn set_update(&self, version: Option<String>) {
        self.0.inner.lock().unwrap().update = version;
    }

    /// Latest client stats (shown in the menu's status line and the tooltip).
    pub fn set_live(&self, live: Live) {
        let mut i = self.0.inner.lock().unwrap();
        if i.live != Some(live) {
            i.live = Some(live);
            i.dirty = true;
        }
    }
}

fn wide<const N: usize>(s: &str) -> [u16; N] {
    let mut out = [0u16; N];
    for (o, c) in out.iter_mut().zip(s.encode_utf16().take(N - 1)) {
        *o = c;
    }
    out
}

/// The Aether icon from the exe's resources (1 = idle, 2 = connected) at the notification-area
/// size for this DPI; a drawn orb if the resources are missing.
unsafe fn load_icon(connected: bool) -> HICON {
    let size = GetSystemMetrics(SM_CXSMICON).max(16);
    if let Ok(hinst) = GetModuleHandleW(None) {
        let id = PCWSTR(if connected { 2 } else { 1 } as *const u16);
        if let Ok(h) = LoadImageW(Some(hinst.into()), id, IMAGE_ICON, size, size, LR_DEFAULTCOLOR) {
            return HICON(h.0);
        }
    }
    make_icon(size * 2, connected)
}

/// A soft glowing orb, drawn in code (fallback when the exe has no icon resources). Blue-white
/// while idle, green while streaming.
unsafe fn make_icon(size: i32, streaming: bool) -> HICON {
    let (r, g, b) = if streaming { (52.0, 211.0, 153.0) } else { (125.0, 170.0, 255.0) };
    let mut px = vec![0u32; (size * size) as usize];
    let c = (size as f32 - 1.0) / 2.0;
    let radius = size as f32 * 0.42;
    for y in 0..size {
        for x in 0..size {
            let (dx, dy) = (x as f32 - c, y as f32 - c);
            let d = (dx * dx + dy * dy).sqrt() / radius;
            let alpha = (1.0 - (d - 1.0) * radius).clamp(0.0, 1.0);
            if alpha <= 0.0 {
                continue;
            }
            let hx = (dx + radius * 0.35) / radius;
            let hy = (dy + radius * 0.35) / radius;
            let highlight = (1.0 - (hx * hx + hy * hy).sqrt() * 1.6).clamp(0.0, 1.0) * 0.55;
            let shade = 0.75 + 0.25 * (1.0 - d);
            let mix = |v: f32| ((v * shade + (255.0 - v * shade) * highlight).min(255.0) * alpha) as u32;
            let a = (alpha * 255.0) as u32;
            px[(y * size + x) as usize] = (a << 24) | (mix(r) << 16) | (mix(g) << 8) | mix(b);
        }
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    let Ok(color) = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else { return HICON::default() };
    std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u32, px.len());
    let mask = CreateBitmap(size, size, 1, 1, None);
    let info = ICONINFO { fIcon: true.into(), xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
    let icon = CreateIconIndirect(&info).unwrap_or_default();
    let _ = DeleteObject(color.into());
    let _ = DeleteObject(mask.into());
    icon
}

static mut STATE: Option<Tray> = None;
static mut ICONS: [HICON; 2] = [HICON(std::ptr::null_mut()); 2];
/// "TaskbarCreated": Explorer (re)started; the icon has to be added again.
static mut TASKBAR_CREATED: u32 = 0;

#[allow(static_mut_refs)]
unsafe fn state() -> Option<&'static Tray> {
    STATE.as_ref()
}

unsafe fn base_nid(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1, ..Default::default() }
}

/// Add the icon (again). Fails while there is no taskbar (before sign-in, Explorer restarting).
unsafe fn add_icon(hwnd: HWND) -> bool {
    let mut nid = base_nid(hwnd);
    nid.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE | NIF_SHOWTIP;
    nid.uCallbackMessage = WM_TRAY;
    nid.hIcon = ICONS[0];
    nid.szTip = wide("Aether host");
    let _ = Shell_NotifyIconW(NIM_DELETE, &base_nid(hwnd));
    if !Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
        return false;
    }
    nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    let _ = Shell_NotifyIconW(NIM_SETVERSION, &nid);
    if let Some(t) = state() {
        let mut i = t.0.inner.lock().unwrap();
        i.added = true;
        i.dirty = true; // re-apply status and tooltip
        i.toast = None;
    }
    true
}

unsafe fn run(tray: Tray) {
    STATE = Some(tray.clone());
    let Ok(hinst) = GetModuleHandleW(None) else { return };
    let class = w!("AetherTrayWindow");
    let wc = WNDCLASSW { lpfnWndProc: Some(wnd_proc), hInstance: hinst.into(), lpszClassName: class, ..Default::default() };
    if RegisterClassW(&wc) == 0 {
        eprintln!("tray: RegisterClassW failed: {:?}", windows::core::Error::from_win32());
    }
    let Ok(hwnd) = CreateWindowExW(Default::default(), class, w!("Aether host"), WINDOW_STYLE::default(), 0, 0, 0, 0, None, None, Some(hinst.into()), None)
    else {
        eprintln!("tray: CreateWindowExW failed: {:?}", windows::core::Error::from_win32());
        return;
    };
    TASKBAR_CREATED = RegisterWindowMessageW(w!("TaskbarCreated"));
    // An elevated or SYSTEM process does not get Explorer's broadcast unless it lets it in.
    let _ = ChangeWindowMessageFilterEx(hwnd, TASKBAR_CREATED, MSGFLT_ALLOW, None);
    ICONS = [load_icon(false), load_icon(true)];
    let added = add_icon(hwnd);
    println!("tray icon {}", if added { "added" } else { "not added yet (no taskbar); retrying" });
    SetTimer(Some(hwnd), TIMER_ID, 250, None);

    let mut msg = MSG::default();
    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
}

fn status_lines(status: &Status, live: Option<Live>) -> (String, Option<String>) {
    match status {
        Status::Waiting => ("Ready for iPad or iPhone".into(), None),
        Status::Streaming { client, detail } => {
            let mut second = detail.clone();
            if let Some(l) = live {
                second.push_str(&format!(" · {:.0} Mbit/s", l.mbps));
                if l.latency_ms > 0.0 {
                    second.push_str(&format!(" · {:.1} ms", l.latency_ms));
                }
            }
            (format!("Connected: {client}"), Some(second))
        }
    }
}

unsafe fn refresh(hwnd: HWND, tick: &mut u32) {
    let Some(tray) = state() else { return };
    *tick = tick.wrapping_add(1);
    let added = tray.0.inner.lock().unwrap().added;
    if !added {
        // No taskbar yet (host started before sign-in): try again every 2 s.
        if (*tick).is_multiple_of(8) && add_icon(hwnd) {
            println!("tray icon added");
        }
        return;
    }
    let (status, live, address, toast) = {
        let mut i = tray.0.inner.lock().unwrap();
        if !i.dirty {
            return;
        }
        i.dirty = false;
        (i.status.clone(), i.live, i.addresses.first().cloned().unwrap_or_else(|| "no network address".into()), i.toast.take())
    };
    let mut nid = base_nid(hwnd);
    nid.uFlags = NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    let streaming = matches!(status, Status::Streaming { .. });
    nid.hIcon = ICONS[streaming as usize];
    let tip = match &status {
        Status::Waiting => format!("Aether host · ready · {address}"),
        Status::Streaming { .. } => {
            let (a, b) = status_lines(&status, live);
            format!("Aether host · {a}\n{}", b.unwrap_or_default())
        }
    };
    nid.szTip = wide(&tip);
    if let Some((title, body)) = toast {
        nid.uFlags |= NIF_INFO;
        nid.szInfoTitle = wide(&title);
        nid.szInfo = wide(&body);
        nid.dwInfoFlags = NIIF_NONE;
    }
    if !Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool() {
        // Explorer went away without telling us: add the icon again.
        tray.0.inner.lock().unwrap().added = false;
    }
}

unsafe fn copy_to_clipboard(hwnd: HWND, text: &str) {
    let w = wstr(text);
    if OpenClipboard(Some(hwnd)).is_err() {
        return;
    }
    let _ = EmptyClipboard();
    if let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2) {
        let p = GlobalLock(mem) as *mut u16;
        if !p.is_null() {
            std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
            let _ = GlobalUnlock(mem);
            const CF_UNICODETEXT: u32 = 13;
            let _ = SetClipboardData(CF_UNICODETEXT, Some(HANDLE(mem.0)));
        }
    }
    let _ = CloseClipboard();
}

/// Keeps menu label strings alive until the menu is gone.
struct Labels(Vec<Vec<u16>>);

impl Labels {
    fn add(&mut self, s: &str) -> PCWSTR {
        self.0.push(wstr(s));
        PCWSTR(self.0.last().unwrap().as_ptr())
    }
}

fn public_label(adapters: &[String]) -> String {
    // A single & would underline the next letter.
    format!("⚠ {} set to Public: local devices may be blocked. Fix…", are(adapters)).replace('&', "&&")
}

fn are(adapters: &[String]) -> String {
    format!("{} {}", adapters.join(" and "), if adapters.len() == 1 { "is" } else { "are" })
}

fn public_help(adapters: &[String]) -> String {
    format!(
        "{} set to Public in Windows, so its firewall keeps devices on this network from reaching Aether. Tailscale still works.\n\n\
         If you trust this network (at home, not in a café or hotel), open the network's properties in Settings and choose \"Private network\". It works at once.\n\n\
         Open Settings now?",
        are(adapters)
    )
}

unsafe fn show_menu(hwnd: HWND, at: Option<POINT>) {
    let Some(tray) = state() else { return };
    let (status, live, addresses, public, update) = {
        let i = tray.0.inner.lock().unwrap();
        (i.status.clone(), i.live, i.addresses.clone(), i.public.clone(), i.update.clone())
    };
    let service_host = tray.0.service_host;
    let cfg = Config::load();
    let service_installed = crate::service::installed();
    let startup = !service_host && startup_enabled();
    let mut l = Labels(Vec::new());
    let Ok(menu) = CreatePopupMenu() else { return };
    let item = |flags: MENU_ITEM_FLAGS, id: usize, text: PCWSTR| {
        let _ = AppendMenuW(menu, flags, id, text);
    };
    let sep = || {
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
    };
    let checked = |on: bool| if on { MF_STRING | MF_CHECKED } else { MF_STRING };

    if let Some(v) = &update {
        item(MF_STRING, CMD_UPDATE, l.add(&format!("Update to Aether {v}…")));
        sep();
    }

    // Status
    let (line1, line2) = status_lines(&status, live);
    item(MF_STRING | MF_GRAYED, 0, l.add(&line1));
    if let Some(s) = line2 {
        item(MF_STRING | MF_GRAYED, 0, l.add(&format!("    {s}")));
    }
    if service_host {
        item(MF_STRING | MF_GRAYED, 0, w!("Running as a service: UAC prompts work remotely"));
    } else if !is_elevated() {
        item(MF_STRING | MF_GRAYED, 0, w!("Not running as administrator: device-sized display off"));
    }
    sep();

    // Addresses
    item(MF_STRING | MF_GRAYED, 0, w!("Addresses (click to copy)"));
    if addresses.is_empty() {
        item(MF_STRING | MF_GRAYED, 0, w!("    no network address"));
    }
    for (i, a) in addresses.iter().enumerate() {
        item(MF_STRING, CMD_ADDR + i, l.add(&format!("    {a}")));
    }
    if !public.is_empty() {
        item(MF_STRING, CMD_PUBLIC, l.add(&public_label(&public)));
    }
    sep();

    // Session and stream settings
    match &status {
        Status::Streaming { client, .. } => item(MF_STRING, CMD_DISCONNECT, l.add(&format!("Disconnect {client}"))),
        Status::Waiting => item(MF_STRING | MF_GRAYED, CMD_DISCONNECT, w!("Disconnect")),
    }
    if let Ok(sub) = CreatePopupMenu() {
        let note = match (&status, live) {
            (Status::Streaming { .. }, Some(lv)) if lv.max_mbps > 0.0 => {
                let now = format!("Streaming at {:.0} Mbit/s", lv.mbps);
                if !lv.adaptive {
                    format!("{now} · adapting is off (AETHER_ADAPTIVE=off)")
                } else if lv.target_mbps + 0.5 < lv.max_mbps {
                    format!("{now} · lowered to {:.0} of {:.0} for the connection", lv.target_mbps, lv.max_mbps)
                } else {
                    format!("{now} · full rate ({:.0})", lv.max_mbps)
                }
            }
            _ => "Lowered automatically when the connection struggles".to_string(),
        };
        let _ = AppendMenuW(sub, MF_STRING | MF_GRAYED, 0, l.add(&note));
        let _ = AppendMenuW(sub, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(sub, checked(cfg.bitrate_mbps.is_none()), CMD_BITRATE, w!("Automatic (set at connect from resolution, refresh rate and network)"));
        for (i, b) in BITRATES.iter().enumerate() {
            let _ = AppendMenuW(sub, checked(cfg.bitrate_mbps == Some(*b)), CMD_BITRATE + 1 + i, l.add(&format!("{b} Mbit/s")));
        }
        let label = match cfg.bitrate_mbps {
            None => "Maximum bitrate: Automatic".to_string(),
            Some(b) => format!("Maximum bitrate: {b} Mbit/s"),
        };
        item(MF_STRING | MF_POPUP, sub.0 as usize, l.add(&label));
    }
    item(checked(cfg.virtual_display), CMD_VIRTUAL_DISPLAY, w!("Virtual display at the device's resolution"));
    item(checked(cfg.mute_speakers), CMD_MUTE, w!("Silence this PC's speakers while a device is connected"));
    item(checked(cfg.file_transfer), CMD_FILES, w!("File transfer with paired devices"));
    if service_host {
        item(checked(cfg.lock_on_disconnect), CMD_LOCK, w!("Lock this PC when a device disconnects"));
    } else {
        item(MF_STRING | MF_GRAYED, CMD_LOCK, w!("Lock this PC when a device disconnects (needs the service)"));
    }
    let devices = crate::pairing::Allowlist::host().list();
    if let Ok(sub) = CreatePopupMenu() {
        if devices.is_empty() {
            let _ = AppendMenuW(sub, MF_STRING | MF_GRAYED, 0, w!("No paired devices yet: a new device asks for approval here"));
        } else {
            let _ = AppendMenuW(sub, MF_STRING | MF_GRAYED, 0, w!("Click a device to remove it"));
        }
        for (i, d) in devices.iter().enumerate() {
            let seen = if d.last_seen > 0 { format!(", last used {}", crate::pairing::date(d.last_seen)) } else { String::new() };
            let label = format!("{}    (paired {}{seen})", d.name, crate::pairing::date(d.paired_at));
            let _ = AppendMenuW(sub, MF_STRING, CMD_DEVICE + i, l.add(&label));
        }
        item(MF_STRING | MF_POPUP, sub.0 as usize, l.add(&format!("Paired devices ({})", devices.len())));
    }
    sep();

    // Logs
    item(MF_STRING, CMD_SESSION_LOGS, w!("Open session logs"));
    item(MF_STRING, CMD_HOST_LOG, w!("Open host log"));
    sep();

    // How the host runs
    item(checked(service_installed), CMD_SERVICE, w!("Run as service (UAC prompts work remotely)"));
    if service_installed {
        item(MF_STRING | MF_GRAYED | MF_CHECKED, CMD_STARTUP, w!("Starts with Windows (the service does, before sign-in)"));
    } else {
        item(checked(startup), CMD_STARTUP, w!("Start with Windows (at sign-in)"));
    }
    item(MF_STRING, CMD_RESTART, w!("Restart host"));
    sep();
    item(checked(cfg.check_updates), CMD_CHECK_DAILY, w!("Check for updates every day"));
    item(MF_STRING, CMD_CHECK_NOW, w!("Check for updates now"));
    item(MF_STRING, CMD_ABOUT, l.add(&format!("About Aether host {VERSION}")));
    item(MF_STRING, CMD_QUIT, w!("Quit Aether host"));

    let pt = at.unwrap_or_else(|| {
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        p
    });
    let _ = SetForegroundWindow(hwnd); // required so the menu closes when clicking elsewhere
    let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, pt.x, pt.y, None, hwnd, None);
    let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
    let _ = DestroyMenu(menu); // also destroys the submenu
    drop(l);
    let act = |a: Action| (tray.0.on_action)(a);
    match cmd.0 as usize {
        0 => {}
        c if (CMD_ADDR..CMD_ADDR + addresses.len()).contains(&c) => copy_to_clipboard(hwnd, &addresses[c - CMD_ADDR]),
        CMD_DISCONNECT => act(Action::Disconnect),
        c if (CMD_DEVICE..CMD_DEVICE + devices.len()).contains(&c) => {
            let d = &devices[c - CMD_DEVICE];
            if confirm(&format!("Remove {}?\n\nIt will have to be approved at this PC again before it can connect. If it is connected now, its session ends.", d.name)) {
                match crate::pairing::Allowlist::host().remove(&d.fingerprint) {
                    Ok(_) => {
                        println!("unpaired {} ({})", d.name, &d.fingerprint[..16]);
                        act(Action::Unpaired(d.fingerprint.clone()));
                    }
                    Err(e) => error_box(&format!("Could not remove {}:\n\n{e}", d.name)),
                }
            }
        }
        c if (CMD_BITRATE..=CMD_BITRATE + BITRATES.len()).contains(&c) => {
            let b = if c == CMD_BITRATE { None } else { Some(BITRATES[c - CMD_BITRATE - 1]) };
            save(|cfg| cfg.bitrate_mbps = b);
        }
        CMD_VIRTUAL_DISPLAY => save(|cfg| cfg.virtual_display = !cfg.virtual_display),
        CMD_MUTE => save(|cfg| cfg.mute_speakers = !cfg.mute_speakers),
        CMD_FILES => save(|cfg| cfg.file_transfer = !cfg.file_transfer),
        CMD_LOCK => save(|cfg| cfg.lock_on_disconnect = !cfg.lock_on_disconnect),
        CMD_UPDATE => act(Action::Update),
        CMD_CHECK_NOW => act(Action::CheckUpdates),
        CMD_CHECK_DAILY => save(|cfg| cfg.check_updates = !cfg.check_updates),
        CMD_PUBLIC => {
            if confirm(&public_help(&public)) {
                if let Err(e) = crate::sys::run_for_user("explorer.exe", "ms-settings:network-status") {
                    error_box(&format!("Could not open Settings:\n\n{e}"));
                }
            }
        }
        CMD_SESSION_LOGS => {
            if let Err(e) = crate::sys::open_folder(&crate::paths::sessions_dir()) {
                error_box(&format!("Could not open the session logs:\n\n{e}"));
            }
        }
        CMD_HOST_LOG => {
            if let Err(e) = crate::sys::open_text(&crate::paths::log_file()) {
                error_box(&format!("Could not open the host log:\n\n{e}"));
            }
        }
        CMD_SERVICE => act(Action::Service(!service_installed)),
        CMD_STARTUP => {
            if let Err(e) = set_startup(!startup) {
                error_box(&format!("Could not change Start with Windows:\n\n{e}"));
            }
        }
        CMD_RESTART => act(Action::Restart),
        CMD_ABOUT => about(service_host, service_installed, &addresses),
        CMD_QUIT => act(Action::Quit),
        _ => {}
    }
}

fn save(f: impl FnOnce(&mut Config)) {
    if let Err(e) = Config::update(f) {
        error_box(&format!("Could not save the setting to {}:\n\n{e}", crate::paths::config_file().display()));
    }
}

/// Also ether-host about (hidden), to preview the window.
pub fn about(service_host: bool, service_installed: bool, addresses: &[String]) {
    use windows::Win32::UI::Controls::*;
    let mode = if service_host {
        "Windows service (SYSTEM): UAC prompts and the lock screen work remotely"
    } else if is_elevated() {
        "Administrator"
    } else {
        "Standard user (no device-sized display)"
    };
    let cfg = Config::load();
    let service = if service_installed { crate::service::status_text() } else { "not installed".into() };
    let service = { let mut c = service.chars(); c.next().map(|f| f.to_uppercase().chain(c).collect::<String>()).unwrap_or_default() };
    let bitrate = cfg.bitrate_mbps.map(|b| format!("{b} Mbit/s")).unwrap_or_else(|| "Automatic, set at connect (doubles on your local network); lowered when the connection struggles".into());

    let title = wstr("About Aether");
    let heading = wstr(&format!("Aether Host {VERSION}"));
    let content = wstr(&format!(
        "Streams this PC to Zephyr on iPad and iPhone, with the lowest latency your network allows.\n\n\
         Running as:  {mode}\n\
         Service:  {service}\n\
         Maximum bitrate:  {bitrate}\n\
         Reachable at:  {}",
        {
            // IPv4 only (the IPv6 ones are long and the iPad learns them anyway).
            let v4: Vec<String> = addresses
                .iter()
                .filter(|a| !a.contains(':'))
                .map(|a| format!("{a} ({})", if a.starts_with("100.") { "Tailscale" } else { "local network" }))
                .collect();
            if v4.is_empty() { "no network".to_string() } else { v4.join(",  ") }
        }
    ));
    let data = crate::paths::data_dir();
    let details = wstr(&format!(
        "Settings and logs: {}\nSession history: {}\nHost log: {}\nPort: UDP 9777 (QUIC)",
        data.display(),
        crate::paths::sessions_dir().display(),
        crate::paths::log_file().display()
    ));
    let footer = wstr("HEVC over QUIC · host-drawn cursor · Wake-on-LAN ready");
    let open_sessions = wstr("Session history\nPerformance of every connection, one file each");
    let open_log = wstr("Host log\nWhat the host has been doing");
    let buttons = [
        TASKDIALOG_BUTTON { nButtonID: 101, pszButtonText: PCWSTR(open_sessions.as_ptr()) },
        TASKDIALOG_BUTTON { nButtonID: 102, pszButtonText: PCWSTR(open_log.as_ptr()) },
    ];
    let show = wstr("Show file locations");
    let hide = wstr("Hide file locations");
    unsafe {
        // The dialog draws its icon at its standard size (32 px at 100%): loading it at twice that
        // gives it the 64 px art (scaled down) rather than the 16 px one LoadIconW picked.
        let size = (64 * windows::Win32::UI::HiDpi::GetDpiForSystem() / 96) as i32;
        let icon = GetModuleHandleW(None)
            .ok()
            .and_then(|m| LoadImageW(Some(m.into()), PCWSTR(1 as _), IMAGE_ICON, size, size, LR_DEFAULTCOLOR).ok())
            .map(|h| HICON(h.0))
            .unwrap_or_default();
        let mut cfg = TASKDIALOGCONFIG {
            cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
            dwFlags: TDF_USE_HICON_MAIN | TDF_USE_COMMAND_LINKS | TDF_ALLOW_DIALOG_CANCELLATION | TDF_POSITION_RELATIVE_TO_WINDOW,
            dwCommonButtons: TDCBF_CLOSE_BUTTON,
            pszWindowTitle: PCWSTR(title.as_ptr()),
            pszMainInstruction: PCWSTR(heading.as_ptr()),
            pszContent: PCWSTR(content.as_ptr()),
            cButtons: buttons.len() as u32,
            pButtons: buttons.as_ptr(),
            pszExpandedInformation: PCWSTR(details.as_ptr()),
            pszExpandedControlText: PCWSTR(hide.as_ptr()),
            pszCollapsedControlText: PCWSTR(show.as_ptr()),
            pszFooter: PCWSTR(footer.as_ptr()),
            ..Default::default()
        };
        cfg.Anonymous1.hMainIcon = icon;
        cfg.Anonymous2.pszFooterIcon = TD_INFORMATION_ICON;
        let mut pressed = 0i32;
        if TaskDialogIndirect(&cfg, Some(&mut pressed), None, None).is_err() {
            // No common controls v6 (shouldn't happen with the manifest): the plain box.
            info_box(&format!("Aether Host {VERSION}\n\nRunning as: {mode}\nService: {service}\nMaximum bitrate: {bitrate}\nSettings and logs: {}", data.display()));
            return;
        }
        match pressed {
            101 => { if let Err(e) = crate::sys::open_folder(&crate::paths::sessions_dir()) { error_box(&format!("Could not open the session logs:\n\n{e}")); } }
            102 => { if let Err(e) = crate::sys::open_text(&crate::paths::log_file()) { error_box(&format!("Could not open the host log:\n\n{e}")); } }
            _ => {}
        }
    }
}
unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    static mut TICK: u32 = 0;
    match msg {
        WM_TIMER => {
            #[allow(static_mut_refs)]
            refresh(hwnd, &mut TICK);
            LRESULT(0)
        }
        WM_TRAY => {
            // NOTIFYICON_VERSION_4: the event is in LOWORD(lParam), the anchor point (screen
            // coordinates) in wParam. Right click → WM_CONTEXTMENU, left click → NIN_SELECT,
            // keyboard → NIN_KEYSELECT; each arrives once, also from the overflow flyout.
            let event = (lparam.0 as u32) & 0xFFFF;
            if event == WM_CONTEXTMENU || event == NIN_SELECT || event == NIN_KEYSELECT {
                let at = POINT { x: (wparam.0 & 0xFFFF) as i16 as i32, y: ((wparam.0 >> 16) & 0xFFFF) as i16 as i32 };
                show_menu(hwnd, Some(at));
            } else if event == NIN_BALLOONUSERCLICK {
                if let Some(tray) = state() {
                    let click = tray.0.inner.lock().unwrap().on_click.take();
                    if let Some(a) = click {
                        (tray.0.on_action)(a);
                    }
                }
            }
            LRESULT(0)
        }
        m if m != 0 && m == TASKBAR_CREATED => {
            add_icon(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// `NIN_SELECT` (WM_USER + 0) and `NIN_KEYSELECT` (WM_USER + 1).
const NIN_SELECT: u32 = WM_USER;
const NIN_KEYSELECT: u32 = WM_USER + 1;
/// The notification itself was clicked.
const NIN_BALLOONUSERCLICK: u32 = WM_USER + 5;

/// Remove the icon on normal process exit paths (best effort).
pub fn remove() {
    unsafe {
        if let Ok(hwnd) = FindWindowW(w!("AetherTrayWindow"), None) {
            let _ = Shell_NotifyIconW(NIM_DELETE, &base_nid(hwnd));
        }
    }
}

/// Send stdout/stderr to `path` (the previous log is kept as `host.prev.log`). Used when there
/// is no console: started by double-click (the console window is closed) or by the service.
pub fn log_to_file(path: &std::path::Path) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::System::Console::{FreeConsole, SetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::rename(path, path.with_extension("prev.log"));
    let Ok(file) = std::fs::File::create(path) else { return false };
    // Through a pipe: `println!` ends the whole host when it can't write, so a full disk must
    // only cost log lines. It also keeps the log from growing without end.
    let Ok((reader, writer)) = std::io::pipe() else { return false };
    let own = path.to_path_buf();
    let spawned = std::thread::Builder::new().name("aether-log".into()).spawn(move || keep_log(reader, file, &own, LOG_LIMIT));
    if spawned.is_err() {
        return false;
    }
    unsafe {
        let _ = FreeConsole();
        let h = HANDLE(writer.as_raw_handle());
        let _ = SetStdHandle(STD_OUTPUT_HANDLE, h);
        let _ = SetStdHandle(STD_ERROR_HANDLE, h);
    }
    std::mem::forget(writer); // the std handles now own it for the life of the process
    // A crash ends the process before the pipe is read: write that one straight to the file.
    let crash = path.to_path_buf();
    std::panic::set_hook(Box::new(move |info| {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(&crash) {
            let _ = writeln!(f, "{info}\n{}", std::backtrace::Backtrace::force_capture());
        }
    }));
    true
}

const LOG_LIMIT: u64 = 16 << 20;

/// Copy what the host prints into its log, starting a new one at `limit` (the full one is kept as
/// `.prev.log`). Never stops reading: a pipe nobody empties would block whoever prints.
fn keep_log(mut from: impl std::io::Read, mut file: std::fs::File, path: &std::path::Path, limit: u64) {
    use std::io::Write;
    let mut buf = [0u8; 8192];
    let mut size = 0u64;
    loop {
        let n = match from.read(&mut buf) {
            Ok(0) => return,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return,
        };
        if size + n as u64 > limit {
            let _ = file.flush();
            // Windows renames an open file that was opened with sharing, as std does.
            let _ = std::fs::rename(path, path.with_extension("prev.log"));
            if let Ok(f) = std::fs::File::create(path) {
                file = f;
            }
            size = 0;
        }
        if file.write_all(&buf[..n]).is_ok() {
            size += n as u64;
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_log_starts_again_when_full() {
        let dir = std::env::temp_dir().join(format!("aether-log-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("host.log");
        let file = std::fs::File::create(&path).unwrap();
        let text: Vec<u8> = (0..5000).flat_map(|i| format!("line {i:05}\n").into_bytes()).collect();
        super::keep_log(&text[..], file, &path, 20_000);
        let now = std::fs::read(&path).unwrap();
        let prev = std::fs::read(path.with_extension("prev.log")).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(now.len() <= 20_000 && prev.len() <= 20_000 && !now.is_empty(), "{} and {}", now.len(), prev.len());
        assert!(text.ends_with(&[prev, now].concat()), "lines were lost or mixed up at the change");
    }
}

/// Error dialog for tray mode, where there is no console to print to.
pub fn error_box(message: &str) {
    let text = wstr(message);
    unsafe {
        MessageBoxW(None, PCWSTR(text.as_ptr()), w!("Aether host"), MB_OK | MB_ICONERROR | MB_SETFOREGROUND);
    }
}

/// Yes / No question; true for Yes.
pub fn confirm(message: &str) -> bool {
    let text = wstr(message);
    unsafe { MessageBoxW(None, PCWSTR(text.as_ptr()), w!("Aether host"), MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_SETFOREGROUND) == IDYES }
}

pub fn info_box(message: &str) {
    let text = wstr(message);
    unsafe {
        MessageBoxW(None, PCWSTR(text.as_ptr()), w!("Aether host"), MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND);
    }
}

/// Start this program again as administrator (UAC prompt). True if the elevated copy started.
pub fn relaunch_elevated() -> bool {
    use windows::Win32::UI::Shell::ShellExecuteW;
    let Ok(exe) = std::env::current_exe() else { return false };
    let exe = wstr(&exe.to_string_lossy());
    let r = unsafe { ShellExecuteW(None, w!("runas"), PCWSTR(exe.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    r.0 as isize > 32
}

fn hidden(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut c = std::process::Command::new(program);
    c.creation_flags(CREATE_NO_WINDOW);
    c
}

/// Is the "start at sign-in, as administrator" task registered?
pub fn startup_enabled() -> bool {
    // Full System32 paths: this host may run elevated (see sys::system32_exe).
    hidden(crate::sys::system32_exe("schtasks.exe")).args(["/Query", "/TN", TASK_NAME]).output().map(|o| o.status.success()).unwrap_or(false)
}

/// Register (or remove) a scheduled task that starts the host at sign-in with highest
/// privileges, so it never needs a UAC prompt again. Registering needs an elevated host.
///
/// The account is given as DOMAIN\user: a bare user name is ambiguous where the computer has
/// the same name as the account (Register-ScheduledTask: "The parameter is incorrect …
/// UserId", HRESULT 0x80070057).
pub fn set_startup(on: bool) -> Result<(), String> {
    if !on && !startup_enabled() {
        return Ok(());
    }
    let script = if on {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?.to_string_lossy().replace('\'', "''");
        format!(
            "$ErrorActionPreference = 'Stop'; \
             $u = [Security.Principal.WindowsIdentity]::GetCurrent().Name; \
             $a = New-ScheduledTaskAction -Execute '{exe}'; \
             $t = New-ScheduledTaskTrigger -AtLogOn -User $u; \
             $p = New-ScheduledTaskPrincipal -UserId $u -LogonType Interactive -RunLevel Highest; \
             $s = New-ScheduledTaskSettingsSet -ExecutionTimeLimit 0 -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -MultipleInstances IgnoreNew; \
             Register-ScheduledTask -TaskName '{TASK_NAME}' -Action $a -Trigger $t -Principal $p -Settings $s -Force | Out-Null"
        )
    } else {
        format!("$ErrorActionPreference = 'Stop'; Unregister-ScheduledTask -TaskName '{TASK_NAME}' -Confirm:$false")
    };
    let o = hidden(crate::sys::system32_exe("WindowsPowerShell\\v1.0\\powershell.exe")).args(["-NoProfile", "-NonInteractive", "-Command", &script]).output().map_err(|e| e.to_string())?;
    if o.status.success() {
        Ok(())
    } else if !is_elevated() {
        Err("Run the Aether host as administrator first.".into())
    } else {
        Err(String::from_utf8_lossy(&o.stderr).trim().to_string())
    }
}
