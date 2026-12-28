//! Windows host: DXGI Desktop Duplication → D3D11 video processor (BGRA→NV12) → AMD AMF (VCN).
//! Every image stays on the GPU; only the compressed bitstream reaches the CPU.

pub mod amf;
pub mod encoder;
pub mod mfenc;
pub mod nvenc;
pub mod announce;
pub mod audio;
pub mod clipboard;
pub mod sas;
pub mod capture;
pub mod config;
pub mod convert;
pub mod desktop;
pub mod pairing;
pub mod pads;
pub mod paths;
pub mod menu;
pub mod pen;
pub mod service;
pub mod sys;
pub mod text_focus;
pub mod touch;
pub mod display;
pub mod pipeline;
pub mod tray;
pub mod user_files;
pub mod input;
pub mod network;
pub mod resize_snap;
pub mod vdd;
pub mod vdd_setup;
pub mod sign_in;
pub mod wake;
pub mod edid;
pub mod cursor;

pub use pipeline::{EncodedFrame, Pipeline, PipelineConfig};

pub mod clock {
    //! System-wide QPC clock in microseconds — the same timebase DXGI uses for
    //! `LastPresentTime`, so capture timestamps and local measurements line up exactly.
    use std::sync::OnceLock;
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

    fn freq() -> i64 {
        static F: OnceLock<i64> = OnceLock::new();
        *F.get_or_init(|| {
            let mut f = 0;
            unsafe { QueryPerformanceFrequency(&mut f).unwrap() };
            f
        })
    }

    pub fn qpc_to_us(qpc: i64) -> u64 {
        let f = freq() as i128;
        (qpc as i128 * 1_000_000 / f) as u64
    }

    pub fn now_us() -> u64 {
        let mut c = 0;
        unsafe { QueryPerformanceCounter(&mut c).unwrap() };
        qpc_to_us(c)
    }
}
