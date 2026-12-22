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
///
/// The wait is measured against how long packets take when this connection is all but silent, not
/// against the fastest one ever: on Wi-Fi that delivers in bursts most packets take 10 ms longer
/// than the luckiest, whatever is sent, and giving way to that would stop the file altogether.
#[derive(Clone)]
struct Polite {
    mtu: u64,
    window: f64,
    /// The round trip when next to nothing is sent, and how much it varies by itself (seconds).
    idle: Option<(f64, f64)>,
    /// The shortest since the last adjustment: a Wi-Fi stall holds up single packets, a queue all.
    shortest: Duration,
    /// The same, of packets sent after going quiet: the queue was gone when they left.
    quiet: Duration,
    quiet_since: Option<Instant>,
    /// `shortest` averaged: below `idle`, the network has become faster.
    usual: f64,
    adjusted: Instant,
    /// No wait seen yet: grow quickly.
    starting: bool,
    /// Now and then stand back for a moment to measure `idle` again.
    rest_at: Instant,
    /// Quiet measurements still to take.
    resting: u32,
    lost_at: Instant,
}

impl Polite {
    const WAIT: f64 = 0.005;
    const REST_EVERY: Duration = Duration::from_secs(8);
    /// Measurements at the start, and at every rest.
    const FIRST: u32 = 5;
    const REST: u32 = 2;

    fn new(now: Instant, mtu: u16) -> Polite {
        Polite {
            mtu: mtu as u64,
            window: 0.0,
            idle: None,
            shortest: Duration::MAX,
            quiet: Duration::MAX,
            quiet_since: None,
            usual: 0.0,
            adjusted: now,
            starting: true,
            rest_at: now + Self::REST_EVERY,
            resting: Self::FIRST,
            lost_at: now,
        }
    }

    fn floor(&self) -> f64 {
        4.0 * self.mtu as f64
    }

    fn window(&self) -> u64 {
        let w = if self.resting > 0 { 0.0 } else { self.window };
        w.max(self.floor()) as u64
    }

    /// The round trip took `t` seconds with next to nothing sent.
    fn measured(&mut self, t: f64) {
        self.idle = Some(match self.idle {
            None => (t, 0.0),
            // One stall must not count for much.
            Some((idle, varies)) => {
                let off = (t - idle).clamp(-0.1, 0.01);
                (idle + off * 0.3, varies + (off.abs() - varies) * 0.3)
            }
        });
    }

    fn on_ack(&mut self, now: Instant, trip: Duration, app_limited: bool, active: bool) {
        if !active {
            // Start gently whenever a stream begins.
            if self.idle.is_some() || self.window > 0.0 {
                *self = Polite::new(now, self.mtu as u16);
            }
            self.adjusted = now;
            return;
        }
        if self.resting > 0 {
            let since = *self.quiet_since.get_or_insert(now);
            if now.checked_sub(trip).is_some_and(|sent| sent >= since) {
                self.quiet = self.quiet.min(trip);
            }
        } else {
            self.quiet_since = None;
            self.quiet = Duration::MAX;
        }
        self.shortest = self.shortest.min(trip);
        let tick = self.shortest.clamp(Duration::from_millis(20), Duration::from_millis(200));
        if now - self.adjusted < tick {
            return;
        }
        let shortest = self.shortest.as_secs_f64();
        let quiet = std::mem::replace(&mut self.quiet, Duration::MAX);
        self.adjusted = now;
        self.shortest = Duration::MAX;
        if self.resting > 0 {
            if quiet < Duration::MAX {
                self.measured(quiet.as_secs_f64());
                self.resting -= 1;
                self.usual = shortest;
            }
            return;
        }
        if now >= self.rest_at {
            self.rest_at = now + Self::REST_EVERY;
            self.resting = Self::REST;
            return;
        }
        let Some((idle, varies)) = &mut self.idle else { return };
        self.usual += (shortest - self.usual) * 0.1;
        *idle = idle.min(self.usual);
        let allowed = Self::WAIT + (2.0 * *varies).min(0.015);
        let room = ((allowed - (shortest - *idle)) / allowed).clamp(-1.0, 1.0);
        if room < 0.5 {
            self.starting = false;
        }
        if room > 0.0 && app_limited {
            return; // the window isn't what holds it back
        }
        let step = if self.starting { 0.5 } else if room > 0.0 { 0.08 } else { 0.25 };
        self.window = (self.window.max(self.floor()) * (1.0 + step * room)).clamp(self.floor(), 64e6);
        if room < 0.0 && self.window <= self.floor() {
            // Next to nothing sent and still a wait: it is not its own. The way has changed.
            self.idle = None;
            self.resting = Self::FIRST;
            self.rest_at = now + Self::REST_EVERY;
            self.starting = true;
        }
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

    /// 30 s on a link of `mbps` with 10 ms round trip that hands packets over every `batch` ms.
    /// Returns the wait this connection causes (median and 99th percentile, ms) and the share of
    /// the link it uses, after the first 5 s.
    fn run(mbps: f64, batch: f64, extra: impl Fn(f64) -> f64) -> (f64, f64, f64) {
        let t0 = Instant::now();
        let mut p = Polite::new(t0, 1200);
        let (mut ms, mut waits, mut used) = (0.0, vec![], vec![]);
        while ms < 30_000.0 {
            let bdp = mbps * 1e6 / 8.0 * 0.010;
            let w = p.window() as f64;
            let wait = ((w - bdp) / (mbps * 1e6 / 8.0)).max(0.0) * 1000.0;
            // Sent at any moment, handed over at the next batch.
            let sent = ms - (ms * 7.3) % 5.0;
            let there = sent + 10.0 + wait + extra(ms);
            let there = if batch > 0.0 { (there / batch).ceil() * batch } else { there };
            p.on_ack(t0 + Duration::from_secs_f64((ms + 100.0) / 1000.0), Duration::from_secs_f64((there - sent) / 1000.0), false, true);
            if ms > 5_000.0 {
                waits.push(wait);
                used.push((w / bdp).min(1.0));
            }
            ms += 1.0;
        }
        waits.sort_by(f64::total_cmp);
        (waits[waits.len() / 2], waits[waits.len() * 99 / 100], used.iter().sum::<f64>() / used.len() as f64)
    }

    /// Does the window settle where the wait is short and the link still busy?
    #[test]
    fn takes_what_is_left_and_no_more() {
        for mbps in [20.0, 200.0, 1000.0] {
            let (median, worst, busy) = run(mbps, 0.0, |_| 0.0);
            assert!(median < 6.0 && worst < 10.0, "{mbps} Mbit/s: waits {median:.1} / {worst:.1} ms");
            assert!(busy > 0.9, "{mbps} Mbit/s: only {busy:.2} used");
        }
    }

    #[test]
    fn bursts_are_not_a_queue() {
        for batch in [4.0, 8.0, 16.0] {
            let (median, worst, busy) = run(200.0, batch, |_| 0.0);
            assert!(busy > 0.7, "every {batch} ms: only {busy:.2} used");
            assert!(median < batch + 6.0 && worst < batch * 2.0 + 12.0, "every {batch} ms: waits {median:.1} / {worst:.1} ms");
        }
    }

    /// The way becomes 40 ms longer after 12 s, and short again after 20 s.
    #[test]
    fn a_new_way_is_learned() {
        let (median, worst, busy) = run(200.0, 0.0, |ms| if (12_000.0..20_000.0).contains(&ms) { 40.0 } else { 0.0 });
        assert!(busy > 0.75 && median < 7.0 && worst < 45.0, "{busy:.2} used, waits {median:.1} / {worst:.1} ms");
    }
}
