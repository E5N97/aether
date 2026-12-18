//! Installing the Zako virtual display driver for the user (Aether Setup's "Virtual display"
//! option), as devcon would: trust the driver's signing certificate, create the root-enumerated
//! display adapter, and install ZakoVDD.inf on it. Needs administrator rights.
//!
//! Zako releases are signed with a WDK test certificate (shipped as ZakoVDD.cer), so Windows
//! refuses the driver until that certificate is in Trusted Root and Trusted Publishers.
//!
//! Integrity: the installer checks the bundled release zip against [`ZIP_SHA256`] before it
//! extracts anything ([`verify_zip`]), and [`install`] checks the certificate's thumbprint against
//! [`CERT_THUMBPRINT`] before it goes into any store. Either mismatch stops the install with
//! nothing changed. Windows' own driver-signature checks are untouched: the driver still has to
//! be signed by that certificate.
//!
//! Ownership: [`install`] records in [`ownership_file`] exactly what it added (each certificate
//! store it was missing from, the adapter it created, the driver package on that adapter, the
//! settings path it set). [`remove_owned`] (Setup's opt-in "Also remove the virtual display")
//! removes only those, and keeps anything another app may still rely on.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Security::Cryptography::*;
use windows::Win32::System::Registry::*;

const HWID: &str = "Root\\ZakoVDD";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const SETTINGS_KEY: PCWSTR = w!("SOFTWARE\\ZakoTech\\ZakoDisplayAdapter");

/// SHA-256 of `zakovdd.zip` from Zako VDD v0.18.2 (github.com/qiin2333/zako-vdd), the release
/// Aether bundles. It matches the digest GitHub publishes for that release asset.
pub const ZIP_SHA256: &str = "E837483B4D9F2915684E75751141ABFC2EB152280264FBB778276FBF6315C3FD";

/// Thumbprint (SHA-1 of the DER encoding, as Windows shows it) of ZakoVDD.cer in that release:
/// CN="WDKTestCert mohaha,133884961232351780", self-signed, code signing only, valid to 2035.
pub const CERT_THUMBPRINT: &str = "0BDDFE6D71BD7BCADBBC519D11FD883D83C0941B";

const STORES: [&str; 2] = ["Root", "TrustedPublisher"];

fn run(exe: &str, args: &[&str]) -> Result<(), String> {
    // Full System32 path: this runs elevated (see sys::system32_exe).
    let out = std::process::Command::new(crate::sys::system32_exe(exe))
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("{exe}: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let text = String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
        Err(format!("{exe} failed: {}", text.trim().lines().last().unwrap_or("")))
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

/// Hex digits only, upper case: "0b dd:fe…" and "0BDDFE…" compare equal.
fn normalize_hex(s: &str) -> String {
    s.chars().filter(char::is_ascii_hexdigit).map(|c| c.to_ascii_uppercase()).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    let s = normalize_hex(s);
    (0..s.len() / 2).filter_map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()).collect()
}

// MARK: integrity

/// SHA-256 with Windows' CNG (the system's validated implementation).
pub fn sha256_hex(data: &[u8]) -> Result<String, String> {
    let mut out = [0u8; 32];
    let st = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut out) };
    if st.is_err() {
        return Err(format!("SHA-256 failed (NTSTATUS {:#x})", st.0));
    }
    Ok(hex(&out))
}

/// The bundled driver zip must be byte-for-byte the pinned release.
pub fn verify_zip(data: &[u8]) -> Result<(), String> {
    verify_zip_against(data, ZIP_SHA256)
}

fn verify_zip_against(data: &[u8], expected: &str) -> Result<(), String> {
    let got = sha256_hex(data)?;
    if got != normalize_hex(expected) {
        return Err(format!(
            "The bundled virtual display driver failed its integrity check (SHA-256 {got}, expected {}). \
             Nothing was installed; download Aether Setup again.",
            normalize_hex(expected)
        ));
    }
    Ok(())
}

