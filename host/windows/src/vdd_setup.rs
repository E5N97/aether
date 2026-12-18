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
//! Ownership: [`install`] records (see [`RecordKey`]) exactly what it added (each certificate
//! store it was missing from, the adapter it created, the driver package on that adapter, the
//! settings path it set). [`remove_owned`] (Setup's opt-in "Also remove the virtual display")
//! removes only those, and keeps anything another app may still rely on.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Devices::Properties::{DEVPKEY_Device_FirstInstallDate, DEVPROPTYPE, DEVPROP_TYPE_FILETIME};
use windows::Win32::Foundation::DEVPROPKEY;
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

/// The adapter Aether created: its instance ID and when its driver was first installed. Instance
/// IDs are reused (`ROOT\DISPLAY\0000` again once the first is gone), so both must match before
/// uninstall touches an adapter.
#[derive(Default, Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OwnedDevice {
    pub id: String,
    /// DEVPKEY_Device_FirstInstallDate (FILETIME). Without it the adapter is never removed.
    #[serde(default)]
    pub first_install: Option<u64>,
}

/// What Aether's installer added for the virtual display, so an uninstall can remove exactly that.
#[derive(Default, Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ownership {
    /// Certificate stores ("Root", "TrustedPublisher") the Zako certificate was missing from
    /// until Aether added it.
    #[serde(default)]
    pub cert_stores: Vec<String>,
    #[serde(default)]
    pub device: Option<OwnedDevice>,
    /// Published name (`oemNN.inf`) of the driver package Aether installed on its adapter.
    #[serde(default)]
    pub driver_inf: Option<String>,
    /// The driver settings path (VDDPATH) Aether set, when no other app had set one.
    #[serde(default)]
    pub vdd_path: Option<String>,
}

fn is_root_display_id(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    lower.strip_prefix("root\\display\\").is_some_and(|n| !n.is_empty() && n.len() <= 8 && n.chars().all(|c| c.is_ascii_digit()))
}

fn is_published_inf_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.strip_prefix("oem").and_then(|r| r.strip_suffix(".inf")).is_some_and(|d| !d.is_empty() && d.len() <= 6 && d.chars().all(|c| c.is_ascii_digit()))
}

impl Ownership {
    pub fn is_empty(&self) -> bool {
        self.cert_stores.is_empty() && self.device.is_none() && self.driver_inf.is_none() && self.vdd_path.is_none()
    }

    /// Add what a later install took over. Nothing is ever dropped here: a reinstall that finds
    /// the certificate already present (because Aether added it last time) keeps owning it.
    pub fn merge(&mut self, more: Ownership) {
        for s in more.cert_stores {
            if !self.cert_stores.iter().any(|k| k.eq_ignore_ascii_case(&s)) {
                self.cert_stores.push(s);
            }
        }
        self.device = more.device.or(self.device.take());
        self.driver_inf = more.driver_inf.or(self.driver_inf.take());
        self.vdd_path = more.vdd_path.or(self.vdd_path.take());
    }

    /// Only entries Aether could have written survive: the two certificate stores, a
    /// root-enumerated display adapter ID, a published INF name, and Aether's own settings folder.
    /// Anything else in the record (corruption, tampering) is dropped, never acted on.
    pub fn sanitized(self, expected_vdd_path: &Path) -> Ownership {
        let mut stores: Vec<String> = Vec::new();
        for s in self.cert_stores {
            if let Some(k) = STORES.iter().find(|k| k.eq_ignore_ascii_case(&s)) {
                if !stores.iter().any(|x| x == k) {
                    stores.push((*k).to_string());
                }
            }
        }
        let expected = expected_vdd_path.to_string_lossy();
        Ownership {
            cert_stores: stores,
            device: self.device.filter(|d| is_root_display_id(&d.id)),
            driver_inf: self.driver_inf.filter(|i| is_published_inf_name(i)),
            vdd_path: self.vdd_path.filter(|p| p.eq_ignore_ascii_case(&expected)),
        }
    }
}

/// Where the record lives: one REG_SZ value (JSON) under HKLM\SOFTWARE\Aether\VirtualDisplay.
/// HKLM\SOFTWARE lets standard users read but never create or change keys, so only an
/// administrator or SYSTEM can write it; and a single registry value is replaced atomically, so
/// an interrupted install or uninstall leaves either the old record or the new one.
pub struct RecordKey {
    root: HKEY,
    path: String,
}

const RECORD_VALUE: PCWSTR = w!("Owned");
/// A real record is a few hundred bytes: anything larger is not Aether's and is ignored.
const RECORD_MAX_BYTES: usize = 8 * 1024;

impl RecordKey {
    pub fn machine() -> RecordKey {
        RecordKey { root: HKEY_LOCAL_MACHINE, path: "SOFTWARE\\Aether\\VirtualDisplay".into() }
    }

