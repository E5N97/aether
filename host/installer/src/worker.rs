//! The elevated half of setup: the steps themselves. Each step is reported to the window as a
//! JSON line in the progress file: `{"step":"service","state":"active"}`, then `"done"` (with an
//! optional `detail`) or `"error"` (with `error`), and finally `{"finished":true,"ok":…}`.
//!
//! Service work is not done here: the embedded `aether-host.exe` does it (`service install` /
//! `service uninstall`), so the installer and the tray's "Run as service" share one code path.

use crate::sys;
use serde_json::json;
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// `%ProgramData%\Aether\setup.log`: every step and error of every install and uninstall, so a
/// failure is still explained when nobody saw the window (silent or remote installs). Written by
/// the elevated half only; kept under 256 KB by starting afresh.
static LOG_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn setup_log(line: &str) {
    use std::sync::Mutex;
    if LOG_OFF.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    static LOG: Mutex<Option<std::fs::File>> = Mutex::new(None);
    let mut g = LOG.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_none() {
        let dir = PathBuf::from(std::env::var_os("ProgramData").unwrap_or_else(|| "C:\\ProgramData".into())).join("Aether");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("setup.log");
        let big = std::fs::metadata(&path).is_ok_and(|m| m.len() > 256 * 1024);
        *g = std::fs::OpenOptions::new().create(true).write(true).append(!big).truncate(big).open(path).ok();
    }
    if let Some(f) = g.as_mut() {
        let _ = writeln!(f, "{} {line}", aether_host_windows::sys::local_time_string());
        let _ = f.flush();
    }
}

/// The release `aether-host.exe` this setup installs (see build.rs).
static PAYLOAD: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/payload.exe"));
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn has_payload() -> bool {
    PAYLOAD.len() > 1024 && PAYLOAD.starts_with(b"MZ")
}

pub struct InstallOptions {
    pub shortcut: bool,
    /// Install the Zako virtual display driver (embedded, pinned to a tested release).
    pub vdd: bool,
}

/// Zako VDD v0.18.2 (MIT, github.com/qiin2333/zako-vdd), the release Aether is tested with.
/// Checked against its pinned SHA-256 before anything is extracted (vdd_setup::verify_zip).
static VDD_ZIP: &[u8] = include_bytes!("../assets/zakovdd-0.18.2.zip");

fn setup_vdd() -> Result<Option<String>, String> {
    if aether_host_windows::vdd::installed() {
        return Ok(Some(repair_vdd_config()?.unwrap_or("already installed").into()));
    }
    let dir = unpack_vdd()?;
    let config = aether_host_windows::vdd_setup::config_dir();
    aether_host_windows::vdd_setup::install(&dir, &config)?;
    // The adapter takes a moment to start and publish its interface.
    let until = Instant::now() + Duration::from_secs(15);
    while Instant::now() < until && !aether_host_windows::vdd::installed() {
        std::thread::sleep(Duration::from_millis(300));
    }
    Ok(None)
}

/// Aether 1.0's "remove data" could delete the driver's settings folder and leave the driver
/// pointing at it (it then runs on built-in defaults): put the folder back. Runs on every install
/// and update with the driver present, whether or not the virtual display switch was shown.
fn repair_vdd_config() -> Result<Option<&'static str>, String> {
    if !aether_host_windows::vdd::installed() || !aether_host_windows::vdd_setup::config_missing() {
        return Ok(None);
    }
    let dir = unpack_vdd()?;
    aether_host_windows::vdd_setup::repair_config(&dir)?;
    Ok(Some("virtual display settings restored"))
}

/// Unpack the bundled driver release into the staging folder; returns that folder.
fn unpack_vdd() -> Result<PathBuf, String> {
    // Integrity first: a modified or corrupted driver bundle stops here, before any file is
    // written, any certificate trusted or any device created.
    aether_host_windows::vdd_setup::verify_zip(VDD_ZIP)?;
    let dir = staging().join("vdd");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let zip = staging().join("zakovdd.zip");
    std::fs::write(&zip, VDD_ZIP).map_err(|e| format!("write {}: {e}", zip.display()))?;
    // Full System32 path: this runs elevated, from a folder (Downloads) anything may sit in.
    let out = std::process::Command::new(aether_host_windows::sys::system32_exe("tar.exe"))
        .arg("-xf")
        .arg(&zip)
        .arg("-C")
        .arg(&dir)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("unpack the display driver: {e}"))?;
    if !out.status.success() {
        return Err("unpack the display driver: tar failed".into());
    }
    Ok(dir)
}

pub struct UninstallOptions {
    pub remove_data: bool,
    /// Also remove the virtual display parts Aether's installer added (and only those).
    pub remove_vdd: bool,
}

