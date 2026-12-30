//! Follow the input desktop. A UAC prompt (and the lock and sign-in screens) switch Windows to
//! the secure `Winlogon` desktop; Desktop Duplication and `SendInput` only work on the desktop
//! that currently receives input, so the capture and input threads move themselves there. Only a
//! SYSTEM process (the service-launched host) may open `Winlogon`; elsewhere switching fails and
//! the host simply waits until the user's desktop is back.

use std::cell::Cell;
use windows::Win32::Foundation::{GENERIC_ALL, HANDLE};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetThreadDesktop, GetUserObjectInformationW, OpenInputDesktop, SetThreadDesktop, DESKTOP_ACCESS_FLAGS,
    DESKTOP_CONTROL_FLAGS, HDESK, UOI_NAME,
};
use windows::Win32::System::Threading::GetCurrentThreadId;

thread_local! {
    /// The desktop handle this thread was moved to; kept open while the thread uses it.
    static OPENED: Cell<Option<isize>> = const { Cell::new(None) };
}

fn name_of(desk: HDESK) -> Option<String> {
    let mut buf = [0u16; 128];
    let mut needed = 0u32;
    unsafe {
        GetUserObjectInformationW(HANDLE(desk.0), UOI_NAME, Some(buf.as_mut_ptr() as *mut _), (buf.len() * 2) as u32, Some(&mut needed)).ok()?;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..end]))
}

/// Name of the desktop receiving input ("Default", "Winlogon", "Screen-saver"), if this process
/// may open it.
pub fn input_desktop_name() -> Option<String> {
    unsafe {
        let d = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(GENERIC_ALL.0)).ok()?;
        let n = name_of(d);
        let _ = CloseDesktop(d);
        n
    }
}

/// Name of the calling thread's desktop.
pub fn thread_desktop_name() -> Option<String> {
    unsafe { name_of(GetThreadDesktop(GetCurrentThreadId()).ok()?) }
}

/// Move the calling thread to the input desktop if it is elsewhere. `Ok(Some(name))` after a
/// switch, `Ok(None)` if it already was there. Fails when the input desktop cannot be opened
/// (not SYSTEM and the secure desktop is up) or the thread owns windows.
pub fn follow_input_desktop() -> windows::core::Result<Option<String>> {
    unsafe {
        let d = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(GENERIC_ALL.0))?;
        let new = name_of(d);
        if new.is_some() && new == thread_desktop_name() {
            let _ = CloseDesktop(d);
            return Ok(None);
        }
        if let Err(e) = SetThreadDesktop(d) {
            let _ = CloseDesktop(d);
            return Err(e);
        }
        if let Some(old) = OPENED.with(|o| o.replace(Some(d.0 as isize))) {
            let _ = CloseDesktop(HDESK(old as *mut _));
        }
        Ok(Some(new.unwrap_or_default()))
    }
}

/// Run `f` on the desktop that receives input. Windows refuses display changes ("access denied")
/// from a thread on any other one, as while a UAC prompt or the sign-in screen is up. Uses a thread
/// of its own when it has to move; where that isn't allowed (not SYSTEM), `f` runs all the same.
pub fn on_input_desktop<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    if !switched() {
        return f();
    }
    std::thread::scope(|s| {
        let moved = s.spawn(|| {
            let home = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
            let _ = follow_input_desktop();
            let r = f();
            // Back, so the handle can be closed: it can't be while a thread is on that desktop.
            if let (Ok(home), Some(d)) = (home, OPENED.with(|o| o.take())) {
                unsafe {
                    let _ = SetThreadDesktop(home);
                    let _ = CloseDesktop(HDESK(d as *mut _));
                }
            }
            r
        });
        moved.join().unwrap_or_else(|e| std::panic::resume_unwind(e))
    })
}

/// Is the user's own desktop the one on screen, not a UAC prompt or the sign-in screen?
pub fn is_users() -> bool {
    input_desktop_name().is_some_and(|n| n.eq_ignore_ascii_case("Default"))
}

/// macOS only: another account has the screen.
pub fn elsewhere() -> bool {
    false
}

/// Cheap check for the input thread: is the input desktop different from this thread's?
pub fn switched() -> bool {
    match input_desktop_name() {
        Some(n) => thread_desktop_name().is_some_and(|t| t != n),
        None => true, // cannot open it: it is the secure desktop and we are not SYSTEM, or in flux
    }
}
