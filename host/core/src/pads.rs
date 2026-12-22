//! Game controllers of the device, as the computer should see them.

pub use aether_protocol::control::pb::Gamepad as Message;
use std::time::Duration;

/// How many a computer takes (XInput has no more).
pub const MOST: u32 = 4;

/// Nothing heard for this long while something is held: the device is out of reach, let go.
/// (It repeats itself every 250 ms while anything is held.)
pub const SILENT: Duration = Duration::from_millis(1500);

/// XInput's units.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub buttons: u16,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub lx: i16,
    pub ly: i16,
    pub rx: i16,
    pub ry: i16,
}

impl State {
    pub fn new(g: &Message) -> State {
        // `as` saturates and turns NaN into 0.
        let stick = |v: f32| (v.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        let trigger = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        State {
            buttons: (g.buttons & 0xF7FF) as u16,
            left_trigger: trigger(g.lt),
            right_trigger: trigger(g.rt),
            lx: stick(g.lx),
            ly: stick(g.ly),
            rx: stick(g.rx),
            ry: stick(g.ry),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units() {
        let s = State::new(&Message { buttons: 0x1_1800, lx: -1.0, ly: 1.0, rx: 9.0, ry: f32::NAN, lt: 0.5, rt: -1.0, ..Default::default() });
        assert_eq!(s, State { buttons: 0x1000, left_trigger: 128, right_trigger: 0, lx: -32767, ly: 32767, rx: 32767, ry: 0 });
    }
}
