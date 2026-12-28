//! Virtual display at the client's exact resolution, through the Zako VDD (the IddCx driver
//! that ships with Sunshine Foundation, MIT, github.com/qiin2333/zako-vdd).
//!
//! Control interface (from the driver's `vdd_control_ioctl.h`): device interface
//! `{DA9F8C2B-7E4F-49A1-9D4E-6F2B0E1A0C4D}`; `IOCTL_VDD_COMMAND` carries a NUL-terminated UTF-16
//! command such as `SETMODES 2752x2064x120` or `CREATEMONITOR {guid}`; `IOCTL_VDD_PING` has no
//! payload.
//!
//! A session: save the current display layout → set the mode list → create the monitor → wait
//! for Windows to attach it → (optionally) make it the only active display. Dropping the
//! [`VirtualDisplay`] restores the saved layout and destroys the monitor. The saved layout is
//! also written to `display-restore.bin` in the data directory ([`crate::paths`]), so [`recover`] can put the
//! user's monitors back if the host died mid-session.

use crate::desktop;
use crate::display::{self, DisplayInfo};
use anyhow::{bail, Context, Result};
use std::time::{Duration, Instant};
use windows::core::{GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
};
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, DisplayConfigSetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig, SetDisplayConfig, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_DEVICE_INFO_TYPE,
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
    QDC_ONLY_ACTIVE_PATHS, SDC_ALLOW_CHANGES, SDC_APPLY, SDC_SAVE_TO_DATABASE, SDC_TOPOLOGY_EXTEND, SDC_USE_SUPPLIED_DISPLAY_CONFIG,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WIN32_ERROR};
use windows::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, CDS_TYPE, DEVMODEW, DISP_CHANGE_SUCCESSFUL, DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH,
};
use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows::Win32::System::IO::DeviceIoControl;

const INTERFACE: GUID = GUID::from_u128(0xDA9F8C2B_7E4F_49A1_9D4E_6F2B0E1A0C4D);
const IOCTL_VDD_COMMAND: u32 = 0x0022_A000; // CTL_CODE(FILE_DEVICE_UNKNOWN, 0x800, METHOD_BUFFERED, FILE_WRITE_DATA)
const IOCTL_VDD_PING: u32 = 0x0022_6004; //    CTL_CODE(FILE_DEVICE_UNKNOWN, 0x801, METHOD_BUFFERED, FILE_READ_ACCESS)
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;

struct Driver(HANDLE);
// The handle is only used for DeviceIoControl, which is thread-safe.
unsafe impl Send for Driver {}

