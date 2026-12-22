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
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

/// The data folder belongs to the signed-in user: nobody else may read or change it.
fn secure_data_dir(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
}

/// The Approve / Deny box on the Mac for a device asking to pair, with the code both screens
/// show (the iPad streaming this Mac can click it). While a pairing window is open
/// (`pair-open-until` in the data directory holds a later Unix time) devices are let in without it.
pub struct ApprovalPrompt {
    id: u64,
    closed: Arc<AtomicBool>,
}

type Answer = Box<dyn FnOnce(bool) + Send>;
static ANSWERS: Mutex<Vec<(u64, Answer)>> = Mutex::new(Vec::new());
static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

extern "C" {
    fn aether_mac_pair_prompt(id: u64, title: *const std::ffi::c_char, text: *const std::ffi::c_char, answer: extern "C" fn(u64, bool));
    fn aether_mac_pair_close(id: u64);
}

extern "C" fn answered(id: u64, yes: bool) {
    let f = {
        let mut a = ANSWERS.lock().unwrap();
        a.iter().position(|(i, _)| *i == id).map(|p| a.remove(p).1)
    };
    if let Some(f) = f {
        f(yes);
    }
}

fn pairing_window_open() -> bool {
    let path = crate::paths::data_dir().join("pair-open-until");
    let until = std::fs::read_to_string(&path).ok().and_then(|s| s.trim().parse::<u64>().ok()).unwrap_or(0);
    until > unix_now()
}

impl ApprovalPrompt {
    pub fn show(device: &str, os: &str, from: &str, code: &str, answer: impl FnOnce(bool) + Send + 'static) -> ApprovalPrompt {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        if pairing_window_open() {
            println!("pairing: {device} ({os}) from {from} approved (pairing window was open)");
            answer(true);
            return ApprovalPrompt { id, closed: Arc::new(AtomicBool::new(true)) };
        }
        ANSWERS.lock().unwrap().push((id, Box::new(answer)));
        let title = std::ffi::CString::new(format!("Allow \u{201c}{device}\u{201d} to control this Mac?")).unwrap_or_default();
        let text = std::ffi::CString::new(format!(
            "{os} device at {from}.\n\nCode {code}: approve only if the device shows the same code. Once approved it can connect without asking."
        ))
        .unwrap_or_default();
        unsafe { aether_mac_pair_prompt(id, title.as_ptr(), text.as_ptr(), answered) };
        ApprovalPrompt { id, closed: Arc::new(AtomicBool::new(false)) }
    }

    pub fn close(&self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            unsafe { aether_mac_pair_close(self.id) };
            answered(self.id, false); // if the box had not answered yet
        }
    }
}

impl Drop for ApprovalPrompt {
    fn drop(&mut self) {
        self.close();
    }
}
