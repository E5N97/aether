//! Adaptive bitrate and FEC for one video session.
//!
//! Everything here is decided on the host, from what it sees of the QUIC path, so it works with
//! every client already shipped:
//! - video still waiting in quinn's send queue at a frame boundary: the link can't keep up;
//! - the round trip above its floor: a queue is building somewhere in the network;
//! - packets lost;
//! - from the client's once-a-second report: how often FEC had to repair a frame, and whether it
//!   ever failed to.
//!
//! Bitrate: cut quickly when a queue builds, climb back slowly, never above what the session
//! negotiated. FEC: enough parity for the loss actually seen, never below a floor; raised at once
//! when loss appears, lowered a step at a time once it has gone.

/// Bounds for one session.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// The negotiated bitrate: adaptation only ever goes below it.
    pub max_bps: u64,
    pub min_bps: u64,
    /// FEC starts here and stays within floor..=ceiling (all 0: FEC off, left alone).
    pub fec_start: u8,
    pub fec_floor: u8,
    pub fec_ceiling: u8,
}

impl Limits {
    /// The usual bounds for a session negotiated at `max_bps` with `fec` percent parity.
    pub fn for_session(max_bps: u64, fec: u8) -> Limits {
        let min_bps = (max_bps / 5).max(5_000_000).min(max_bps);
        if fec == 0 {
            return Limits { max_bps, min_bps, fec_start: 0, fec_floor: 0, fec_ceiling: 0 };
        }
        Limits { max_bps, min_bps, fec_start: fec, fec_floor: fec.min(FEC_FLOOR), fec_ceiling: fec.max(FEC_CEILING) }
    }
}

/// What the host saw of the path since the last sample (taken every [`TICK_MS`]).
#[derive(Debug, Default, Clone, Copy)]
pub struct PathSample {
    /// The least video waiting in the send queue at any frame boundary in the window: a keyframe
    /// burst that drains in time doesn't count, a queue that never empties does.
    pub queued_bytes: u64,
    pub rtt_ms: f64,
    pub min_rtt_ms: f64,
    pub sent_packets: u64,
    pub lost_packets: u64,
}

/// The client's report, as differences from its previous one.
#[derive(Debug, Default, Clone, Copy)]
pub struct ClientSample {
    pub delivered: u64,
    pub recovered: u64,
    /// Frames lost even after FEC.
    pub dropped: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub bps: Option<u64>,
    pub fec: Option<u8>,
    pub why: String,
}

pub const TICK_MS: u64 = 100;
const FEC_FLOOR: u8 = 10;
const FEC_CEILING: u8 = 50;
/// Queue (ms of video at the current rate) and round trip above its floor (ms) that count as
/// congestion. Mild needs two samples in a row, so one Wi-Fi hiccup doesn't cost quality.
const SEVERE_QUEUE_MS: f64 = 40.0;
const SEVERE_RTT_MS: f64 = 40.0;
const MILD_QUEUE_MS: f64 = 12.0;
const MILD_RTT_MS: f64 = 15.0;
const MILD_LOSS_PCT: f64 = 15.0;
/// A longer round trip only counts as our doing while we send at least this share of the rate. An
/// idle stream sees it too: a phone's Wi-Fi radio sleeps between packets and answers late.
const BUSY_PCT: u64 = 25;
const PACKET_BYTES: u64 = 1200;
/// After a cut, wait for it to show (the encoder applies it next frame, the queue then drains).
const CUT_COOLDOWN_MS: u64 = 400;
/// Climb back 3% of the maximum every half second, once the path has been clean for 2 s.
const CLEAN_BEFORE_UP_MS: u64 = 2000;
const UP_EVERY_MS: u64 = 500;
const UP_STEP_PCT: u64 = 3;
/// Loss is remembered this long when sizing FEC; FEC then comes down 5 points every 3 s.
const LOSS_MEMORY_MS: u64 = 10_000;
const FEC_DOWN_EVERY_MS: u64 = 3000;
const FEC_DOWN_STEP: u8 = 5;
/// Fewer packets than this in a sample: too few to judge loss.
const MIN_PACKETS: u64 = 50;

