//! Notification-area (system tray) icon: shows whether the host is idle or streaming (with live
//! figures from the client's stats), announces connections with a toast, and has the host's
//! menu: addresses, disconnect, bitrate, virtual display, logs, service / start-up mode, restart,
//! about, quit. Left click and right click (also from the "show hidden icons" flyout) open it.
//!
//! Runs its own thread with a hidden window and message loop. Other threads only touch the
//! shared [`Tray`] state; a 250 ms timer applies changes to the icon. Menu commands that concern
//! the host as a whole are handed to the `on_action` callback.

use crate::config::{Config, BITRATES};
use crate::menu::{icon, Menu};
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

/// Everything the menu shows.
struct Shown {
    status: Status,
    live: Option<Live>,
    addresses: Vec<String>,
    public: Vec<String>,
    update: Option<String>,
    service_host: bool,
    service_installed: bool,
    elevated: bool,
    startup: bool,
    cfg: Config,
    /// Name and when it was last used.
    devices: Vec<(String, String)>,
}

fn bitrate_menu(s: &Shown) -> Menu {
    let mut m = Menu::default();
    m.note(&match (&s.status, s.live) {
        (Status::Streaming { .. }, Some(lv)) if lv.max_mbps > 0.0 => {
            let now = format!("Now {:.0} Mbit/s", lv.mbps);
            if !lv.adaptive {
                format!("{now} · adapting is off (AETHER_ADAPTIVE=off)")
            } else if lv.target_mbps + 0.5 < lv.max_mbps {
                format!("{now} · lowered to {:.0} of {:.0} for the connection", lv.target_mbps, lv.max_mbps)
            } else {
                format!("{now} · full rate ({:.0})", lv.max_mbps)
            }
        }
        _ => "Lowered by itself when the connection struggles".to_string(),
    });
    m.choice("Automatic", "Fits the screen and network", s.cfg.bitrate_mbps.is_none(), CMD_BITRATE);
    for (i, b) in BITRATES.iter().enumerate() {
        m.choice(&format!("{b} Mbit/s"), "", s.cfg.bitrate_mbps == Some(*b), CMD_BITRATE + 1 + i);
    }
    m
}

fn devices_menu(s: &Shown) -> Menu {
    let mut m = Menu::default();
    m.note(if s.devices.is_empty() { "None yet: a new device asks for approval here" } else { "Click a device to remove it" });
    for (i, (name, used)) in s.devices.iter().enumerate() {
        m.item(icon::REMOVE, name, used, CMD_DEVICE + i);
    }
    m
}

fn more_menu(s: &Shown) -> Menu {
    let mut m = Menu::default();
    m.choice("Run as a service", "UAC prompts work remotely", s.service_installed, CMD_SERVICE);
    if s.service_installed {
        m.fixed(icon::START, "Start with Windows", "The service does", true);
    } else {
        m.choice("Start with Windows", "At sign-in", s.startup, CMD_STARTUP);
    }
    m.line();
    m.switch(icon::CALENDAR, "Check for updates every day", s.cfg.check_updates, CMD_CHECK_DAILY);
    m.item(icon::SEARCH, "Check for updates now", "", CMD_CHECK_NOW);
    m.line();
    m.item(icon::HISTORY, "Session logs", "", CMD_SESSION_LOGS);
    m.item(icon::PAGE, "Host log", "", CMD_HOST_LOG);
    m.line();
    m.item(icon::RESTART, "Restart host", "", CMD_RESTART);
    m.item(icon::INFO, "About Aether", VERSION, CMD_ABOUT);
    m
}

