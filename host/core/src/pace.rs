//! How fast a connection sends. Every connection uses BBR; a file transfer beside a live stream
//! also gives way to it.
//!
//! The picture and a file share the same Wi-Fi. A transfer at full speed fills the queues on the
//! way, and every video packet then waits in them. So while something is being streamed, a file
//! connection watches how long its own packets wait (their round trip against the shortest one
//! lately) and keeps that wait to a few milliseconds: it takes what the network has left and no
//! more. With nothing streaming it is plain BBR, as fast as the network goes.

use quinn::congestion::{BbrConfig, Controller, ControllerFactory, ControllerMetrics};
use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Sessions streaming in this process.
static LIVE: AtomicUsize = AtomicUsize::new(0);

/// Held for as long as a session streams.
pub struct Live(());

impl Live {
    pub fn new() -> Live {
        LIVE.fetch_add(1, Relaxed);
        Live(())
    }
}

/// Is anything being streamed in this process?
pub fn is_live() -> bool {
    LIVE.load(Relaxed) > 0
}

impl Default for Live {
    fn default() -> Self {
        Live::new()
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, Relaxed);
    }
}

/// What a connection carries.
#[derive(Default, Debug)]
pub struct Pace {
    files: AtomicBool,
    /// The other side says it is streaming (from another computer, perhaps).
    peer_live: AtomicBool,
}

impl Pace {
    /// This connection's switch.
    pub fn of(conn: &quinn::Connection) -> Option<Arc<Pace>> {
        conn.congestion_state().into_any().downcast::<Paced>().ok().map(|p| p.pace.clone())
    }

    pub fn set_files(&self) {
        self.files.store(true, Relaxed);
    }

    pub fn set_peer_live(&self, on: bool) {
        self.peer_live.store(on, Relaxed);
    }

    fn polite(&self) -> bool {
        self.files.load(Relaxed) && (self.peer_live.load(Relaxed) || LIVE.load(Relaxed) > 0)
    }
}

pub struct PacedConfig(Arc<BbrConfig>);

impl PacedConfig {
    pub fn new(bbr: BbrConfig) -> PacedConfig {
        PacedConfig(Arc::new(bbr))
    }
}

impl ControllerFactory for PacedConfig {
    fn build(self: Arc<Self>, now: Instant, mtu: u16) -> Box<dyn Controller> {
        Box::new(Paced { bbr: self.0.clone().build(now, mtu), pace: Default::default(), polite: Polite::new(now, mtu) })
    }
}

/// BBR, held back by [`Polite`] when [`Pace`] says so.
struct Paced {
    bbr: Box<dyn Controller>,
    pace: Arc<Pace>,
    polite: Polite,
}

impl Controller for Paced {
    fn on_sent(&mut self, now: Instant, bytes: u64, last_packet_number: u64) {
        self.bbr.on_sent(now, bytes, last_packet_number);
    }

    fn on_ack(&mut self, now: Instant, sent: Instant, bytes: u64, app_limited: bool, rtt: &quinn_proto::RttEstimator) {
        self.bbr.on_ack(now, sent, bytes, app_limited, rtt);
        if self.pace.files.load(Relaxed) {
            self.polite.on_ack(now, now.saturating_duration_since(sent), app_limited, self.pace.polite());
        }
    }

    fn on_end_acks(&mut self, now: Instant, in_flight: u64, app_limited: bool, largest: Option<u64>) {
        self.bbr.on_end_acks(now, in_flight, app_limited, largest);
    }

    fn on_congestion_event(&mut self, now: Instant, sent: Instant, persistent: bool, lost: u64) {
        self.bbr.on_congestion_event(now, sent, persistent, lost);
        self.polite.on_loss(sent, now);
    }

    fn on_mtu_update(&mut self, mtu: u16) {
        self.bbr.on_mtu_update(mtu);
        self.polite.mtu = mtu as u64;
    }

    fn window(&self) -> u64 {
        let w = self.bbr.window();
        if self.pace.polite() { w.min(self.polite.window()) } else { w }
    }

    fn metrics(&self) -> ControllerMetrics {
        let mut m = self.bbr.metrics();
        m.congestion_window = self.window();
        m
    }

    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(Paced { bbr: self.bbr.clone_box(), pace: self.pace.clone(), polite: self.polite.clone() })
    }

    fn initial_window(&self) -> u64 {
        self.bbr.initial_window()
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}

