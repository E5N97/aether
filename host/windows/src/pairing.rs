//! Who may connect: the host's own long-lived key and the list of paired devices.
//!
//! Both live in this process's data directory only (never the fallback ones [`crate::paths::data_dirs`]
//! reads settings from: for the service that would let a standard user's `%LOCALAPPDATA%` add a
//! device). In `%ProgramData%\Aether` the directory is closed to writes by anyone but SYSTEM and
//! Administrators, and the two files can be read only by them.
//!
//! A device is identified by the SHA-256 of the public key in the certificate it presents
//! (`transport::peer_fingerprint`). Unknown devices are approved at the PC ([`ApprovalPrompt`]),
//! with a six-digit code both screens show.

use aether_host_core::transport::{fingerprint_hex, parse_fingerprint, Identity};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub const HOST_KEY_FILE: &str = "host-key.der";
pub const DEVICES_FILE: &str = "paired-devices.json";

/// SYSTEM and Administrators only, not inherited from the folder.
const PRIVATE_FILE_SDDL: &str = "D:P(A;;FA;;;SY)(A;;FA;;;BA)";
/// The data folder: SYSTEM and Administrators change it, users may read (logs, settings).
const DATA_DIR_SDDL: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)";

/// The host's identity, created on first start and kept in the data directory.
pub fn host_identity() -> anyhow::Result<Identity> {
    let dir = crate::paths::data_dir();
    secure_data_dir(&dir);
    load_or_create_identity(&dir.join(HOST_KEY_FILE))
}