fn main_menu(s: &Shown) -> Menu {
    let mut m = Menu::default();
    let (mut title, detail) = status_lines(&s.status, s.live);
    if let Status::Streaming { client, .. } = &s.status {
        title = client.clone(); // the green dot says that it is connected
    }
    let how = if s.service_host { "Runs as a service, so UAC prompts work too" } else if s.elevated { "Runs as administrator" } else { "Not administrator: device-sized display off" };
    m.header(detail.is_some(), &title, detail.as_deref().unwrap_or(how));
    if detail.is_some() && !s.service_host && !s.elevated {
        m.note(how);
    }
    if let Some(v) = &s.update {
        m.item(icon::UPDATE, &format!("Update to {v}…"), "", CMD_UPDATE);
    }
    m.line();

    m.note(if s.addresses.is_empty() { "No network address" } else { "Addresses, click to copy" });
    let mut long = Menu::default();
    for (i, a) in s.addresses.iter().enumerate() {
        let tailscale = a.starts_with("100.") || a.starts_with("fd7a:115c:a1e0:");
        let (icon, net) = if tailscale { (icon::GLOBE, "Tailscale") } else { (icon::HOME, "Local network") };
        if a.contains(':') { &mut long } else { &mut m }.item(icon, a, net, CMD_ADDR + i);
    }
    if s.addresses.iter().any(|a| a.contains(':')) {
        m.sub(icon::COPY, "IPv6 addresses", "", long);
    }
    if !s.public.is_empty() {
        m.item(icon::WARNING, "Local devices may be blocked", "Fix…", CMD_PUBLIC);
    }
    m.line();

    if let Status::Streaming { client, .. } = &s.status {
        m.item(icon::STOP, &format!("Disconnect {client}"), "", CMD_DISCONNECT);
    }
    m.sub(icon::SPEED, "Maximum bitrate", &s.cfg.bitrate_mbps.map_or("Automatic".into(), |b| format!("{b} Mbit/s")), bitrate_menu(s));
    m.sub(icon::DEVICES, "Paired devices", &s.devices.len().to_string(), devices_menu(s));
    m.line();

    m.switch(icon::DISPLAY, "Display in the device's own size", s.cfg.virtual_display, CMD_VIRTUAL_DISPLAY);
    m.switch(icon::MUTE, "Silence this PC while connected", s.cfg.mute_speakers, CMD_MUTE);
    m.switch(icon::FILES, "File transfer", s.cfg.file_transfer, CMD_FILES);
    if s.service_host {
        m.switch(icon::LOCK, "Lock when a device disconnects", s.cfg.lock_on_disconnect, CMD_LOCK);
    } else {
        m.fixed(icon::LOCK, "Lock on disconnect", "Needs the service", false);
    }
    m.line();

    m.sub(icon::SETTINGS, "More", "", more_menu(s));
    m.item(icon::POWER, "Quit Aether", "", CMD_QUIT);
    m
}

/// The settings that are a switch in the menu.
fn flip(id: usize) {
    save(|cfg| match id {
        CMD_VIRTUAL_DISPLAY => cfg.virtual_display = !cfg.virtual_display,
        CMD_MUTE => cfg.mute_speakers = !cfg.mute_speakers,
        CMD_FILES => cfg.file_transfer = !cfg.file_transfer,
        CMD_LOCK => cfg.lock_on_disconnect = !cfg.lock_on_disconnect,
        CMD_CHECK_DAILY => cfg.check_updates = !cfg.check_updates,
        _ => {}
    });
}

unsafe fn show_menu(hwnd: HWND, at: Option<POINT>) {
    let Some(tray) = state() else { return };
    let service_host = tray.0.service_host;
    let service_installed = crate::service::installed();
    let startup = !service_host && startup_enabled();
    let devices = crate::pairing::Allowlist::host().list();
    let shown = {
        let i = tray.0.inner.lock().unwrap();
        Shown {
            status: i.status.clone(),
            live: i.live,
            addresses: i.addresses.clone(),
            public: i.public.clone(),
            update: i.update.clone(),
            service_host,
            service_installed,
            elevated: is_elevated(),
            startup,
            cfg: Config::load(),
            devices: devices
                .iter()
                .map(|d| (d.name.clone(), if d.last_seen > 0 { format!("Last used {}", crate::pairing::date(d.last_seen)) } else { format!("Paired {}", crate::pairing::date(d.paired_at)) }))
                .collect(),
        }
    };
    let (addresses, public) = (&shown.addresses, &shown.public);
    let pt = at.unwrap_or_else(|| {
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        p
    });
    let cmd = main_menu(&shown).show(hwnd, pt, &flip);
    let act = |a: Action| (tray.0.on_action)(a);
    match cmd {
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
        CMD_UPDATE => act(Action::Update),
        CMD_CHECK_NOW => act(Action::CheckUpdates),
        CMD_PUBLIC => {
            if confirm(&public_help(public)) {
                if let Err(e) = crate::sys::run_for_user("explorer.exe", "ms-settings:network-status") {
                    error_box(&format!("Could not open Settings:\n\n{e}"));
                }
            }
        }
        CMD_SESSION_LOGS | CMD_HOST_LOG => open_logs(cmd),
        CMD_SERVICE => act(Action::Service(!service_installed)),
        CMD_STARTUP => {
            if let Err(e) = set_startup(!startup) {
                error_box(&format!("Could not change Start with Windows:\n\n{e}"));
            }
        }
        CMD_RESTART => act(Action::Restart),
        CMD_ABOUT => about(service_host, service_installed, addresses),
        CMD_QUIT => act(Action::Quit),
        _ => {}
    }
}