    /// The raw record (unvalidated); empty when absent, too large or not valid JSON.
    fn load(&self) -> Ownership {
        let path = wide(&self.path);
        let mut buf = vec![0u16; RECORD_MAX_BYTES / 2];
        let mut len = (buf.len() * 2) as u32;
        let r = unsafe {
            RegGetValueW(self.root, PCWSTR(path.as_ptr()), RECORD_VALUE, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut len))
        };
        if r.is_err() {
            return Ownership::default(); // absent, wrong type, or larger than any real record
        }
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        serde_json::from_str(&String::from_utf16_lossy(&buf[..n])).unwrap_or_default()
    }

    /// Replace the record, or delete it (and an empty parent key) when nothing is owned.
    fn save(&self, o: &Ownership) -> Result<(), String> {
        let path = wide(&self.path);
        unsafe {
            if o.is_empty() {
                let _ = RegDeleteTreeW(self.root, PCWSTR(path.as_ptr()));
                let _ = RegDeleteKeyW(self.root, PCWSTR(path.as_ptr()));
                if let Some((parent, _)) = self.path.rsplit_once('\\') {
                    delete_if_empty(self.root, parent);
                }
                return Ok(());
            }
            let mut key = HKEY::default();
            RegCreateKeyExW(self.root, PCWSTR(path.as_ptr()), None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, None, &mut key, None)
                .ok()
                .map_err(|e| format!("open the virtual display record: {e}"))?;
            let json: Vec<u8> = wide(&serde_json::to_string(o).map_err(|e| e.to_string())?).into_iter().flat_map(u16::to_le_bytes).collect();
            let r = RegSetValueExW(key, RECORD_VALUE, None, REG_SZ, Some(&json)).ok();
            let _ = RegCloseKey(key);
            r.map_err(|e| format!("write the virtual display record: {e}"))
        }
    }

    fn update(&self, more: Ownership) {
        let mut o = self.load();
        o.merge(more);
        // A record that can't be written never fails the install.
        if let Err(e) = self.save(&o) {
            eprintln!("vdd: {e}");
        }
    }
}

unsafe fn delete_if_empty(root: HKEY, path: &str) {
    let p = wide(path);
    let mut key = HKEY::default();
    if RegOpenKeyExW(root, PCWSTR(p.as_ptr()), None, KEY_READ, &mut key).is_err() {
        return;
    }
    let (mut subkeys, mut values) = (0u32, 0u32);
    let ok = RegQueryInfoKeyW(key, None, None, None, Some(&mut subkeys), None, None, Some(&mut values), None, None, None, None).is_ok();
    let _ = RegCloseKey(key);
    if ok && subkeys == 0 && values == 0 {
        let _ = RegDeleteKeyW(root, PCWSTR(p.as_ptr()));
    }
}

/// `%ProgramData%\Aether\vdd`: the settings folder Aether points the driver at (VDDPATH).
pub fn config_dir() -> PathBuf {
    crate::paths::data_dir().join("vdd")
}

/// Create Aether's driver settings folder with the release's vdd_settings.xml, keeping any
/// settings file already there.
fn restore_config(dir: &Path, config: &Path) -> Result<(), String> {
    std::fs::create_dir_all(config).map_err(|e| format!("create {}: {e}", config.display()))?;
    let settings = config.join("vdd_settings.xml");
    if !settings.exists() {
        std::fs::copy(dir.join("vdd_settings.xml"), &settings).map_err(|e| format!("copy settings: {e}"))?;
    }
    Ok(())
}

/// The driver points at Aether's settings folder but its vdd_settings.xml is gone (Aether 1.0's
/// uninstall with "remove data" deleted the folder and left the path set). The driver then runs
/// on defaults and the host can't name the monitor after the device.
pub fn config_missing() -> bool {
    let config = config_dir();
    vdd_path_setting().is_some_and(|p| p.eq_ignore_ascii_case(&config.to_string_lossy())) && !config.join("vdd_settings.xml").exists()
}

/// Put Aether's settings folder back from the driver release unpacked in `dir`.
pub fn repair_config(dir: &Path) -> Result<(), String> {
    restore_config(dir, &config_dir())
}

/// What Aether installed, as uninstall will see it (validated).
pub fn owned() -> Ownership {
    RecordKey::machine().load().sanitized(&config_dir())
}

// MARK: the PC

/// A Zako display adapter on this PC.
#[derive(Debug, Clone, PartialEq)]
pub struct Adapter {
    pub id: String,
    pub first_install: Option<u64>,
}

/// Everything install and uninstall do to the PC, behind one interface: [`Machine`] is the real
/// PC; the tests drive the same install and uninstall logic against a simulated one.
trait System {
    fn zako_adapters(&self) -> Vec<Adapter>;
    fn cert_in_store(&self, store: &str) -> bool;
    fn add_cert(&mut self, store: &str, cer: &Path) -> Result<(), String>;
    fn remove_cert(&mut self, store: &str) -> Result<(), String>;
    /// VDDPATH as text; `exists` is true for any value type.
    fn vdd_path(&self) -> (bool, Option<String>);
    fn set_vdd_path(&mut self, path: &str) -> Result<(), String>;
    fn remove_vdd_path(&mut self) -> Result<(), String>;
    fn create_adapter(&mut self) -> Result<String, String>;
    fn install_driver(&mut self, inf: &Path) -> Result<(), String>;
    fn driver_inf_of(&self, id: &str) -> Option<String>;
    fn remove_adapter(&mut self, id: &str) -> Result<(), String>;
    /// Does published INF `name` exist and belong to the Zako driver?
    fn inf_is_zako(&self, name: &str) -> bool;
    /// Delete a driver package; refused while any device uses it (never forced).
    fn delete_driver(&mut self, name: &str) -> Result<(), String>;
}

struct Machine;

