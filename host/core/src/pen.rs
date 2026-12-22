//! A pencil on the device as a pen on the computer.
//!
//! The device sends samples; a pen comes into range, hovers, touches, moves, lifts and leaves. The
//! [`Tracker`] makes sure a computer always sees them in that order, whatever arrives.

use aether_protocol::control::pb;
use std::time::{Duration, Instant};

pub use pb::Pencil as Message;

/// Where the pen is and how it is held.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sample {
    /// 0..1 of the streamed display.
    pub x: f32,
    pub y: f32,
    /// 0..1; 0 while hovering.
    pub pressure: f32,
    /// Degrees from upright: right and towards the user are positive (-90..90).
    pub tilt_x: f32,
    pub tilt_y: f32,
    /// Degrees clockwise around its own axis (0..360).
    pub rotation: f32,
}

impl Sample {
    /// `None` when the position is no number.
    pub fn new(p: &pb::Pencil) -> Option<Sample> {
        if !p.x.is_finite() || !p.y.is_finite() {
            return None;
        }
        let ok = |v: f32, or: f32| if v.is_finite() { v } else { or };
        let upright = std::f32::consts::FRAC_PI_2;
        // 0 means not known: upright.
        let altitude = match ok(p.altitude, upright) {
            a if a <= 0.0 => upright,
            a => a.clamp(0.02, upright),
        };
        let (sin, cos) = ok(p.azimuth, 0.0).sin_cos();
        let lean = |part: f32| (part * altitude.cos().max(0.0)).atan2(altitude.sin()).to_degrees();
        Some(Sample {
            x: p.x.clamp(0.0, 1.0),
            y: p.y.clamp(0.0, 1.0),
            pressure: if p.hovering { 0.0 } else { ok(p.pressure, 0.5).clamp(0.0, 1.0) },
            tilt_x: lean(cos),
            tilt_y: lean(sin),
            rotation: ok(p.roll, 0.0).to_degrees().rem_euclid(360.0),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Comes into range, or moves in it, without touching.
    Hover,
    Down,
    Move,
    /// Lifted, still in range.
    Up,
    /// Out of range.
    Leave,
}

#[derive(Default)]
pub struct Tracker {
    near: bool,
    down: bool,
    last: Sample,
    /// Lifted: gone at this time unless it hovers.
    leaves: Option<Instant>,
}

impl Tracker {
    /// A device without hover never says the pen has gone.
    const LINGER: Duration = Duration::from_millis(400);

    pub fn near(&self) -> bool {
        self.near
    }

    pub fn last(&self) -> (Step, Sample) {
        (if self.down { Step::Move } else { Step::Hover }, self.last)
    }

    /// What the computer's pen does for this message.
    pub fn event(&mut self, p: &pb::Pencil, now: Instant) -> Vec<(Step, Sample)> {
        let Some(s) = Sample::new(p) else { return vec![] };
        let over = matches!(p.phase(), pb::Phase::End | pb::Phase::Cancel);
        let mut out = vec![];
        if p.hovering {
            if self.down {
                return out; // a hover sample that was overtaken by the touch
            }
            self.leaves = None;
            if !over {
                self.near = true;
                out.push((Step::Hover, s));
            } else if self.near {
                self.near = false;
                out.push((Step::Leave, s));
            }
        } else if over {
            if self.down {
                self.down = false;
                self.leaves = Some(now + Self::LINGER);
                // Lifted where it was: the last sample of a lift often slips.
                out.push((Step::Up, Sample { pressure: 0.0, ..self.last }));
            }
        } else {
            if !self.near {
                self.near = true;
                out.push((Step::Hover, Sample { pressure: 0.0, ..s }));
            }
            out.push((if self.down { Step::Move } else { Step::Down }, s));
            self.down = true;
            self.leaves = None;
        }
        if let Some((_, s)) = out.last() {
            self.last = *s;
        }
        out
    }

    /// Call now and then: a lifted pen that doesn't hover is gone after a while.
    pub fn tick(&mut self, now: Instant) -> Option<(Step, Sample)> {
        if self.leaves.is_some_and(|t| now >= t) {
            return self.lift().pop();
        }
        None
    }

    /// The session ends or something else takes over: lift it and take it away.
    pub fn lift(&mut self) -> Vec<(Step, Sample)> {
        let mut out = vec![];
        let s = Sample { pressure: 0.0, ..self.last };
        if self.down {
            out.push((Step::Up, s));
        }
        if self.near {
            out.push((Step::Leave, s));
        }
        *self = Tracker::default();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI};

    fn p(phase: pb::Phase, hovering: bool, x: f32) -> pb::Pencil {
        pb::Pencil { phase: phase as i32, hovering, x, y: 0.5, pressure: 0.4, altitude: FRAC_PI_2, ..Default::default() }
    }

    fn steps(v: Vec<(Step, Sample)>) -> Vec<Step> {
        v.into_iter().map(|(s, _)| s).collect()
    }

    #[test]
    fn a_stroke_without_hover() {
        let (mut t, now) = (Tracker::default(), Instant::now());
        assert_eq!(steps(t.event(&p(pb::Phase::Begin, false, 0.1), now)), [Step::Hover, Step::Down]);
        assert_eq!(steps(t.event(&p(pb::Phase::Move, false, 0.2), now)), [Step::Move]);
        assert_eq!(steps(t.event(&p(pb::Phase::End, false, 0.9), now)), [Step::Up]);
        assert_eq!(t.last().1.x, 0.2, "lifted where it was");
        assert_eq!(t.tick(now), None);
        assert_eq!(t.tick(now + Duration::from_secs(1)).unwrap().0, Step::Leave);
        assert_eq!(t.tick(now + Duration::from_secs(2)), None);
    }

    #[test]
    fn hovering_between_strokes_keeps_it_near() {
        let (mut t, now) = (Tracker::default(), Instant::now());
        t.event(&p(pb::Phase::Begin, true, 0.1), now);
        assert_eq!(steps(t.event(&p(pb::Phase::Begin, false, 0.1), now)), [Step::Down]);
        assert!(t.event(&p(pb::Phase::Move, true, 0.3), now).is_empty(), "late hover");
        t.event(&p(pb::Phase::End, false, 0.1), now);
        t.event(&p(pb::Phase::Move, true, 0.3), now);
        assert_eq!(t.tick(now + Duration::from_secs(1)), None);
        assert_eq!(steps(t.event(&p(pb::Phase::End, true, 0.3), now)), [Step::Leave]);
        assert!(!t.near());
    }

    #[test]
    fn a_session_ending_mid_stroke_lifts_it() {
        let (mut t, now) = (Tracker::default(), Instant::now());
        t.event(&p(pb::Phase::Begin, false, 0.1), now);
        assert_eq!(steps(t.lift()), [Step::Up, Step::Leave]);
        assert!(t.lift().is_empty());
        assert!(t.event(&p(pb::Phase::End, false, 0.1), now).is_empty(), "an end without a start");
    }

    #[test]
    fn tilt() {
        let at = |altitude, azimuth| {
            let s = Sample::new(&pb::Pencil { altitude, azimuth, ..Default::default() }).unwrap();
            (s.tilt_x.round(), s.tilt_y.round())
        };
        assert_eq!(at(FRAC_PI_2, 1.0), (0.0, 0.0));
        assert_eq!(at(FRAC_PI_4, 0.0), (45.0, 0.0), "leaning right");
        assert_eq!(at(FRAC_PI_4, FRAC_PI_2), (0.0, 45.0), "towards the user");
        assert_eq!(at(FRAC_PI_4, PI), (-45.0, 0.0));
        assert_eq!(at(0.0, 0.0), (0.0, 0.0), "not known");
    }

    #[test]
    fn nonsense_is_harmless() {
        assert!(Sample::new(&pb::Pencil { x: f32::NAN, ..Default::default() }).is_none());
        let s = Sample::new(&pb::Pencil { x: 7.0, y: -1.0, pressure: f32::INFINITY, altitude: f32::NAN, azimuth: f32::NAN, roll: f32::NAN, ..Default::default() }).unwrap();
        assert_eq!((s.x, s.y, s.pressure, s.tilt_x, s.rotation), (1.0, 0.0, 0.5, 0.0, 0.0));
    }
}
