//! How sharp a page is once it stops scrolling, and what sharpening it costs the next change.
//! Needs an AMD GPU and nobody streaming. `AETHER_PAGE` is a tall 2752-wide raw NV12 picture,
//! `AETHER_PAGE_H` its height, `AETHER_OUT` where the stream goes:
//! `cargo test --release -p aether-host-windows --test still_sharpness -- --ignored --nocapture`

use aether_host_windows::amf::{Codec, Encoder, EncoderConfig};
use aether_host_windows::display;
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;

const W: usize = 2752;
const H: usize = 2064;
const FPS: u32 = 120;
const BPS: u64 = 82_000_000;

struct Page {
    nv12: Vec<u8>,
    height: usize,
}

impl Page {
    /// The part of the page a window scrolled down by `y` shows.
    fn at(&self, y: usize) -> Vec<u8> {
        let (y, luma) = (y & !1, W * self.height);
        let mut v = self.nv12[y * W..(y + H) * W].to_vec();
        v.extend_from_slice(&self.nv12[luma + y / 2 * W..luma + (y + H) / 2 * W]);
        v
    }
}

#[test]
#[ignore]
fn a_page_after_it_stops() {
    let var = |n: &str| std::env::var(n).unwrap_or_else(|_| panic!("{n} is not set"));
    let page = Page { nv12: std::fs::read(var("AETHER_PAGE")).unwrap(), height: var("AETHER_PAGE_H").parse().unwrap() };
    let displays = display::list().unwrap();
    let gpu = display::open(&displays[0]).unwrap();
    let texture = |data: &[u8]| {
        let d = D3D11_TEXTURE2D_DESC {
            Width: W as u32,
            Height: H as u32,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..Default::default()
        };
        let init = D3D11_SUBRESOURCE_DATA { pSysMem: data.as_ptr() as *const _, SysMemPitch: W as u32, SysMemSlicePitch: 0 };
        let mut t = None;
        unsafe { gpu.device.CreateTexture2D(&d, Some(&init), Some(&mut t)) }.unwrap();
        t.unwrap()
    };
    let new = || Encoder::new(&gpu.device, EncoderConfig { codec: Codec::Hevc, width: W as u32, height: H as u32, fps: FPS, bitrate_bps: BPS }).unwrap();
    let budget = BPS / 8 / FPS as u64;

    // Three pages' worth of scrolling at different speeds, each stopped and then repeated.
    let mut out = Vec::new();
    for (name, step, frames) in [("slow scroll", 24usize, 40usize), ("fast scroll", 90, 25), ("jump to another page", 1800, 1)] {
        let mut enc = new();
        let mut bits = Vec::new();
        enc.encode(&texture(&page.at(0)), true, &mut bits).unwrap();
        out.extend_from_slice(&bits);
        for _ in 0..12 {
            enc.encode(&texture(&page.at(0)), false, &mut bits).unwrap();
            out.extend_from_slice(&bits);
        }
        let mut sizes = Vec::new();
        for i in 1..=frames {
            enc.encode(&texture(&page.at(i * step)), false, &mut bits).unwrap();
            sizes.push(bits.len());
            out.extend_from_slice(&bits);
        }
        let last = page.at(frames * step);
        std::fs::write(format!("{}.{}.ref", var("AETHER_OUT"), name.split(' ').next().unwrap()), &last).unwrap();
        let still = texture(&last);
        let mut repeats = Vec::new();
        for _ in 0..12 {
            enc.encode(&still, false, &mut bits).unwrap();
            repeats.push(bits.len());
            out.extend_from_slice(&bits);
        }
        println!("{name}: budget {budget}, last moving frames {:?}, repeats {repeats:?}", &sizes[sizes.len().saturating_sub(5)..]);
        std::fs::write(format!("{}.{}.h265", var("AETHER_OUT"), name.split(' ').next().unwrap()), &out).unwrap();
        out.clear();
    }

    // What a real change waits: after a quiet encoder, and at its worst, right behind a repeat.
    let mut enc = new();
    let mut bits = Vec::new();
    let pages: Vec<_> = (0..8).map(|i| texture(&page.at(i * 40))).collect();
    enc.encode(&pages[0], true, &mut bits).unwrap();
    let mut time = |behind: bool, gap: u64| {
        let mut v: Vec<f64> = (0..60)
            .map(|i| {
                std::thread::sleep(Duration::from_millis(gap));
                if behind {
                    enc.submit(&pages[(i + 7) % 8], false).unwrap();
                }
                let t = Instant::now();
                enc.submit(&pages[i % 8], false).unwrap();
                if behind {
                    enc.collect(false, &mut bits).unwrap();
                }
                enc.collect(false, &mut bits).unwrap();
                t.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        v.sort_by(f64::total_cmp);
        (v[30], v[57])
    };
    for (what, behind, gap) in [("8 ms after the last frame", false, 8), ("30 ms after", false, 30), ("100 ms after", false, 100), ("right behind a repeat", true, 30)] {
        let (p50, p95) = time(behind, gap);
        println!("a change {what}: encoded in {p50:.1} ms (p95 {p95:.1})");
    }
}

/// The real capture loop: one full picture over a still desktop is followed by a few repeats,
/// then by nothing. Needs an unlocked desktop where nothing moves.
#[test]
#[ignore]
fn a_still_desktop_goes_quiet_again() {
    use aether_host_windows::{Pipeline, PipelineConfig};
    use std::sync::{Arc, Mutex};
    let frames = Arc::new(Mutex::new(Vec::new()));
    let sink = frames.clone();
    let start = Instant::now();
    let p = Pipeline::start(
        PipelineConfig { display: 0, codec: Codec::Hevc, bitrate_bps: 40_000_000, idle_refresh_ms: 0, pin_ccd0: false, full_chroma: false },
        Box::new(move |f| sink.lock().unwrap().push((start.elapsed().as_millis() as u64, f.keyframe, f.data.len()))),
    )
    .expect("pipeline");
    std::thread::sleep(Duration::from_secs(2));
    for round in 0..3 {
        frames.lock().unwrap().clear();
        let t0 = start.elapsed().as_millis() as u64;
        p.request_keyframe();
        std::thread::sleep(Duration::from_millis(1500));
        let f: Vec<_> = frames.lock().unwrap().iter().map(|(t, k, b)| (t - t0, *k, *b)).collect();
        println!("round {round}: (ms, keyframe, bytes) {f:?}");
    }
}

/// Letters typed one by one into an empty box on a sharp page, then nothing: writes the stream and
/// the box as it should look in every frame, to compare the two.
#[test]
#[ignore]
fn typed_letters() {
    let (bx, by, bw, bh) = (60usize, 1000usize, 1200usize, 64usize);
    let var = |n: &str| std::env::var(n).unwrap_or_else(|_| panic!("{n} is not set"));
    let page = Page { nv12: std::fs::read(var("AETHER_PAGE")).unwrap(), height: var("AETHER_PAGE_H").parse().unwrap() };
    let displays = display::list().unwrap();
    let gpu = display::open(&displays[0]).unwrap();
    let texture = |data: &[u8]| {
        let d = D3D11_TEXTURE2D_DESC {
            Width: W as u32,
            Height: H as u32,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..Default::default()
        };
        let init = D3D11_SUBRESOURCE_DATA { pSysMem: data.as_ptr() as *const _, SysMemPitch: W as u32, SysMemSlicePitch: 0 };
        let mut t = None;
        unsafe { gpu.device.CreateTexture2D(&d, Some(&init), Some(&mut t)) }.unwrap();
        t.unwrap()
    };
    // The page with an empty box, and the first `letters` of a line typed into it.
    let screen = |letters: usize| {
        let mut v = page.at(0);
        for y in 0..bh {
            v[(by + y) * W + bx..][..bw].fill(235);
            if y % 2 == 0 {
                v[(H + (by + y) / 2) * W + bx..][..bw].fill(128);
            }
        }
        for y in 0..46 {
            let from = (3000 + y) * W + bx;
            let to = (by + 8 + y) * W + bx;
            v[to..to + letters * 16].copy_from_slice(&page.nv12[from..from + letters * 16]);
        }
        v
    };
    for mbps in [82u64, 164] {
        let mut enc = Encoder::new(&gpu.device, EncoderConfig { codec: Codec::Hevc, width: W as u32, height: H as u32, fps: FPS, bitrate_bps: mbps * 1_000_000 }).unwrap();
        let (mut out, mut want, mut bits, mut sizes) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        // 20 frames to a sharp page, 40 letters, 12 repeats of the last.
        for i in 0..72usize {
            let s = screen(i.saturating_sub(19).min(40));
            enc.encode(&texture(&s), i == 0, &mut bits).unwrap();
            sizes.push(bits.len());
            out.extend_from_slice(&bits);
            for y in 0..bh {
                want.extend_from_slice(&s[(by + y) * W + bx..][..bw]);
            }
        }
        println!("{mbps} Mbit/s: letters {:?}, repeats {:?}", &sizes[20..60], &sizes[60..]);
        std::fs::write(format!("{}.typed{mbps}.h265", var("AETHER_OUT")), &out).unwrap();
        std::fs::write(format!("{}.typed{mbps}.gray", var("AETHER_OUT")), &want).unwrap();
    }
}
