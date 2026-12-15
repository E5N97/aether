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
//! also written to `%LOCALAPPDATA%\Aether\display-restore.bin`, so [`recover`] can put the
//! user's monitors back if the host died mid-session.

use crate::display::{self, DisplayInfo};
use anyhow::{bail, Context, Result};
use std::time::{Duration, Instant};
use windows::core::{GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
};
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig, SetDisplayConfig, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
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
/// Fixed monitor id, so Windows remembers this display's settings between sessions.
const MONITOR_GUID: &str = "{6b1f3c2e-5a7d-4e90-9c1a-ae7e4e2a1001}";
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
        let r = unsafe { SetDisplayConfig(Some(&self.paths), Some(&self.modes), flags) };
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

fn restore_file() -> Option<std::path::PathBuf> {
    let dir = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Aether");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join("display-restore.bin"))
}

/// A live virtual display. Dropping it restores the user's displays.
pub struct VirtualDisplay {
    driver: Driver,
    saved: Layout,
    /// `\\.\DISPLAYn` of the virtual monitor.
    pub device_name: String,
}

impl VirtualDisplay {
    /// Create a `width`×`height`@`refresh` display; with `only`, turn every other display off.
    pub fn create(width: u32, height: u32, refresh: u32, only: bool) -> Result<VirtualDisplay> {
        recover(); // a previous session that died mid-stream
        let driver = Driver::open()?;
        let saved = Layout::current()?;
        if let Some(f) = restore_file() {
            let _ = std::fs::write(f, saved.to_bytes());
        }
        let before: Vec<String> = display::list()?.into_iter().map(|d| d.device_name).collect();

        driver.command(&format!("SETMODES {width}x{height}x{refresh}"))?;
        driver.command(&format!("CREATEMONITOR {MONITOR_GUID}"))?;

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
        let vd = VirtualDisplay { driver, saved, device_name };
        vd.set_mode(width, height, refresh);
        if only {
            let now = Layout::current()?;
            match now.only(&vd.device_name) {
                Some(l) => {
                    if let Err(e) = l.apply(false) {
                        eprintln!("could not turn the other displays off: {e:#}");
                    }
                }
                None => eprintln!("virtual display not found in the active layout"),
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
        let r = unsafe { ChangeDisplaySettingsExW(PCWSTR(name.as_ptr()), Some(&m), None, CDS_TYPE(0), None) };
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
        if let Err(e) = self.saved.apply(false) {
            eprintln!("restoring displays: {e:#}");
            extend_all();
        }
        let _ = self.driver.command("DESTROYMONITOR");
        if let Some(f) = restore_file() {
            let _ = std::fs::remove_file(f);
        }
    }
}

fn extend_all() {
    unsafe {
        let _ = SetDisplayConfig(None, None, SDC_APPLY | SDC_TOPOLOGY_EXTEND);
    }
}

/// Put the user's displays back after a session that never cleaned up (crash, kill, power).
/// Safe to call any time: does nothing unless a restore file exists.
pub fn recover() {
    let Some(f) = restore_file() else { return };
    let Ok(bytes) = std::fs::read(&f) else { return };
    eprintln!("restoring displays from an interrupted session");
    if let Ok(d) = Driver::open() {
        let _ = d.command("DESTROYMONITOR");
        std::thread::sleep(Duration::from_millis(500));
    }
    match Layout::from_bytes(&bytes) {
        Some(l) if l.apply(false).is_ok() => {}
        _ => extend_all(),
    }
    let _ = std::fs::remove_file(f);
}