/// Windows' thumbprint of a DER-encoded certificate (CryptoAPI's SHA-1 hash property). Fails if
/// the bytes are not a certificate.
pub fn cert_thumbprint(der: &[u8]) -> Result<String, String> {
    unsafe {
        let ctx = CertCreateCertificateContext(X509_ASN_ENCODING, der);
        if ctx.is_null() {
            return Err("ZakoVDD.cer is not a valid certificate".into());
        }
        let mut hash = [0u8; 20];
        let mut len = hash.len() as u32;
        let r = CertGetCertificateContextProperty(ctx, CERT_SHA1_HASH_PROP_ID, Some(hash.as_mut_ptr().cast()), &mut len);
        let _ = CertFreeCertificateContext(Some(ctx));
        r.map_err(|e| format!("read the certificate's thumbprint: {e}"))?;
        Ok(hex(&hash[..len as usize]))
    }
}

/// The certificate file must be the pinned one before it is trusted.
pub fn verify_cert_file(path: &Path) -> Result<(), String> {
    verify_cert_file_against(path, CERT_THUMBPRINT)
}

fn verify_cert_file_against(path: &Path, expected: &str) -> Result<(), String> {
    let der = std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let got = cert_thumbprint(&der)?;
    if got != normalize_hex(expected) {
        return Err(format!(
            "The virtual display driver's certificate is not the expected one (thumbprint {got}, expected {}). \
             It was not trusted and nothing was installed.",
            normalize_hex(expected)
        ));
    }
    Ok(())
}

fn open_machine_store(name: &str, write: bool) -> Option<HCERTSTORE> {
    let n = wide(name);
    let mut flags = CERT_OPEN_STORE_FLAGS(CERT_SYSTEM_STORE_LOCAL_MACHINE_ID << CERT_SYSTEM_STORE_LOCATION_SHIFT) | CERT_STORE_OPEN_EXISTING_FLAG;
    if !write {
        flags |= CERT_STORE_READONLY_FLAG;
    }
    unsafe { CertOpenStore(CERT_STORE_PROV_SYSTEM_W, CERT_QUERY_ENCODING_TYPE(0), None, flags, Some(n.as_ptr().cast())).ok() }
}

/// Run `f` on the certificate with `thumbprint` in the machine store `name`, if it is there.
fn with_store_cert<T>(name: &str, write: bool, thumbprint: &str, f: impl FnOnce(*mut CERT_CONTEXT) -> T) -> Option<T> {
    let hash = unhex(thumbprint);
    let store = open_machine_store(name, write)?;
    let blob = CRYPT_INTEGER_BLOB { cbData: hash.len() as u32, pbData: hash.as_ptr() as *mut u8 };
    let r = unsafe {
        let c = CertFindCertificateInStore(store, X509_ASN_ENCODING, 0, CERT_FIND_SHA1_HASH, Some(&blob as *const _ as *const _), None);
        if c.is_null() {
            None
        } else {
            Some(f(c))
        }
    };
    unsafe {
        let _ = CertCloseStore(Some(store), 0);
    }
    r
}

/// Is the certificate with `thumbprint` in the local machine store `name` ("Root", …)?
pub fn cert_in_machine_store(name: &str, thumbprint: &str) -> bool {
    with_store_cert(name, false, thumbprint, |c| unsafe {
        let _ = CertFreeCertificateContext(Some(c));
    })
    .is_some()
}

fn remove_from_machine_store(name: &str, thumbprint: &str) -> Result<(), String> {
    match with_store_cert(name, true, thumbprint, |c| unsafe { CertDeleteCertificateFromStore(c) }) {
        None => Ok(()), // already gone
        Some(r) => r.map_err(|e| format!("remove the certificate from {name}: {e}")),
    }
}

// MARK: what Aether added