pub struct Adapt {
    lim: Limits,
    bps: u64,
    fec: u8,
    mild_samples: u32,
    last_cut: Option<u64>,
    clean_since: u64,
    last_up: u64,
    loss_peak: f64,
    loss_peak_at: u64,
    fec_hold_until: u64,
    fec_changed: u64,
}

impl Adapt {
    pub fn new(lim: Limits) -> Adapt {
        Adapt {
            lim,
            bps: lim.max_bps,
            fec: lim.fec_start,
            mild_samples: 0,
            last_cut: None,
            clean_since: 0,
            last_up: 0,
            loss_peak: 0.0,
            loss_peak_at: 0,
            fec_hold_until: 0,
            fec_changed: 0,
        }
    }

    pub fn bps(&self) -> u64 {
        self.bps
    }

    pub fn fec(&self) -> u8 {
        self.fec
    }

    /// One path sample, every [`TICK_MS`]. `now` in ms, from any fixed start.
    pub fn on_path(&mut self, now: u64, s: PathSample) -> Option<Change> {
        let queue_ms = s.queued_bytes as f64 * 8000.0 / self.bps.max(1) as f64;
        let excess = (s.rtt_ms - s.min_rtt_ms).max(0.0);
        let loss = if s.sent_packets >= MIN_PACKETS { s.lost_packets as f64 * 100.0 / s.sent_packets as f64 } else { 0.0 };
        // A rough windowed maximum: the worst recent loss sizes FEC.
        if loss >= self.loss_peak || now.saturating_sub(self.loss_peak_at) > LOSS_MEMORY_MS {
            self.loss_peak = loss;
            self.loss_peak_at = now;
        }

        let mut change = Change { bps: None, fec: None, why: String::new() };
        let sending_bps = s.sent_packets * PACKET_BYTES * 8 * 1000 / TICK_MS;
        let slow = excess >= MILD_RTT_MS;
        let ours = sending_bps * 100 >= self.bps * BUSY_PCT;
        let severe = queue_ms >= SEVERE_QUEUE_MS || (excess >= SEVERE_RTT_MS && ours);
        let mild = queue_ms >= MILD_QUEUE_MS || (slow && ours) || loss >= MILD_LOSS_PCT;
        self.mild_samples = if mild { self.mild_samples + 1 } else { 0 };
        let cooled = self.last_cut.is_none_or(|t| now.saturating_sub(t) >= CUT_COOLDOWN_MS);
        if (severe || self.mild_samples >= 2) && cooled && self.bps > self.lim.min_bps {
            let pct = if severe { 70 } else { 85 };
            let bps = (self.bps * pct / 100).max(self.lim.min_bps);
            change.why = format!("send queue {queue_ms:.0} ms, round trip +{excess:.0} ms, loss {loss:.1}%");
            change.bps = Some(bps);
            self.bps = bps;
            self.last_cut = Some(now);
            self.clean_since = now;
            self.mild_samples = 0;
        } else if mild || severe || slow {
            self.clean_since = now; // no reason to cut, or not yet; none to climb either
        } else if self.bps < self.lim.max_bps
            && now.saturating_sub(self.clean_since) >= CLEAN_BEFORE_UP_MS
            && now.saturating_sub(self.last_up) >= UP_EVERY_MS
        {
            let bps = (self.bps + self.lim.max_bps * UP_STEP_PCT / 100).min(self.lim.max_bps);
            change.why = "path clear".into();
            change.bps = Some(bps);
            self.bps = bps;
            self.last_up = now;
        }

        if let Some(fec) = self.fec_for(now) {
            if change.why.is_empty() {
                change.why = format!("loss {:.1}% (worst in the last 10 s)", self.loss_peak);
            }
            change.fec = Some(fec);
        }
        (change.bps.is_some() || change.fec.is_some()).then_some(change)
    }

