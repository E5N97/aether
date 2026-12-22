//! What goes out of the encoder's frames, and when a repair is due.
//!
//! Two things a stream of frames alone cannot fix are handled here, because a still screen sends
//! no next frame to notice them by:
//! - frames skipped on a slow link: the keyframe that ends the gap is asked for as soon as the
//!   queue has drained, not when the next frame happens to come;
//! - the last frame before the screen went still: nothing after it would reveal that it was lost,
//!   so it is sent again shortly after, and then one packet of it twice a second. A device that
//!   has the frame ignores them; one that does not learns of it, and asks for a keyframe.

use crate::{sender::VideoSender, EncodedFrame};
use quinn::SendDatagramError;
use std::time::{Duration, Instant};

/// Ask again for a keyframe that has not come after this long.
const ASK_AGAIN: Duration = Duration::from_millis(1000);
/// Repeats of the last frame, after it was sent (the first) and after each other. Longer than a
/// Wi-Fi loss burst, and than the 50 ms refresh the Mac host does on its own.
const REPEAT_AFTER: [Duration; 2] = [Duration::from_millis(60), Duration::from_millis(190)];
/// Then one packet of it, this often, for as long as the screen is still.
const REMIND_EVERY: Duration = Duration::from_millis(500);
/// A repeat waits while more than this is still queued.
const REPEAT_QUEUE_MAX: u64 = 16 << 10;

/// Skips whole frames while the link can't keep up, and says when a keyframe is needed.
#[derive(Default)]
pub struct FrameGate {
    skipping: bool,
    asked: Option<Instant>,
    last_key_bytes: u64,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Verdict {
    Send,
    /// `ask`: request a keyframe now.
    Skip { ask: bool },
}

impl FrameGate {
    /// The most video that may wait in the send queue: ~100 ms, or a keyframe burst.
    fn limit(&self, bps: u64) -> u64 {
        (bps / 80).max(self.last_key_bytes * 2).max(256 << 10)
    }

    pub fn skipping(&self) -> bool {
        self.skipping
    }

    /// A frame was lost before it was sent: the ones after it can't decode until a keyframe.
    pub fn resync(&mut self) {
        self.skipping = true;
        self.asked = None;
    }

    pub fn offer(&mut self, now: Instant, keyframe: bool, len: usize, queued: u64, bps: u64) -> Verdict {
        let limit = self.limit(bps);
        if !self.skipping && !keyframe && queued > limit {
            self.resync();
        }
        if self.skipping {
            // Resume with a keyframe, but only once the queue has drained to half: sent into a
            // full queue it only deepens it (at session start that became a run of keyframes,
            // each skipped in turn).
            if !(keyframe && queued <= limit / 2) {
                if keyframe {
                    self.asked = None; // couldn't send this one: ask again once drained
                    return Verdict::Skip { ask: false };
                }
                return Verdict::Skip { ask: self.ask_due(now, queued, bps) };
            }
            self.skipping = false;
        }
        if keyframe {
            self.last_key_bytes = len as u64;
        }
        Verdict::Send
    }

    /// Called every tick, frames or not: true when a keyframe is to be requested now.
    pub fn ask_due(&mut self, now: Instant, queued: u64, bps: u64) -> bool {
        let due = self.skipping && queued <= self.limit(bps) / 2 && self.asked.is_none_or(|t| now.duration_since(t) >= ASK_AGAIN);
        if due {
            self.asked = Some(now);
        }
        due
    }
}

/// When to repeat the last frame.
#[derive(Default)]
struct Repeats {
    at: Option<Instant>,
    done: usize,
}

impl Repeats {
    fn sent(&mut self, now: Instant) {
        *self = Repeats { at: Some(now + REPEAT_AFTER[0]), done: 0 };
    }

