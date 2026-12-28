//! Sign in from the device: it keeps the PIN or password behind Face ID, and it is typed here, at the
//! sign-in box, as somebody at the PC would. Nothing is kept on this side, and nothing is typed
//! anywhere else: not on the user's desktop, and not into a UAC prompt.

use crate::{desktop, input, wake};
use std::time::Duration;
use windows::Win32::UI::Input::KeyboardAndMouse::INPUT;

/// How long the sign-in box takes to be ready for typing once it is up.
const SETTLE: Duration = Duration::from_millis(700);
/// The same with nobody signed in: the picture in front of the box is then on the same desktop, and
/// Windows doesn't say whether it is still there.
const LIFT: Duration = Duration::from_millis(1500);

/// The PC is waiting for a PIN or password: locked, or nobody has signed in.
pub fn wanted() -> bool {
    wake::locked() == Some(true) || wake::nobody()
}

/// Only the service may type at the sign-in box.
pub fn available() -> bool {
    crate::sys::is_system()
}

/// Type `secret` at the sign-in box and press Enter. Whether Windows took it shows in [`wanted`].
pub fn sign_in(secret: &str) -> Result<(), &'static str> {
    if !wanted() {
        return Err("nobody has to sign in");
    }
    let lift = if wake::nobody() { LIFT } else { SETTLE };
    wake::screen();
    wake::show_sign_in();
    let box_up = || wanted() && !desktop::switched() && desktop::thread_desktop_name().is_some_and(|n| n.eq_ignore_ascii_case("Winlogon"));
    desktop::on_input_desktop(|| enter(&input::typing(secret), lift, box_up, wake::inject, std::thread::sleep))
}

/// `here` is asked before anything is pressed: somebody may sign in at the PC meanwhile.
fn enter(
    secret: &[INPUT],
    lift: Duration,
    here: impl Fn() -> bool,
    mut press: impl FnMut(&[INPUT]) -> bool,
    mut wait: impl FnMut(Duration),
) -> Result<(), &'static str> {
    let mut press = |keys: &[INPUT]| match here() && press(keys) {
        true => Ok(()),
        false => Err("the sign-in box is not there"),
    };
    // Backspace lifts the picture, if it is there, and does nothing to an empty box.
    press(&input::tap(BACKSPACE))?;
    wait(lift);
    // What somebody began to type.
    press(&input::tap(BACKSPACE).repeat(64))?;
    wait(Duration::from_millis(100));
    for keys in secret.chunks(16) {
        press(keys)?;
        wait(Duration::from_millis(10));
    }
    wait(Duration::from_millis(100));
    // A PIN goes by itself once it is long enough, and the box may be gone by now.
    let _ = press(&input::tap(ENTER));
    Ok(())
}

const BACKSPACE: u16 = 0x0E;
const ENTER: u16 = 0x1C;

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    fn codes(keys: &[INPUT]) -> Vec<u16> {
        keys.iter().map(|k| unsafe { k.Anonymous.ki.wScan }).collect()
    }

    /// What is pressed when the box goes away after `looks` looks.
    fn run(looks: u32) -> (Result<(), &'static str>, Vec<u16>) {
        let (left, pressed) = (Cell::new(looks), RefCell::new(Vec::new()));
        let secret: Vec<INPUT> = (0x02..0x06).flat_map(input::tap).collect(); // 1234
        let here = || left.replace(left.get().saturating_sub(1)) > 0;
        let r = enter(&secret, SETTLE, here, |k| { pressed.borrow_mut().extend(codes(k)); true }, |_| {});
        (r, pressed.into_inner())
    }

    #[test]
    fn empties_the_box_then_types_then_enter() {
        let (r, pressed) = run(99);
        assert_eq!(r, Ok(()));
        let first = pressed.iter().position(|&c| c != BACKSPACE).unwrap();
        assert_eq!(first, 2 + 128);
        assert_eq!(pressed[first..], [2, 2, 3, 3, 4, 4, 5, 5, ENTER, ENTER]);
    }

    #[test]
    fn nothing_is_typed_without_the_box() {
        assert_eq!(run(0), (Err("the sign-in box is not there"), vec![]));
        // It went away while the picture lifted, and just before the PIN.
        for looks in [1, 2] {
            let (r, pressed) = run(looks);
            assert!(r.is_err() && pressed.iter().all(|&c| c == BACKSPACE));
        }
    }

    #[test]
    fn keys_windows_refused_are_an_error() {
        assert!(enter(&[], SETTLE, || true, |_| false, |_| {}).is_err());
    }

    /// On an unlocked PC the secret goes nowhere.
    #[test]
    #[ignore = "needs a signed-in, unlocked session"]
    fn refuses_on_an_unlocked_pc() {
        assert!(!wanted());
        assert_eq!(sign_in("never typed"), Err("nobody has to sign in"));
    }
}