impl System for Machine {
    fn zako_adapters(&self) -> Vec<Adapter> {
        zako_adapters()
    }
    fn cert_in_store(&self, store: &str) -> bool {
        cert_in_machine_store(store, CERT_THUMBPRINT)
    }
    fn add_cert(&mut self, store: &str, cer: &Path) -> Result<(), String> {
        run("certutil.exe", &["-f", "-addstore", store, &cer.to_string_lossy()])
    }
    fn remove_cert(&mut self, store: &str) -> Result<(), String> {
        remove_from_machine_store(store, CERT_THUMBPRINT)
    }
    fn vdd_path(&self) -> (bool, Option<String>) {
        (vdd_path_exists(), vdd_path_setting())
    }
    fn set_vdd_path(&mut self, path: &str) -> Result<(), String> {
        run("reg.exe", &["add", "HKLM\\SOFTWARE\\ZakoTech\\ZakoDisplayAdapter", "/v", "VDDPATH", "/t", "REG_SZ", "/d", path, "/f"])
    }
    fn remove_vdd_path(&mut self) -> Result<(), String> {
        run("reg.exe", &["delete", "HKLM\\SOFTWARE\\ZakoTech\\ZakoDisplayAdapter", "/v", "VDDPATH", "/f"])
    }
    fn create_adapter(&mut self) -> Result<String, String> {
        create_device_node()
    }
    fn install_driver(&mut self, inf: &Path) -> Result<(), String> {
        let inf_w = wide(&inf.to_string_lossy());
        let hwid_w = wide(HWID);
        let mut reboot = BOOL(0);
        unsafe {
            UpdateDriverForPlugAndPlayDevicesW(None, PCWSTR(hwid_w.as_ptr()), PCWSTR(inf_w.as_ptr()), INSTALLFLAG_FORCE, Some(&mut reboot))
                .map_err(|e| format!("install the display driver: {e}"))
        }
    }
    fn driver_inf_of(&self, id: &str) -> Option<String> {
        driver_inf_of(id)
    }
    fn remove_adapter(&mut self, id: &str) -> Result<(), String> {
        match with_device(id, |set, info| unsafe { SetupDiCallClassInstaller(DIF_REMOVE, set, Some(info)) }) {
            Some(r) => r.map_err(|e| format!("remove the display adapter: {e}")),
            None => Ok(()), // already gone
        }
    }
    fn inf_is_zako(&self, name: &str) -> bool {
        is_zako_published_inf(name)
    }
    fn delete_driver(&mut self, name: &str) -> Result<(), String> {
        run("pnputil.exe", &["/delete-driver", name])
    }
}

/// Every display adapter with our hardware ID (driver or not).
fn zako_adapters() -> Vec<Adapter> {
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
                        found.push(Adapter { id, first_install: device_filetime(set, &info, &DEVPKEY_Device_FirstInstallDate) });
                    }
                }
            }
        }
        let _ = SetupDiDestroyDeviceInfoList(set);
    }
    found
}

