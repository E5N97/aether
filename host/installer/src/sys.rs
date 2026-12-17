//! Small Windows helpers: elevation, the Apps & Features entry, the Start menu shortcut, the
//! clipboard, and what the window shows about this PC.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Shell::{ShellExecuteExW, ShellExecuteW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK, SW_HIDE, SW_SHOWNORMAL};

pub use aether_host_windows::sys::wstr;

pub const PRODUCT: &str = "Aether";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// `HKLM\…\Uninstall\Aether`: the Apps & Features entry.
const UNINSTALL_KEY: &str = "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Aether";

pub fn error_box(text: &str) {
    let t = wstr(text);
    unsafe {
        MessageBoxW(None, PCWSTR(t.as_ptr()), w!("Aether Setup"), MB_OK | MB_ICONERROR);
    }
}

/// `%ProgramFiles%\Aether`, where `service install` puts the host.
pub fn install_dir() -> PathBuf {
    aether_host_windows::service::installed_exe().parent().unwrap().to_path_buf()
}

/// This exe's installed copy: the Start menu entry and the uninstaller.
pub fn app_exe() -> PathBuf {
    install_dir().join("Aether.exe")
}

pub fn quote(a: &str) -> String {
    if a.is_empty() || a.contains([' ', '\t', '"']) { format!("\"{}\"", a.replace('"', "\\\"")) } else { a.to_string() }
}

pub enum Elevation {
    Started(HANDLE),
    /// The user said no to the UAC prompt.
    Declined,
    Failed(String),
}

/// Start this exe with `args` as administrator (one UAC prompt), hidden. Doesn't wait.
pub fn spawn_elevated(args: &[&str]) -> Elevation {
    let Ok(exe) = std::env::current_exe() else { return Elevation::Failed("can't find Aether Setup's own file".into()) };
    let file = wstr(&exe.to_string_lossy());
    let params = wstr(&args.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" "));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    match unsafe { ShellExecuteExW(&mut info) } {
        Ok(()) if !info.hProcess.is_invalid() => Elevation::Started(info.hProcess),
        Ok(()) => Elevation::Failed("Windows did not start the installer".into()),
        // ERROR_CANCELLED (1223): "No" on the UAC prompt.
        Err(e) if e.code().0 as u32 == 0x8007_04C7 => Elevation::Declined,
        Err(e) => Elevation::Failed(e.message()),
    }
}

/// Exit code of a finished process, or `None` while it runs.
pub fn exit_code(h: HANDLE) -> Option<u32> {
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    unsafe {
        if WaitForSingleObject(h, 0).0 != 0 {
            return None;
        }
        let mut c = 1u32;
        let _ = GetExitCodeProcess(h, &mut c);
        Some(c)
    }
}

pub fn close(h: HANDLE) {
    unsafe {
        let _ = CloseHandle(h);
    }
}

/// `--silent`: run the worker elevated (UAC prompt unless already administrator) and wait.
pub fn run_self_elevated_wait(args: &[&str]) -> u32 {
    if aether_host_windows::sys::is_elevated() {
        let Ok(exe) = std::env::current_exe() else { return 1 };
        return std::process::Command::new(exe).args(args).status().ok().and_then(|s| s.code()).unwrap_or(1) as u32;
    }
    match spawn_elevated(args) {
        Elevation::Started(h) => {
            unsafe {
                windows::Win32::System::Threading::WaitForSingleObject(h, u32::MAX);
            }
            let c = exit_code(h).unwrap_or(1);
            close(h);
            c
        }
        Elevation::Declined => 1223,
        Elevation::Failed(_) => 1,
    }
}

/// When this exe is the installed copy (in `%ProgramFiles%\Aether`), start a copy of it from the
/// temp folder with `args` and return true: the caller exits, so the install folder can go.
pub fn relaunch_outside_install_dir(args: &[&str]) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let inside = match (exe.parent().and_then(|p| p.canonicalize().ok()), install_dir().canonicalize().ok()) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    };
    if !inside {
        return false;
    }
    let tmp = std::env::temp_dir().join(format!("Aether-Uninstall-{}.exe", std::process::id()));
    if std::fs::copy(&exe, &tmp).is_err() {
        return false;
    }
    std::process::Command::new(&tmp).args(args).spawn().is_ok()
}