impl Drop for Driver {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn interface_path() -> Option<Vec<u16>> {
    unsafe {
        let set = SetupDiGetClassDevsW(Some(&INTERFACE), PCWSTR::null(), None, DIGCF_DEVICEINTERFACE | DIGCF_PRESENT).ok()?;
        let mut data = SP_DEVICE_INTERFACE_DATA { cbSize: std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32, ..Default::default() };
        let mut path = None;
        if SetupDiEnumDeviceInterfaces(set, None, &INTERFACE, 0, &mut data).is_ok() {
            let mut needed = 0u32;
            let _ = SetupDiGetDeviceInterfaceDetailW(set, &data, None, 0, Some(&mut needed), None);
            if needed > 0 {
                let mut buf = vec![0u8; needed as usize];
                let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
                (*detail).cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
                if SetupDiGetDeviceInterfaceDetailW(set, &data, Some(detail), needed, None, None).is_ok() {
                    let p = std::ptr::addr_of!((*detail).DevicePath) as *const u16;
                    let len = (0..).take_while(|&i| *p.add(i) != 0).count();
                    let mut v = std::slice::from_raw_parts(p, len).to_vec();
                    v.push(0);
                    path = Some(v);
                }
            }
        }
        let _ = SetupDiDestroyDeviceInfoList(set);
        path
    }
}

impl Driver {
    fn open() -> Result<Driver> {
        let path = interface_path().context("the Zako virtual display driver is not installed (it comes with Sunshine Foundation)")?;
        let h = unsafe {
            CreateFileW(
                PCWSTR(path.as_ptr()),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        }
        .context("open the virtual display driver")?;
        let d = Driver(h);
        unsafe { DeviceIoControl(d.0, IOCTL_VDD_PING, None, 0, None, 0, None, None) }.context("virtual display driver did not answer")?;
        Ok(d)
    }

    fn command(&self, cmd: &str) -> Result<()> {
        let w: Vec<u16> = cmd.encode_utf16().chain(Some(0)).collect();
        unsafe {
            DeviceIoControl(self.0, IOCTL_VDD_COMMAND, Some(w.as_ptr() as *const _), (w.len() * 2) as u32, None, 0, None, None)
        }
        .with_context(|| format!("virtual display driver rejected `{cmd}`"))
    }
}

/// Is the driver installed (its device interface present)? Needs no administrator rights,
/// unlike opening it; the installer uses this.
pub fn installed() -> bool {
    interface_path().is_some()
}

/// Is the driver installed and answering?
pub fn available() -> bool {
    Driver::open().is_ok()
}

/// Why the driver can't be used, if it can't.
pub fn check() -> Result<()> {
    Driver::open().map(|_| ())
}

/// Active display layout, as QueryDisplayConfig returns it.
#[derive(Clone)]
struct Layout {
    paths: Vec<DISPLAYCONFIG_PATH_INFO>,
    modes: Vec<DISPLAYCONFIG_MODE_INFO>,
}

impl Layout {
    fn current() -> Result<Layout> {
        unsafe {
            let (mut np, mut nm) = (0u32, 0u32);
            GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm).ok()?;
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
            QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None).ok()?;
            paths.truncate(np as usize);
            modes.truncate(nm as usize);
            Ok(Layout { paths, modes })
        }
    }

    fn apply(&self, save: bool) -> Result<()> {
        let mut flags = SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES;
        if save {
            flags |= SDC_SAVE_TO_DATABASE;
        }
        let r = desktop::on_input_desktop(|| unsafe { SetDisplayConfig(Some(&self.paths), Some(&self.modes), flags) });
        if r != 0 {
            bail!("SetDisplayConfig failed ({})", WIN32_ERROR(r as u32).0);
        }
        Ok(())
    }

    /// GDI name (`\\.\DISPLAYn`) of a path's source.
    fn source_name(path: &DISPLAYCONFIG_PATH_INFO) -> String {
        unsafe {
            let mut n = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            n.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
            n.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
            n.header.adapterId = path.sourceInfo.adapterId;
            n.header.id = path.sourceInfo.id;
            if DisplayConfigGetDeviceInfo(&mut n.header) != 0 {
                return String::new();
            }
            let end = n.viewGdiDeviceName.iter().position(|&c| c == 0).unwrap_or(n.viewGdiDeviceName.len());
            String::from_utf16_lossy(&n.viewGdiDeviceName[..end])
        }
    }

    /// Only the path whose source is `gdi_name`, positioned at (0,0) so it becomes primary.
    fn only(&self, gdi_name: &str) -> Option<Layout> {
        let mut path = *self.paths.iter().find(|p| Self::source_name(p) == gdi_name)?;
        let mut modes = Vec::new();
        unsafe {
            let si = path.sourceInfo.Anonymous.modeInfoIdx as usize;
            let ti = path.targetInfo.Anonymous.modeInfoIdx as usize;
            let mut src = *self.modes.get(si)?;
            if src.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE {
                src.Anonymous.sourceMode.position.x = 0;
                src.Anonymous.sourceMode.position.y = 0;
            }
            modes.push(src);
            modes.push(*self.modes.get(ti)?);
            path.sourceInfo.Anonymous.modeInfoIdx = 0;
            path.targetInfo.Anonymous.modeInfoIdx = 1;
        }
        Some(Layout { paths: vec![path], modes })
    }

