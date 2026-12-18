//! Aether Setup: installs, updates and removes the Aether host on Windows.
//!
//! One exe, three faces:
//!
//!   aether-setup.exe                      the installer window (as the user)
//!   Aether.exe --about                    Start menu: "Aether is running, connect at …"
//!   Aether.exe --uninstall [--silent]     Apps & Features → Uninstall
//!     [--remove-data] [--remove-vdd]      also settings/logs; the virtual display Aether added
//!
//! The window runs as the user. Only the work itself runs elevated, in a second copy of this
//! exe started through one UAC prompt (`--worker install|uninstall --progress <file>`); it
//! reports each step as a JSON line in the progress file, which the window follows. The worker
//! does no service work of its own: it runs the embedded `aether-host.exe service install`
//! (or `uninstall`), the same code the tray and command line use.
//!
//! The UI is HTML in WebView2 (present on every Windows 11 PC) over a Mica window, so the
//! animation can be as smooth as the iPad app's; see `ui/index.html`.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(windows)]
mod sys;
#[cfg(windows)]
mod window;
#[cfg(windows)]
mod worker;

#[cfg(not(windows))]
fn main() {
    eprintln!("aether-setup is a Windows installer");
}

#[cfg(windows)]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |f: &str| args.iter().any(|a| a == f);
    let value = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();

    if let Some(job) = value("--worker") {
        // Elevated half: do the work, report through the progress file, exit with 0 on success.
        let progress = value("--progress").map(std::path::PathBuf::from);
        let ok = match job.as_str() {
            "install" => worker::install(progress.as_deref(), worker::InstallOptions { shortcut: has("--shortcut"), vdd: has("--vdd") }),
            "uninstall" => worker::uninstall(progress.as_deref(), worker::UninstallOptions { remove_data: has("--remove-data"), remove_vdd: has("--remove-vdd") }),
            _ => false,
        };
        std::process::exit(if ok { 0 } else { 1 });
    }

    if has("--silent") {
        // Scripted (or QuietUninstallString): no window; elevate once if needed and wait.
        let code = if has("--uninstall") {
            let mut a = vec!["--worker", "uninstall"];
            if has("--remove-data") {
                a.push("--remove-data");
            }
            if has("--remove-vdd") {
                a.push("--remove-vdd");
            }
            sys::run_self_elevated_wait(&a)
        } else {
            let mut a = vec!["--worker", "install"];
            if !has("--no-shortcut") {
                a.push("--shortcut");
            }
            if has("--vdd") {
                a.push("--vdd");
            }
            sys::run_self_elevated_wait(&a)
        };
        std::process::exit(code as i32);
    }

    if has("--start-service") {
        // Elevated helper for --about below: start the installed service, nothing else.
        std::process::exit(if aether_host_windows::service::start().is_ok() { 0 } else { 1 });
    }
    let mode = if has("--uninstall") {
        // The installed copy can't delete itself while it runs: carry on from a temporary copy.
        if sys::relaunch_outside_install_dir(&["--uninstall"]) {
            return;
        }
        window::Mode::Uninstall
    } else if has("--about") {
        // Quit in the tray stops the service until the next restart; opening Aether from the Start
        // menu brings it back (one UAC prompt when this account may not start services).
        use aether_host_windows::service;
        if service::installed() && !service::running() && service::start().is_err() && !aether_host_windows::sys::is_elevated() {
            sys::run_self_elevated_wait(&["--start-service"]);
        }
        window::Mode::About
    } else {
        window::Mode::Install
    };
    if let Err(e) = window::run(mode) {
        sys::error_box(&format!("Aether Setup could not open its window.\n\n{e}\n\nIt needs the Microsoft Edge WebView2 Runtime, which comes with Windows 11."));
    }
}
