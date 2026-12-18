//! Where the host keeps its files.
//!
//! An elevated or SYSTEM host (the service, the tray started as administrator) uses
//! `%ProgramData%\Aether`, which is the same for every account, so the service and an elevated
//! tray host share settings, logs and the display-restore state. A host running as a plain user
//! cannot write files the service created there, so it falls back to `%LOCALAPPDATA%\Aether`;
//! readers ([`data_dirs`]) look in both.

use std::path::PathBuf;

pub fn program_data() -> Option<PathBuf> {
    std::env::var_os("ProgramData").map(|p| PathBuf::from(p).join("Aether"))
}

fn local_app_data() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("Aether"))
}

/// This process's data directory (created on first use). `AETHER_DATA_DIR` overrides it (tests:
/// a second host on another port with its own key and paired devices).
pub fn data_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("AETHER_DATA_DIR") {
        let d = PathBuf::from(d);
        let _ = std::fs::create_dir_all(&d);
        return d;
    }
    let dir = if crate::sys::is_elevated() { program_data().or_else(local_app_data) } else { local_app_data().or_else(program_data) }
        .unwrap_or_else(|| std::env::temp_dir().join("Aether"));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Every directory a host may have written to, this process's own first.
pub fn data_dirs() -> Vec<PathBuf> {
    let mut v = vec![data_dir()];
    for d in [program_data(), local_app_data()].into_iter().flatten() {
        if !v.contains(&d) {
            v.push(d);
        }
    }
    v
}

pub fn config_file() -> PathBuf {
    data_dir().join("config.json")
}

pub fn log_file() -> PathBuf {
    data_dir().join("host.log")
}

pub fn sessions_dir() -> PathBuf {
    data_dir().join("sessions")
}

/// Every sessions directory, this process's own first.
pub fn sessions_dirs() -> Vec<PathBuf> {
    data_dirs().into_iter().map(|d| d.join("sessions")).collect()
}

/// The pre-service location of the display-restore files (`%LOCALAPPDATA%\Aether` of whoever
/// ran the host), still checked so a layout saved by an older host is restored.
pub fn legacy_dir() -> Option<PathBuf> {
    local_app_data()
}