fn load_or_create_identity(path: &Path) -> anyhow::Result<Identity> {
    match std::fs::read(path) {
        Ok(key) => match Identity::from_pkcs8(&key, "aether") {
            Ok(id) => {
                secure_file(path); // files from before the folder was locked down
                return Ok(id);
            }
            Err(e) => eprintln!("host key {} unreadable ({e:#}); making a new one (paired devices will warn)", path.display()),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => println!("creating the host key {}", path.display()),
        Err(e) => anyhow::bail!("read host key {}: {e}", path.display()),
    }
    let key = Identity::generate_key()?;
    write_private(path, &key)?;
    Identity::from_pkcs8(&key, "aether")
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// SHA-256 of the device's public key (SPKI), hex.
    pub fingerprint: String,
    /// What the device calls itself ("iPad Pro M4").
    pub name: String,
    #[serde(default)]
    pub os: String,
    /// Unix seconds.
    pub paired_at: u64,
    /// Unix seconds of the last session (0 = none yet).
    #[serde(default)]
    pub last_seen: u64,
}

#[derive(Serialize, Deserialize, Default)]
struct DevicesFile {
    #[serde(default)]
    devices: Vec<Device>,
}

/// The list of paired devices, in a JSON file. Every call reads the file (it is small), so the
/// tray menu and the connection handler always agree. Writes go through a temporary file and a
/// rename, so a crash never leaves half a list.
pub struct Allowlist {
    path: PathBuf,
}

/// Serializes read-modify-write within the process.
static WRITE: Mutex<()> = Mutex::new(());

impl Allowlist {
    pub fn at(path: impl Into<PathBuf>) -> Allowlist {
        Allowlist { path: path.into() }
    }

    /// This host's list (in its own data directory).
    pub fn host() -> Allowlist {
        Allowlist::at(crate::paths::data_dir().join(DEVICES_FILE))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Every paired device, oldest first. A missing file is an empty list; an unreadable one
    /// too (logged), so a damaged file locks devices out rather than letting anyone in.
    pub fn list(&self) -> Vec<Device> {
        self.try_list().unwrap_or_else(|e| {
            eprintln!("paired devices {}: {e}", self.path.display());
            vec![]
        })
    }

    /// Fails if there is a list that can't be read just now: changing it then would lose the
    /// devices on it.
    fn try_list(&self) -> std::io::Result<Vec<Device>> {
        Ok(match std::fs::read_to_string(&self.path) {
            Ok(text) => match serde_json::from_str::<DevicesFile>(&text) {
                Ok(f) => f.devices.into_iter().filter(|d| parse_fingerprint(&d.fingerprint).is_some()).collect(),
                Err(e) => {
                    eprintln!("paired devices {}: {e}; treating as empty", self.path.display());
                    vec![]
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
            Err(e) => return Err(e),
        })
    }

    pub fn find(&self, fingerprint: &[u8; 32]) -> Option<Device> {
        let hex = fingerprint_hex(fingerprint);
        self.list().into_iter().find(|d| d.fingerprint == hex)
    }

    /// Pair a device (again: a device already on the list keeps its place, with the new name).
    pub fn add(&self, fingerprint: &[u8; 32], name: &str, os: &str) -> std::io::Result<Device> {
        let _g = WRITE.lock().unwrap();
        let hex = fingerprint_hex(fingerprint);
        let mut devices = self.try_list()?;
        let now = unix_now();
        let dev = Device { fingerprint: hex.clone(), name: name.to_string(), os: os.to_string(), paired_at: now, last_seen: now };
        match devices.iter_mut().find(|d| d.fingerprint == hex) {
            Some(d) => *d = dev.clone(),
            None => devices.push(dev.clone()),
        }
        self.save(devices)?;
        Ok(dev)
    }

    /// Unpair. False if it was not on the list.
    pub fn remove(&self, fingerprint_hex: &str) -> std::io::Result<bool> {
        let _g = WRITE.lock().unwrap();
        let mut devices = self.try_list()?;
        let before = devices.len();
        devices.retain(|d| d.fingerprint != fingerprint_hex);
        if devices.len() == before {
            return Ok(false);
        }
        self.save(devices)?;
        Ok(true)
    }

    /// Note a session from this device (shown in the tray's list).
    pub fn touch(&self, fingerprint: &[u8; 32]) {
        let _g = WRITE.lock().unwrap();
        let hex = fingerprint_hex(fingerprint);
        let mut devices = self.list();
        if let Some(d) = devices.iter_mut().find(|d| d.fingerprint == hex) {
            // Reconnecting in a burst must not rewrite the file (and its security descriptor) each time.
            if unix_now().saturating_sub(d.last_seen) < 60 {
                return;
            }
            d.last_seen = unix_now();
            let _ = self.save(devices);
        }
    }

    fn save(&self, devices: Vec<Device>) -> std::io::Result<()> {
        let text = serde_json::to_string_pretty(&DevicesFile { devices }).unwrap_or_default();
        write_private(&self.path, text.as_bytes())
    }
}

pub fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// `2026-12-17` (UTC) from Unix seconds.
pub fn date(unix: u64) -> String {
    // Howard Hinnant's civil_from_days.
    let z = (unix / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}")
}

/// Write a file that only SYSTEM and Administrators may read (when this process is elevated;
/// a standard user's host keeps its files in its own profile, which is private already).
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    std::fs::write(&tmp, bytes)?;
    secure_file(&tmp);
    std::fs::rename(&tmp, path) // keeps the temporary file's protected DACL
}

fn secure_file(path: &Path) {
    if crate::sys::is_elevated() {
        if let Err(e) = set_dacl(path, PRIVATE_FILE_SDDL) {
            eprintln!("could not restrict {}: {e}", path.display());
        }
    }
}

/// `%ProgramData%\Aether` inherits "Users may create files" from ProgramData; a standard user
/// could then plant a paired-devices file before the host writes one. Close it.
fn secure_data_dir(dir: &Path) {
    if crate::sys::is_elevated() && std::env::var_os("AETHER_DATA_DIR").is_none() {
        if let Err(e) = set_dacl(dir, DATA_DIR_SDDL) {
            eprintln!("could not restrict {}: {e}", dir.display());
        }
    }
}

fn set_dacl(path: &Path, sddl: &str) -> Result<(), String> {
    use crate::sys::wstr;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
    };
    use windows::Win32::Security::{GetSecurityDescriptorDacl, ACL, DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};
    let sddl = wstr(sddl);
    let name = wstr(&path.to_string_lossy());
    unsafe {
        let mut sd = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(sddl.as_ptr()), SDDL_REVISION_1, &mut sd, None)
            .map_err(|e| e.to_string())?;
        let mut present = Default::default();
        let mut defaulted = Default::default();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let r = GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted).map_err(|e| e.to_string());
        let r = r.and_then(|_| {
            let e = SetNamedSecurityInfoW(
                PCWSTR(name.as_ptr()),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                None,
                None,
                Some(dacl),
                None,
            );
            if e.is_ok() { Ok(()) } else { Err(format!("SetNamedSecurityInfo: {}", e.0)) }
        });
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        r
    }
}