fn save(f: impl FnOnce(&mut Config)) {
    if let Err(e) = Config::update(f) {
        error_box(&format!("Could not save the setting to {}:\n\n{e}", crate::paths::config_file().display()));
    }
}

/// The Aether icon at `size`, for the caller to destroy.
fn app_icon(size: i32) -> HICON {
    unsafe {
        GetModuleHandleW(None)
            .ok()
            .and_then(|m| LoadImageW(Some(m.into()), PCWSTR(1 as _), IMAGE_ICON, size, size, LR_DEFAULTCOLOR).ok())
            .map_or_else(|| make_icon(size, false), |h| HICON(h.0))
    }
}

/// "About Aether", as rows of the menu.
fn about_menu(icon: fn(i32) -> HICON, runs_as: &str, service: &str, bitrate: &str, addresses: &[String]) -> Menu {
    let mut m = Menu::default();
    m.title(icon, "Aether", &format!("Version {VERSION} for Windows"));
    m.note("Streams this PC to Zephyr on your iPad and iPhone.");
    m.line();
    m.fact(icon::SHIELD, "Runs as", runs_as);
    m.fact(icon::SETTINGS, "Service", service);
    m.fact(icon::SPEED, "Maximum bitrate", bitrate);
    // IPv4 only: the others are long, and devices learn them anyway.
    for a in addresses.iter().filter(|a| !a.contains(':')) {
        if a.starts_with("100.") { m.fact(icon::GLOBE, "Tailscale", a) } else { m.fact(icon::HOME, "Local network", a) }
    }
    m.fact(icon::PORT, "Port", "UDP 9777");
    m.line();
    m.item(icon::HISTORY, "Session logs", "Each connection", CMD_SESSION_LOGS);
    m.item(icon::PAGE, "Host log", "What the host did", CMD_HOST_LOG);
    m
}

fn open_logs(cmd: usize) {
    if cmd == CMD_SESSION_LOGS {
        if let Err(e) = crate::sys::open_folder(&crate::paths::sessions_dir()) {
            error_box(&format!("Could not open the session logs:\n\n{e}"));
        }
    } else if cmd == CMD_HOST_LOG {
        if let Err(e) = crate::sys::open_text(&crate::paths::log_file()) {
            error_box(&format!("Could not open the host log:\n\n{e}"));
        }
    }
}