    fn to_bytes(&self) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&(self.paths.len() as u32).to_le_bytes());
        b.extend_from_slice(&(self.modes.len() as u32).to_le_bytes());
        unsafe {
            b.extend_from_slice(std::slice::from_raw_parts(self.paths.as_ptr() as *const u8, std::mem::size_of_val(&self.paths[..])));
            b.extend_from_slice(std::slice::from_raw_parts(self.modes.as_ptr() as *const u8, std::mem::size_of_val(&self.modes[..])));
        }
        b
    }

    fn from_bytes(b: &[u8]) -> Option<Layout> {
        let np = u32::from_le_bytes(b.get(0..4)?.try_into().ok()?) as usize;
        let nm = u32::from_le_bytes(b.get(4..8)?.try_into().ok()?) as usize;
        let ps = std::mem::size_of::<DISPLAYCONFIG_PATH_INFO>();
        let ms = std::mem::size_of::<DISPLAYCONFIG_MODE_INFO>();
        if b.len() != 8 + np * ps + nm * ms || np == 0 {
            return None;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm];
        unsafe {
            std::ptr::copy_nonoverlapping(b[8..].as_ptr(), paths.as_mut_ptr() as *mut u8, np * ps);
            std::ptr::copy_nonoverlapping(b[8 + np * ps..].as_ptr(), modes.as_mut_ptr() as *mut u8, nm * ms);
        }
        Some(Layout { paths, modes })
    }
}

/// With "only this display": turn off any other display that has come back on. Ending a
/// fullscreen game (restoring its display mode) can make Windows re-apply its saved layout, with
/// every monitor on. `Ok(true)` if it had to.
pub fn keep_only(device_name: &str) -> Result<bool> {
    let now = Layout::current()?;
    if now.paths.len() <= 1 {
        return Ok(false);
    }
    now.only(device_name).context("the virtual display is not in the active layout")?.apply(false)?;
    Ok(true)
}

fn restore_file() -> Option<std::path::PathBuf> {
    Some(crate::paths::data_dir().join("display-restore.bin"))
}

/// Restore points written by a host from before the move to `%ProgramData%\Aether` (it used
/// `%LOCALAPPDATA%\Aether`): adopt them so [`recover`] finds them.
fn adopt_legacy_restore_files() {
    let (Some(old), Some(new)) = (crate::paths::legacy_dir(), restore_file()) else { return };
    let Some(new_dir) = new.parent() else { return };
    if old == new_dir {
        return;
    }
    for name in ["display-restore.bin", "display-name-restore.bin"] {
        let (from, to) = (old.join(name), new_dir.join(name));
        if from.exists() && !to.exists() && std::fs::copy(&from, &to).is_ok() {
            let _ = std::fs::remove_file(&from);
        }
    }
}

/// A live virtual display. Dropping it restores the user's displays.
pub struct VirtualDisplay {
    driver: Driver,
    saved: Layout,
    naming: Option<Naming>,
    /// `\\.\DISPLAYn` of the virtual monitor.
    pub device_name: String,
    /// The other monitors are off, as asked.
    pub alone: bool,
    /// They should be off, but a UAC prompt or the sign-in screen is up and Windows refused: the
    /// prompt is on the main monitor, and this one shows nothing.
    pub beside_prompt: bool,
}