/// The Approve / Deny dialog on the PC for a device asking to pair. Runs on its own thread;
/// [`ApprovalPrompt::close`] takes it away (the device gave up, the request timed out).
pub struct ApprovalPrompt {
    closed: Arc<AtomicBool>,
}

impl ApprovalPrompt {
    /// Show the prompt. `answer(true)` = Approve; anything else (Deny, the close button,
    /// [`ApprovalPrompt::close`]) answers `false`. `answer` runs exactly once, on the dialog's thread.
    pub fn show(device: &str, os: &str, from: &str, code: &str, answer: impl FnOnce(bool) + Send + 'static) -> ApprovalPrompt {
        let closed = Arc::new(AtomicBool::new(false));
        let c = closed.clone();
        let (device, os, from, code) = (device.to_string(), os.to_string(), from.to_string(), code.to_string());
        std::thread::Builder::new()
            .name("aether-pair-prompt".into())
            .spawn(move || answer(unsafe { approval_dialog(&device, &os, &from, &code, &c) }))
            .expect("prompt thread");
        ApprovalPrompt { closed }
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }
}

impl Drop for ApprovalPrompt {
    fn drop(&mut self) {
        self.close();
    }
}

const ID_APPROVE: i32 = 201;
const ID_DENY: i32 = 202;

unsafe extern "system" fn prompt_callback(
    hwnd: windows::Win32::Foundation::HWND,
    msg: windows::Win32::UI::Controls::TASKDIALOG_NOTIFICATIONS,
    _: windows::Win32::Foundation::WPARAM,
    _: windows::Win32::Foundation::LPARAM,
    data: isize,
) -> windows::core::HRESULT {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::Controls::{TDM_CLICK_BUTTON, TDN_CREATED, TDN_TIMER};
    use windows::Win32::UI::WindowsAndMessaging::*;
    let closed = &*(data as *const AtomicBool);
    if msg == TDN_CREATED {
        // Above everything, so it is not missed behind a full-screen window.
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        let _ = SetForegroundWindow(hwnd);
        let _ = FlashWindow(hwnd, true);
    } else if msg == TDN_TIMER && closed.load(Ordering::SeqCst) {
        SendMessageW(hwnd, TDM_CLICK_BUTTON.0 as u32, Some(WPARAM(ID_DENY as usize)), Some(LPARAM(0)));
    }
    windows::core::HRESULT(0)
}

