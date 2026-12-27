//! Live check that the encoder takes a new bitrate mid-session (adaptive bitrate). Needs a GPU
//! and display 0, and nobody streaming:
//! `cargo test -p aether-host-windows --test live_bitrate -- --ignored --nocapture`

use aether_host_windows::{amf::Codec, Pipeline, PipelineConfig};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Average keyframe size over `n` forced keyframes (re-encodes of the still desktop).
fn keyframe_bytes(p: &Pipeline, frames: &Mutex<Vec<(bool, usize)>>, n: usize) -> usize {
    frames.lock().unwrap().clear();
    for _ in 0..n {
        p.request_keyframe();
        std::thread::sleep(Duration::from_millis(60));
    }
    let f = frames.lock().unwrap();
    let keys: Vec<usize> = f.iter().filter(|(k, _)| *k).map(|(_, b)| *b).collect();
    assert!(keys.len() >= n / 2, "only {} keyframes for {n} requests", keys.len());
    keys.iter().sum::<usize>() / keys.len()
}

#[test]
#[ignore]
fn live_bitrate_change_takes_effect() {
    let frames = Arc::new(Mutex::new(Vec::new()));
    let sink = frames.clone();
    let p = Pipeline::start(
        PipelineConfig { display: 0, codec: Codec::Hevc, bitrate_bps: 120_000_000, idle_refresh_ms: 0, pin_ccd0: false, full_chroma: false },
        Box::new(move |f| sink.lock().unwrap().push((f.keyframe, f.data.len()))),
    )
    .expect("pipeline");
    std::thread::sleep(Duration::from_millis(500));
    let high = keyframe_bytes(&p, &frames, 12);
    p.bitrate_bps.store(8_000_000, Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(100));
    let low = keyframe_bytes(&p, &frames, 12);
    p.bitrate_bps.store(120_000_000, Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(100));
    let back = keyframe_bytes(&p, &frames, 12);
    println!("keyframes: {high} bytes at 120 Mbit/s, {low} at 8 Mbit/s, {back} back at 120");
    assert!(low * 2 < high, "8 Mbit/s keyframes ({low} B) should be far smaller than 120 Mbit/s ones ({high} B)");
    assert!(back * 2 > high, "back at 120 Mbit/s ({back} B) should be near the first ({high} B)");
}