/// A window that keeps the wait it causes near [`Polite::WAIT`] (the idea of LEDBAT++).
#[derive(Clone)]
struct Polite {
    mtu: u64,
    window: f64,
    /// The shortest round trip of these ten seconds and of the ten before.
    base: (Duration, Duration),
    base_since: Instant,
    /// The shortest since the last adjustment: a Wi-Fi stall holds up single packets, a queue all.
    shortest: Duration,
    adjusted: Instant,
    /// No wait seen yet: grow quickly.
    starting: bool,
    /// Now and then stand back for a moment, so the queue empties and `base` stays honest.
    rest_at: Instant,
    resting: bool,
    lost_at: Instant,
}

impl Polite {
    const WAIT: f64 = 0.005;
    const START: f64 = 16.0 * 1024.0;
    const REST_EVERY: Duration = Duration::from_secs(8);

    fn new(now: Instant, mtu: u16) -> Polite {
        Polite {
            mtu: mtu as u64,
            window: Self::START,
            base: (Duration::MAX, Duration::MAX),
            base_since: now,
            shortest: Duration::MAX,
            adjusted: now,
            starting: true,
            rest_at: now + Duration::from_secs(1),
            resting: false,
            lost_at: now,
        }
    }

    fn window(&self) -> u64 {
        let w = if self.resting { self.window / 8.0 } else { self.window };
        (w as u64).max(4 * self.mtu)
    }

    fn on_ack(&mut self, now: Instant, trip: Duration, app_limited: bool, active: bool) {
        if now - self.base_since > Duration::from_secs(10) {
            self.base = (trip, self.base.0);
            self.base_since = now;
        }
        self.base.0 = self.base.0.min(trip);
        self.shortest = self.shortest.min(trip);
        let base = self.base.0.min(self.base.1);
        let tick = base.clamp(Duration::from_millis(20), Duration::from_millis(200));
        if now - self.adjusted < tick {
            return;
        }
        let wait = self.shortest.saturating_sub(base).as_secs_f64();
        self.adjusted = now;
        self.shortest = Duration::MAX;
        if !active {
            // Start gently whenever a stream begins.
            self.window = Self::START;
            self.starting = true;
            self.rest_at = now + Duration::from_secs(1);
            self.resting = false;
            return;
        }
        if self.resting {
            self.resting = false; // one tick is enough
            return;
        }
        if now >= self.rest_at {
            self.rest_at = now + Self::REST_EVERY;
            self.resting = true;
            return;
        }
        let room = ((Self::WAIT - wait) / Self::WAIT).clamp(-1.0, 1.0);
        if room < 0.5 {
            self.starting = false;
        }
        if room > 0.0 && app_limited {
            return; // the window isn't what holds it back
        }
        let step = if self.starting { 0.5 } else if room > 0.0 { 0.08 } else { 0.25 };
        self.window = (self.window * (1.0 + step * room)).clamp(4.0 * self.mtu as f64, 64e6);
    }

    fn on_loss(&mut self, sent: Instant, now: Instant) {
        if sent > self.lost_at {
            self.lost_at = now;
            self.starting = false;
            self.window *= 0.85;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A link of `mbps` with 10 ms round trip: does the window settle where the wait is short and
    /// the link still busy?
    #[test]
    fn takes_what_is_left_and_no_more() {
        for mbps in [20.0, 200.0, 1000.0] {
            let t0 = Instant::now();
            let mut p = Polite::new(t0, 1200);
            let (mut now, mut waits, mut used) = (t0, vec![], vec![]);
            while now - t0 < Duration::from_secs(30) {
                let bdp = mbps * 1e6 / 8.0 * 0.010;
                let w = p.window() as f64;
                let wait = ((w - bdp) / (mbps * 1e6 / 8.0)).max(0.0);
                p.on_ack(now, Duration::from_secs_f64(0.010 + wait), false, true);
                if now - t0 > Duration::from_secs(5) {
                    waits.push(wait * 1000.0);
                    used.push((w / bdp).min(1.0));
                }
                now += Duration::from_millis(1);
            }
            waits.sort_by(f64::total_cmp);
            let (median, worst) = (waits[waits.len() / 2], waits[waits.len() * 99 / 100]);
            let busy = used.iter().sum::<f64>() / used.len() as f64;
            assert!(median < 6.0 && worst < 9.0, "{mbps} Mbit/s: waits {median:.1} / {worst:.1} ms");
            assert!(busy > 0.9, "{mbps} Mbit/s: only {busy:.2} used");
        }
    }
}
