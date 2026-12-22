//! The "AetherHost" Windows service, as Sunshine does it: a LocalSystem service whose only job
//! is to run `aether-host serve` in the active console session with a SYSTEM token. Running as
//! SYSTEM on `winsta0\default` lets the host follow Windows onto the secure desktop (UAC
//! prompts, lock and sign-in screens), capture it and send input to it.
//!
//! The service relaunches the host if it exits (backing off if it keeps failing), follows
//! session changes (sign-out, fast user switching, console reconnect) and asks the host to shut
//! down cleanly (restoring displays) through a named event when it stops.
//!
//! The installed binary is a copy in `%ProgramFiles%\Aether`: a SYSTEM service must not run an
//! exe the user (or anything running as the user) can overwrite.

use crate::sys::{is_elevated, wstr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, NO_ERROR, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Security::{DuplicateTokenEx, SecurityImpersonation, SetTokenInformation, TokenPrimary, TokenSessionId, TOKEN_ALL_ACCESS};
use windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
use windows::Win32::System::Services::*;
use windows::Win32::System::Threading::{
    CreateEventW, CreateProcessAsUserW, GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, ResetEvent, SetEvent, TerminateProcess,
    WaitForMultipleObjects, WaitForSingleObject, CREATE_NO_WINDOW, INFINITE, PROCESS_INFORMATION, STARTUPINFOW,
};

pub const SERVICE_NAME: &str = "AetherHost";
const DISPLAY_NAME: &str = "Aether Host";
const DESCRIPTION: &str = "Streams this PC to Aether on iPad and iPhone. Runs the host as SYSTEM in the signed-in session so UAC prompts and the lock screen can be used remotely.";
/// Set by the service when it stops; the host watches it and shuts down cleanly.
pub const STOP_EVENT: &str = "Global\\AetherHostStop";
/// Host exit code: the user chose Quit, stop the service until the next boot.
pub const EXIT_QUIT: u32 = 0x51;
/// Host exit code: restart the host now.
pub const EXIT_RESTART: u32 = 0x52;

// ---------------------------------------------------------------------------------------------
// Service control (install / uninstall / start / stop / status)

struct Sc(SC_HANDLE);
impl Drop for Sc {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseServiceHandle(self.0);
        }
    }
}

fn manager(access: u32) -> windows::core::Result<Sc> {
    unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), access).map(Sc) }
}

fn open(access: u32) -> windows::core::Result<Sc> {
    let m = manager(SC_MANAGER_CONNECT)?;
    let name = wstr(SERVICE_NAME);
    unsafe { OpenServiceW(m.0, PCWSTR(name.as_ptr()), access).map(Sc) }
}

fn state(s: &Sc) -> Option<SERVICE_STATUS_CURRENT_STATE> {
    let mut st = SERVICE_STATUS::default();
    unsafe { QueryServiceStatus(s.0, &mut st).ok()? };
    Some(st.dwCurrentState)
}

pub fn installed() -> bool {
    open(SERVICE_QUERY_STATUS).is_ok()
}

pub fn running() -> bool {
    open(SERVICE_QUERY_STATUS).ok().and_then(|s| state(&s)).is_some_and(|s| s == SERVICE_RUNNING || s == SERVICE_START_PENDING)
}

pub fn status_text() -> String {
    match open(SERVICE_QUERY_STATUS) {
        Err(_) => "not installed".into(),
        Ok(s) => match state(&s) {
            Some(SERVICE_RUNNING) => "running".into(),
            Some(SERVICE_STOPPED) => "stopped".into(),
            Some(SERVICE_START_PENDING) => "starting".into(),
            Some(SERVICE_STOP_PENDING) => "stopping".into(),
            Some(o) => format!("state {}", o.0),
            None => "unknown".into(),
        },
    }
}

