//! Process identity and small OS helpers: elevated / SYSTEM checks, local time, and starting
//! programs as the signed-in user (a SYSTEM host must never open Explorer or Notepad as SYSTEM:
//! their file dialogs would hand the user a SYSTEM shell).

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{GetTokenInformation, IsWellKnownSid, TokenUser, WinLocalSystemSid, TOKEN_QUERY, TOKEN_USER};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

pub fn wstr(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Elevated administrator or SYSTEM.
pub fn is_elevated() -> bool {
    unsafe { windows::Win32::UI::Shell::IsUserAnAdmin().as_bool() }
}

/// Running as LocalSystem (the service-launched host).
pub fn is_system() -> bool {
    use std::sync::OnceLock;
    static S: OnceLock<bool> = OnceLock::new();
    *S.get_or_init(|| unsafe {
        let mut tok = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).is_err() {
            return false;
        }
        let mut buf = [0u8; 256];
        let mut len = 0u32;
        let ok = GetTokenInformation(tok, TokenUser, Some(buf.as_mut_ptr() as *mut _), buf.len() as u32, &mut len).is_ok();
        let _ = CloseHandle(tok);
        ok && IsWellKnownSid((*(buf.as_ptr() as *const TOKEN_USER)).User.Sid, WinLocalSystemSid).as_bool()
    })
}

/// Lock Windows, as Win+L does, and see that it is. Only from a host in the signed-in session.
/// Takes up to a few seconds.
pub fn lock() -> Result<(), String> {
    use crate::wake::{locked, nobody};
    if locked() == Some(true) || nobody() {
        return Ok(());
    }
    // LockWorkStation only asks for it, and says yes before anything has happened.
    let happened = || {
        (0..20).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(100));
            locked() == Some(true)
        })
    };
    let asked = unsafe { windows::Win32::System::Shutdown::LockWorkStation() }.map_err(|e| e.to_string());
    if asked.is_ok() && happened() {
        return Ok(());
    }
    // It is meant for the person's own programs, and the service's host isn't one: let one of theirs ask.
    if is_system() {
        spawn_as_console_user(&format!("\"{}\" user32.dll,LockWorkStation", system32_exe("rundll32.exe").display()))?;
        if happened() {
            return Ok(());
        }
    }
    asked.and(Err("Windows did not lock".into()))
}

/// The Windows session this process runs in (1+ for a signed-in console, 0 for services).
pub fn session_id() -> u32 {
    let mut id = 0;
    unsafe {
        let _ = windows::Win32::System::RemoteDesktop::ProcessIdToSessionId(std::process::id(), &mut id);
    }
    id
}

/// Local wall-clock time: (year, month, day, hour, minute, second).
pub fn local_time() -> (u16, u16, u16, u16, u16, u16) {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    (t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

/// `2026-12-15 23:04:05`
pub fn local_time_string() -> String {
    let (y, mo, d, h, mi, s) = local_time();
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
}

/// Start `command_line` (a full command line, program first) in the active console session as
/// the signed-in user. Needs SYSTEM (WTSQueryUserToken).
pub fn spawn_as_console_user(command_line: &str) -> Result<(), String> {
    use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
    use windows::Win32::System::RemoteDesktop::{WTSGetActiveConsoleSessionId, WTSQueryUserToken};
    use windows::Win32::System::Threading::{CreateProcessAsUserW, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, STARTUPINFOW};
    unsafe {
        let mut token = HANDLE::default();
        WTSQueryUserToken(WTSGetActiveConsoleSessionId(), &mut token).map_err(|e| format!("nobody is signed in ({e})"))?;
        let mut env = std::ptr::null_mut();
        let have_env = CreateEnvironmentBlock(&mut env, Some(token), false).is_ok();
        let mut cmd = wstr(command_line);
        let desktop = wstr("winsta0\\default");
        let si = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, lpDesktop: PWSTR(desktop.as_ptr() as *mut _), ..Default::default() };
        let mut pi = PROCESS_INFORMATION::default();
        let r = CreateProcessAsUserW(
            Some(token),
            PCWSTR::null(),
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_UNICODE_ENVIRONMENT,
            if have_env { Some(env as *const _) } else { None },
            PCWSTR::null(),
            &si,
            &mut pi,
        );
        if have_env {
            let _ = DestroyEnvironmentBlock(env);
        }
        let _ = CloseHandle(token);
        r.map_err(|e| e.to_string())?;
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
        Ok(())
    }
}

/// The signed-in user's SID ("S-1-5-21-…"), under which HKEY_USERS has their settings. Needs SYSTEM.
pub fn console_user_sid() -> Option<String> {
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::Win32::System::RemoteDesktop::{WTSGetActiveConsoleSessionId, WTSQueryUserToken};
    unsafe {
        let mut token = HANDLE::default();
        WTSQueryUserToken(WTSGetActiveConsoleSessionId(), &mut token).ok()?;
        let mut buf = [0u64; 32]; // aligned for TOKEN_USER; a SID has at most 68 bytes
        let mut len = 0;
        let got = GetTokenInformation(token, TokenUser, Some(buf.as_mut_ptr() as *mut _), std::mem::size_of_val(&buf) as u32, &mut len);
        let _ = CloseHandle(token);
        got.ok()?;
        let mut s = PWSTR::null();
        ConvertSidToStringSidW((*(buf.as_ptr() as *const TOKEN_USER)).User.Sid, &mut s).ok()?;
        let sid = s.to_string().ok();
        let _ = windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(s.0 as *mut _)));
        sid
    }
}