unsafe fn device_filetime(set: HDEVINFO, info: &SP_DEVINFO_DATA, key: &DEVPROPKEY) -> Option<u64> {
    let mut ty = DEVPROPTYPE::default();
    let mut buf = [0u8; 8];
    let mut need = 0u32;
    SetupDiGetDevicePropertyW(set, info, key, &mut ty, Some(&mut buf), Some(&mut need), 0).ok()?;
    (ty == DEVPROP_TYPE_FILETIME && need == 8).then(|| u64::from_le_bytes(buf))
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
/// What this adds is recorded (see [`RecordKey`]).
pub fn install(dir: &Path, config: &Path) -> Result<(), String> {
    install_with(&mut Machine, &RecordKey::machine(), dir, config)
}

fn install_with(sys: &mut impl System, rec: &RecordKey, dir: &Path, config: &Path) -> Result<(), String> {
    let cer = dir.join("ZakoVDD.cer");
    let inf = dir.join("ZakoVDD.inf");
    let missing: Vec<&str> = [("ZakoVDD.cer", &cer), ("ZakoVDD.inf", &inf)].iter().filter(|(_, p)| !p.exists()).map(|(n, _)| *n).collect();
    if !missing.is_empty() {
        return Err(format!("driver files missing in {}: {}", dir.display(), missing.join(", ")));
    }
    // Pinned certificate, before it is trusted anywhere.
    verify_cert_file(&cer)?;

    // Each step is recorded as soon as it is done: an install that fails halfway still knows
    // what it changed.
    for store in STORES {
        let had = sys.cert_in_store(store);
        sys.add_cert(store, &cer)?;
        if !had {
            rec.update(Ownership { cert_stores: vec![store.into()], ..Default::default() });
        }
    }

    // Settings folder (where the driver reads vdd_settings.xml and Aether serves its EDIDs).
    let (exists, current) = sys.vdd_path();
    if !exists {
        restore_config(dir, config)?;
        let path = config.to_string_lossy().into_owned();
        sys.set_vdd_path(&path)?;
        rec.update(Ownership { vdd_path: Some(path), ..Default::default() });
    } else if current.is_some_and(|c| c.eq_ignore_ascii_case(&config.to_string_lossy())) {
        // Already Aether's folder (an earlier install set it): make sure it's still there.
        restore_config(dir, config)?;
    }

    let adapters = sys.zako_adapters();
    // An earlier install that stopped before the driver went on left Aether's adapter bare:
    // carry on with that one (still Aether's) rather than treating it as another app's.
    let bare_ours = rec.load().sanitized(config).device.filter(|d| d.first_install.is_none()).and_then(|d| {
        adapters.iter().find(|a| a.id.eq_ignore_ascii_case(&d.id) && a.first_install.is_none()).map(|a| a.id.clone())
    });
    let created = if adapters.is_empty() {
        let id = sys.create_adapter()?;
        rec.update(Ownership { device: Some(OwnedDevice { id: id.clone(), first_install: None }), ..Default::default() });
        Some(id)
    } else if bare_ours.is_some() {
        bare_ours
    } else {
        None
    };
    sys.install_driver(&inf)?;
    // The adapter's identity (first driver install time) exists only now. The driver package
    // counts as Aether's only on an adapter Aether created.
    if let Some(id) = created {
        let first_install = sys.zako_adapters().into_iter().find(|a| a.id.eq_ignore_ascii_case(&id)).and_then(|a| a.first_install);
        rec.update(Ownership {
            device: Some(OwnedDevice { id: id.clone(), first_install }),
            driver_inf: sys.driver_inf_of(&id),
            ..Default::default()
        });
    }
    Ok(())
}

// MARK: uninstall (opt-in)

/// Is `name` a published driver INF (`oem<digits>.inf`) whose content is Zako's? Published
/// names are reused once a package is gone, so a recorded name is checked before deleting.
fn is_zako_published_inf(name: &str) -> bool {
    if !is_published_inf_name(name) {
        return false;
    }
    let mut windir = [0u16; 260];
    let n = unsafe { windows::Win32::System::SystemInformation::GetWindowsDirectoryW(Some(&mut windir)) } as usize;
    if n == 0 || n >= windir.len() {
        return false;
    }
    let path = Path::new(&String::from_utf16_lossy(&windir[..n])).join("INF").join(name.to_ascii_lowercase());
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

/// Remove what [`install`] recorded, and only that:
/// - nothing at all if another app has pointed the driver at its own settings (VDDPATH no longer
///   Aether's folder): that app uses the driver;
/// - the adapter only if both its ID and its first-install time match the record;
/// - the driver package only if it is still Zako's, and never forced (Windows refuses while any
///   device uses it);
/// - the certificate and settings path only once no Zako adapter is left on the PC.
///
/// The record is updated after every step, so an interrupted uninstall can be run again.
/// Returns a short summary for the progress window.
pub fn remove_owned() -> Result<String, String> {
    remove_with(&mut Machine, &RecordKey::machine(), &config_dir())
}

fn remove_with(sys: &mut impl System, rec: &RecordKey, expected_vdd_path: &Path) -> Result<String, String> {
    let mut o = rec.load().sanitized(expected_vdd_path);
    rec.save(&o)?; // drop anything that failed validation
    if o.is_empty() {
        return Ok("nothing Aether installed".into());
    }
    let mut done: Vec<&str> = Vec::new();
    let mut kept: Vec<String> = Vec::new();

    // Another app configured the driver: it relies on it, so leave everything. Aether's own
    // folder is never another app's, even when this record didn't set it (Aether 1.0 did not
    // keep a record); it is then left in place but doesn't stop the rest.
    let (exists, current) = sys.vdd_path();
    let expected = expected_vdd_path.to_string_lossy();
    let ours = |p: &str| p.eq_ignore_ascii_case(&expected) || o.vdd_path.as_deref().is_some_and(|v| v.eq_ignore_ascii_case(p));
    if exists && !current.as_deref().is_some_and(ours) {
        return Ok(format!(
            "kept everything: another app has configured the Zako driver (settings in {})",
            current.unwrap_or_else(|| "an unreadable value".into())
        ));
    }

    if let Some(d) = o.device.clone() {
        match sys.zako_adapters().into_iter().find(|a| a.id.eq_ignore_ascii_case(&d.id)) {
            None => {} // already gone
            // Same identity; or still bare (no driver ever installed on it), as Aether left it.
            Some(a) if a.first_install == d.first_install => match sys.remove_adapter(&d.id) {
                Ok(()) => done.push("adapter"),
                Err(e) => {
                    kept.push(e);
                    rec.save(&o)?;
                    return Ok(summary(&done, &kept));
                }
            },
            Some(_) => kept.push(format!("adapter {} (not the one Aether created)", d.id)),
        }
        o.device = None;
        rec.save(&o)?;
    }

    if let Some(inf) = o.driver_inf.clone() {
        if !sys.inf_is_zako(&inf) {
            o.driver_inf = None; // gone, or the name now belongs to another driver
        } else if sys.delete_driver(&inf).is_ok() {
            done.push("driver");
            o.driver_inf = None;
        } else {
            kept.push("driver (still in use)".into());
        }
        rec.save(&o)?;
    }

    if !sys.zako_adapters().is_empty() {
        if !o.cert_stores.is_empty() || o.vdd_path.is_some() {
            kept.push("certificate and settings (another Zako display adapter is still installed)".into());
        }
    } else {
        let had_certs = !o.cert_stores.is_empty();
        for store in std::mem::take(&mut o.cert_stores) {
            if let Err(e) = sys.remove_cert(&store) {
                kept.push(e);
                o.cert_stores.push(store);
            }
            rec.save(&o)?;
        }
        if had_certs && o.cert_stores.is_empty() {
            done.push("certificate");
        }
        if let Some(p) = o.vdd_path.clone() {
            // Only if it still says what Aether wrote.
            if sys.vdd_path().1.is_some_and(|cur| cur.eq_ignore_ascii_case(&p)) {
                match sys.remove_vdd_path() {
                    Ok(()) => done.push("settings path"),
                    Err(e) => kept.push(e),
                }
            }
            o.vdd_path = None;
            rec.save(&o)?;
        }
    }
    Ok(summary(&done, &kept))
}

fn summary(done: &[&str], kept: &[String]) -> String {
    let mut s = if done.is_empty() { "nothing removed".to_string() } else { format!("removed {}", done.join(", ")) };
    if !kept.is_empty() {
        s += &format!("; kept {}", kept.join("; "));
    }
    s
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
    fn zako_cert_file(name: &str) -> PathBuf {
        let d = temp(&format!("unzip-{name}"));
        let zip = d.join("z.zip");
        std::fs::write(&zip, bundled_zip()).unwrap();
        let ok = std::process::Command::new(crate::sys::system32_exe("tar.exe")).arg("-xf").arg(&zip).arg("-C").arg(&d).status().unwrap().success();
        assert!(ok, "tar");
        find(&d, "ZakoVDD.cer").expect("ZakoVDD.cer in the release")
    }

    // MARK: integrity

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
        let f = zako_cert_file("pin");
        assert_eq!(cert_thumbprint(&std::fs::read(&f).unwrap()).unwrap(), CERT_THUMBPRINT);
        assert!(verify_cert_file(&f).is_ok());
        // Microsoft's root has the thumbprint Windows shows for it, spaced or not.
        assert_eq!(cert_thumbprint(&other_cert()).unwrap(), MS_ROOT_2011);
        let d = temp("cert-ok");
        let f = d.join("ZakoVDD.cer");
        std::fs::write(&f, other_cert()).unwrap();
        assert!(verify_cert_file_against(&f, MS_ROOT_2011).is_ok());
        assert!(verify_cert_file_against(&f, "8f 43 28 8a d2 72 f3 10 3b 6f b1 42 84 85 ea 30 14 c0 bc fe").is_ok());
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
    fn store_lookup() {
        // Microsoft Root Certificate Authority 2011: in every Windows 10/11 machine Root store.
        assert!(cert_in_machine_store("Root", MS_ROOT_2011));
        assert!(!cert_in_machine_store("Root", "0000000000000000000000000000000000000000"));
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

    /// Read-only, on this PC: if a Zako adapter is installed, its identity and driver package
    /// can be read the way install records them and uninstall checks them.
    #[test]
    fn this_pc_zako_adapter_is_identifiable() {
        let adapters = zako_adapters();
        eprintln!("Zako adapters here: {adapters:?}");
        for a in adapters {
            assert!(is_root_display_id(&a.id), "{}", a.id);
            assert!(a.first_install.is_some(), "first-install time readable");
            let inf = Machine.driver_inf_of(&a.id).expect("driver INF readable");
            eprintln!("{} uses {inf}", a.id);
            assert!(is_published_inf_name(&inf) && Machine.inf_is_zako(&inf), "{inf}");
        }
    }

    // MARK: a simulated PC

    #[derive(Debug, Clone, PartialEq)]
    struct FakeAdapter {
        id: String,
        first_install: Option<u64>,
        driver: Option<String>,
    }

    /// Windows as install/uninstall see it: adapters, certificate stores, VDDPATH, driver store.
    #[derive(Debug, Clone, PartialEq, Default)]
    struct Fake {
        adapters: Vec<FakeAdapter>,
        certs: Vec<String>,
        vdd: Option<String>,
        /// Driver store: (published name, is it Zako's).
        packages: Vec<(String, bool)>,
        clock: u64,
        die_on_delete_driver: bool,
        fail_install_driver: bool,
    }

    impl Fake {
        /// Another app (Sunshine, Apollo…) installs the same Zako release on its own adapter.
        fn other_app_adds_adapter(&mut self) -> String {
            let id = self.create_adapter().unwrap();
            self.install_driver(Path::new("ZakoVDD.inf")).unwrap();
            id
        }
    }

    impl System for Fake {
        fn zako_adapters(&self) -> Vec<Adapter> {
            self.adapters.iter().map(|a| Adapter { id: a.id.clone(), first_install: a.first_install }).collect()
        }
        fn cert_in_store(&self, store: &str) -> bool {
            self.certs.iter().any(|s| s == store)
        }
        fn add_cert(&mut self, store: &str, _: &Path) -> Result<(), String> {
            if !self.cert_in_store(store) {
                self.certs.push(store.into());
            }
            Ok(())
        }
        fn remove_cert(&mut self, store: &str) -> Result<(), String> {
            self.certs.retain(|s| s != store);
            Ok(())
        }
        fn vdd_path(&self) -> (bool, Option<String>) {
            (self.vdd.is_some(), self.vdd.clone())
        }
        fn set_vdd_path(&mut self, path: &str) -> Result<(), String> {
            self.vdd = Some(path.into());
            Ok(())
        }
        fn remove_vdd_path(&mut self) -> Result<(), String> {
            self.vdd = None;
            Ok(())
        }
        fn create_adapter(&mut self) -> Result<String, String> {
            // Windows hands out the lowest free number, so IDs are reused.
            let n = (0..).find(|n| !self.adapters.iter().any(|a| a.id == format!("ROOT\\DISPLAY\\{n:04}"))).unwrap();
            let id = format!("ROOT\\DISPLAY\\{n:04}");
            self.adapters.push(FakeAdapter { id: id.clone(), first_install: None, driver: None });
            Ok(id)
        }
        fn install_driver(&mut self, _: &Path) -> Result<(), String> {
            if self.fail_install_driver {
                return Err("install the display driver: failed".into());
            }
            let pkg = match self.packages.iter().find(|(_, z)| *z) {
                Some((p, _)) => p.clone(),
                None => {
                    let p = format!("oem{}.inf", 85 + self.packages.len());
                    self.packages.push((p.clone(), true));
                    p
                }
            };
            for a in self.adapters.iter_mut().filter(|a| a.driver.is_none()) {
                self.clock += 1;
                a.driver = Some(pkg.clone());
                a.first_install.get_or_insert(1_000 + self.clock);
            }
            Ok(())
        }
        fn driver_inf_of(&self, id: &str) -> Option<String> {
            self.adapters.iter().find(|a| a.id == id).and_then(|a| a.driver.clone())
        }
        fn remove_adapter(&mut self, id: &str) -> Result<(), String> {
            self.adapters.retain(|a| a.id != id);
            Ok(())
        }
        fn inf_is_zako(&self, name: &str) -> bool {
            self.packages.iter().any(|(p, z)| p.eq_ignore_ascii_case(name) && *z)
        }
        fn delete_driver(&mut self, name: &str) -> Result<(), String> {
            if self.die_on_delete_driver {
                panic!("uninstall interrupted");
            }
            if self.adapters.iter().any(|a| a.driver.as_deref() == Some(name)) {
                return Err("pnputil: in use".into());
            }
            self.packages.retain(|(p, _)| p != name);
            Ok(())
        }
    }

    /// A record under HKCU (tests are not elevated); same code as the HKLM one.
    struct TestRec(RecordKey);
    impl TestRec {
        fn new(name: &str) -> TestRec {
            let r = RecordKey { root: HKEY_CURRENT_USER, path: format!("Software\\AetherTest-{}-{name}", std::process::id()) };
            r.save(&Ownership::default()).unwrap();
            TestRec(r)
        }
        fn raw(&self, text: &str) {
            let path = wide(&self.0.path);
            let data: Vec<u8> = wide(text).into_iter().flat_map(u16::to_le_bytes).collect();
            unsafe {
                let mut key = HKEY::default();
                RegCreateKeyExW(self.0.root, PCWSTR(path.as_ptr()), None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, None, &mut key, None).ok().unwrap();
                RegSetValueExW(key, RECORD_VALUE, None, REG_SZ, Some(&data)).ok().unwrap();
                let _ = RegCloseKey(key);
            }
        }
    }
    impl Drop for TestRec {
        fn drop(&mut self) {
            let _ = self.0.save(&Ownership::default());
        }
    }

    /// Driver files as Setup unpacks them (the real certificate; the rest stand-ins).
    fn driver_dir(name: &str) -> (PathBuf, PathBuf) {
        let d = temp(name);
        std::fs::copy(zako_cert_file(name), d.join("ZakoVDD.cer")).unwrap();
        std::fs::write(d.join("ZakoVDD.inf"), "; ZakoVDD").unwrap();
        std::fs::write(d.join("vdd_settings.xml"), "<vdd_settings/>").unwrap();
        let cfg = d.join("cfg");
        (d, cfg)
    }

    fn install(pc: &mut Fake, rec: &TestRec, dir: &Path, cfg: &Path) {
        install_with(pc, &rec.0, dir, cfg).unwrap();
    }

    fn uninstall(pc: &mut Fake, rec: &TestRec, cfg: &Path) -> String {
        let s = remove_with(pc, &rec.0, cfg).unwrap();
        eprintln!("uninstall: {s}");
        s
    }

    // MARK: install and uninstall scenarios

    #[test]
    fn clean_pc_install_records_everything_and_uninstall_removes_it_all() {
        let (dir, cfg) = driver_dir("clean");
        let rec = TestRec::new("clean");
        let mut pc = Fake::default();
        install(&mut pc, &rec, &dir, &cfg);
        let o = rec.0.load().sanitized(&cfg);
        assert_eq!(o.cert_stores, vec!["Root", "TrustedPublisher"]);
        assert_eq!(o.device.as_ref().map(|d| d.id.as_str()), Some("ROOT\\DISPLAY\\0000"));
        assert!(o.device.as_ref().unwrap().first_install.is_some());
        assert_eq!(o.driver_inf.as_deref(), Some("oem85.inf"));
        assert_eq!(o.vdd_path.as_deref(), Some(cfg.to_string_lossy().as_ref()));

        let s = uninstall(&mut pc, &rec, &cfg);
        assert_eq!(s, "removed adapter, driver, certificate, settings path");
        assert_eq!(pc, Fake { clock: pc.clock, ..Default::default() }, "PC back as it was");
        assert!(rec.0.load().is_empty(), "record gone");
    }

    #[test]
    fn another_app_configuring_the_driver_keeps_everything() {
        // Aether installs; then another app takes the driver over with its own settings path.
        let (dir, cfg) = driver_dir("claimed");
        let rec = TestRec::new("claimed");
        let mut pc = Fake::default();
        install(&mut pc, &rec, &dir, &cfg);
        pc.vdd = Some("C:\\Program Files\\Apollo\\config".into());
        let before = pc.clone();
        let s = uninstall(&mut pc, &rec, &cfg);
        assert!(s.starts_with("kept everything: another app"), "{s}");
        assert_eq!(pc, before, "nothing touched");
    }

    #[test]
    fn another_zako_adapter_keeps_driver_certificate_and_settings() {
        // Aether installs; another app adds its own adapter on the same driver package.
        let (dir, cfg) = driver_dir("shared");
        let rec = TestRec::new("shared");
        let mut pc = Fake::default();
        install(&mut pc, &rec, &dir, &cfg);
        let theirs = pc.other_app_adds_adapter();
        let s = uninstall(&mut pc, &rec, &cfg);
        assert!(s.starts_with("removed adapter;") && s.contains("driver (still in use)") && s.contains("another Zako display adapter"), "{s}");
        assert_eq!(pc.adapters.iter().map(|a| a.id.clone()).collect::<Vec<_>>(), vec![theirs], "only Aether's adapter went");
        assert_eq!(pc.packages.len(), 1, "driver package kept");
        assert_eq!(pc.certs, vec!["Root", "TrustedPublisher"], "certificate kept");
        assert!(pc.vdd.is_some(), "settings path kept");
        // The other app's adapter goes later: a second uninstall run finishes the job.
        pc.adapters.clear();
        let s = uninstall(&mut pc, &rec, &cfg);
        assert_eq!(s, "removed driver, certificate, settings path");
        assert!(rec.0.load().is_empty());
    }

    #[test]
    fn a_certificate_that_was_already_trusted_is_never_removed() {
        let (dir, cfg) = driver_dir("precert");
        let rec = TestRec::new("precert");
        let mut pc = Fake { certs: vec!["Root".into()], ..Default::default() };
        install(&mut pc, &rec, &dir, &cfg);
        assert_eq!(rec.0.load().cert_stores, vec!["TrustedPublisher"], "only the store Aether added to");
        uninstall(&mut pc, &rec, &cfg);
        assert_eq!(pc.certs, vec!["Root"], "the pre-existing Root entry stays");
    }

    #[test]
    fn an_adapter_or_settings_from_before_aether_are_never_removed() {
        // Another app's Zako adapter and settings path were already there.
        let (dir, cfg) = driver_dir("preadapter");
        let rec = TestRec::new("preadapter");
        let mut pc = Fake { vdd: Some("C:\\Sunshine\\vdd".into()), ..Default::default() };
        let theirs = pc.other_app_adds_adapter();
        install(&mut pc, &rec, &dir, &cfg);
        let o = rec.0.load();
        assert!(o.device.is_none() && o.driver_inf.is_none() && o.vdd_path.is_none(), "{o:?}");
        let before = pc.clone();
        let s = uninstall(&mut pc, &rec, &cfg);
        assert!(s.starts_with("kept everything"), "{s}");
        assert_eq!(pc, before);
        assert_eq!(pc.adapters[0].id, theirs);
    }

    #[test]
    fn settings_left_by_aether_1_0_are_not_another_apps() {
        // Aether 1.0 installed everything without a record; the adapter and driver were then
        // removed by hand, leaving its certificate and settings path (Aether's own folder).
        let (dir, cfg) = driver_dir("from-1-0");
        let rec = TestRec::new("from-1-0");
        let mut pc = Fake { certs: vec!["Root".into(), "TrustedPublisher".into()], vdd: Some(cfg.to_string_lossy().into()), ..Default::default() };
        // 1.0's "remove data" deleted the folder the path points at.
        assert!(!cfg.exists());
        install(&mut pc, &rec, &dir, &cfg);
        assert!(cfg.join("vdd_settings.xml").exists(), "Aether's settings folder restored");
        let o = rec.0.load();
        assert!(o.cert_stores.is_empty() && o.vdd_path.is_none(), "1.0's leftovers aren't claimed: {o:?}");
        assert!(o.device.is_some() && o.driver_inf.is_some());
        let s = uninstall(&mut pc, &rec, &cfg);
        assert_eq!(s, "removed adapter, driver");
        assert!(pc.adapters.is_empty() && pc.packages.is_empty());
        assert_eq!(pc.certs.len(), 2, "unrecorded certificate kept");
        assert!(pc.vdd.is_some(), "unrecorded settings path kept");
        assert!(rec.0.load().is_empty());
    }

    #[test]
    fn driver_package_removed_externally() {
        let (dir, cfg) = driver_dir("pkg-gone");
        let rec = TestRec::new("pkg-gone");
        let mut pc = Fake::default();
        install(&mut pc, &rec, &dir, &cfg);
        // Someone removed the adapter and the package by hand.
        pc.adapters.clear();
        pc.packages.clear();
        let s = uninstall(&mut pc, &rec, &cfg);
        assert_eq!(s, "removed certificate, settings path");
        assert!(rec.0.load().is_empty());
    }

    #[test]
    fn adapter_replaced_externally_with_a_reused_id_is_not_removed() {
        let (dir, cfg) = driver_dir("replaced");
        let rec = TestRec::new("replaced");
        let mut pc = Fake::default();
        install(&mut pc, &rec, &dir, &cfg);
        // Aether's adapter removed; another app creates one, which gets the same ID back.
        pc.adapters.clear();
        let theirs = pc.other_app_adds_adapter();
        assert_eq!(theirs, "ROOT\\DISPLAY\\0000");
        let s = uninstall(&mut pc, &rec, &cfg);
        assert!(s.contains("not the one Aether created") && s.contains("another Zako display adapter"), "{s}");
        assert_eq!(pc.adapters.len(), 1, "their adapter stays");
        assert_eq!(pc.certs.len(), 2, "certificate stays while their adapter exists");
    }

    #[test]
    fn published_name_reused_by_another_driver_is_not_deleted() {
        let (dir, cfg) = driver_dir("reused-inf");
        let rec = TestRec::new("reused-inf");
        let mut pc = Fake::default();
        install(&mut pc, &rec, &dir, &cfg);
        // The Zako package went; Windows gave oem85.inf to an unrelated driver.
        pc.adapters.clear();
        pc.packages = vec![("oem85.inf".into(), false)];
        uninstall(&mut pc, &rec, &cfg);
        assert_eq!(pc.packages, vec![("oem85.inf".to_string(), false)], "unrelated driver untouched");
    }

    #[test]
    fn reinstall_after_an_interrupted_uninstall() {
        let (dir, cfg) = driver_dir("interrupted");
        let rec = TestRec::new("interrupted");
        let mut pc = Fake::default();
        install(&mut pc, &rec, &dir, &cfg);
        // Uninstall dies right after removing the adapter (before the driver package).
        pc.die_on_delete_driver = true;
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| remove_with(&mut pc, &rec.0, &cfg)));
        assert!(r.is_err());
        pc.die_on_delete_driver = false;
        let o = rec.0.load();
        assert!(o.device.is_none(), "adapter removal was recorded before the crash");
        assert_eq!(o.driver_inf.as_deref(), Some("oem85.inf"));
        assert_eq!(o.cert_stores.len(), 2);
        // Reinstall: certificate and settings already there (from Aether), adapter recreated.
        install(&mut pc, &rec, &dir, &cfg);
        let o = rec.0.load();
        assert_eq!(o.cert_stores.len(), 2, "still owned after the reinstall found them present");
        assert!(o.vdd_path.is_some() && o.device.is_some() && o.driver_inf.is_some());
        // A full uninstall now leaves the PC clean.
        let s = uninstall(&mut pc, &rec, &cfg);
        assert_eq!(s, "removed adapter, driver, certificate, settings path");
        assert_eq!(pc, Fake { clock: pc.clock, ..Default::default() });
    }

    #[test]
    fn interrupted_install_then_reinstall_or_uninstall() {
        // The driver install fails after the certificate, settings and adapter are in place.
        let (dir, cfg) = driver_dir("halfway");
        let rec = TestRec::new("halfway");
        let mut pc = Fake { fail_install_driver: true, ..Default::default() };
        assert!(install_with(&mut pc, &rec.0, &dir, &cfg).is_err());
        let o = rec.0.load();
        assert_eq!(o.cert_stores.len(), 2);
        assert!(o.vdd_path.is_some());
        assert_eq!(o.device, Some(OwnedDevice { id: "ROOT\\DISPLAY\\0000".into(), first_install: None }), "bare adapter recorded");
        // Uninstall now: the bare adapter is still Aether's, so everything goes.
        let mut after_uninstall = pc.clone();
        let s = uninstall(&mut after_uninstall, &rec, &cfg);
        assert_eq!(s, "removed adapter, certificate, settings path");
        assert_eq!(after_uninstall, Fake { fail_install_driver: true, clock: pc.clock, ..Default::default() });
        // Or reinstall instead: it carries on with the same adapter and records its identity.
        let rec2 = TestRec::new("halfway2");
        let mut pc = Fake { fail_install_driver: true, ..Default::default() };
        let _ = install_with(&mut pc, &rec2.0, &dir, &cfg);
        pc.fail_install_driver = false;
        install(&mut pc, &rec2, &dir, &cfg);
        assert_eq!(pc.adapters.len(), 1, "no second adapter");
        let o = rec2.0.load();
        assert!(o.device.as_ref().unwrap().first_install.is_some() && o.driver_inf.is_some());
        let s = uninstall(&mut pc, &rec2, &cfg);
        assert_eq!(s, "removed adapter, driver, certificate, settings path");
    }

    // MARK: the record

    #[test]
    fn tampered_or_corrupt_records_are_never_acted_on() {
        let (_dir, cfg) = driver_dir("tamper");
        let rec = TestRec::new("tamper");
        // A PC with Aether's things plus unrelated ones.
        let mut pc = Fake {
            adapters: vec![FakeAdapter { id: "ROOT\\DISPLAY\\0000".into(), first_install: Some(7), driver: Some("oem85.inf".into()) }],
            certs: vec!["Root".into(), "TrustedPublisher".into(), "My".into()],
            vdd: None,
            packages: vec![("oem85.inf".into(), true), ("oem1.inf".into(), false)],
            ..Default::default()
        };
        let before = pc.clone();
        // Entries Aether would never write: other stores, a PCI device, an unrelated driver,
        // another folder, and the right adapter ID with the wrong identity.
        rec.raw(
            r#"{"cert_stores":["My","CA","Disallowed"],
                "device":{"id":"PCI\\VEN_1002&DEV_73BF\\6&37E63920&0&00000019","first_install":7},
                "driver_inf":"oem1.inf","vdd_path":"C:\\Windows"}"#,
        );
        // Only "oem1.inf" passes validation (it is a published name), and it is not Zako's.
        let s = uninstall(&mut pc, &rec, &cfg);
        assert_eq!(s, "nothing removed");
        assert_eq!(pc, before);
        rec.raw(r#"{"device":{"id":"ROOT\\DISPLAY\\0000","first_install":8}}"#);
        uninstall(&mut pc, &rec, &cfg);
        assert_eq!(pc.adapters, before.adapters, "identity mismatch: adapter kept");
        rec.raw(r#"{"device":{"id":"ROOT\\DISPLAY\\0000"}}"#);
        uninstall(&mut pc, &rec, &cfg);
        assert_eq!(pc.adapters, before.adapters, "no recorded identity: adapter kept");
        // Not JSON, or larger than any real record: ignored.
        rec.raw("{\"cert_stores\":[\"Root\"");
        assert!(rec.0.load().is_empty());
        rec.raw(&format!(r#"{{"cert_stores":["Root"],"pad":"{}"}}"#, "x".repeat(RECORD_MAX_BYTES)));
        assert!(rec.0.load().is_empty());
        uninstall(&mut pc, &rec, &cfg);
        assert_eq!(pc.certs, before.certs);
    }

    #[test]
    fn record_round_trip_and_merge() {
        let rec = TestRec::new("merge");
        assert!(rec.0.load().is_empty());
        rec.0.update(Ownership { cert_stores: vec!["Root".into()], ..Default::default() });
        rec.0.update(Ownership { device: Some(OwnedDevice { id: "ROOT\\DISPLAY\\0001".into(), first_install: Some(5) }), ..Default::default() });
        rec.0.update(Ownership::default());
        let o = rec.0.load();
        assert_eq!(o.cert_stores, vec!["Root"]);
        assert_eq!(o.device.unwrap().first_install, Some(5));
        rec.0.save(&Ownership::default()).unwrap();
        assert!(rec.0.load().is_empty());
    }

    #[test]
    fn missing_files_stop_before_any_change() {
        let d = temp("missing");
        let rec = TestRec::new("missing");
        let mut pc = Fake::default();
        let e = install_with(&mut pc, &rec.0, &d, &d.join("cfg")).unwrap_err();
        assert!(e.contains("ZakoVDD.cer") && e.contains("ZakoVDD.inf"), "{e}");
        std::fs::write(d.join("ZakoVDD.cer"), other_cert()).unwrap();
        let e = install_with(&mut pc, &rec.0, &d, &d.join("cfg")).unwrap_err();
        assert!(e.contains("ZakoVDD.inf") && !e.contains("ZakoVDD.cer"), "{e}");
        assert_eq!(pc, Fake::default());
        assert!(rec.0.load().is_empty());
    }

    #[test]
    fn wrong_certificate_stops_before_any_change() {
        let d = temp("wrongcert");
        std::fs::write(d.join("ZakoVDD.cer"), other_cert()).unwrap();
        std::fs::write(d.join("ZakoVDD.inf"), b"; inf").unwrap();
        let rec = TestRec::new("wrongcert");
        let mut pc = Fake::default();
        let e = install_with(&mut pc, &rec.0, &d, &d.join("cfg")).unwrap_err();
        assert!(e.contains("not the expected one"), "{e}");
        assert_eq!(pc, Fake::default(), "no certificate, adapter, driver or setting");
        assert!(!d.join("cfg").exists() && rec.0.load().is_empty());
    }
}