fn wait_for(s: &Sc, want: SERVICE_STATUS_CURRENT_STATE, timeout: Duration) -> bool {
    let until = Instant::now() + timeout;
    while Instant::now() < until {
        if state(s) == Some(want) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    state(s) == Some(want)
}

pub fn start() -> Result<(), String> {
    let s = open(SERVICE_START | SERVICE_QUERY_STATUS).map_err(|e| format!("open service: {e}"))?;
    if state(&s) == Some(SERVICE_RUNNING) {
        return Ok(());
    }
    unsafe { StartServiceW(s.0, None) }.map_err(|e| format!("start service: {e}"))?;
    if wait_for(&s, SERVICE_RUNNING, Duration::from_secs(10)) { Ok(()) } else { Err("service did not start".into()) }
}

pub fn stop() -> Result<(), String> {
    let s = open(SERVICE_STOP | SERVICE_QUERY_STATUS).map_err(|e| format!("open service: {e}"))?;
    if state(&s) == Some(SERVICE_STOPPED) {
        return Ok(());
    }
    let mut st = SERVICE_STATUS::default();
    if state(&s) != Some(SERVICE_STOP_PENDING) {
        unsafe { ControlService(s.0, SERVICE_CONTROL_STOP, &mut st) }.map_err(|e| format!("stop service: {e}"))?;
    }
    if wait_for(&s, SERVICE_STOPPED, Duration::from_secs(20)) { Ok(()) } else { Err("service did not stop".into()) }
}

/// `%ProgramFiles%\Aether\aether-host.exe`
pub fn installed_exe() -> PathBuf {
    let pf = std::env::var_os("ProgramFiles").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\Program Files"));
    pf.join("Aether").join("aether-host.exe")
}

fn quote(a: &str) -> String {
    if a.is_empty() || a.contains([' ', '\t', '"']) { format!("\"{}\"", a.replace('"', "\\\"")) } else { a.to_string() }
}

/// The options after `--` in the service's command line, as written there.
fn options(cmd: &str) -> Option<String> {
    let (_, o) = cmd.split_once(" service run -- ")?;
    Some(o.trim().to_string())
}

/// The installed service's command line.
fn command_line() -> Option<String> {
    let s = open(SERVICE_QUERY_CONFIG).ok()?;
    let mut need = 0u32;
    unsafe {
        let _ = QueryServiceConfigW(s.0, None, 0, &mut need);
        let mut buf = vec![0u64; (need as usize).div_ceil(8)]; // aligned for the struct
        let c = buf.as_mut_ptr() as *mut QUERY_SERVICE_CONFIGW;
        QueryServiceConfigW(s.0, Some(c), need, &mut need).ok()?;
        (*c).lpBinaryPathName.to_string().ok()
    }
}

/// Install (or update) and start the service. `serve_args` are passed to `aether-host serve`
/// (e.g. `--bind 127.0.0.1:9791`). Needs administrator rights.
pub fn install(serve_args: &[String]) -> Result<(), String> {
    if !is_elevated() {
        return Err("installing the service needs administrator rights".into());
    }
    let src = std::env::current_exe().map_err(|e| e.to_string())?;
    let dst = installed_exe();
    if installed() {
        stop()?; // the installed exe is locked while it runs
    }
    if !same_file(&src, &dst) {
        std::fs::create_dir_all(dst.parent().unwrap()).map_err(|e| format!("create {}: {e}", dst.parent().unwrap().display()))?;
        // Beside the old one first: a copy that fails half way must not leave this PC without a host.
        let new = dst.with_extension("new.exe");
        std::fs::copy(&src, &new).map_err(|e| format!("copy to {}: {e}", new.display()))?;
        std::fs::rename(&new, &dst).map_err(|e| format!("replace {}: {e}", dst.display()))?;
        let _ = crate::config::Config::update(|c| c.installed_from = Some(src.to_string_lossy().into_owned()));
    }
    let mut cmd = format!("\"{}\" service run", dst.display());
    // An update (the installer passes no options) keeps the ones the service was set up with.
    let kept = if serve_args.is_empty() { command_line().as_deref().and_then(options).unwrap_or_default() } else { String::new() };
    if !kept.is_empty() {
        cmd.push_str(" -- ");
        cmd.push_str(&kept);
    }
    if !serve_args.is_empty() {
        cmd.push_str(" --");
        for a in serve_args {
            cmd.push(' ');
            cmd.push_str(&quote(a));
        }
    }
    let path = wstr(&cmd);
    let name = wstr(SERVICE_NAME);
    let display = wstr(DISPLAY_NAME);
    unsafe {
        let svc = match open(SERVICE_ALL_ACCESS) {
            Ok(s) => {
                ChangeServiceConfigW(
                    s.0,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    PCWSTR(path.as_ptr()),
                    PCWSTR::null(),
                    None,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR(display.as_ptr()),
                )
                .map_err(|e| format!("update service: {e}"))?;
                s
            }
            Err(_) => {
                let m = manager(SC_MANAGER_CREATE_SERVICE | SC_MANAGER_CONNECT).map_err(|e| format!("service manager: {e}"))?;
                Sc(CreateServiceW(
                    m.0,
                    PCWSTR(name.as_ptr()),
                    PCWSTR(display.as_ptr()),
                    SERVICE_ALL_ACCESS,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    PCWSTR(path.as_ptr()),
                    PCWSTR::null(),
                    None,
                    PCWSTR::null(),
                    PCWSTR::null(), // LocalSystem
                    PCWSTR::null(),
                )
                .map_err(|e| format!("create service: {e}"))?)
            }
        };
        let mut desc = wstr(DESCRIPTION);
        let d = SERVICE_DESCRIPTIONW { lpDescription: PWSTR(desc.as_mut_ptr()) };
        let _ = ChangeServiceConfig2W(svc.0, SERVICE_CONFIG_DESCRIPTION, Some(&d as *const _ as *const _));
        // If the service process itself dies, the SCM restarts it.
        let mut actions = [SC_ACTION { Type: SC_ACTION_RESTART, Delay: 5000 }; 3];
        let fa = SERVICE_FAILURE_ACTIONSW { dwResetPeriod: 86_400, cActions: 3, lpsaActions: actions.as_mut_ptr(), ..Default::default() };
        let _ = ChangeServiceConfig2W(svc.0, SERVICE_CONFIG_FAILURE_ACTIONS, Some(&fa as *const _ as *const _));
    }
    // The service replaces the "start at sign-in" task; both would fight over the port.
    let _ = crate::tray::set_startup(false);
    firewall(Some(&dst));
    // Ctrl+Alt+Del from the iPad (⌥⌘⌫): services may send the secure attention sequence.
    if let Err(e) = crate::sas::enable_policy() {
        eprintln!("Ctrl+Alt+Del from devices unavailable: {e}");
    }
    start()
}

const FIREWALL_RULE: &str = "Aether Host (service)";

/// Let devices on the local network reach the service's copy of the host (UDP, private networks
/// only). Windows Firewall rules are per program path; without this only Tailscale (which adds
/// its own allow rule) gets through, and iPads on the same Wi-Fi fall back to the slower path.
/// `None` removes the rule.
fn firewall(program: Option<&std::path::Path>) {
    use std::os::windows::process::CommandExt;
    const NO_WINDOW: u32 = 0x0800_0000;
    let netsh = |args: &[&str]| {
        let _ = std::process::Command::new(crate::sys::system32_exe("netsh.exe")).args(args).creation_flags(NO_WINDOW).output();
    };
    let name = format!("name={FIREWALL_RULE}");
    netsh(&["advfirewall", "firewall", "delete", "rule", &name]);
    if let Some(p) = program {
        let prog = format!("program={}", p.display());
        netsh(&["advfirewall", "firewall", "add", "rule", &name, "dir=in", "action=allow", &prog, "protocol=UDP", "profile=private", "enable=yes"]);
    }
}

/// Stop and delete the service, and (unless `keep_exe`) its copy of the exe. Needs administrator
/// rights.
pub fn uninstall(keep_exe: bool) -> Result<(), String> {
    if !is_elevated() {
        return Err("removing the service needs administrator rights".into());
    }
    firewall(None);
    crate::sas::restore_policy();
    if installed() {
        stop()?;
        let s = open(SERVICE_ALL_ACCESS).map_err(|e| format!("open service: {e}"))?;
        unsafe { DeleteService(s.0) }.map_err(|e| format!("delete service: {e}"))?;
    }
    let exe = installed_exe();
    if !keep_exe && exe.exists() {
        // Still running (this very process, or the host shutting down): delete at next boot.
        if std::fs::remove_file(&exe).is_err() {
            use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT};
            // Under another name, so a host installed again before then is not deleted with it.
            let old = exe.with_extension(format!("old-{}.exe", std::process::id()));
            let doomed = if std::fs::rename(&exe, &old).is_ok() { &old } else { &exe };
            let p = wstr(&doomed.to_string_lossy());
            unsafe {
                let _ = MoveFileExW(PCWSTR(p.as_ptr()), PCWSTR::null(), MOVEFILE_DELAY_UNTIL_REBOOT);
            }
        } else if let Some(dir) = exe.parent() {
            let _ = std::fs::remove_dir(dir);
        }
    }
    Ok(())
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Is this process the host the service launched?
pub fn is_service_host() -> bool {
    crate::sys::is_system() && std::env::args().any(|a| a == "--service")
}

// ---------------------------------------------------------------------------------------------
// The service process itself (`aether-host service run`)

static STATUS_HANDLE: AtomicIsize = AtomicIsize::new(0);
static STOP: AtomicIsize = AtomicIsize::new(0);
static SESSION_CHANGED: AtomicIsize = AtomicIsize::new(0);
static CHILD_ARGS: OnceLock<Vec<String>> = OnceLock::new();

fn log(msg: &str) {
    use std::io::Write;
    let path = crate::paths::data_dir().join("service.log");
    // Keep it small: start over past 1 MB.
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 1 << 20) {
        let _ = std::fs::rename(&path, path.with_extension("old.log"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{} {msg}", crate::sys::local_time_string());
    }
}

fn set_status(state: SERVICE_STATUS_CURRENT_STATE, exit_code: u32) {
    let h = STATUS_HANDLE.load(Ordering::Acquire);
    if h == 0 {
        return;
    }
    let accepts = if state == SERVICE_RUNNING { SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_SESSIONCHANGE } else { 0 };
    let st = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: accepts,
        dwWin32ExitCode: exit_code,
        dwWaitHint: if state == SERVICE_STOP_PENDING { 15_000 } else { 0 },
        ..Default::default()
    };
    unsafe {
        let _ = SetServiceStatus(SERVICE_STATUS_HANDLE(h as *mut _), &st);
    }
}

fn event(slot: &AtomicIsize) -> HANDLE {
    HANDLE(slot.load(Ordering::Acquire) as *mut _)
}

unsafe extern "system" fn handler(control: u32, _event_type: u32, _data: *mut core::ffi::c_void, _ctx: *mut core::ffi::c_void) -> u32 {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            set_status(SERVICE_STOP_PENDING, 0);
            let _ = SetEvent(event(&STOP));
            NO_ERROR.0
        }
        SERVICE_CONTROL_SESSIONCHANGE => {
            let _ = SetEvent(event(&SESSION_CHANGED));
            NO_ERROR.0
        }
        SERVICE_CONTROL_INTERROGATE => NO_ERROR.0,
        _ => 120, // ERROR_CALL_NOT_IMPLEMENTED
    }
}