impl VirtualDisplay {
    /// Create a `width`×`height`@`refresh` display; with `only`, turn every other display off.
    /// `device` names the monitor in Windows ("iPad Pro 13-inch (M4)").
    pub fn create(width: u32, height: u32, refresh: u32, only: bool, scale: u32, device: &str) -> Result<VirtualDisplay> {
        recover(); // a previous session that died mid-stream
        let mut driver = Driver::open()?;
        let naming = match name_monitor(&mut driver, device, width, height) {
            Ok(n) => Some(n),
            Err(e) => {
                eprintln!("display keeps the driver's name: {e:#}");
                None
            }
        };
        let saved = Layout::current()?;
        if let Some(f) = restore_file() {
            let _ = std::fs::write(f, saved.to_bytes());
        }
        let before: Vec<String> = display::list()?.into_iter().map(|d| d.device_name).collect();

        driver.command(&format!("SETMODES {width}x{height}x{refresh}"))?;
        // A GUID per device: the driver derives the EDID serial from it, so Windows remembers
        // scale and arrangement separately for each iPad / iPhone.
        let s = crate::edid::serial(device);
        driver.command(&format!("CREATEMONITOR {{6b1f3c2e-5a7d-4e90-9c1a-{s:08x}{:04x}}}", width as u16))?;

        // Wait for Windows to attach the new monitor to the desktop.
        let deadline = Instant::now() + Duration::from_secs(8);
        let device_name = loop {
            if let Some(d) = display::list()?.into_iter().find(|d| !before.contains(&d.device_name)) {
                break d.device_name;
            }
            if Instant::now() > deadline {
                let _ = driver.command("DESTROYMONITOR");
                bail!("the virtual display did not appear");
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        let mut vd = VirtualDisplay { driver, saved, naming, device_name, alone: false, beside_prompt: false };
        vd.set_mode(width, height, refresh);
        if only {
            let now = Layout::current()?;
            match now.only(&vd.device_name) {
                Some(l) => {
                    match l.apply(false) {
                        Ok(()) => vd.alone = true,
                        Err(e) => {
                            eprintln!("could not turn the other displays off: {e:#}");
                            vd.beside_prompt = !desktop::is_users();
                        }
                    }
                }
                None => eprintln!("virtual display not found in the active layout"),
            }
        }
        if scale > 0 {
            match set_scale(&vd.device_name, scale) {
                Ok((now, recommended)) => println!("  things are shown at {now}% (Windows recommends {recommended}%)"),
                Err(e) => eprintln!("could not set the display's scale to {scale}%: {e:#}"),
            }
        }
        // Let the desktop settle before capture starts.
        std::thread::sleep(Duration::from_millis(400));
        Ok(vd)
    }

    /// Windows may attach the monitor at another mode from its list; insist on the requested one.
    fn set_mode(&self, width: u32, height: u32, refresh: u32) {
        let name: Vec<u16> = self.device_name.encode_utf16().chain(Some(0)).collect();
        let mut m = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        m.dmPelsWidth = width;
        m.dmPelsHeight = height;
        m.dmDisplayFrequency = refresh;
        m.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;
        let r = desktop::on_input_desktop(|| unsafe { ChangeDisplaySettingsExW(PCWSTR(name.as_ptr()), Some(&m), None, CDS_TYPE(0), None) });
        if r != DISP_CHANGE_SUCCESSFUL {
            eprintln!("virtual display mode {width}x{height}@{refresh} not applied ({})", r.0);
        }
    }

    /// The virtual display as a capture target.
    pub fn info(&self) -> Result<DisplayInfo> {
        display::list()?.into_iter().find(|d| d.device_name == self.device_name).context("virtual display vanished")
    }
}

impl Drop for VirtualDisplay {
    fn drop(&mut self) {
        let restored = self.saved.apply(false);
        let _ = self.driver.command("DESTROYMONITOR");
        if let Err(e) = restored {
            eprintln!("restoring displays: {e:#}");
            settle(Some(&self.saved));
        }
        if let Some(n) = self.naming.take() {
            n.restore(&self.driver);
        }
        if let Some(f) = restore_file() {
            let _ = std::fs::remove_file(f);
        }
    }
}

/// Show things at `percent` (or the nearest Windows has) on this display from now on. What it is then,
/// and what Windows recommends.
pub fn set_scale(device_name: &str, percent: u32) -> Result<(u32, u32)> {
    let s = Scale::of(device_name)?.set(percent)?;
    Ok((s.percent(), s.recommended()))
}

/// How big Windows shows things on a display ("Scale" in Settings). Windows keeps it for each monitor,
/// and ours is one of its own for each device: no other display changes. Settings uses these two
/// requests, which have no name in the SDK but have been the same since Windows 10.
struct Scale {
    path: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    /// Steps in [`SCALES`] from the recommended one: the least, the present and the most.
    least: i32,
    now: i32,
    most: i32,
}

const SCALES: [u32; 12] = [100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500];

#[repr(C)]
struct ScaleGet {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    least: i32,
    now: i32,
    most: i32,
}

#[repr(C)]
struct ScaleSet {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    step: i32,
}

impl Scale {
    fn of(gdi_name: &str) -> Result<Scale> {
        let layout = Layout::current()?;
        let p = layout.paths.iter().find(|p| Layout::source_name(p) == gdi_name).context("display not found")?;
        Scale::read(DISPLAYCONFIG_DEVICE_INFO_HEADER { adapterId: p.sourceInfo.adapterId, id: p.sourceInfo.id, ..Default::default() })
    }

    fn read(path: DISPLAYCONFIG_DEVICE_INFO_HEADER) -> Result<Scale> {
        let header = DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(-3), size: std::mem::size_of::<ScaleGet>() as u32, ..path };
        let mut g = ScaleGet { header, least: 0, now: 0, most: 0 };
        let r = unsafe { DisplayConfigGetDeviceInfo(&mut g as *mut _ as *mut _) };
        if r != 0 {
            bail!("Windows doesn't say what it is ({})", WIN32_ERROR(r as u32).0);
        }
        if g.least > 0 || g.most < 0 || (g.most - g.least) as usize >= SCALES.len() {
            bail!("unexpected answer {} {} {}", g.least, g.now, g.most);
        }
        Ok(Scale { path, least: g.least, now: g.now.clamp(g.least, g.most), most: g.most })
    }

    fn recommended(&self) -> u32 {
        SCALES[-self.least as usize]
    }

    fn percent(&self) -> u32 {
        SCALES[(self.now - self.least) as usize]
    }

    /// The step that comes nearest to `percent`, of those this display can have.
    fn step(&self, percent: u32) -> i32 {
        (self.least..=self.most).min_by_key(|s| SCALES[(s - self.least) as usize].abs_diff(percent)).unwrap_or(0)
    }

    fn set(self, percent: u32) -> Result<Scale> {
        let step = self.step(percent);
        if step == self.now {
            return Ok(self);
        }
        let header = DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(-4), size: std::mem::size_of::<ScaleSet>() as u32, ..self.path };
        let ask = || desktop::on_input_desktop(|| unsafe { DisplayConfigSetDeviceInfo(&ScaleSet { header, step } as *const _ as *const _) });
        let mut r = ask();
        let mut s = Scale::read(self.path)?;
        if s.now != step {
            // It is the signed-in user's setting, and the service is somebody else.
            crate::user_files::as_user(&mut || r = ask())?;
            s = Scale::read(self.path)?;
        }
        if s.now != step {
            bail!("Windows kept {}% ({})", s.percent(), WIN32_ERROR(r as u32).0);
        }
        Ok(s)
    }
}

