//! Ctrl+Alt+Del from a remote client. Windows ignores a simulated keystroke for the secure
//! attention sequence; a service running as LocalSystem may call `SendSAS` from sas.dll, but
//! only when the "Software Secure Attention Sequence" policy allows services
//! (`SoftwareSASGeneration` = 1 or 3). `service install` turns that on (the user agreed) and
//! `service uninstall` puts back what was there before.

use std::os::windows::ffi::OsStrExt;
use windows::core::{s, w, PCWSTR};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegQueryValueExW, RegSetValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE,
    REG_DWORD, REG_OPTION_NON_VOLATILE,
};

const POLICY_KEY: PCWSTR = w!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System");
const POLICY_VALUE: PCWSTR = w!("SoftwareSASGeneration");
const SAVE_KEY: PCWSTR = w!(r"SOFTWARE\Aether");
/// The policy value before install; "absent" (u32::MAX) when there was none.
const SAVE_VALUE: PCWSTR = w!("PreviousSoftwareSASGeneration");
const ABSENT: u32 = u32::MAX;
/// 1 = services may generate the SAS.
const SERVICES: u32 = 1;

/// Show the Ctrl+Alt+Del screen on the console session. Needs LocalSystem + the policy.
/// Event the service waits on to send the SAS for the host (see [`crate::service`]). Windows only
/// honours `SendSAS` from a real service process, not from the SYSTEM host it launches into the
/// console session, so the host signals this and the service makes the call. SYSTEM-only DACL.
pub const EVENT: &str = "Global\\AetherHostSas";

pub fn send() -> Result<(), String> {
    if !allowed() {
        return Err("the Software Secure Attention Sequence policy does not allow services: reinstall the Aether service".into());
    }
    if signal_service() {
        return Ok(());
    }
    send_direct()
}

/// Ask the Aether service to send it; false when there is no service (a host started by hand).
fn signal_service() -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenEventW, SetEvent, SYNCHRONIZATION_ACCESS_RIGHTS};
    const EVENT_MODIFY_STATE: u32 = 0x0002;
    let name = crate::sys::wstr(EVENT);
    unsafe {
        let Ok(ev) = OpenEventW(SYNCHRONIZATION_ACCESS_RIGHTS(EVENT_MODIFY_STATE), false, PCWSTR(name.as_ptr())) else { return false };
        let ok = SetEvent(ev).is_ok();
        let _ = CloseHandle(ev);
        ok
    }
}

/// Call `SendSAS` in this process (what the service does when the host signals it).
pub fn send_direct() -> Result<(), String> {
    unsafe {
        // Full System32 path, so a planted sas.dll elsewhere is never loaded into this SYSTEM process.
        let path: Vec<u16> = crate::sys::system32_exe("sas.dll").as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let lib = LoadLibraryW(PCWSTR(path.as_ptr())).map_err(|e| format!("sas.dll: {e}"))?;
        let f = GetProcAddress(lib, s!("SendSAS")).ok_or("SendSAS missing")?;
        let send_sas: unsafe extern "system" fn(i32) = std::mem::transmute(f);
        send_sas(0); // FALSE: called from a service, not as the user
    }
    Ok(())
}

/// Whether the policy currently lets services send it.
pub fn allowed() -> bool {
    matches!(read(HKEY_LOCAL_MACHINE, POLICY_KEY, POLICY_VALUE), Some(1) | Some(3))
}

/// At service install: remember the current value (once), then allow services.
pub fn enable_policy() -> Result<(), String> {
    let current = read(HKEY_LOCAL_MACHINE, POLICY_KEY, POLICY_VALUE);
    if read(HKEY_LOCAL_MACHINE, SAVE_KEY, SAVE_VALUE).is_none() {
        write(HKEY_LOCAL_MACHINE, SAVE_KEY, SAVE_VALUE, current.unwrap_or(ABSENT))?;
    }
    // 2 = "Ease of Access applications" only: keep those working too (3 = both).
    let want = if current == Some(2) || current == Some(3) { 3 } else { SERVICES };
    write(HKEY_LOCAL_MACHINE, POLICY_KEY, POLICY_VALUE, want)
}

/// At service uninstall: put back what install found.
pub fn restore_policy() {
    let Some(prev) = read(HKEY_LOCAL_MACHINE, SAVE_KEY, SAVE_VALUE) else { return };
    if prev == ABSENT {
        delete(HKEY_LOCAL_MACHINE, POLICY_KEY, POLICY_VALUE);
    } else {
        let _ = write(HKEY_LOCAL_MACHINE, POLICY_KEY, POLICY_VALUE, prev);
    }
    delete(HKEY_LOCAL_MACHINE, SAVE_KEY, SAVE_VALUE);
}

fn open(root: HKEY, key: PCWSTR, access: windows::Win32::System::Registry::REG_SAM_FLAGS) -> Option<HKEY> {
    let mut h = HKEY::default();
    let r = unsafe { RegCreateKeyExW(root, key, None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, access, None, &mut h, None) };
    r.is_ok().then_some(h)
}

fn read(root: HKEY, key: PCWSTR, value: PCWSTR) -> Option<u32> {
    let h = open(root, key, KEY_READ)?;
    let mut data = 0u32;
    let mut size = 4u32;
    let mut kind = REG_DWORD;
    let r = unsafe { RegQueryValueExW(h, value, None, Some(&mut kind), Some(&mut data as *mut u32 as *mut u8), Some(&mut size)) };
    unsafe { let _ = RegCloseKey(h); }
    (r.is_ok() && kind == REG_DWORD).then_some(data)
}

fn write(root: HKEY, key: PCWSTR, value: PCWSTR, data: u32) -> Result<(), String> {
    let h = open(root, key, KEY_WRITE).ok_or("cannot open the policy key (needs administrator)")?;
    let r = unsafe { RegSetValueExW(h, value, None, REG_DWORD, Some(&data.to_le_bytes())) };
    unsafe { let _ = RegCloseKey(h); }
    r.ok().map_err(|e| format!("set {}: {e}", unsafe { value.to_string() }.unwrap_or_default()))
}

fn delete(root: HKEY, key: PCWSTR, value: PCWSTR) {
    if let Some(h) = open(root, key, KEY_WRITE) {
        unsafe {
            let _ = RegDeleteValueW(h, value);
            let _ = RegCloseKey(h);
        }
    }
}