/// Entry point of `aether-host service run`: hand the thread to the service control manager.
/// `child_args` are appended to `serve --service`.
pub fn run_dispatcher(child_args: Vec<String>) -> Result<(), String> {
    let _ = CHILD_ARGS.set(child_args);
    let mut name = wstr(SERVICE_NAME);
    let table = [
        SERVICE_TABLE_ENTRYW { lpServiceName: PWSTR(name.as_mut_ptr()), lpServiceProc: Some(service_main) },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }
        .map_err(|e| format!("{e} (`service run` is started by Windows; use `aether-host service install`)"))
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
    let name = wstr(SERVICE_NAME);
    let Ok(h) = RegisterServiceCtrlHandlerExW(PCWSTR(name.as_ptr()), Some(handler), None) else { return };
    STATUS_HANDLE.store(h.0 as isize, Ordering::Release);
    set_status(SERVICE_START_PENDING, 0);
    let (Ok(stop), Ok(changed)) = (CreateEventW(None, true, false, PCWSTR::null()), CreateEventW(None, false, false, PCWSTR::null())) else {
        set_status(SERVICE_STOPPED, 1);
        return;
    };
    STOP.store(stop.0 as isize, Ordering::Release);
    SESSION_CHANGED.store(changed.0 as isize, Ordering::Release);
    let stop_name = wstr(STOP_EVENT);
    let child_stop = CreateEventW(None, true, false, PCWSTR(stop_name.as_ptr())).unwrap_or_default();
    serve_sas(stop);
    set_status(SERVICE_RUNNING, 0);
    log("service started");
    supervise(stop, changed, child_stop);
    log("service stopped");
    set_status(SERVICE_STOPPED, 0);
}