/// What naming the monitor changed in the driver's config, so it can be put back.
struct Naming {
    edid_path: std::path::PathBuf,
    backup: Option<Vec<u8>>,
    was_enabled: bool,
}

impl Naming {
    fn restore(self, driver: &Driver) {
        let _ = match &self.backup {
            Some(b) => std::fs::write(&self.edid_path, b),
            None => std::fs::remove_file(&self.edid_path),
        };
        if !self.was_enabled {
            set_custom_edid_flag(false);
        }
        let _ = driver.command("RELOAD_DRIVER");
        eprintln!("display name: restored the driver's own EDID");
        if let Some(f) = naming_file() {
            let _ = std::fs::remove_file(f);
        }
    }

    fn to_bytes(&self) -> Vec<u8> {
        let mut b = vec![self.was_enabled as u8, self.backup.is_some() as u8];
        b.extend(self.backup.iter().flatten());
        b
    }

    fn from_bytes(edid_path: std::path::PathBuf, b: &[u8]) -> Option<Naming> {
        Some(Naming { edid_path, was_enabled: *b.first()? != 0, backup: (*b.get(1)? != 0).then(|| b[2..].to_vec()) })
    }
}

fn naming_file() -> Option<std::path::PathBuf> {
    restore_file().map(|f| f.with_file_name("display-name-restore.bin"))
}