/// What Aether's installer added for the virtual display, so an uninstall can remove exactly that.
#[derive(Default, Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ownership {
    /// Certificate stores ("Root", "TrustedPublisher") the Zako certificate was missing from
    /// until Aether added it.
    #[serde(default)]
    pub cert_stores: Vec<String>,
    /// Device instance ID of the adapter Aether created (`ROOT\DISPLAY\000n`).
    #[serde(default)]
    pub device: Option<String>,
    /// Published name (`oemNN.inf`) of the driver package Aether installed on that adapter.
    #[serde(default)]
    pub driver_inf: Option<String>,
    /// The driver settings path (VDDPATH) Aether set, when no other app had set one.
    #[serde(default)]
    pub vdd_path: Option<String>,
}

impl Ownership {
    pub fn is_empty(&self) -> bool {
        self.cert_stores.is_empty() && self.device.is_none() && self.driver_inf.is_none() && self.vdd_path.is_none()
    }

    pub fn load(path: &Path) -> Ownership {
        std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// Write it, or delete the file when there is nothing left to own.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if self.is_empty() {
            return match std::fs::remove_file(path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("remove {}: {e}", path.display())),
                _ => Ok(()),
            };
        }
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let json = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(path, json).map_err(|e| format!("write {}: {e}", path.display()))
    }

    /// Add what a later install took over. Nothing is ever dropped here: a reinstall that finds
    /// the certificate already present (because Aether added it last time) keeps owning it.
    pub fn merge(&mut self, more: Ownership) {
        for s in more.cert_stores {
            if !self.cert_stores.contains(&s) {
                self.cert_stores.push(s);
            }
        }
        self.device = more.device.or(self.device.take());
        self.driver_inf = more.driver_inf.or(self.driver_inf.take());
        self.vdd_path = more.vdd_path.or(self.vdd_path.take());
    }
}

/// `%ProgramData%\Aether\vdd-owned.json`: written by the elevated installer, read by the
/// uninstaller's window (not elevated) and its elevated worker alike.
pub fn ownership_file() -> PathBuf {
    crate::paths::program_data().unwrap_or_else(crate::paths::data_dir).join("vdd-owned.json")
}

/// Record one more thing Aether added, right away: an install that fails halfway still knows
/// what it changed. A record that can't be written never fails the install.
fn record(path: &Path, more: Ownership) {
    let mut o = Ownership::load(path);
    o.merge(more);
    if let Err(e) = o.save(path) {
        eprintln!("vdd: {e}");
    }
}

// MARK: devices

/// Instance IDs of every display adapter with our hardware ID (driver or not).
fn zako_devices() -> Vec<String> {
    let mut found = Vec::new();
    unsafe {
        let Ok(set) = SetupDiGetClassDevsW(Some(&GUID_DEVCLASS_DISPLAY), PCWSTR::null(), None, SETUP_DI_GET_CLASS_DEVS_FLAGS(0)) else {
            return found;
        };
        let mut i = 0;
        loop {
            let mut info = SP_DEVINFO_DATA { cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
            if SetupDiEnumDeviceInfo(set, i, &mut info).is_err() {
                break;
            }
            i += 1;
            let mut buf = [0u8; 1024];
            if SetupDiGetDeviceRegistryPropertyW(set, &info, SPDRP_HARDWAREID, None, Some(&mut buf), None).is_ok() {
                let w: Vec<u16> = buf.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                if String::from_utf16_lossy(&w).split('\0').any(|id| id.eq_ignore_ascii_case(HWID)) {
                    if let Some(id) = instance_id(set, &info) {
                        found.push(id);
                    }
                }
            }
        }
        let _ = SetupDiDestroyDeviceInfoList(set);
    }
    found
}

/// Is there already a display adapter node with our hardware ID (driver or not)?
fn device_node_exists() -> bool {
    !zako_devices().is_empty()
}

unsafe fn instance_id(set: HDEVINFO, info: &SP_DEVINFO_DATA) -> Option<String> {
    let mut buf = [0u16; 512];
    let mut need = 0u32;
    SetupDiGetDeviceInstanceIdW(set, info, Some(&mut buf), Some(&mut need)).ok()?;
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..n]))
}