/// Send Ctrl+Alt+Del whenever the host signals [`crate::sas::EVENT`]: Windows ignores `SendSAS`
/// from the host (a SYSTEM process in the console session) and only honours it from a service.
/// The event's DACL lets only SYSTEM open it.
unsafe fn serve_sas(stop: HANDLE) {
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    let sddl = wstr("D:P(A;;GA;;;SY)");
    let mut sd = PSECURITY_DESCRIPTOR::default();
    if let Err(e) = ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(sddl.as_ptr()), SDDL_REVISION_1, &mut sd, None) {
        log(&format!("Ctrl+Alt+Del relay unavailable: {e}"));
        return;
    }
    let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0, bInheritHandle: false.into() };
    let name = wstr(crate::sas::EVENT);
    let ev = CreateEventW(Some(&sa), false, false, PCWSTR(name.as_ptr()));
    let _ = LocalFree(Some(HLOCAL(sd.0)));
    let ev = match ev {
        Ok(ev) => ev,
        Err(e) => {
            log(&format!("Ctrl+Alt+Del relay unavailable: {e}"));
            return;
        }
    };
    let (ev, stop) = (ev.0 as isize, stop.0 as isize);
    std::thread::spawn(move || loop {
        let r = WaitForMultipleObjects(&[HANDLE(ev as *mut _), HANDLE(stop as *mut _)], false, INFINITE);
        if r != WAIT_OBJECT_0 {
            return;
        }
        match crate::sas::send_direct() {
            Ok(()) => log("Ctrl+Alt+Del sent for the host"),
            Err(e) => log(&format!("Ctrl+Alt+Del failed: {e}")),
        }
    });
}