fn reg_value(name: &str) -> Option<Vec<u8>> {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_ANY};
    let key: Vec<u16> = "SOFTWARE\\ZakoTech\\ZakoDisplayAdapter".encode_utf16().chain(Some(0)).collect();
    let val: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let mut size = 0u32;
    unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, PCWSTR(key.as_ptr()), PCWSTR(val.as_ptr()), RRF_RT_ANY, None, None, Some(&mut size)).ok().ok()?;
        let mut buf = vec![0u8; size as usize];
        RegGetValueW(HKEY_LOCAL_MACHINE, PCWSTR(key.as_ptr()), PCWSTR(val.as_ptr()), RRF_RT_ANY, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size))
            .ok()
            .ok()?;
        buf.truncate(size as usize);
        Some(buf)
    }
}

/// The driver's config folder (`VDDPATH`; Sunshine Foundation points it at its config dir).
fn config_dir() -> Option<std::path::PathBuf> {
    if let Some(p) = std::env::var_os("ZAKOVDDPATH") {
        return Some(p.into());
    }
    let b = reg_value("VDDPATH")?;
    let w: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
    Some(String::from_utf16_lossy(&w).into())
}

/// Set (`on`) or remove the driver's CUSTOMEDID registry override.
fn set_custom_edid_flag(on: bool) -> bool {
    use windows::Win32::System::Registry::{RegDeleteKeyValueW, RegSetKeyValueW, HKEY_LOCAL_MACHINE, REG_DWORD};
    let key: Vec<u16> = "SOFTWARE\\ZakoTech\\ZakoDisplayAdapter".encode_utf16().chain(Some(0)).collect();
    let val: Vec<u16> = "CUSTOMEDID".encode_utf16().chain(Some(0)).collect();
    unsafe {
        if on {
            let one = 1u32.to_le_bytes();
            RegSetKeyValueW(HKEY_LOCAL_MACHINE, PCWSTR(key.as_ptr()), PCWSTR(val.as_ptr()), REG_DWORD.0, Some(one.as_ptr() as *const _), 4).is_ok()
        } else {
            RegDeleteKeyValueW(HKEY_LOCAL_MACHINE, PCWSTR(key.as_ptr()), PCWSTR(val.as_ptr())).is_ok()
        }
    }
}

fn custom_edid_enabled(dir: &std::path::Path) -> bool {
    if let Some(v) = reg_value("CUSTOMEDID") {
        return v.first().is_some_and(|&b| b != 0);
    }
    std::fs::read_to_string(dir.join("vdd_settings.xml"))
        .map(|x| x.to_lowercase().replace(char::is_whitespace, "").contains("<customedid>true"))
        .unwrap_or(false)
}