// ---------------------------------------------------------------------------------------------
// Apps & Features

fn reg_set_sz(key: HKEY, name: &str, value: &str) {
    let n = wstr(name);
    let v = wstr(value);
    let bytes = unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 2) };
    unsafe {
        let _ = RegSetValueExW(key, PCWSTR(n.as_ptr()), None, REG_SZ, Some(bytes));
    }
}

fn reg_set_dword(key: HKEY, name: &str, value: u32) {
    let n = wstr(name);
    unsafe {
        let _ = RegSetValueExW(key, PCWSTR(n.as_ptr()), None, REG_DWORD, Some(&value.to_le_bytes()));
    }
}

/// Write the Apps & Features entry (elevated).
pub fn register_uninstaller() -> Result<(), String> {
    let path = wstr(UNINSTALL_KEY);
    let mut key = HKEY::default();
    unsafe {
        RegCreateKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(path.as_ptr()), None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_WRITE, None, &mut key, None)
            .ok()
            .map_err(|e| format!("registry: {e}"))?;
    }
    let dir = install_dir();
    let app = app_exe();
    let host = aether_host_windows::service::installed_exe();
    let size_kb = [&app, &host].iter().filter_map(|p| std::fs::metadata(p).ok()).map(|m| m.len()).sum::<u64>() / 1024;
    let (y, mo, d, ..) = aether_host_windows::sys::local_time();
    reg_set_sz(key, "DisplayName", PRODUCT);
    reg_set_sz(key, "DisplayVersion", VERSION);
    reg_set_sz(key, "Publisher", PRODUCT);
    reg_set_sz(key, "DisplayIcon", &format!("{},0", host.display()));
    reg_set_sz(key, "InstallLocation", &dir.to_string_lossy());
    reg_set_sz(key, "InstallDate", &format!("{y:04}{mo:02}{d:02}"));
    reg_set_sz(key, "UninstallString", &format!("\"{}\" --uninstall", app.display()));
    reg_set_sz(key, "QuietUninstallString", &format!("\"{}\" --uninstall --silent", app.display()));
    reg_set_sz(key, "Comments", "Streams this PC to Aether on iPad and iPhone.");
    reg_set_dword(key, "EstimatedSize", size_kb as u32);
    reg_set_dword(key, "NoModify", 1);
    reg_set_dword(key, "NoRepair", 1);
    unsafe {
        let _ = RegCloseKey(key);
    }
    Ok(())
}

pub fn unregister_uninstaller() {
    let path = wstr(UNINSTALL_KEY);
    unsafe {
        let _ = RegDeleteTreeW(HKEY_LOCAL_MACHINE, PCWSTR(path.as_ptr()));
        let _ = RegDeleteKeyW(HKEY_LOCAL_MACHINE, PCWSTR(path.as_ptr()));
    }
}

/// The installed version, from the Apps & Features entry (`None`: not installed by this setup).
pub fn installed_version() -> Option<String> {
    let path = wstr(UNINSTALL_KEY);
    let mut buf = [0u16; 64];
    let mut len = (buf.len() * 2) as u32;
    unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, PCWSTR(path.as_ptr()), w!("DisplayVersion"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut len))
            .ok()
            .ok()?;
    }
    let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
    Some(String::from_utf16_lossy(&buf[..n]))
}

// ---------------------------------------------------------------------------------------------
// Start menu

/// `%ProgramData%\Microsoft\Windows\Start Menu\Programs\Aether.lnk` (every account's Start menu).
pub fn shortcut_path() -> Option<PathBuf> {
    use windows::Win32::UI::Shell::{FOLDERID_CommonPrograms, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_CommonPrograms, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
        s.map(|s| PathBuf::from(s).join("Aether.lnk"))
    }
}