struct Child {
    process: HANDLE,
    session: u32,
}

/// Run the host in the console session until the service is told to stop.
unsafe fn supervise(stop: HANDLE, changed: HANDLE, child_stop: HANDLE) {
    let mut backoff = Duration::from_secs(1);
    loop {
        if WaitForSingleObject(stop, 0) == WAIT_OBJECT_0 {
            return;
        }
        let session = WTSGetActiveConsoleSessionId();
        if session == u32::MAX {
            // Between sessions (console being switched): wait for one.
            let _ = WaitForMultipleObjects(&[stop, changed], false, 1000);
            continue;
        }
        let _ = ResetEvent(child_stop);
        let child = match launch(session) {
            Ok(c) => c,
            Err(e) => {
                log(&format!("could not start the host in session {session}: {e}"));
                if WaitForMultipleObjects(&[stop, changed], false, 5000) == WAIT_OBJECT_0 {
                    return;
                }
                continue;
            }
        };
        log(&format!("host started in session {}", child.session));
        let started = Instant::now();
        let mut code = None;
        loop {
            let r = WaitForMultipleObjects(&[child.process, stop, changed], false, INFINITE);
            if r == WAIT_OBJECT_0 {
                let mut c = 0u32;
                let _ = GetExitCodeProcess(child.process, &mut c);
                code = Some(c);
                break;
            } else if r.0 == WAIT_OBJECT_0.0 + 1 {
                end(&child, child_stop);
                return;
            } else if r.0 == WAIT_OBJECT_0.0 + 2 {
                let now = WTSGetActiveConsoleSessionId();
                if now != child.session {
                    log(&format!("console moved to session {now}: restarting the host there"));
                    end(&child, child_stop);
                    break;
                }
            } else {
                // WAIT_FAILED: should not happen; relaunch, but not in a tight loop.
                std::thread::sleep(Duration::from_secs(1));
                break;
            }
        }
        let _ = CloseHandle(child.process);
        match code {
            None => backoff = Duration::from_secs(1),
            Some(EXIT_QUIT) => {
                log("host quit from its menu: stopping the service until the next restart");
                return;
            }
            Some(EXIT_RESTART) => {
                log("host asked to be restarted");
                backoff = Duration::from_secs(1);
            }
            Some(c) => {
                log(&format!("host exited with code {c:#x}"));
                if started.elapsed() > Duration::from_secs(60) {
                    backoff = Duration::from_secs(1);
                }
                // A session change also cuts the wait short (e.g. the user just signed in).
                if WaitForMultipleObjects(&[stop, changed], false, backoff.as_millis() as u32) == WAIT_OBJECT_0 {
                    return;
                }
                backoff = (backoff * 2).min(Duration::from_secs(30));
            }
        }
    }
}

