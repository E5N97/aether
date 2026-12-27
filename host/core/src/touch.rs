//! Fingers on the device as fingers on the computer's touch screen.
//!
//! The device sends each finger on its own; a touch screen reports all of them at once, every time.
//! The [`Tracker`] keeps the set, and makes sure a finger always goes down, moves and lifts in that
//! order, whatever arrives.

use aether_protocol::control::pb;

pub use pb::Touch as Message;

/// As many as Windows takes from one touch screen.
pub const MOST: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Down,
    Move,
    Up,
    /// Taken back: not a tap.
    Cancel,
}

/// One finger in a report.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Contact {
    /// 0..[`MOST`], the same for as long as this finger is down.
    pub slot: u32,
    pub step: Step,
    /// 0..1 of the streamed display.
    pub x: f32,
    pub y: f32,
}

#[derive(Default)]
pub struct Tracker {
    /// The device's number for the finger in each slot, and where it is.
    slots: [Option<(u32, f32, f32)>; MOST],
}

impl Tracker {
    pub fn touching(&self) -> bool {
        self.slots.iter().any(Option::is_some)
    }

    /// Every finger as it is: said again now and then, or the computer thinks they have gone.
    pub fn report(&self) -> Vec<Contact> {
        self.with(None)
    }

    /// The report to make for this message; empty when there is nothing to say.
    pub fn event(&mut self, t: &pb::Touch) -> Vec<Contact> {
        let at = (t.x.is_finite() && t.y.is_finite()).then(|| (t.x.clamp(0.0, 1.0), t.y.clamp(0.0, 1.0)));
        let slot = self.slots.iter().position(|s| s.is_some_and(|s| s.0 == t.id));
        match (t.phase(), slot, at) {
            (pb::Phase::End | pb::Phase::Cancel, Some(i), _) => {
                // Lifted where it was: the last sample of a lift often slips.
                let out = self.with(Some((i, if t.phase() == pb::Phase::End { Step::Up } else { Step::Cancel })));
                self.slots[i] = None;
                out
            }
            (pb::Phase::Begin | pb::Phase::Move, Some(i), Some((x, y))) => {
                self.slots[i] = Some((t.id, x, y));
                self.with(None)
            }
            // A move without its beginning is a finger that was taken back here: it stays gone.
            (pb::Phase::Begin, None, Some((x, y))) => {
                let Some(i) = self.slots.iter().position(Option::is_none) else { return vec![] };
                self.slots[i] = Some((t.id, x, y));
                self.with(Some((i, Step::Down)))
            }
            _ => vec![],
        }
    }

    /// The session ends or something else takes over: every finger is taken back.
    pub fn lift(&mut self) -> Vec<Contact> {
        let mut out = self.report();
        out.iter_mut().for_each(|c| c.step = Step::Cancel);
        *self = Tracker::default();
        out
    }

    fn with(&self, changed: Option<(usize, Step)>) -> Vec<Contact> {
        let step = |i| changed.filter(|c| c.0 == i).map_or(Step::Move, |c| c.1);
        self.slots.iter().enumerate().filter_map(|(i, s)| s.map(|(_, x, y)| Contact { slot: i as u32, step: step(i), x, y })).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pb::Phase::*;

    fn t(id: u32, phase: pb::Phase, x: f32) -> pb::Touch {
        pb::Touch { id, phase: phase as i32, x, y: 0.5, ..Default::default() }
    }

    fn steps(v: Vec<Contact>) -> Vec<(u32, Step)> {
        v.into_iter().map(|c| (c.slot, c.step)).collect()
    }

    #[test]
    fn every_report_has_every_finger() {
        let mut k = Tracker::default();
        assert_eq!(steps(k.event(&t(7, Begin, 0.1))), [(0, Step::Down)]);
        assert_eq!(steps(k.event(&t(9, Begin, 0.9))), [(0, Step::Move), (1, Step::Down)]);
        assert_eq!(steps(k.event(&t(7, Move, 0.2))), [(0, Step::Move), (1, Step::Move)]);
        assert_eq!(k.report()[0].x, 0.2);
        assert_eq!(steps(k.event(&t(7, End, 0.3))), [(0, Step::Up), (1, Step::Move)]);
        // Its slot is free again; the other finger keeps its own.
        assert_eq!(steps(k.event(&t(11, Begin, 0.3))), [(0, Step::Down), (1, Step::Move)]);
        assert_eq!(steps(k.lift()), [(0, Step::Cancel), (1, Step::Cancel)]);
        assert!(!k.touching() && k.report().is_empty());
    }

    #[test]
    fn what_makes_no_sense_is_left_out() {
        let mut k = Tracker::default();
        assert!(k.event(&t(1, Move, 0.5)).is_empty());
        assert!(k.event(&t(1, End, 0.5)).is_empty());
        assert!(k.event(&t(1, Begin, f32::NAN)).is_empty());
        for id in 0..MOST as u32 {
            assert_eq!(k.event(&t(id, Begin, 2.0)).len(), id as usize + 1);
        }
        assert!(k.event(&t(99, Begin, 0.5)).is_empty());
        assert!(k.report().iter().all(|c| c.x == 1.0));
        // Down twice is a move; a lift without a position still lifts, where it was.
        assert_eq!(steps(k.event(&t(3, Begin, 0.5)))[3], (3, Step::Move));
        let up = k.event(&t(3, End, f32::NAN))[3];
        assert_eq!((up.step, up.x), (Step::Up, 0.5));
        assert_eq!(k.report().len(), MOST - 1);
    }
}