/// Create the adapter; returns its device instance ID.
fn create_device_node() -> Result<String, String> {
    unsafe {
        let set = SetupDiCreateDeviceInfoList(Some(&GUID_DEVCLASS_DISPLAY), None).map_err(|e| format!("device list: {e}"))?;
        let r = (|| {
            let mut info = SP_DEVINFO_DATA { cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
            SetupDiCreateDeviceInfoW(set, w!("Display"), &GUID_DEVCLASS_DISPLAY, PCWSTR::null(), None, DICD_GENERATE_ID, Some(&mut info))
                .map_err(|e| format!("create display adapter: {e}"))?;
            // REG_MULTI_SZ: the ID, then an empty string.
            let ids: Vec<u8> = wide(HWID).into_iter().chain(Some(0)).flat_map(u16::to_le_bytes).collect();
            SetupDiSetDeviceRegistryPropertyW(set, &mut info, SPDRP_HARDWAREID, Some(&ids)).map_err(|e| format!("set hardware ID: {e}"))?;
            SetupDiCallClassInstaller(DIF_REGISTERDEVICE, set, Some(&info)).map_err(|e| format!("register display adapter: {e}"))?;
            instance_id(set, &info).ok_or_else(|| "read the new adapter's ID".to_string())
        })();
        let _ = SetupDiDestroyDeviceInfoList(set);
        r
    }
}

/// Open one device by instance ID and run `f` on it.
fn with_device<T>(id: &str, f: impl FnOnce(HDEVINFO, &SP_DEVINFO_DATA) -> T) -> Option<T> {
    unsafe {
        let set = SetupDiCreateDeviceInfoList(None, None).ok()?;
        let mut info = SP_DEVINFO_DATA { cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
        let idw = wide(id);
        let r = if SetupDiOpenDeviceInfoW(set, PCWSTR(idw.as_ptr()), None, 0, Some(&mut info)).is_ok() { Some(f(set, &info)) } else { None };
        let _ = SetupDiDestroyDeviceInfoList(set);
        r
    }
}

/// The published INF (`oemNN.inf`) of the driver installed on device `id`.
fn driver_inf_of(id: &str) -> Option<String> {
    with_device(id, |set, info| unsafe {
        let key = SetupDiOpenDevRegKey(set, info, DICS_FLAG_GLOBAL.0, 0, DIREG_DRV, KEY_READ.0).ok()?;
        let s = reg_string(key, w!("InfPath"));
        let _ = RegCloseKey(key);
        s
    })
    .flatten()
}

fn reg_string(key: HKEY, value: PCWSTR) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    unsafe {
        RegGetValueW(key, PCWSTR::null(), value, RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND, None, Some(buf.as_mut_ptr().cast()), Some(&mut len))
            .ok()
            .ok()?;
    }
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..n]))
}

/// Is VDDPATH set at all (any type), as `reg query` checked before?
fn vdd_path_exists() -> bool {
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, SETTINGS_KEY, None, KEY_READ, &mut key).is_err() {
            return false;
        }
        let r = RegGetValueW(key, PCWSTR::null(), w!("VDDPATH"), RRF_RT_ANY | RRF_NOEXPAND, None, None, None).is_ok();
        let _ = RegCloseKey(key);
        r
    }
}

fn vdd_path_setting() -> Option<String> {
    unsafe {
        let mut key = HKEY::default();
        RegOpenKeyExW(HKEY_LOCAL_MACHINE, SETTINGS_KEY, None, KEY_READ, &mut key).ok().ok()?;
        let s = reg_string(key, w!("VDDPATH"));
        let _ = RegCloseKey(key);
        s
    }
}

// MARK: install

/// Install the driver unpacked in `dir` (ZakoVDD.inf, .cat, .dll, .cer, vdd_settings.xml).
/// `config` becomes the driver's settings folder unless another app (Sunshine) already set one.
/// What this adds is recorded in [`ownership_file`].
pub fn install(dir: &Path, config: &Path) -> Result<(), String> {
    install_recording(dir, config, &ownership_file())
}