/// Ask the host to shut down cleanly (it restores displays), then make sure it is gone.
unsafe fn end(child: &Child, child_stop: HANDLE) {
    let _ = SetEvent(child_stop);
    if WaitForSingleObject(child.process, 10_000) == WAIT_TIMEOUT {
        log("host did not stop within 10 s: terminating it");
        let _ = TerminateProcess(child.process, 1);
        let _ = WaitForSingleObject(child.process, 5_000);
    }
}

/// `aether-host serve --service …` in `session` with this service's own SYSTEM token.
unsafe fn launch(session: u32) -> windows::core::Result<Child> {
    use windows::Win32::Security::{TOKEN_ADJUST_DEFAULT, TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_QUERY};
    let mut own = HANDLE::default();
    OpenProcessToken(GetCurrentProcess(), TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_SESSIONID | TOKEN_ADJUST_DEFAULT, &mut own)?;
    let mut token = HANDLE::default();
    let r = DuplicateTokenEx(own, TOKEN_ALL_ACCESS, None, SecurityImpersonation, TokenPrimary, &mut token);
    let _ = CloseHandle(own);
    r?;
    let result = (|| {
        SetTokenInformation(token, TokenSessionId, &session as *const u32 as *const _, 4)?;
        let exe = std::env::current_exe().map_err(|_| windows::core::Error::from_win32())?;
        let mut cmd = format!("\"{}\" serve --service", exe.display());
        for a in CHILD_ARGS.get().map(|v| v.as_slice()).unwrap_or_default() {
            cmd.push(' ');
            cmd.push_str(&quote(a));
        }
        let mut cmdw = wstr(&cmd);
        let desktop = wstr("winsta0\\default");
        let si = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, lpDesktop: PWSTR(desktop.as_ptr() as *mut _), ..Default::default() };
        let mut pi = PROCESS_INFORMATION::default();
        CreateProcessAsUserW(Some(token), PCWSTR::null(), Some(PWSTR(cmdw.as_mut_ptr())), None, None, false, CREATE_NO_WINDOW, None, PCWSTR::null(), &si, &mut pi)?;
        let _ = CloseHandle(pi.hThread);
        Ok(Child { process: pi.hProcess, session })
    })();
    let _ = CloseHandle(token);
    result
}

/// In the host the service launched: call `on_stop` (once) when the service wants it gone.
pub fn watch_stop_event(on_stop: impl FnOnce() + Send + 'static) {
    use windows::Win32::System::Threading::{OpenEventW, SYNCHRONIZATION_SYNCHRONIZE};
    let name = wstr(STOP_EVENT);
    let Ok(ev) = (unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(name.as_ptr())) }) else {
        eprintln!("service stop event not found; the service will terminate this host when it stops");
        return;
    };
    let ev = ev.0 as isize;
    std::thread::spawn(move || unsafe {
        let _ = WaitForSingleObject(HANDLE(ev as *mut _), INFINITE);
        on_stop();
    });
}
