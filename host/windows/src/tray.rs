//! Notification-area (system tray) icon: shows whether the host is waiting or streaming,
//! announces connections with a toast, and offers Copy address / Quit.
//!
//! Runs its own thread with a hidden window and message loop. Other threads only touch the
//! shared [`Tray`] state; a 250 ms timer applies changes to the icon.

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

const WM_TRAY: u32 = WM_APP + 1;
const TIMER_ID: usize = 1;
const CMD_QUIT: usize = 1;
const CMD_COPY: usize = 2;

#[derive(Clone, PartialEq, Eq)]
pub enum Status {
    Waiting,
    Streaming { client: String, detail: String },
}

struct Inner {
    status: Status,
    address: String,
    toast: Option<(String, String)>,
    dirty: bool,
}

/// Shared handle; cheap to clone.
#[derive(Clone)]
pub struct Tray(Arc<Mutex<Inner>>);

impl Tray {
    /// Start the tray thread. `address` is what the iPad should connect to.
    pub fn spawn(address: String) -> Tray {
        let tray = Tray(Arc::new(Mutex::new(Inner { status: Status::Waiting, address, toast: None, dirty: true })));
        let t = tray.clone();
        std::thread::Builder::new().name("aether-tray".into()).spawn(move || unsafe { run(t) }).expect("tray thread");
        tray
    }

    pub fn set_status(&self, status: Status) {
        let mut i = self.0.lock().unwrap();
        if i.status == status {
            return;
        }
        i.toast = match &status {
            Status::Streaming { client, detail } => Some((format!("{client} connected"), detail.clone())),
            Status::Waiting if matches!(i.status, Status::Streaming { .. }) => {
                Some(("Disconnected".into(), "Waiting for the iPad to connect.".into()))
            }
            Status::Waiting => None,
        };
        i.status = status;
        i.dirty = true;
    }
}

fn wide<const N: usize>(s: &str) -> [u16; N] {
    let mut out = [0u16; N];
    for (o, c) in out.iter_mut().zip(s.encode_utf16().take(N - 1)) {
        *o = c;
    }
    out
}