/// Also `aether-host about` (hidden), to preview the window.
pub fn about(service_host: bool, service_installed: bool, addresses: &[String]) {
    let runs_as = if service_host { "Windows service" } else if is_elevated() { "Administrator" } else { "Standard user" };
    let service = if service_installed { crate::service::status_text() } else { "not installed".into() };
    let service = { let mut c = service.chars(); c.next().map(|f| f.to_uppercase().chain(c).collect::<String>()).unwrap_or_default() };
    let bitrate = Config::load().bitrate_mbps.map_or("Automatic".into(), |b| format!("{b} Mbit/s"));
    unsafe {
        let small = app_icon(GetSystemMetrics(SM_CXSMICON).max(16));
        if !crate::menu::window(about_menu(app_icon, runs_as, &service, &bitrate, addresses), "About Aether", small, &open_logs) {
            // A high-contrast theme: Windows draws it.
            let v4: Vec<&str> = addresses.iter().filter(|a| !a.contains(':')).map(|a| a.as_str()).collect();
            info_box(&format!("Aether {VERSION} for Windows\n\nStreams this PC to Zephyr on your iPad and iPhone.\n\nRuns as: {runs_as}\nService: {service}\nMaximum bitrate: {bitrate}\nAddresses: {}\nPort: UDP 9777\nLogs: {}", v4.join(", "), crate::paths::data_dir().display()));
        }
        let _ = DestroyIcon(small);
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
        WM_MEASUREITEM | WM_DRAWITEM | WM_MENUCHAR | WM_ENTERIDLE => crate::menu::message(msg, wparam, lparam).unwrap_or_else(|| DefWindowProcW(hwnd, msg, wparam, lparam)),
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

#[cfg(test)]
mod menu_tests {
    use super::*;

    fn shown(streaming: bool) -> Shown {
        Shown {
            status: if streaming { Status::Streaming { client: "iPad Pro M4".into(), detail: "2752×2064 @ 120 Hz · HEVC".into() } } else { Status::Waiting },
            live: streaming.then_some(Live { mbps: 34.0, fps: 120.0, latency_ms: 12.3, target_mbps: 60.0, max_mbps: 100.0, adaptive: true }),
            addresses: vec!["100.64.0.1".into(), "192.168.1.20".into(), "fd7a:115c:a1e0::1234:5678".into()],
            public: if streaming { vec![] } else { vec!["Wi-Fi".into()] },
            update: (!streaming).then(|| "1.0.17".into()),
            service_host: streaming,
            service_installed: streaming,
            elevated: true,
            startup: false,
            cfg: Config::default(),
            devices: vec![("iPad Pro M4".into(), "Last used 2026-12-27".into()), ("iPhone 17 Pro Max".into(), "Last used 2026-12-26".into())],
        }
    }

    fn save(name: &str, (w, h, px): (i32, i32, Vec<u32>)) {
        let dir = std::env::var("AETHER_MENU_PICTURES").unwrap_or_else(|_| std::env::temp_dir().display().to_string());
        let mut e = png::Encoder::new(std::fs::File::create(format!("{dir}/{name}.png")).unwrap(), w as u32, h as u32);
        e.set_color(png::ColorType::Rgb);
        let rgb: Vec<u8> = px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect();
        e.write_header().unwrap().write_image_data(&rgb).unwrap();
    }

    unsafe extern "system" fn owner(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        use windows::Win32::Graphics::Gdi::*;
        static mut STEP: u32 = 0;
        if msg != WM_TIMER {
            return crate::menu::message(msg, wparam, lparam).unwrap_or_else(|| DefWindowProcW(hwnd, msg, wparam, lparam));
        }
        STEP += 1;
        let Ok(own) = FindWindowW(w!("#32768"), None) else { return LRESULT(0) };
        match STEP {
            1 => {
                // As the menu's loop sees a click on the first switch.
                let menu = HMENU(SendMessageW(own, 0x01E1, None, None).0 as *mut _);
                let i = (0..GetMenuItemCount(Some(menu)) as u32).find(|i| GetMenuItemID(menu, *i as i32) == CMD_VIRTUAL_DISPLAY as u32).unwrap();
                let mut r = windows::Win32::Foundation::RECT::default();
                GetMenuItemRect(None, menu, i, &mut r).unwrap();
                let click = MSG { hwnd: own, message: WM_LBUTTONUP, pt: POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 }, ..Default::default() };
                assert_eq!(crate::menu::clicked(MSGF_MENU as i32, WPARAM(0), LPARAM(&click as *const _ as isize)).0, 1, "the switch keeps the click");
            }
            2 => {
                let mut r = windows::Win32::Foundation::RECT::default();
                let _ = GetWindowRect(own, &mut r);
                let (w, h) = (r.right - r.left + 24, r.bottom - r.top + 24);
                let mut info = BITMAPINFO::default();
                info.bmiHeader = BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() };
                let mut bits = std::ptr::null_mut();
                let (screen, dc) = (GetDC(None), CreateCompatibleDC(None));
                let map = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
                SelectObject(dc, map.into());
                let _ = BitBlt(dc, 0, 0, w, h, Some(screen), r.left - 12, r.top - 12, SRCCOPY);
                let _ = GdiFlush();
                save("on-screen", (w, h, std::slice::from_raw_parts(bits as *const u32, (w * h) as usize).to_vec()));
                ReleaseDC(None, screen);
            }
            3 => {
                let _ = EndMenu();
            }
            _ => {}
        }
        LRESULT(0)
    }

    /// The real menu, for a second: a switch flips, the menu stays, and a picture of it is taken.
    #[test]
    #[ignore]
    fn menu_on_screen() {
        static FLIPPED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        unsafe {
            let _ = windows::Win32::UI::HiDpi::SetThreadDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let inst = GetModuleHandleW(None).unwrap();
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(owner), hInstance: inst.into(), lpszClassName: w!("AetherMenuTest"), ..Default::default() });
            let h = CreateWindowExW(Default::default(), w!("AetherMenuTest"), w!(""), WINDOW_STYLE::default(), 0, 0, 0, 0, None, None, Some(inst.into()), None).unwrap();
            SetTimer(Some(h), 1, 350, None);
            let at = POINT { x: GetSystemMetrics(SM_CXSCREEN) - 40, y: GetSystemMetrics(SM_CYSCREEN) - 60 };
            let picked = main_menu(&shown(true)).show(h, at, &|id| FLIPPED.store(id, std::sync::atomic::Ordering::Relaxed));
            assert_eq!((picked, FLIPPED.load(std::sync::atomic::Ordering::Relaxed)), (0, CMD_VIRTUAL_DISPLAY));
        }
    }

    /// The real icon: a test program has none of its own.
    fn test_icon(size: i32) -> HICON {
        let file = wstr(concat!(env!("CARGO_MANIFEST_DIR"), "/../cli/assets/aether.ico"));
        unsafe { LoadImageW(None, PCWSTR(file.as_ptr()), IMAGE_ICON, size, size, LR_LOADFROMFILE).map(|h| HICON(h.0)).unwrap() }
    }

    /// The About window, shown beside the screen so nobody is disturbed: its buttons, its keys, a picture.
    #[test]
    #[ignore]
    fn about_window() {
        use crate::menu::{chosen, hidden_window};
        use windows::Win32::Graphics::Gdi::*;
        use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
        unsafe fn pump(ms: u64) {
            let until = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            let mut m = MSG::default();
            while std::time::Instant::now() < until {
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&m);
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        unsafe {
            let _ = windows::Win32::UI::HiDpi::SetThreadDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            for light in [false, true] {
                let m = about_menu(test_icon, "Windows service", "Running", "Automatic", &["100.64.0.1".into(), "fd7a:115c:a1e0::1".into(), "192.168.1.20".into()]);
                let h = hidden_window(m, "About Aether", test_icon(16), POINT::default(), light).unwrap();
                SetWindowPos(h, None, -6000, 100, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW).unwrap();
                pump(400);
                let mut r = windows::Win32::Foundation::RECT::default();
                GetWindowRect(h, &mut r).unwrap();
                let (wide, high) = (r.right - r.left, r.bottom - r.top);
                let mut info = BITMAPINFO::default();
                info.bmiHeader = BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: wide, biHeight: -high, biPlanes: 1, biBitCount: 32, ..Default::default() };
                let mut bits = std::ptr::null_mut();
                let dc = CreateCompatibleDC(None);
                let map = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
                SelectObject(dc, map.into());
                assert!(PrintWindow(h, dc, PRINT_WINDOW_FLAGS(2)).as_bool());
                let _ = GdiFlush();
                save(if light { "light-about" } else { "dark-about" }, (wide, high, std::slice::from_raw_parts(bits as *const u32, (wide * high) as usize).to_vec()));
                // What a screen reader and Tab find: two buttons, each with its name.
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetActiveWindow(h); // as a click or Tab finds it
                let mut names = Vec::new();
                let mut k = HWND::default();
                while let Ok(next) = FindWindowExW(Some(h), Some(k), w!("BUTTON"), None) {
                    let mut t = [0u16; 80];
                    let n = GetWindowTextW(next, &mut t) as usize;
                    names.push(String::from_utf16_lossy(&t[..n]));
                    SendMessageW(next, BM_CLICK, None, None);
                    names.push(chosen().to_string());
                    k = next;
                }
                assert_eq!(names, ["Session logs, Each connection", "7", "Host log, What the host did", "8"]);
                SendMessageW(h, WM_COMMAND, Some(WPARAM(2)), None); // Esc
                assert!(!IsWindow(Some(h)).as_bool());
            }
        }
    }

    /// Pictures of every menu, into AETHER_MENU_PICTURES. Nothing appears on the screen.
    #[test]
    #[ignore]
    fn menu_pictures() {
        use crate::menu::tests::picture;
        unsafe {
            for (light, theme) in [(false, "dark"), (true, "light")] {
                save(&format!("{theme}-streaming"), picture(&main_menu(&shown(true)), 144, light, 9));
                save(&format!("{theme}-waiting"), picture(&main_menu(&shown(false)), 144, light, 13));
                save(&format!("{theme}-bitrate"), picture(&bitrate_menu(&shown(true)), 144, light, 2));
                save(&format!("{theme}-devices"), picture(&devices_menu(&shown(true)), 144, light, 1));
                save(&format!("{theme}-more"), picture(&more_menu(&shown(light)), 144, light, 3));
            }
        }
    }
}