/// Serve an EDID named after `device` and reload the driver so the next monitor uses it.
fn name_monitor(driver: &mut Driver, device: &str, width: u32, height: u32) -> Result<Naming> {
    if device.is_empty() {
        bail!("no device name");
    }
    if reg_value("CUSTOMEDID").is_some_and(|v| v.first() == Some(&0)) {
        bail!("custom EDIDs are switched off in the driver's registry settings");
    }
    let dir = config_dir().context("driver config folder not found")?;
    let edid_path = dir.join("user_edid.bin");
    // Physical size from the panel's pixel density, so Windows recommends a sensible scale.
    let ppi = if device.starts_with("iPhone") { 460.0 } else { 264.0 };
    let cm = |px: u32| (px as f64 / ppi * 2.54).round().clamp(1.0, 255.0) as u8;
    let edid = crate::edid::build(device, cm(width), cm(height));
    let naming = Naming { backup: std::fs::read(&edid_path).ok(), was_enabled: custom_edid_enabled(&dir), edid_path: edid_path.clone() };
    if naming.was_enabled && naming.backup.as_deref() == Some(&edid[..]) {
        return Ok(naming); // already serving this device's EDID
    }
    if let Some(f) = naming_file() {
        std::fs::write(f, naming.to_bytes()).context("save restore point")?;
    }
    std::fs::write(&edid_path, edid).context("write user_edid.bin")?;
    // The driver's own CUSTOMEDID command saves the flag to vdd_settings.xml, which it cannot
    // write (Program Files) when running as a low-privilege driver host, so the flag is lost on
    // reload. The registry value of the same name takes precedence and we can set it.
    if !naming.was_enabled && !set_custom_edid_flag(true) {
        bail!("could not set the driver's CUSTOMEDID registry value");
    }
    driver.command("RELOAD_DRIVER")?;
    eprintln!("display name: \"{}\" (custom EDID, driver reloaded)", crate::edid::short_name(device));
    // The reload restarts the device: reopen the control interface once it is back.
    std::thread::sleep(Duration::from_millis(800));
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Ok(d) = Driver::open() {
            *driver = d;
            break;
        }
        if Instant::now() > deadline {
            bail!("driver did not come back after reloading");
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Ok(naming)
}

/// The saved layout would not go back on (a monitor was unplugged meanwhile, say). With the virtual
/// display gone Windows usually brings the desktop back by itself, as the user had it; turning every
/// monitor on, even ones they keep off, is only for when that leaves no picture at all.
fn settle(saved: Option<&Layout>) {
    std::thread::sleep(Duration::from_millis(500));
    if saved.is_some_and(|l| l.apply(false).is_ok()) {
        return;
    }
    for _ in 0..10 {
        if display::list().is_ok_and(|l| !l.is_empty()) {
            return;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    eprintln!("no display is on: turning them all on");
    extend_all();
}

fn extend_all() {
    desktop::on_input_desktop(|| unsafe {
        let _ = SetDisplayConfig(None, None, SDC_APPLY | SDC_TOPOLOGY_EXTEND);
    });
}

/// Put the user's displays back after a session that never cleaned up (crash, kill, power).
/// Safe to call any time: does nothing unless a restore file exists.
pub fn recover() {
    adopt_legacy_restore_files();
    let Some(f) = restore_file() else { return };
    let Ok(bytes) = std::fs::read(&f) else {
        recover_naming();
        return;
    };
    eprintln!("restoring displays from an interrupted session");
    if let Ok(d) = Driver::open() {
        let _ = d.command("DESTROYMONITOR");
        std::thread::sleep(Duration::from_millis(500));
    }
    match Layout::from_bytes(&bytes) {
        Some(l) if l.apply(false).is_ok() => {}
        l => settle(l.as_ref()),
    }
    let _ = std::fs::remove_file(f);
    recover_naming();
}

fn recover_naming() {
    let (Some(f), Some(dir)) = (naming_file(), config_dir()) else { return };
    let Ok(b) = std::fs::read(&f) else { return };
    match (Naming::from_bytes(dir.join("user_edid.bin"), &b), Driver::open()) {
        (Some(n), Ok(d)) => n.restore(&d),
        _ => {
            let _ = std::fs::remove_file(f);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_nearest_scale() {
        // Recommended 150%, at most 225%.
        let s = |now| Scale { path: Default::default(), least: -2, now, most: 3 };
        assert_eq!((s(0).recommended(), s(0).percent(), s(-2).percent(), s(3).percent()), (150, 150, 100, 225));
        assert_eq!((s(0).step(200), s(0).step(150), s(0).step(100)), (2, 0, -2));
        assert_eq!(s(0).step(300), 3, "no more than it can");
        assert_eq!(s(0).step(1), -2);
        // Recommended 100%.
        assert_eq!(Scale { path: Default::default(), least: 0, now: 0, most: 5 }.step(200), 4);
    }

    /// What Windows says about the displays that are on. Changes nothing.
    #[test]
    #[ignore]
    fn scales_now() {
        for d in display::list().unwrap() {
            let s = Scale::of(&d.device_name).unwrap();
            eprintln!("{} {}x{}: {}%, recommended {}%, at most {}%", d.device_name, d.width, d.height, s.percent(), s.recommended(), SCALES[(s.most - s.least) as usize]);
        }
    }

    /// A display as an iPhone asks for, at the scale it wants, and at another while it is in use; the
    /// others stay as they are. Adds a
    /// monitor for a few seconds. AETHER_SCALE_PICTURE: where to put what is on it (24-bit RGB).
    #[test]
    #[ignore]
    fn an_iphone_gets_its_scale() {
        use windows::Win32::Graphics::Gdi::*;
        let all = || display::list().unwrap().into_iter().map(|d| (Scale::of(&d.device_name).unwrap().percent(), d.device_name)).collect::<Vec<_>>();
        let before = all();
        for scale in [100, 200] {
            let vd = VirtualDisplay::create(2496, 1236, 60, false, scale, "iPhone Test").unwrap();
            assert_eq!(Scale::of(&vd.device_name).unwrap().percent(), scale);
            assert!(before.iter().all(|b| all().contains(b)), "another display changed");
            std::thread::sleep(Duration::from_secs(3)); // its taskbar
            if let Ok(dir) = std::env::var("AETHER_SCALE_PICTURE") {
                let name: Vec<u16> = vd.device_name.encode_utf16().chain(Some(0)).collect();
                unsafe {
                    let screen = CreateDCW(PCWSTR(name.as_ptr()), PCWSTR(name.as_ptr()), None, None);
                    let (w, h) = (GetDeviceCaps(Some(screen), HORZRES), GetDeviceCaps(Some(screen), VERTRES));
                    let mut info = BITMAPINFO::default();
                    info.bmiHeader = BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() };
                    let mut bits = std::ptr::null_mut();
                    let dc = CreateCompatibleDC(Some(screen));
                    let map = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
                    SelectObject(dc, map.into());
                    BitBlt(dc, 0, 0, w, h, Some(screen), 0, 0, SRCCOPY).unwrap();
                    let _ = GdiFlush();
                    let px = std::slice::from_raw_parts(bits as *const u32, (w * h) as usize);
                    let rgb: Vec<u8> = px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect();
                    let mut e = png::Encoder::new(std::fs::File::create(format!("{dir}/iphone-{scale}.png")).unwrap(), w as u32, h as u32);
                    e.set_color(png::ColorType::Rgb);
                    e.write_header().unwrap().write_image_data(&rgb).unwrap();
                }
            }
            // Changed from the device during a session, there and back.
            for other in [150, 250, scale] {
                assert_eq!(set_scale(&vd.device_name, other).unwrap().0, other);
                assert_eq!(Scale::of(&vd.device_name).unwrap().percent(), other);
                let now = vd.info().unwrap();
                assert_eq!((now.width, now.height), (2496, 1236), "the picture keeps its size");
                assert!(before.iter().all(|b| all().contains(b)), "another display changed");
            }
            drop(vd);
            std::thread::sleep(Duration::from_secs(1));
        }
        assert_eq!(all(), before, "all as it was");
        assert!(set_scale("no such display", 200).is_err());
    }
}