fn wstr(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// A soft glowing orb, drawn in code so the exe needs no resources. Blue-white while waiting,
/// green while streaming.
unsafe fn make_icon(size: i32, streaming: bool) -> HICON {
    let (r, g, b) = if streaming { (52.0, 211.0, 153.0) } else { (125.0, 170.0, 255.0) };
    let mut px = vec![0u32; (size * size) as usize];
    let c = (size as f32 - 1.0) / 2.0;
    let radius = size as f32 * 0.42;
    for y in 0..size {
        for x in 0..size {
            let (dx, dy) = (x as f32 - c, y as f32 - c);
            let d = (dx * dx + dy * dy).sqrt() / radius;
            // Solid disc with a 1-px antialiased rim and a highlight towards the top-left.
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
            // Premultiplied BGRA.
            px[(y * size + x) as usize] = (a << 24) | (mix(r) << 16) | (mix(g) << 8) | mix(b);
        }
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size, // top-down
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

#[allow(static_mut_refs)]
unsafe fn state() -> Option<&'static Tray> {
    STATE.as_ref()
}

unsafe fn base_nid(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: 1, ..Default::default() }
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

    let size = GetSystemMetrics(SM_CXSMICON).max(16) * 2; // render at 2x, Windows downsamples crisply
    let icons = [make_icon(size, false), make_icon(size, true)];

    let mut nid = base_nid(hwnd);
    nid.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE | NIF_SHOWTIP;
    nid.uCallbackMessage = WM_TRAY;
    nid.hIcon = icons[0];
    nid.szTip = wide("Aether host");
    let added = Shell_NotifyIconW(NIM_ADD, &nid).as_bool();
    println!("tray icon {}", if added { "added" } else { "could not be added" });
    nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    let _ = Shell_NotifyIconW(NIM_SETVERSION, &nid);
    SetTimer(Some(hwnd), TIMER_ID, 250, None);
    ICONS = icons;

    let mut msg = MSG::default();
    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
}

static mut ICONS: [HICON; 2] = [HICON(std::ptr::null_mut()); 2];

unsafe fn refresh(hwnd: HWND) {
    let Some(tray) = state() else { return };
    let (status, address, toast) = {
        let mut i = tray.0.lock().unwrap();
        if !i.dirty {
            return;
        }
        i.dirty = false;
        (i.status.clone(), i.address.clone(), i.toast.take())
    };
    let mut nid = base_nid(hwnd);
    nid.uFlags = NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    let streaming = matches!(status, Status::Streaming { .. });
    nid.hIcon = ICONS[streaming as usize];
    let tip = match &status {
        Status::Waiting => format!("Aether host · waiting · {address}"),
        Status::Streaming { client, .. } => format!("Aether host · streaming to {client}"),
    };
    nid.szTip = wide(&tip);
    if let Some((title, body)) = toast {
        nid.uFlags |= NIF_INFO;
        nid.szInfoTitle = wide(&title);
        nid.szInfo = wide(&body);
        nid.dwInfoFlags = NIIF_NONE;
    }
    let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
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

unsafe fn show_menu(hwnd: HWND) {
    let Some(tray) = state() else { return };
    let (status, address) = {
        let i = tray.0.lock().unwrap();
        (i.status.clone(), i.address.clone())
    };
    let Ok(menu) = CreatePopupMenu() else { return };
    let headline = match &status {
        Status::Waiting => "Waiting for the iPad".to_string(),
        Status::Streaming { client, detail } => format!("Streaming to {client} · {detail}"),
    };
    let headline = wstr(&headline);
    let addr = wstr(&format!("Address: {address}"));
    let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, PCWSTR(headline.as_ptr()));
    let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, PCWSTR(addr.as_ptr()));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
    let _ = AppendMenuW(menu, MF_STRING, CMD_COPY, w!("Copy address"));
    let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, w!("Quit Aether host"));
    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd); // required so the menu closes when clicking elsewhere
    let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, pt.x, pt.y, None, hwnd, None);
    let _ = DestroyMenu(menu);
    match cmd.0 as usize {
        CMD_COPY => copy_to_clipboard(hwnd, &address),
        CMD_QUIT => {
            let _ = Shell_NotifyIconW(NIM_DELETE, &base_nid(hwnd));
            std::process::exit(0);
        }
        _ => {}
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => {
            refresh(hwnd);
            LRESULT(0)
        }
        WM_TRAY => {
            // NOTIFYICON_VERSION_4: the event is in LOWORD(lParam).
            let event = (lparam.0 as u32) & 0xFFFF;
            if event == WM_CONTEXTMENU || event == WM_RBUTTONUP || event == NIN_SELECT_EVENT || event == WM_LBUTTONUP {
                show_menu(hwnd);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// `NIN_SELECT` (WM_USER + 0): a left click or keyboard selection on the icon.
const NIN_SELECT_EVENT: u32 = WM_USER;

/// Remove the icon on normal process exit paths that run destructors (best effort).
pub fn remove() {
    unsafe {
        if let Ok(hwnd) = FindWindowW(w!("AetherTrayWindow"), None) {
            let _ = Shell_NotifyIconW(NIM_DELETE, &base_nid(hwnd));
        }
    }
}

/// When started by double-click, swap the console window for the tray: detach from the console
/// (which closes its window) and send stdout/stderr to `%LOCALAPPDATA%\Aether\host.log`.
pub fn detach_console() -> Option<std::path::PathBuf> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::System::Console::{FreeConsole, SetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
    let dir = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Aether");
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join("host.log");
    let file = std::fs::File::create(&path).ok()?;
    unsafe {
        let _ = FreeConsole();
        let h = HANDLE(file.as_raw_handle());
        let _ = SetStdHandle(STD_OUTPUT_HANDLE, h);
        let _ = SetStdHandle(STD_ERROR_HANDLE, h);
    }
    std::mem::forget(file); // the std handles now own it for the life of the process
    Some(path)
}

/// Error dialog for tray mode, where there is no console to print to.
pub fn error_box(message: &str) {
    let text = wstr(message);
    unsafe {
        MessageBoxW(None, PCWSTR(text.as_ptr()), w!("Aether host"), MB_OK | MB_ICONERROR);
    }
}