/// `name` in the System32 folder, located with GetSystemDirectoryW (not %SystemRoot%, which the
/// user's environment can redefine). An elevated process must never run a tool by bare name:
/// Windows would look in the process's own folder first (for the installer, often Downloads),
/// where a planted `tar.exe` or `certutil.exe` would run as administrator.
pub fn system32_exe(name: &str) -> std::path::PathBuf {
    let mut buf = [0u16; 260];
    let n = unsafe { windows::Win32::System::SystemInformation::GetSystemDirectoryW(Some(&mut buf)) } as usize;
    let dir = if n > 0 && n < buf.len() { String::from_utf16_lossy(&buf[..n]) } else { "C:\\Windows\\System32".into() };
    std::path::Path::new(&dir).join(name)
}

fn system_dir_exe(name: &str) -> String {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    match name {
        "explorer.exe" => format!("{root}\\explorer.exe"),
        _ => format!("{root}\\System32\\{name}"),
    }
}

/// Run a program for the person at the PC: as the console user when this process is SYSTEM,
/// otherwise directly.
pub fn run_for_user(program: &str, arg: &str) -> Result<(), String> {
    let exe = system_dir_exe(program);
    if is_system() {
        spawn_as_console_user(&format!("\"{exe}\" \"{arg}\""))
    } else {
        std::process::Command::new(exe).arg(arg).spawn().map(drop).map_err(|e| e.to_string())
    }
}

/// Start a program of the user's own (a download), as the user and never as SYSTEM.
pub fn start_for_user(exe: &std::path::Path) -> Result<(), String> {
    if is_system() {
        spawn_as_console_user(&format!("\"{}\"", exe.display()))
    } else {
        std::process::Command::new(exe).spawn().map(drop).map_err(|e| e.to_string())
    }
}

/// Run this exe with `args` as administrator and wait for it: directly when already elevated,
/// otherwise through a UAC prompt. Returns its exit code.
pub fn run_self_elevated(args: &[&str]) -> Result<u32, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    if is_elevated() {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let s = std::process::Command::new(exe).args(args).creation_flags(CREATE_NO_WINDOW).status().map_err(|e| e.to_string())?;
        return Ok(s.code().unwrap_or(1) as u32);
    }
    use windows::core::w;
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    let file = wstr(&exe.to_string_lossy());
    let params = wstr(&args.join(" "));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut info).map_err(|e| format!("not started: {e}"))?;
        if info.hProcess.is_invalid() {
            return Err("not started".into());
        }
        let _ = WaitForSingleObject(info.hProcess, INFINITE);
        let mut code = 1u32;
        let _ = GetExitCodeProcess(info.hProcess, &mut code);
        let _ = CloseHandle(info.hProcess);
        Ok(code)
    }
}

/// Open a folder in Explorer for the user.
pub fn open_folder(path: &std::path::Path) -> Result<(), String> {
    std::fs::create_dir_all(path).map_err(|e| e.to_string())?;
    run_for_user("explorer.exe", &path.to_string_lossy())
}

/// Open a text file in Notepad for the user.
pub fn open_text(path: &std::path::Path) -> Result<(), String> {
    run_for_user("notepad.exe", &path.to_string_lossy())
}