fn install_recording(dir: &Path, config: &Path, owned: &Path) -> Result<(), String> {
    let cer = dir.join("ZakoVDD.cer");
    let inf = dir.join("ZakoVDD.inf");
    let missing: Vec<&str> = [("ZakoVDD.cer", &cer), ("ZakoVDD.inf", &inf)].iter().filter(|(_, p)| !p.exists()).map(|(n, _)| *n).collect();
    if !missing.is_empty() {
        return Err(format!("driver files missing in {}: {}", dir.display(), missing.join(", ")));
    }
    // Pinned certificate, before it is trusted anywhere.
    verify_cert_file(&cer)?;

    let cer_s = cer.to_string_lossy().into_owned();
    for store in STORES {
        let had = cert_in_machine_store(store, CERT_THUMBPRINT);
        run("certutil.exe", &["-f", "-addstore", store, &cer_s])?;
        if !had {
            record(owned, Ownership { cert_stores: vec![store.into()], ..Default::default() });
        }
    }

    // Settings folder (where the driver reads vdd_settings.xml and Aether serves its EDIDs).
    if !vdd_path_exists() {
        std::fs::create_dir_all(config).map_err(|e| format!("create {}: {e}", config.display()))?;
        let settings = config.join("vdd_settings.xml");
        if !settings.exists() {
            std::fs::copy(dir.join("vdd_settings.xml"), &settings).map_err(|e| format!("copy settings: {e}"))?;
        }
        let path = config.to_string_lossy().into_owned();
        run("reg.exe", &["add", "HKLM\\SOFTWARE\\ZakoTech\\ZakoDisplayAdapter", "/v", "VDDPATH", "/t", "REG_SZ", "/d", &path, "/f"])?;
        record(owned, Ownership { vdd_path: Some(path), ..Default::default() });
    }

    let created = if device_node_exists() {
        None
    } else {
        let id = create_device_node()?;
        record(owned, Ownership { device: Some(id.clone()), ..Default::default() });
        Some(id)
    };
    let inf_w = wide(&inf.to_string_lossy());
    let hwid_w = wide(HWID);
    let mut reboot = BOOL(0);
    unsafe {
        UpdateDriverForPlugAndPlayDevicesW(None, PCWSTR(hwid_w.as_ptr()), PCWSTR(inf_w.as_ptr()), INSTALLFLAG_FORCE, Some(&mut reboot))
            .map_err(|e| format!("install the display driver: {e}"))?;
    }
    // The driver package counts as Aether's only on an adapter Aether created.
    if let Some(inf) = created.as_deref().and_then(driver_inf_of) {
        record(owned, Ownership { driver_inf: Some(inf), ..Default::default() });
    }
    Ok(())
}

// MARK: uninstall (opt-in)

/// Is `name` a published driver INF (`oem<digits>.inf`) whose content is Zako's? Published
/// names are reused once a package is gone, so a recorded name is checked before deleting.
fn is_zako_published_inf(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let digits = lower.strip_prefix("oem").and_then(|r| r.strip_suffix(".inf"));
    if !digits.is_some_and(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit())) {
        return false;
    }
    let mut windir = [0u16; 260];
    let n = unsafe { windows::Win32::System::SystemInformation::GetWindowsDirectoryW(Some(&mut windir)) } as usize;
    if n == 0 || n >= windir.len() {
        return false;
    }
    let path = Path::new(&String::from_utf16_lossy(&windir[..n])).join("INF").join(&lower);
    let Ok(bytes) = std::fs::read(&path) else { return false };
    inf_mentions_zako(&bytes)
}

/// INF text (ANSI/UTF-8 or UTF-16LE) that names the Zako driver.
fn inf_mentions_zako(bytes: &[u8]) -> bool {
    let text = if bytes.starts_with(&[0xFF, 0xFE]) {
        let w: Vec<u16> = bytes[2..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&w)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    };
    text.to_ascii_lowercase().contains("zakovdd")
}

