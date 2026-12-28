//! Show something when a device connects to a PC that was asleep or locked.
//!
//! - Woken over the network, Windows leaves the screen off until somebody uses the PC, and draws
//!   nothing. Asking to keep the display on (`ES_DISPLAY_REQUIRED`) does not turn it on; input does.
//! - The picture with the clock in front of the sign-in box is an app on the user's own desktop. It
//!   can stay blank when the displays change under it. Any key lifts it, as on the PC itself; the
//!   sign-in box behind it is drawn properly, and still wants the PIN or password.

use crate::desktop;
use std::time::Duration;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

/// How often to press before giving up, and how long each press gets to work.
const PRESSES: u32 = 3;
const LOOKS: u32 = 15;
const LOOK_EVERY: Duration = Duration::from_millis(100);

/// Turn the screen on, if it is off: one step of the mouse and back.
pub fn screen() {
    let step = |dx| INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy: 0, mouseData: 0, dwFlags: MOUSEEVENTF_MOVE, time: 0, dwExtraInfo: 0 } },
    };
    desktop::on_input_desktop(|| {
        inject(&[step(1), step(-1)]);
    });
}

/// Locked, with the picture still in front of the sign-in box: lift it. Returns at once otherwise.
pub fn show_sign_in() {
    let space = |up| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: 0x39, dwFlags: KEYEVENTF_SCANCODE | up, time: 0, dwExtraInfo: 0 },
        },
    };
    // Down and up in one call: the desktop may change right after it.
    let press = || {
        inject(&[space(KEYBD_EVENT_FLAGS(0)), space(KEYEVENTF_KEYUP)]);
    };
    match lift(covered, press, || std::thread::sleep(LOOK_EVERY)) {
        (0, _) => {}
        (_, true) => println!("  the PC is locked: showing its sign-in box"),
        (n, false) => println!("  the PC is locked and its lock screen did not lift ({n} tries)"),
    }
}

/// Locked, and not yet at the sign-in box (which has a desktop of its own, `Winlogon`).
fn covered() -> bool {
    locked() == Some(true) && desktop::is_users()
}

/// Press while `covered`, looking again between presses. How many presses, and whether it lifted.
fn lift(mut covered: impl FnMut() -> bool, mut press: impl FnMut(), mut wait: impl FnMut()) -> (u32, bool) {
    for n in 0..PRESSES {
        if !covered() {
            return (n, true);
        }
        press();
        for _ in 0..LOOKS {
            wait();
            if !covered() {
                return (n + 1, true);
            }
        }
    }
    (PRESSES, false)
}

/// Is this Windows session locked? None when Windows doesn't say.
pub fn locked() -> Option<bool> {
    use windows::Win32::System::RemoteDesktop::*;
    match session()?.SessionFlags as u32 {
        WTS_SESSIONSTATE_LOCK => Some(true),
        WTS_SESSIONSTATE_UNLOCK => Some(false),
        _ => None,
    }
}

/// Nobody has signed in to this Windows session (the PC has just started, or somebody signed out).
pub fn nobody() -> bool {
    session().is_some_and(|s| s.UserName[0] == 0)
}

fn session() -> Option<windows::Win32::System::RemoteDesktop::WTSINFOEX_LEVEL1_W> {
    use windows::Win32::System::RemoteDesktop::*;
    let (mut buf, mut len) = (windows::core::PWSTR::null(), 0u32);
    unsafe {
        WTSQuerySessionInformationW(None, crate::sys::session_id(), WTSSessionInfoEx, &mut buf, &mut len).ok()?;
        let info = (len as usize >= std::mem::size_of::<WTSINFOEXW>()).then(|| std::ptr::read_unaligned(buf.0 as *const WTSINFOEXW));
        WTSFreeMemory(buf.0 as *mut _);
        Some(info.filter(|i| i.Level == 1)?.Data.WTSInfoExLevel1)
    }
}

/// Only to the desktop this thread is on. `input::send` follows the input to another one, where
/// the key would land in the password. Whether Windows took all of it.
pub(crate) fn inject(inputs: &[INPUT]) -> bool {
    unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) as usize == inputs.len() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// The picture lifts after `needed` presses, `delay` looks later.
    fn run(needed: u32, delay: u32) -> (u32, bool, u32) {
        let (pressed, looks) = (Cell::new(0), Cell::new(0));
        let up = || pressed.get() < needed || looks.get() < delay;
        let (n, lifted) = lift(up, || { pressed.set(pressed.get() + 1); looks.set(0) }, || looks.set(looks.get() + 1));
        (n, lifted, pressed.get())
    }

    #[test]
    fn nothing_is_pressed_unless_covered() {
        assert_eq!(run(0, 0), (0, true, 0));
    }

    #[test]
    fn one_press_is_enough_even_when_it_lifts_slowly() {
        assert_eq!(run(1, 1), (1, true, 1));
        assert_eq!(run(1, LOOKS), (1, true, 1));
    }

    #[test]
    fn presses_again_then_gives_up() {
        assert_eq!(run(2, 1), (2, true, 2));
        assert_eq!(run(99, 1), (PRESSES, false, PRESSES));
    }

    /// On an unlocked PC: Windows says so, the mouse ends where it was, and no key is pressed.
    #[test]
    #[ignore = "needs a signed-in, unlocked session"]
    fn leaves_an_unlocked_pc_alone() {
        use windows::Win32::{Foundation::POINT, UI::WindowsAndMessaging::GetCursorPos};
        let at = || { let mut p = POINT::default(); unsafe { GetCursorPos(&mut p) }.unwrap(); (p.x, p.y) };
        assert_eq!(locked(), Some(false));
        assert!(!nobody());
        assert!(!covered());
        let (before, space) = (at(), || unsafe { GetAsyncKeyState(VK_SPACE.0 as i32) } as u16);
        space();
        screen();
        show_sign_in();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(at(), before);
        assert_eq!(space(), 0);
    }
}
