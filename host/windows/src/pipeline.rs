//! The media thread: capture → convert → encode, one dedicated high-priority OS thread pinned to
//! the first CCD of the Ryzen (cores share one L3, no cross-CCD hops). Never touches the async
//! runtime; hands finished access units over a bounded channel (newest wins when full).

use crate::{amf, capture, clock, convert, display};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::System::Threading::{
    AvSetMmThreadCharacteristicsW, GetCurrentThread, SetThreadAffinityMask, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
};

#[derive(Clone, Copy, Debug)]
pub struct PipelineConfig {
    pub display: usize,
    pub codec: amf::Codec,
    pub bitrate_bps: u64,
    /// Re-send the last image at least this often when the desktop is static (keeps the client's
    /// stats alive and recovers quickly from loss). 0 = never.
    pub idle_refresh_ms: u64,
    pub pin_ccd0: bool,
}

#[derive(Debug, Clone)]
pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub keyframe: bool,
    pub capture_us: u64,
    pub convert_done_us: u64,
    pub encode_done_us: u64,
}

pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

pub struct Pipeline {
    pub info: VideoInfo,
    pub force_idr: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

pub type FrameSink = Box<dyn FnMut(EncodedFrame) + Send>;

fn boost_current_thread(pin_ccd0: bool) {
    unsafe {
        let mut task = 0u32;
        // MMCSS "Pro Audio" class: the scheduler's most latency-sensitive tier.
        let _ = AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task);
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        if pin_ccd0 {
            // 5900X: logical CPUs 0-11 = CCD0 (6 cores × SMT).
            SetThreadAffinityMask(GetCurrentThread(), 0x0FFF);
        }
    }
}

impl Pipeline {
    pub fn start(cfg: PipelineConfig, mut sink: FrameSink) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let displays = display::list()?;
        let d = displays.get(cfg.display).ok_or("no such display")?.clone();
        let info = VideoInfo { width: d.width & !1, height: d.height & !1, fps: d.refresh_hz.max(30) };
        let force_idr = Arc::new(AtomicBool::new(true));
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();

        let (fi, st, w, h, fps) = (force_idr.clone(), stop.clone(), info.width, info.height, info.fps);
        let thread = std::thread::Builder::new()
            .name("aether-media".into())
            .spawn(move || {
                boost_current_thread(cfg.pin_ccd0);
                let setup = || -> Result<_, Box<dyn std::error::Error + Send + Sync>> {
                    let gpu = display::open(&d)?;
                    let cap = capture::Capture::new(&gpu.device, &gpu.output)?;
                    let conv = convert::Converter::new(&gpu.device, &gpu.context, w, h, fps, 3)?;
                    let enc = amf::Encoder::new(&gpu.device, amf::EncoderConfig { codec: cfg.codec, width: w, height: h, fps, bitrate_bps: cfg.bitrate_bps })?;
                    Ok((gpu, cap, conv, enc))
                };
                let (_gpu, mut cap, mut conv, mut enc) = match setup() {
                    Ok(v) => {
                        let _ = ready_tx.send(Ok(()));
                        v
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e.to_string()));
                        return;
                    }
                };

                let mut bitstream = Vec::with_capacity(1 << 20);
                let mut last_nv12 = None;
                let mut last_sent = Instant::now();
                let frame_ms = (1000 / fps).max(1);
                while !st.load(Ordering::Relaxed) {
                    let (nv12, capture_us) = match cap.next(frame_ms) {
                        Ok(capture::Next::Frame { texture, present_qpc }) => {
                            let t = match conv.convert(&texture) {
                                Ok(t) => t,
                                Err(e) => {
                                    eprintln!("convert: {e}");
                                    continue;
                                }
                            };
                            cap.release(); // GPU work is queued; hand the image back to DWM now
                            (t, clock::qpc_to_us(present_qpc))
                        }
                        Ok(capture::Next::Idle) => {
                            let due = cfg.idle_refresh_ms > 0 && last_sent.elapsed() >= Duration::from_millis(cfg.idle_refresh_ms);
                            match (&last_nv12, due || fi.load(Ordering::Relaxed)) {
                                (Some(t), true) => (Clone::clone(t), clock::now_us()),
                                _ => continue,
                            }
                        }
                        Err(e) => {
                            eprintln!("capture: {e}");
                            std::thread::sleep(Duration::from_millis(100));
                            continue;
                        }
                    };
                    let convert_done_us = clock::now_us();
                    let idr = fi.swap(false, Ordering::AcqRel);
                    match enc.encode(&nv12, idr, &mut bitstream) {
                        Ok(keyframe) => {
                            let encode_done_us = clock::now_us();
                            last_sent = Instant::now();
                            sink(EncodedFrame {
                                data: bitstream.clone(),
                                keyframe,
                                capture_us,
                                convert_done_us,
                                encode_done_us,
                            });
                        }
                        Err(e) => {
                            eprintln!("encode: {e}");
                            fi.store(true, Ordering::Relaxed);
                        }
                    }
                    last_nv12 = Some(nv12);
                }
            })?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Pipeline { info, force_idr, stop, thread: Some(thread) }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e.into())
            }
            Err(_) => Err("media thread died during setup".into()),
        }
    }

    pub fn request_keyframe(&self) {
        self.force_idr.store(true, Ordering::Release);
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