unsafe fn approval_dialog(device: &str, os: &str, from: &str, code: &str, closed: &Arc<AtomicBool>) -> bool {
    use crate::sys::wstr;
    use windows::core::PCWSTR;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Controls::*;
    use windows::Win32::UI::WindowsAndMessaging::LoadIconW;
    let title = wstr("Aether: new device");
    let heading = wstr(&format!("{device} wants to connect to this PC"));
    let os = if os.is_empty() { String::new() } else { format!(" ({os})") };
    let content = wstr(&format!(
        "Pairing code:   {code}\n\n\
         Approve only if {device}{os} shows the same code and you started this from it. \
         A paired device can see this PC's screen and control it, including the sign-in and UAC screens.\n\n\
         Asking from {from}."
    ));
    let approve = wstr(&format!("Approve\n{device} can connect from now on, without asking"));
    let deny = wstr("Deny\nRefuse this request");
    let footer = wstr("Unanswered requests are denied after 2 minutes. Remove a device later from the tray menu: Paired devices.");
    let buttons = [
        TASKDIALOG_BUTTON { nButtonID: ID_APPROVE, pszButtonText: PCWSTR(approve.as_ptr()) },
        TASKDIALOG_BUTTON { nButtonID: ID_DENY, pszButtonText: PCWSTR(deny.as_ptr()) },
    ];
    let icon = GetModuleHandleW(None).ok().and_then(|m| LoadIconW(Some(m.into()), PCWSTR(1 as _)).ok()).unwrap_or_default();
    let mut cfg = TASKDIALOGCONFIG {
        cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
        dwFlags: TDF_USE_HICON_MAIN | TDF_USE_COMMAND_LINKS | TDF_ALLOW_DIALOG_CANCELLATION | TDF_CALLBACK_TIMER,
        pszWindowTitle: PCWSTR(title.as_ptr()),
        pszMainInstruction: PCWSTR(heading.as_ptr()),
        pszContent: PCWSTR(content.as_ptr()),
        cButtons: buttons.len() as u32,
        pButtons: buttons.as_ptr(),
        nDefaultButton: ID_DENY,
        pszFooter: PCWSTR(footer.as_ptr()),
        pfCallback: Some(prompt_callback),
        lpCallbackData: Arc::as_ptr(closed) as isize,
        ..Default::default()
    };
    cfg.Anonymous1.hMainIcon = icon;
    cfg.Anonymous2.pszFooterIcon = TD_INFORMATION_ICON;
    let mut pressed = 0i32;
    if TaskDialogIndirect(&cfg, Some(&mut pressed), None, None).is_err() {
        eprintln!("pairing prompt could not be shown; denying");
        return false;
    }
    pressed == ID_APPROVE && !closed.load(Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_host_core::transport::sha256;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("aether-pairing-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn empty_when_missing() {
        let l = Allowlist::at(temp("missing").join(DEVICES_FILE));
        assert!(l.list().is_empty());
        assert!(l.find(&[7; 32]).is_none());
        assert!(!l.remove(&fingerprint_hex(&[7; 32])).unwrap());
    }

    #[test]
    fn add_find_remove() {
        let dir = temp("add");
        let l = Allowlist::at(dir.join(DEVICES_FILE));
        let (a, b) = (sha256(b"a"), sha256(b"b"));
        l.add(&a, "iPad Pro", "iPadOS").unwrap();
        l.add(&b, "iPhone", "iOS").unwrap();
        assert_eq!(l.find(&a).unwrap().name, "iPad Pro");
        assert!(l.find(&sha256(b"c")).is_none());
        // Re-pairing replaces, never duplicates.
        l.add(&a, "iPad Pro M4", "iPadOS").unwrap();
        let all = l.list();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].name, "iPad Pro M4");
        // Another reader of the same file sees the same list.
        assert_eq!(Allowlist::at(dir.join(DEVICES_FILE)).list(), all);
        assert!(l.remove(&fingerprint_hex(&a)).unwrap());
        assert!(l.find(&a).is_none());
        assert!(l.find(&b).is_some());
        assert!(!dir.join("paired-devices.tmp").exists());
    }

    #[test]
    fn touch_updates_last_seen_only_for_paired() {
        let l = Allowlist::at(temp("touch").join(DEVICES_FILE));
        let a = sha256(b"a");
        l.touch(&a); // not paired: no file appears
        assert!(!l.path().exists());
        let d = l.add(&a, "iPad", "").unwrap();
        l.touch(&a);
        assert!(l.find(&a).unwrap().last_seen >= d.last_seen);
    }

    #[test]
    fn damaged_file_lets_nobody_in() {
        let dir = temp("damaged");
        std::fs::write(dir.join(DEVICES_FILE), "{ not json").unwrap();
        let l = Allowlist::at(dir.join(DEVICES_FILE));
        assert!(l.list().is_empty());
        // Entries with a malformed fingerprint are ignored.
        std::fs::write(dir.join(DEVICES_FILE), r#"{"devices":[{"fingerprint":"xyz","name":"x","paired_at":0}]}"#).unwrap();
        assert!(l.list().is_empty());
    }

    #[test]
    fn host_key_is_kept() {
        let path = temp("key").join(HOST_KEY_FILE);
        let a = load_or_create_identity(&path).unwrap();
        let b = load_or_create_identity(&path).unwrap();
        assert_eq!(a.fingerprint, b.fingerprint);
        std::fs::write(&path, b"garbage").unwrap();
        let c = load_or_create_identity(&path).unwrap();
        assert_ne!(c.fingerprint, a.fingerprint, "a damaged key is replaced (devices will warn)");
    }

    /// The DACL the host key and the device list get: a standard user cannot read the file.
    #[test]
    fn private_dacl_locks_out_standard_users() {
        let f = temp("dacl").join("secret");
        std::fs::write(&f, b"x").unwrap();
        set_dacl(&f, PRIVATE_FILE_SDDL).unwrap();
        assert_eq!(std::fs::read(&f).is_ok(), crate::sys::is_elevated());
        let _ = std::fs::remove_file(&f);
    }

    #[test]
    fn dates() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(1_797_465_600), "2026-12-17");
        assert_eq!(date(951_782_400), "2000-02-29");
    }
}