struct Progress(Option<std::fs::File>);

impl Progress {
    fn open(path: Option<&Path>) -> Progress {
        Progress(path.and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok()))
    }
    fn send(&mut self, v: serde_json::Value) {
        setup_log(&v.to_string());
        match &mut self.0 {
            Some(f) => {
                let _ = writeln!(f, "{v}");
                let _ = f.flush();
            }
            None => println!("{v}"),
        }
    }
    /// Run one step: report it active, then done (with what `f` returns) or failed.
    fn step(&mut self, id: &str, f: impl FnOnce() -> Result<Option<String>, String>) -> Result<(), String> {
        self.send(json!({ "step": id, "state": "active" }));
        let started = Instant::now();
        let r = f();
        // Let each step be seen: a step that takes 5 ms would only flicker in the window.
        if let Some(rest) = Duration::from_millis(450).checked_sub(started.elapsed()) {
            std::thread::sleep(rest);
        }
        match r {
            Ok(detail) => {
                self.send(json!({ "step": id, "state": "done", "detail": detail }));
                Ok(())
            }
            Err(e) => {
                self.send(json!({ "step": id, "state": "error", "error": e }));
                Err(e)
            }
        }
    }
    fn finish(&mut self, r: &Result<(), String>) {
        self.send(json!({ "finished": true, "ok": r.is_ok(), "error": r.as_ref().err() }));
    }
}

/// `%ProgramFiles%\Aether\.setup`: where the embedded host is unpacked to run. Inside Program
/// Files, so nothing running as the user can swap it before it runs as administrator.
fn staging() -> PathBuf {
    sys::install_dir().join(".setup")
}

fn unpack() -> Result<PathBuf, String> {
    if !has_payload() {
        return Err("This copy of Aether Setup was built without the Aether host inside it.".into());
    }
    let dir = staging();
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let exe = dir.join("aether-host.exe");
    std::fs::write(&exe, PAYLOAD).map_err(|e| format!("write {}: {e}", exe.display()))?;
    Ok(exe)
}

/// Run `aether-host.exe args…` without a console; its last line of output on failure.
fn host(exe: &Path, args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new(exe)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("could not run {}: {e}", exe.display()))?;
    let text = |b: &[u8]| String::from_utf8_lossy(b).trim().to_string();
    if out.status.success() {
        Ok(text(&out.stdout))
    } else {
        let err = text(&out.stderr);
        let err = if err.is_empty() { text(&out.stdout) } else { err };
        setup_log(&format!("aether-host {} failed ({}):\n{err}", args.join(" "), out.status));
        let line = err.lines().last().unwrap_or("").trim_start_matches("Error: ").to_string();
        Err(if line.is_empty() { format!("aether-host {} failed ({})", args.join(" "), out.status) } else { line })
    }
}

/// Delete a file now, or at the next restart if it's in use.
fn remove_file(p: &Path) {
    if p.exists() && std::fs::remove_file(p).is_err() {
        use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT};
        let w = sys::wstr(&p.to_string_lossy());
        unsafe {
            let _ = MoveFileExW(windows::core::PCWSTR(w.as_ptr()), windows::core::PCWSTR::null(), MOVEFILE_DELAY_UNTIL_REBOOT);
        }
    }
}

fn com() {
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
}

/// Copy this exe to `%ProgramFiles%\Aether\Aether.exe` (Start menu entry and uninstaller).
fn copy_self() -> Result<(), String> {
    let src = std::env::current_exe().map_err(|e| e.to_string())?;
    let dst = sys::app_exe();
    if src.canonicalize().ok() == dst.canonicalize().ok() {
        return Ok(());
    }
    if std::fs::copy(&src, &dst).is_err() {
        // Open (e.g. the About window): move it aside, it goes at the next restart.
        let old = dst.with_extension(format!("old-{}.exe", std::process::id()));
        std::fs::rename(&dst, &old).map_err(|e| format!("replace {}: {e}", dst.display()))?;
        remove_file(&old);
        std::fs::copy(&src, &dst).map_err(|e| format!("copy to {}: {e}", dst.display()))?;
    }
    Ok(())
}