/// Remove what [`install`] recorded, and only that. Kept (and reported) instead:
/// - the driver package while any device still uses it (pnputil refuses without /force, and
///   Aether never forces it);
/// - the certificate and the settings path while any Zako adapter remains (another app's).
/// Returns a short summary for the progress window.
pub fn remove_owned() -> Result<String, String> {
    remove_owned_at(&ownership_file())
}

fn remove_owned_at(path: &Path) -> Result<String, String> {
    let mut o = Ownership::load(path);
    if o.is_empty() {
        return Ok("nothing Aether installed".into());
    }
    let mut done = Vec::new();
    let mut kept = Vec::new();

    if let Some(id) = o.device.clone() {
        // Only the adapter Aether created, and only if it is still a Zako adapter.
        if zako_devices().iter().any(|d| d.eq_ignore_ascii_case(&id)) {
            let r = with_device(&id, |set, info| unsafe { SetupDiCallClassInstaller(DIF_REMOVE, set, Some(info)) });
            match r {
                Some(Ok(())) => {
                    done.push("adapter");
                    o.device = None;
                }
                Some(Err(e)) => kept.push(format!("adapter ({e})")),
                None => o.device = None,
            }
        } else {
            o.device = None; // already gone
        }
    }

    if let Some(inf) = o.driver_inf.clone() {
        if !is_zako_published_inf(&inf) {
            o.driver_inf = None; // gone, or the name now belongs to another driver
        } else if run("pnputil.exe", &["/delete-driver", &inf]).is_ok() {
            done.push("driver");
            o.driver_inf = None;
        } else {
            kept.push("driver (still in use)".into());
        }
    }

    // Certificate and settings path: only once no Zako adapter is left on the PC.
    let others = !zako_devices().is_empty();
    if others && (!o.cert_stores.is_empty() || o.vdd_path.is_some()) {
        kept.push("certificate and settings (another Zako display adapter is still installed)".into());
    } else {
        let mut left = Vec::new();
        let had_certs = !o.cert_stores.is_empty();
        for store in std::mem::take(&mut o.cert_stores) {
            match remove_from_machine_store(&store, CERT_THUMBPRINT) {
                Ok(()) => {}
                Err(e) => {
                    kept.push(e);
                    left.push(store);
                }
            }
        }
        if had_certs && left.is_empty() {
            done.push("certificate");
        }
        o.cert_stores = left;
        if let Some(p) = o.vdd_path.take() {
            // Only if it still says what Aether wrote.
            if vdd_path_setting().as_deref().is_some_and(|cur| cur.eq_ignore_ascii_case(&p)) {
                let _ = run("reg.exe", &["delete", "HKLM\\SOFTWARE\\ZakoTech\\ZakoDisplayAdapter", "/v", "VDDPATH", "/f"]);
            }
        }
    }
    o.save(path)?;
    let mut s = if done.is_empty() { "nothing removed".to_string() } else { format!("removed {}", done.join(", ")) };
    if !kept.is_empty() {
        s += &format!("; kept {}", kept.join("; "));
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("aether-vdd-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    const MS_ROOT_2011: &str = "8F43288AD272F3103B6FB1428485EA3014C0BCFE";

    /// A real certificate that is not Zako's: Microsoft Root Certificate Authority 2011, read
    /// from this machine's Root store (present on every Windows 10/11 PC).
    fn other_cert() -> Vec<u8> {
        with_store_cert("Root", false, MS_ROOT_2011, |c| unsafe {
            let der = std::slice::from_raw_parts((*c).pbCertEncoded, (*c).cbCertEncoded as usize).to_vec();
            let _ = CertFreeCertificateContext(Some(c));
            der
        })
        .expect("Microsoft Root Certificate Authority 2011 in the Root store")
    }

    fn bundled_zip() -> Vec<u8> {
        std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../installer/assets/zakovdd-0.18.2.zip")).unwrap()
    }

    fn find(dir: &Path, name: &str) -> Option<PathBuf> {
        for e in std::fs::read_dir(dir).ok()?.flatten() {
            let p = e.path();
            if p.is_dir() {
                if let Some(f) = find(&p, name) {
                    return Some(f);
                }
            } else if p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(name)) {
                return Some(p);
            }
        }
        None
    }

    /// The real ZakoVDD.cer, unpacked from the bundled release.
    fn zako_cert_file() -> PathBuf {
        let d = temp("unzip");
        let zip = d.join("z.zip");
        std::fs::write(&zip, bundled_zip()).unwrap();
        let ok = std::process::Command::new(crate::sys::system32_exe("tar.exe")).arg("-xf").arg(&zip).arg("-C").arg(&d).status().unwrap().success();
        assert!(ok, "tar");
        find(&d, "ZakoVDD.cer").expect("ZakoVDD.cer in the release")
    }

    #[test]
    fn sha256_known_answer() {
        // FIPS 180-2 test vector.
        assert_eq!(sha256_hex(b"abc").unwrap(), "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD");
    }

    #[test]
    fn zip_hash_matches_and_mismatches() {
        let data = b"pretend zip";
        let good = sha256_hex(data).unwrap();
        assert!(verify_zip_against(data, &good).is_ok());
        assert!(verify_zip_against(data, &good.to_lowercase()).is_ok(), "case doesn't matter");
        let mut modified = data.to_vec();
        modified[0] ^= 1;
        let e = verify_zip_against(&modified, &good).unwrap_err();
        assert!(e.contains("integrity check"), "{e}");
        assert!(verify_zip(data).is_err(), "only the pinned release passes");
    }

    #[test]
    fn bundled_zip_passes_and_a_modified_copy_fails() {
        let zip = bundled_zip();
        assert!(verify_zip(&zip).is_ok());
        let mut bad = zip.clone();
        let mid = bad.len() / 2;
        bad[mid] ^= 0x40;
        assert!(verify_zip(&bad).unwrap_err().contains("integrity check"));
        assert!(verify_zip(&zip[..zip.len() - 1]).is_err(), "truncated");
    }

    #[test]
    fn pinned_zako_certificate_verifies() {
        let f = zako_cert_file();
        assert_eq!(cert_thumbprint(&std::fs::read(&f).unwrap()).unwrap(), CERT_THUMBPRINT);
        assert!(verify_cert_file(&f).is_ok());
        // Microsoft's root has the thumbprint Windows shows for it.
        assert_eq!(cert_thumbprint(&other_cert()).unwrap(), MS_ROOT_2011);
        let t = MS_ROOT_2011;
        let d = temp("cert-ok");
        let f = d.join("ZakoVDD.cer");
        std::fs::write(&f, other_cert()).unwrap();
        assert!(verify_cert_file_against(&f, t).is_ok());
        // Spaced, lower-case thumbprints (as certmgr shows them) compare equal.
        let spaced: String = t.to_lowercase().chars().collect::<Vec<_>>().chunks(2).map(|c| c.iter().collect::<String>()).collect::<Vec<_>>().join(" ");
        assert!(verify_cert_file_against(&f, &spaced).is_ok());
    }

    #[test]
    fn mismatched_thumbprint_is_refused() {
        let d = temp("cert-bad");
        let f = d.join("ZakoVDD.cer");
        std::fs::write(&f, other_cert()).unwrap();
        let e = verify_cert_file(&f).unwrap_err();
        assert!(e.contains("not the expected one"), "{e}");
    }

    #[test]
    fn garbage_is_not_a_certificate() {
        assert!(cert_thumbprint(b"not a certificate").is_err());
        let d = temp("cert-garbage");
        let f = d.join("ZakoVDD.cer");
        std::fs::write(&f, b"-----BEGIN NOTHING-----").unwrap();
        assert!(verify_cert_file(&f).is_err());
    }

    #[test]
    fn missing_files_stop_before_any_change() {
        let d = temp("missing");
        let owned = d.join("owned.json");
        let e = install_recording(&d, &d.join("cfg"), &owned).unwrap_err();
        assert!(e.contains("ZakoVDD.cer") && e.contains("ZakoVDD.inf"), "{e}");
        // Only the INF missing.
        std::fs::write(d.join("ZakoVDD.cer"), other_cert()).unwrap();
        let e = install_recording(&d, &d.join("cfg"), &owned).unwrap_err();
        assert!(e.contains("ZakoVDD.inf") && !e.contains("ZakoVDD.cer"), "{e}");
        assert!(!owned.exists(), "nothing recorded");
    }

    #[test]
    fn wrong_certificate_stops_before_any_change() {
        // Files present, certificate not the pinned one: refused before certutil runs.
        let d = temp("wrongcert");
        std::fs::write(d.join("ZakoVDD.cer"), other_cert()).unwrap();
        std::fs::write(d.join("ZakoVDD.inf"), b"; inf").unwrap();
        let owned = d.join("owned.json");
        let e = install_recording(&d, &d.join("cfg"), &owned).unwrap_err();
        assert!(e.contains("not the expected one"), "{e}");
        assert!(!owned.exists() && !d.join("cfg").exists(), "nothing changed");
    }

    #[test]
    fn store_lookup() {
        // Microsoft Root Certificate Authority 2011: in every Windows 10/11 machine Root store.
        assert!(cert_in_machine_store("Root", "8F43288AD272F3103B6FB1428485EA3014C0BCFE"));
        assert!(!cert_in_machine_store("Root", "0000000000000000000000000000000000000000"));
    }

    #[test]
    fn ownership_merges_and_never_forgets() {
        let d = temp("own");
        let f = d.join("owned.json");
        assert!(Ownership::load(&f).is_empty());
        record(&f, Ownership { cert_stores: vec!["Root".into()], ..Default::default() });
        record(&f, Ownership { device: Some("ROOT\\DISPLAY\\0001".into()), ..Default::default() });
        // A reinstall that adds nothing keeps what was recorded.
        record(&f, Ownership::default());
        let o = Ownership::load(&f);
        assert_eq!(o.cert_stores, vec!["Root".to_string()]);
        assert_eq!(o.device.as_deref(), Some("ROOT\\DISPLAY\\0001"));
        // Saving an empty record deletes the file.
        Ownership::default().save(&f).unwrap();
        assert!(!f.exists());
    }

    #[test]
    fn uninstall_with_no_record_touches_nothing() {
        let d = temp("noown");
        let f = d.join("owned.json");
        assert_eq!(remove_owned_at(&f).unwrap(), "nothing Aether installed");
        assert!(!f.exists());
    }

    #[test]
    fn uninstall_skips_what_is_already_gone() {
        // Recorded adapter and driver that no longer exist: dropped from the record, nothing
        // else touched. (No certificate or settings path recorded, so none are removed.)
        let d = temp("gone");
        let f = d.join("owned.json");
        Ownership { device: Some("ROOT\\DISPLAY\\9999".into()), driver_inf: Some("oem99999.inf".into()), ..Default::default() }.save(&f).unwrap();
        let s = remove_owned_at(&f).unwrap();
        assert!(s.starts_with("nothing removed") || s.contains("certificate"), "{s}");
        assert!(!f.exists(), "record cleared");
    }

    #[test]
    fn published_inf_names() {
        assert!(!is_zako_published_inf("zakovdd.inf"));
        assert!(!is_zako_published_inf("oem.inf"));
        assert!(!is_zako_published_inf("oem12a.inf"));
        assert!(!is_zako_published_inf("..\\oem1.inf"));
        assert!(inf_mentions_zako(b"[Version]\r\nSignature=\"$Windows NT$\"\r\n; ZakoVDD"));
        let utf16: Vec<u8> = [0xFF, 0xFE].into_iter().chain("CatalogFile=ZakoVDD.cat".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert!(inf_mentions_zako(&utf16));
        assert!(!inf_mentions_zako(b"[Version]\r\nProvider=Someone Else"));
    }
}
