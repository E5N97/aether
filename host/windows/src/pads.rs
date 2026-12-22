//! The device's game controllers as Xbox 360 controllers, through the ViGEm bus driver
//! (<https://github.com/nefarius/ViGEmBus>, which Sunshine and others install too). Windows has no
//! way to make a controller that games see without a driver. Without the bus nothing is plugged in
//! and the device is told so.

use aether_host_core::pads::{Message, State, MOST, SILENT};
use std::collections::HashMap;
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use vigem_client::{Client, TargetId, XButtons, XGamepad, Xbox360Wired};

/// A game shakes a controller: index, heavy motor, light motor (0..1).
pub type Rumble = Arc<dyn Fn(u32, f32, f32) + Send + Sync>;

/// Is the bus driver there?
pub fn available() -> bool {
    Client::connect().is_ok()
}

struct Pad {
    target: Xbox360Wired<Client>,
    state: State,
    /// The driver has `state`. It refuses the first ones after plugging in.
    taken: bool,
    heard: Instant,
}

impl Pad {
    fn plug_in(index: u32, rumble: Option<Rumble>) -> Result<Pad, vigem_client::Error> {
        let mut target = Xbox360Wired::new(Client::connect()?, TargetId::XBOX360_WIRED);
        target.plugin()?;
        target.wait_ready()?;
        if let Some(rumble) = rumble {
            let mut last = (0, 0);
            // Ends when the target is unplugged.
            target.request_notification()?.spawn_thread(move |_, n| {
                if (n.large_motor, n.small_motor) != last {
                    last = (n.large_motor, n.small_motor);
                    rumble(index, last.0 as f32 / 255.0, last.1 as f32 / 255.0);
                }
            });
        }
        Ok(Pad { target, state: State::default(), taken: true, heard: Instant::now() })
    }

    fn set(&mut self, s: State) {
        if s == self.state && self.taken {
            return;
        }
        self.state = s;
        let sent = self.target.update(&XGamepad {
            buttons: XButtons { raw: s.buttons },
            left_trigger: s.left_trigger,
            right_trigger: s.right_trigger,
            thumb_lx: s.lx,
            thumb_ly: s.ly,
            thumb_rx: s.rx,
            thumb_ry: s.ry,
        });
        self.taken = sent.is_ok();
    }
}

/// Plugging in takes a moment, so controllers have a thread of their own: the mouse never waits.
/// All are unplugged on drop.
pub struct Pads {
    tx: Option<Sender<Message>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Pads {
    pub fn new(rumble: Option<Rumble>) -> Pads {
        let (tx, rx) = channel::<Message>();
        let run = move || {
            let mut pads: HashMap<u32, Pad> = HashMap::new();
            // A bus that failed is not asked again for every movement of a stick.
            let mut failed: Option<Instant> = None;
            loop {
                let wait = match pads.values().all(|p| p.taken) {
                    _ if pads.is_empty() => 60_000,
                    true => 300,
                    false => 10,
                };
                match rx.recv_timeout(Duration::from_millis(wait)) {
                    Ok(g) if g.index >= MOST => {}
                    Ok(g) if g.gone => {
                        if pads.remove(&g.index).is_some() {
                            println!("  controller {} unplugged", g.index + 1);
                        }
                    }
                    Ok(g) => {
                        if !pads.contains_key(&g.index) && failed.is_none_or(|t| t.elapsed() > Duration::from_secs(5)) {
                            match Pad::plug_in(g.index, rumble.clone()) {
                                Ok(p) => {
                                    println!("  controller {} plugged in", g.index + 1);
                                    failed = None;
                                    pads.insert(g.index, p);
                                }
                                Err(e) => {
                                    eprintln!("controller: {e:?}");
                                    failed = Some(Instant::now());
                                }
                            }
                        }
                        if let Some(p) = pads.get_mut(&g.index) {
                            p.heard = Instant::now();
                            p.set(State::new(&g));
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                for p in pads.values_mut().filter(|p| p.heard.elapsed() > SILENT) {
                    p.set(State::default());
                }
                for p in pads.values_mut().filter(|p| !p.taken) {
                    p.set(p.state);
                }
            }
        };
        let thread = std::thread::Builder::new().name("aether-pads".into()).spawn(run).ok();
        Pads { tx: Some(tx), thread }
    }

    pub fn send(&self, g: Message) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(g);
        }
    }
}

impl Drop for Pads {
    fn drop(&mut self) {
        self.tx = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use windows::Win32::UI::Input::XboxController::*;

    fn seen() -> Vec<XINPUT_GAMEPAD> {
        (0..4)
            .filter_map(|i| {
                let mut s = XINPUT_STATE::default();
                (unsafe { XInputGetState(i, &mut s) } == 0).then_some(s.Gamepad)
            })
            .collect()
    }

    fn until(what: &str, f: impl Fn() -> bool) {
        let t = Instant::now();
        while !f() {
            assert!(t.elapsed() < Duration::from_secs(5), "{what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// As a game sees it. Needs the bus driver; shows up as a controller for a few seconds.
    #[test]
    #[ignore]
    fn a_game_sees_the_controller() {
        let before = seen().len();
        let shaken: Arc<Mutex<Vec<(u32, f32, f32)>>> = Default::default();
        let s = shaken.clone();
        let pads = Pads::new(Some(Arc::new(move |i, a, b| s.lock().unwrap().push((i, a, b)))));
        let held = Message { buttons: 0x40, lx: 0.5, rt: 1.0, ..Default::default() };
        pads.send(held);
        let ours = |g: &XINPUT_GAMEPAD| g.sThumbLX == 16384 && g.bRightTrigger == 255 && g.wButtons.0 == 0x40;
        until("the controller", || seen().iter().any(ours));
        for i in 0..4 {
            unsafe { XInputSetState(i, &XINPUT_VIBRATION { wLeftMotorSpeed: 65535, wRightMotorSpeed: 0 }) };
        }
        until("vibration", || shaken.lock().unwrap().iter().any(|r| r.0 == 0 && r.1 > 0.9));
        until("let go when the device is silent", || !seen().iter().any(ours));
        pads.send(Message { gone: true, ..Default::default() });
        until("unplugged", || seen().len() == before);
        pads.send(held);
        until("plugged in again", || seen().iter().any(ours));
        drop(pads);
        until("unplugged at the end", || seen().len() == before);
    }
}
