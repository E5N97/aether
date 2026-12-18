//! Installing the Zako virtual display driver for the user (Aether Setup's "Virtual display"
//! option), as devcon would: trust the driver's signing certificate, create the root-enumerated
//! display adapter, and install ZakoVDD.inf on it. Needs administrator rights.
//!
//! Zako releases are signed with a WDK test certificate (shipped as ZakoVDD.cer), so Windows
//! refuses the driver until that certificate is in Trusted Root and Trusted Publishers.

use std::os::windows::process::CommandExt;
use std::path::Path;

use windows::core::{w, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::core::BOOL;

const HWID: &str = "Root\\ZakoVDD";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn run(exe: &str, args: &[&str]) -> Result<(), String> {
    let out = std::process::Command::new(exe)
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

/// Is there already a display adapter node with our hardware ID (driver or not)?
fn device_node_exists() -> bool {
    unsafe {
        let Ok(set) = SetupDiGetClassDevsW(Some(&GUID_DEVCLASS_DISPLAY), PCWSTR::null(), None, SETUP_DI_GET_CLASS_DEVS_FLAGS(0)) else {
            return false;
        };
        let mut found = false;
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
                    found = true;
                    break;
                }
            }
        }
        let _ = SetupDiDestroyDeviceInfoList(set);
        found
    }
}

fn create_device_node() -> Result<(), String> {
    unsafe {
        let set = SetupDiCreateDeviceInfoList(Some(&GUID_DEVCLASS_DISPLAY), None).map_err(|e| format!("device list: {e}"))?;
        let r = (|| {
            let mut info = SP_DEVINFO_DATA { cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
            SetupDiCreateDeviceInfoW(set, w!("Display"), &GUID_DEVCLASS_DISPLAY, PCWSTR::null(), None, DICD_GENERATE_ID, Some(&mut info))
                .map_err(|e| format!("create display adapter: {e}"))?;
            // REG_MULTI_SZ: the ID, then an empty string.
            let ids: Vec<u8> = wide(HWID).into_iter().chain(Some(0)).flat_map(u16::to_le_bytes).collect();
            SetupDiSetDeviceRegistryPropertyW(set, &mut info, SPDRP_HARDWAREID, Some(&ids)).map_err(|e| format!("set hardware ID: {e}"))?;
            SetupDiCallClassInstaller(DIF_REGISTERDEVICE, set, Some(&info)).map_err(|e| format!("register display adapter: {e}"))
        })();
        let _ = SetupDiDestroyDeviceInfoList(set);
        r
    }
}

/// Install the driver unpacked in `dir` (ZakoVDD.inf, .cat, .dll, .cer, vdd_settings.xml).
/// `config` becomes the driver's settings folder unless another app (Sunshine) already set one.
pub fn install(dir: &Path, config: &Path) -> Result<(), String> {
    let cer = dir.join("ZakoVDD.cer");
    let inf = dir.join("ZakoVDD.inf");
    if !cer.exists() || !inf.exists() {
        return Err(format!("driver files missing in {}", dir.display()));
    }
    let cer_s = cer.to_string_lossy().into_owned();
    for store in ["Root", "TrustedPublisher"] {
        run("certutil.exe", &["-f", "-addstore", store, &cer_s])?;
    }

    // Settings folder (where the driver reads vdd_settings.xml and Aether serves its EDIDs).
    let key = "HKLM\\SOFTWARE\\ZakoTech\\ZakoDisplayAdapter";
    let has_path = run("reg.exe", &["query", key, "/v", "VDDPATH"]).is_ok();
    if !has_path {
        std::fs::create_dir_all(config).map_err(|e| format!("create {}: {e}", config.display()))?;
        let settings = config.join("vdd_settings.xml");
        if !settings.exists() {
            std::fs::copy(dir.join("vdd_settings.xml"), &settings).map_err(|e| format!("copy settings: {e}"))?;
        }
        run("reg.exe", &["add", key, "/v", "VDDPATH", "/t", "REG_SZ", "/d", &config.to_string_lossy(), "/f"])?;
    }

    if !device_node_exists() {
        create_device_node()?;
    }
    let inf_w = wide(&inf.to_string_lossy());
    let hwid_w = wide(HWID);
    let mut reboot = BOOL(0);
    unsafe {
        UpdateDriverForPlugAndPlayDevicesW(None, PCWSTR(hwid_w.as_ptr()), PCWSTR(inf_w.as_ptr()), INSTALLFLAG_FORCE, Some(&mut reboot))
            .map_err(|e| format!("install the display driver: {e}"))?;
    }
    Ok(())
}