    /// At `at`: what to send now.
    fn fire(&mut self, now: Instant, queued: u64) -> Repeat {
        if queued > REPEAT_QUEUE_MAX {
            self.at = Some(now + REPEAT_AFTER[0]);
            return Repeat::Wait;
        }
        self.done += 1;
        self.at = Some(now + REPEAT_AFTER.get(self.done).copied().unwrap_or(REMIND_EVERY));
        if self.done <= REPEAT_AFTER.len() { Repeat::Frame } else { Repeat::Packet }
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Repeat {
    /// The queue has not emptied yet.
    Wait,
    Frame,
    Packet,
}

/// The video sender with both of the above.
pub struct VideoOut {
    pub sender: VideoSender,
    pub gate: FrameGate,
    repeats: Repeats,
}

/// What became of an offered frame.
#[derive(Debug, Default, PartialEq, Eq, Clone, Copy)]
pub struct Offered {
    pub sent: bool,
    /// Request a keyframe from the encoder.
    pub ask_keyframe: bool,
    /// This frame is the first of a run of skipped ones.
    pub began_skipping: bool,
    /// The path's packet size shrank between sizing and sending: this frame was dropped.
    pub too_large: bool,
}

impl VideoOut {
    pub fn new(sender: VideoSender) -> VideoOut {
        VideoOut { sender, gate: FrameGate::default(), repeats: Repeats::default() }
    }

    pub fn offer(&mut self, f: &EncodedFrame, bps: u64) -> Result<Offered, SendDatagramError> {
        let now = Instant::now();
        let was = self.gate.skipping();
        match self.gate.offer(now, f.keyframe, f.data.len(), self.sender.queued_bytes(), bps) {
            Verdict::Skip { ask } => Ok(Offered { ask_keyframe: ask, began_skipping: !was, ..Default::default() }),
            Verdict::Send => match self.sender.send(f) {
                Ok(_) => {
                    self.repeats.sent(now);
                    Ok(Offered { sent: true, ..Default::default() })
                }
                Err(SendDatagramError::TooLarge) => {
                    self.gate.resync();
                    Ok(Offered { too_large: true, ..Default::default() })
                }
                Err(e) => Err(e),
            },
        }
    }

    /// Every ~100 ms: true when a keyframe is to be requested now.
    pub fn tick(&mut self, bps: u64) -> bool {
        self.gate.ask_due(Instant::now(), self.sender.queued_bytes(), bps)
    }

    /// When to call [`VideoOut::repeat`] next, if no frame is sent before.
    pub fn repeat_at(&self) -> Option<Instant> {
        self.repeats.at
    }

    pub fn repeat(&mut self) {
        match self.repeats.fire(Instant::now(), self.sender.queued_bytes()) {
            Repeat::Wait => {}
            Repeat::Frame => self.sender.repeat_last(false),
            Repeat::Packet => self.sender.repeat_last(true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BPS: u64 = 80_000_000; // limit: 1 MB
    const FULL: u64 = 2 << 20;

    #[test]
    fn a_skipped_run_ends_with_a_keyframe_even_if_no_more_frames_come() {
        let (mut g, t) = (FrameGate::default(), Instant::now());
        assert_eq!(g.offer(t, true, 200_000, 0, BPS), Verdict::Send);
        assert_eq!(g.offer(t, false, 50_000, 0, BPS), Verdict::Send);
        assert_eq!(g.offer(t, false, 50_000, FULL, BPS), Verdict::Skip { ask: false }, "queue full: not yet");
        // The screen goes still here. The tick asks once the queue has drained, and only once…
        assert!(!g.ask_due(t, FULL, BPS));
        assert!(g.ask_due(t, 0, BPS));
        assert!(!g.ask_due(t + Duration::from_millis(500), 0, BPS));
        // …unless the keyframe never comes.
        assert!(g.ask_due(t + Duration::from_millis(1100), 0, BPS));
        assert_eq!(g.offer(t, true, 200_000, 0, BPS), Verdict::Send);
        assert!(!g.skipping() && !g.ask_due(t + Duration::from_secs(9), 0, BPS));
    }

    #[test]
    fn a_keyframe_that_meets_a_full_queue_is_asked_for_again_later() {
        let (mut g, t) = (FrameGate::default(), Instant::now());
        g.resync();
        assert!(g.ask_due(t, 0, BPS));
        assert_eq!(g.offer(t, true, 200_000, FULL, BPS), Verdict::Skip { ask: false });
        assert_eq!(g.offer(t, false, 50_000, 0, BPS), Verdict::Skip { ask: true });
        assert_eq!(g.offer(t, true, 200_000, 0, BPS), Verdict::Send);
    }

    #[test]
    fn the_last_frame_is_repeated_twice_then_one_packet_of_it() {
        let (mut r, t) = (Repeats::default(), Instant::now());
        assert_eq!(r.at, None);
        r.sent(t);
        let first = r.at.unwrap();
        assert_eq!(r.fire(first, FULL), Repeat::Wait);
        let mut sent = vec![];
        for _ in 0..4 {
            let at = r.at.unwrap();
            sent.push(r.fire(at, 0));
            assert!(r.at.unwrap() > at);
        }
        assert_eq!(sent, [Repeat::Frame, Repeat::Frame, Repeat::Packet, Repeat::Packet]);
        r.sent(t);
        assert_eq!(r.fire(t, 0), Repeat::Frame, "a new frame starts over");
    }
}