/// Start menu entry "Aether" → `Aether.exe --about` (elevated; COM initialised by the caller).
pub fn create_shortcut() -> Result<(), String> {
    use windows::Win32::System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    let lnk = shortcut_path().ok_or("no Start menu folder")?;
    let app = wstr(&app_exe().to_string_lossy());
    let args = wstr("--about");
    let desc = wstr("Aether: this PC's address and status");
    let dir = wstr(&install_dir().to_string_lossy());
    let icon = wstr(&aether_host_windows::service::installed_exe().to_string_lossy());
    let file = wstr(&lnk.to_string_lossy());
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(|e| format!("shortcut: {e}"))?;
        link.SetPath(PCWSTR(app.as_ptr())).map_err(|e| e.to_string())?;
        link.SetArguments(PCWSTR(args.as_ptr())).map_err(|e| e.to_string())?;
        link.SetDescription(PCWSTR(desc.as_ptr())).map_err(|e| e.to_string())?;
        link.SetWorkingDirectory(PCWSTR(dir.as_ptr())).map_err(|e| e.to_string())?;
        link.SetIconLocation(PCWSTR(icon.as_ptr()), 0).map_err(|e| e.to_string())?;
        let pf: IPersistFile = link.cast().map_err(|e| e.to_string())?;
        pf.Save(PCWSTR(file.as_ptr()), true).map_err(|e| format!("save shortcut: {e}"))?;
    }
    Ok(())
}

pub fn remove_shortcut() {
    if let Some(p) = shortcut_path() {
        let _ = std::fs::remove_file(p);
    }
}

// ---------------------------------------------------------------------------------------------
// What the window shows

/// A file in a sessions folder written in the last few seconds: a device is streaming now.
pub fn live_session() -> bool {
    let recent = |p: &Path| {
        std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| SystemTime::now().duration_since(t).ok()).is_some_and(|age| age < Duration::from_secs(8))
    };
    for dir in aether_host_windows::paths::sessions_dirs() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        if rd.flatten().any(|e| e.path().extension().is_some_and(|x| x == "jsonl") && recent(&e.path())) {
            return true;
        }
    }
    false
}

/// Addresses for the iPad/iPhone app's "Add Host", as JSON: IPv4 only (what people type),
/// local network first, then Tailscale.
pub fn addresses_json() -> serde_json::Value {
    use aether_host_core::addrs::Kind;
    let mut v: Vec<_> = aether_host_core::addrs::list().into_iter().filter(|a| a.ip.is_ipv4()).collect();
    v.sort_by_key(|a| (a.kind != Kind::Lan, a.ip));
    v.dedup_by_key(|a| a.ip);
    serde_json::Value::Array(
        v.iter()
            .map(|a| serde_json::json!({ "ip": a.ip.to_string(), "kind": if a.kind == Kind::Lan { "lan" } else { "tailscale" }, "interface": a.interface }))
            .collect(),
    )
}

pub fn computer_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "This PC".into())
}

/// Windows app theme: dark unless `AppsUseLightTheme` is 1.
pub fn dark_mode() -> bool {
    let mut v = 1u32;
    let mut len = 4u32;
    unsafe {
        let _ = RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut _),
            Some(&mut len),
        );
    }
    v == 0
}

pub fn set_clipboard(hwnd: HWND, text: &str) -> bool {
    use windows::Win32::Foundation::HANDLE as H;
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    const CF_UNICODETEXT: u32 = 13;
    let w = wstr(text);
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let ok = (|| {
            let mem = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2).ok()?;
            let p = GlobalLock(mem) as *mut u16;
            if p.is_null() {
                return None;
            }
            std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
            let _ = GlobalUnlock(mem);
            SetClipboardData(CF_UNICODETEXT, Some(H(mem.0))).ok()
        })()
        .is_some();
        let _ = CloseClipboard();
        ok
    }
}

/// Open one of the window's links in the browser (only ours: the page can't open anything else).
pub fn open_link(which: &str) {
    let url = match which {
        "vdd" => w!("https://github.com/qiin2333/zako-vdd/releases"),
        "tailscale" => w!("https://tailscale.com/download/windows"),
        _ => return,
    };
    unsafe {
        ShellExecuteW(None, w!("open"), url, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}