    /// The client's report (once a second).
    pub fn on_client(&mut self, now: u64, c: ClientSample) -> Option<Change> {
        if self.lim.fec_ceiling == 0 {
            return None;
        }
        let (want, hold, why) = if c.dropped > 0 {
            // FEC ran out: raise it well past where it was, and keep it there a while.
            (self.fec.saturating_add(10).max(25), 10_000, format!("{} frames lost after FEC", c.dropped))
        } else if c.delivered > 0 && c.recovered * 100 / c.delivered >= 20 {
            (self.fec.saturating_add(5), 5_000, format!("FEC repaired {} of {} frames", c.recovered, c.delivered))
        } else {
            return None;
        };
        let want = want.min(self.lim.fec_ceiling);
        self.fec_hold_until = self.fec_hold_until.max(now + hold);
        if want <= self.fec {
            return None;
        }
        self.fec = want;
        self.fec_changed = now;
        Some(Change { bps: None, fec: Some(want), why })
    }

    /// FEC for the loss seen lately: up at once, down a step at a time.
    fn fec_for(&mut self, now: u64) -> Option<u8> {
        if self.lim.fec_ceiling == 0 {
            return None;
        }
        let target = if self.loss_peak < 0.5 { 0.0 } else { 2.0 * self.loss_peak + 8.0 };
        let target = (target.round() as u8).clamp(self.lim.fec_floor, self.lim.fec_ceiling);
        let next = if target > self.fec {
            target
        } else if target < self.fec && now >= self.fec_hold_until && now.saturating_sub(self.fec_changed) >= FEC_DOWN_EVERY_MS {
            self.fec.saturating_sub(FEC_DOWN_STEP).max(target)
        } else {
            return None;
        };
        self.fec = next;
        self.fec_changed = now;
        Some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: u64 = 1_000_000;

    fn clean(rtt: f64) -> PathSample {
        PathSample { queued_bytes: 0, rtt_ms: rtt, min_rtt_ms: 3.0, sent_packets: 2000, lost_packets: 0 }
    }

    fn run(a: &mut Adapt, from: u64, to: u64, s: PathSample) -> u64 {
        let mut t = from;
        while t < to {
            a.on_path(t, s);
            t += TICK_MS;
        }
        t
    }

    #[test]
    fn clean_link_keeps_the_negotiated_rate_and_lowers_fec_to_the_floor() {
        let mut a = Adapt::new(Limits::for_session(164 * M, 30));
        run(&mut a, 0, 30_000, clean(4.0));
        assert_eq!(a.bps(), 164 * M);
        assert_eq!(a.fec(), 10);
    }

    #[test]
    fn a_standing_send_queue_cuts_fast_then_recovers_slowly() {
        let mut a = Adapt::new(Limits::for_session(100 * M, 30));
        // 50 ms of video stuck in the queue: severe, 30% off at once.
        let c = a.on_path(0, PathSample { queued_bytes: 100 * M / 8 / 20, ..clean(4.0) }).unwrap();
        assert_eq!(c.bps, Some(70 * M));
        // Still congested inside the cooldown: no second cut yet.
        assert!(a.on_path(100, PathSample { queued_bytes: 70 * M / 8 / 20, ..clean(4.0) }).and_then(|c| c.bps).is_none());
        assert_eq!(a.on_path(400, PathSample { queued_bytes: 70 * M / 8 / 20, ..clean(4.0) }).unwrap().bps, Some(49 * M));
        // Clear: nothing for 2 s, then +3 Mbit/s every 500 ms back to the maximum.
        let t = run(&mut a, 500, 2400, clean(4.0));
        assert_eq!(a.bps(), 49 * M);
        run(&mut a, t, t + 20_000, clean(4.0));
        assert_eq!(a.bps(), 100 * M);
    }

    #[test]
    fn one_rtt_spike_is_ignored_two_in_a_row_are_not() {
        let mut a = Adapt::new(Limits::for_session(100 * M, 30));
        assert!(a.on_path(0, clean(20.0)).and_then(|c| c.bps).is_none());
        assert!(a.on_path(100, clean(4.0)).and_then(|c| c.bps).is_none());
        assert!(a.on_path(200, clean(20.0)).and_then(|c| c.bps).is_none());
        assert_eq!(a.on_path(300, clean(20.0)).unwrap().bps, Some(85 * M));
    }

    #[test]
    fn a_slow_round_trip_on_an_idle_stream_costs_no_quality() {
        let mut a = Adapt::new(Limits::for_session(80 * M, 30));
        // Audio and a few small frames: 45 packets in 100 ms, far below the rate.
        run(&mut a, 0, 10_000, PathSample { sent_packets: 45, ..clean(70.0) });
        assert_eq!(a.bps(), 80 * M);
        // The same round trip while sending at the rate is a queue somewhere: cut.
        run(&mut a, 10_000, 11_000, PathSample { sent_packets: 800, ..clean(70.0) });
        assert!(a.bps() < 80 * M);
    }

    #[test]
    fn never_below_the_minimum() {
        let mut a = Adapt::new(Limits::for_session(20 * M, 30));
        run(&mut a, 0, 20_000, PathSample { queued_bytes: 10 * M, ..clean(100.0) });
        assert_eq!(a.bps(), 5 * M);
    }

    #[test]
    fn loss_raises_fec_at_once_and_it_comes_back_down_gradually() {
        let mut a = Adapt::new(Limits::for_session(100 * M, 30));
        let t = run(&mut a, 0, 20_000, clean(4.0));
        assert_eq!(a.fec(), 10);
        // 10% packet loss: 2×10 + 8 = 28%.
        let c = a.on_path(t, PathSample { lost_packets: 200, ..clean(4.0) }).unwrap();
        assert_eq!(c.fec, Some(28));
        // Loss gone: held for the 10 s memory, then 5 points every 3 s to the floor.
        let t2 = run(&mut a, t + 100, t + 9_000, clean(4.0));
        assert_eq!(a.fec(), 28);
        run(&mut a, t2, t2 + 15_000, clean(4.0));
        assert_eq!(a.fec(), 10);
    }

    #[test]
    fn frames_lost_after_fec_raise_it_and_hold_it() {
        let mut a = Adapt::new(Limits::for_session(100 * M, 30));
        let t = run(&mut a, 0, 20_000, clean(4.0));
        assert_eq!(a.fec(), 10);
        assert_eq!(a.on_client(t, ClientSample { delivered: 118, recovered: 3, dropped: 2 }).unwrap().fec, Some(25));
        run(&mut a, t, t + 9_900, clean(4.0));
        assert_eq!(a.fec(), 25);
        run(&mut a, t + 9_900, t + 30_000, clean(4.0));
        assert_eq!(a.fec(), 10);
    }

    #[test]
    fn fec_off_stays_off() {
        let mut a = Adapt::new(Limits::for_session(100 * M, 0));
        run(&mut a, 0, 5_000, PathSample { lost_packets: 400, ..clean(4.0) });
        assert!(a.on_client(5_000, ClientSample { delivered: 100, recovered: 0, dropped: 10 }).is_none());
        assert_eq!(a.fec(), 0);
    }

    #[test]
    fn a_higher_configured_fec_is_the_ceiling_not_the_floor() {
        let lim = Limits::for_session(100 * M, 60);
        assert_eq!((lim.fec_start, lim.fec_floor, lim.fec_ceiling), (60, 10, 60));
        let lim = Limits::for_session(100 * M, 5);
        assert_eq!((lim.fec_start, lim.fec_floor, lim.fec_ceiling), (5, 5, 50));
    }
}