/// Ask the freshly installed host whether it answers, as the iPad's library does.
fn probe() -> Result<Option<String>, String> {
    let exe = aether_host_windows::service::installed_exe();
    let until = Instant::now() + Duration::from_secs(25);
    let mut last = String::new();
    while Instant::now() < until {
        match host(&exe, &["probe", "127.0.0.1:9777"]) {
            // A "device key …" line can come first (pairing).
            Ok(out) if out.lines().any(|l| l.starts_with("online")) => {
                // "online, rtt 0.31 ms, host key …" → "0.31 ms"
                let line = out.lines().find(|l| l.starts_with("online")).unwrap_or_default();
                let rtt = line.split("rtt ").nth(1).and_then(|s| s.split(',').next()).map(str::to_string);
                return Ok(rtt);
            }
            Ok(out) => last = out,
            Err(e) => last = e,
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Err(format!("Aether is installed but did not answer on port 9777 ({}). The host log in C:\\ProgramData\\Aether says why.", last.trim()))
}

pub fn install(progress: Option<&Path>, opts: InstallOptions) -> bool {
    com();
    setup_log(&format!("install {} (vdd {}, shortcut {})", env!("CARGO_PKG_VERSION"), opts.vdd, opts.shortcut));
    let mut p = Progress::open(progress);
    let r = (|| {
        let mut exe = PathBuf::new();
        p.step("prepare", || {
            exe = unpack()?;
            Ok(None)
        })?;
        // Stops a running copy (upgrade), copies the host, registers the service, opens the
        // firewall for the local network and starts it.
        p.step("service", || host(&exe, &["service", "install"]).map(|_| None))?;
        p.step("files", || {
            copy_self()?;
            sys::register_uninstaller()?;
            if opts.shortcut {
                sys::create_shortcut()?;
            } else {
                sys::remove_shortcut();
            }
            // With the switch hidden (driver already installed) the display step doesn't run.
            if opts.vdd {
                return Ok(None);
            }
            match repair_vdd_config() {
                Ok(done) => Ok(done.map(String::from)),
                Err(e) => {
                    eprintln!("vdd: {e}");
                    Ok(None) // never fails the update
                }
            }
        })?;
        if opts.vdd {
            p.step("display", setup_vdd)?;
        }
        p.step("verify", probe)
    })();
    let _ = std::fs::remove_dir_all(staging());
    if r.is_err() {
        restart_service();
    }
    p.finish(&r);
    r.is_ok()
}

/// After a failed install: an upgrade stops the service first, so without this a failure part
/// way leaves the PC offline until someone at it starts it again (a remote update can't).
/// Starts whatever is installed, old or new.
fn restart_service() {
    if !aether_host_windows::service::installed() {
        return;
    }
    match aether_host_windows::service::start() {
        Ok(()) => setup_log("install failed: the Aether service is running (started again if it had stopped)"),
        Err(e) => setup_log(&format!("install failed and the Aether service could not be started: {e}")),
    }
}

pub fn uninstall(progress: Option<&Path>, opts: UninstallOptions) -> bool {
    // Removing settings and files deletes %ProgramData%\Aether: an open log there would stop it.
    LOG_OFF.store(opts.remove_data, std::sync::atomic::Ordering::Relaxed);
    setup_log(&format!("uninstall {} (remove vdd {})", env!("CARGO_PKG_VERSION"), opts.remove_vdd));
    let mut p = Progress::open(progress);
    let r = (|| {
        p.step("service", || {
            // The embedded host, or the installed one if this copy has none.
            let exe = unpack().or_else(|e| {
                let installed = aether_host_windows::service::installed_exe();
                if installed.exists() { Ok(installed) } else { Err(e) }
            });
            match exe {
                Ok(exe) => host(&exe, &["service", "uninstall"]).map(|_| None),
                Err(_) if !aether_host_windows::service::installed() => Ok(None), // nothing to remove
                Err(e) => Err(e),
            }
        })?;
        if opts.remove_vdd {
            // After the service (which holds the driver open) has stopped.
            p.step("display", || aether_host_windows::vdd_setup::remove_owned().map(Some))?;
        }
        p.step("files", || {
            sys::remove_shortcut();
            sys::unregister_uninstaller();
            let dir = sys::install_dir();
            let _ = std::fs::remove_dir_all(staging());
            remove_file(&dir.join("aether-host.exe"));
            remove_file(&sys::app_exe());
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().to_lowercase();
                    if name.starts_with("aether.old-") {
                        remove_file(&e.path());
                    }
                }
            }
            let _ = std::fs::remove_dir(&dir); // only if empty
            if opts.remove_data {
                for d in aether_host_windows::paths::data_dirs() {
                    let _ = std::fs::remove_dir_all(d);
                }
            }
            // This copy runs from the temp folder (see main): tidy it away at the next restart.
            if let Ok(me) = std::env::current_exe() {
                if me.starts_with(std::env::temp_dir()) {
                    remove_file(&me);
                }
            }
            Ok(None)
        })
    })();
    p.finish(&r);
    r.is_ok()
}
