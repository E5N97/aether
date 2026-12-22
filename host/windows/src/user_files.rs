//! File work as the person signed in at this PC. The host usually runs as SYSTEM, which may read
//! and write anything: a device must only ever reach what its owner's own account can.

use aether_host_core::files::Refused;
use anyhow::Result;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{ImpersonateLoggedOnUser, RevertToSelf};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::RemoteDesktop::{WTSGetActiveConsoleSessionId, WTSQueryUserToken};
use windows::Win32::UI::Shell::{FOLDERID_Downloads, SHGetKnownFolderPath, KF_FLAG_DEFAULT};

struct Token(HANDLE);

impl Drop for Token {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// The signed-in user's token; None when this process is that user already.
fn user() -> Result<Option<Token>> {
    if !crate::sys::is_system() {
        return Ok(None);
    }
    let mut t = HANDLE::default();
    unsafe { WTSQueryUserToken(WTSGetActiveConsoleSessionId(), &mut t) }.map_err(|_| Refused("Nobody is signed in on this PC".into()))?;
    Ok(Some(Token(t)))
}

/// Back to SYSTEM however the work ends.
struct Impersonating;

impl Drop for Impersonating {
    fn drop(&mut self) {
        if unsafe { RevertToSelf() }.is_err() {
            // This thread would go on under the wrong account.
            std::process::abort();
        }
    }
}

pub fn as_user(f: &mut dyn FnMut()) -> Result<()> {
    match user()? {
        None => f(),
        Some(t) => {
            unsafe { ImpersonateLoggedOnUser(t.0)? };
            let _back = Impersonating;
            f();
        }
    }
    Ok(())
}

/// The signed-in user's Downloads folder, wherever they have put it.
pub fn downloads() -> Result<PathBuf> {
    let t = user()?;
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, t.as_ref().map(|t| t.0))?;
        let s = p.to_string();
        CoTaskMemFree(Some(p.0 as *const _));
        Ok(PathBuf::from(s?))
    }
}

pub fn received(_path: &Path) {}

#[cfg(test)]
mod tests {
    #[test]
    fn finds_downloads_and_runs_the_work() {
        assert!(super::downloads().unwrap().is_absolute());
        let mut n = 0;
        super::as_user(&mut || n += 1).unwrap();
        assert_eq!(n, 1);
    }
}
