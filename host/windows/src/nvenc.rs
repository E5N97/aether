//! Direct NVENC on NVIDIA GPUs (the C shim in `nvenc/nvenc.c`, built against NVIDIA's MIT
//! `nvEncodeAPI.h`, loading the driver's nvEncodeAPI64.dll at run time). Unlike Media
//! Foundation's NVIDIA encoder it never holds a frame back waiting for the next one.

use std::ffi::{c_char, c_int, c_void, CStr};

use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};

use crate::amf::{Codec, EncoderConfig};

#[repr(C)]
struct Nv(c_void);

unsafe extern "C" {
    fn aether_nvenc_open(device: *mut c_void, codec: c_int, w: u32, h: u32, fps: u32, bitrate: u32, err: *mut c_char, errlen: usize) -> *mut Nv;
    fn aether_nvenc_close(nv: *mut Nv);
    fn aether_nvenc_error(nv: *mut Nv) -> *const c_char;
    fn aether_nvenc_submit(nv: *mut Nv, tex: *mut c_void, force_idr: c_int) -> c_int;
    fn aether_nvenc_lock(nv: *mut Nv, data: *mut *const u8, len: *mut u32, keyframe: *mut c_int) -> c_int;
    fn aether_nvenc_unlock(nv: *mut Nv);
    fn aether_nvenc_set_bitrate(nv: *mut Nv, bitrate: u32) -> c_int;
}

#[derive(Debug)]
pub struct NvError(pub String);

impl std::fmt::Display for NvError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for NvError {}

pub struct Encoder {
    nv: *mut Nv,
    codec: Codec,
    _device: ID3D11Device,
}

// The shim locks around everything submit and collect share.
unsafe impl Send for Encoder {}
unsafe impl Sync for Encoder {}

impl Encoder {
    pub fn new(device: &ID3D11Device, cfg: EncoderConfig) -> Result<Self, NvError> {
        let mut err = [0 as c_char; 512];
        let codec = match cfg.codec {
            Codec::H264 => 0,
            Codec::Hevc => 1,
        };
        let bitrate = cfg.bitrate_bps.min(u32::MAX as u64) as u32;
        let nv = unsafe { aether_nvenc_open(device.as_raw(), codec, cfg.width, cfg.height, cfg.fps, bitrate, err.as_mut_ptr(), err.len()) };
        if nv.is_null() {
            let msg = unsafe { CStr::from_ptr(err.as_ptr()) }.to_string_lossy().into_owned();
            return Err(NvError(if msg.is_empty() { "NVENC failed to start".into() } else { msg }));
        }
        println!("encoder: NVENC direct ({:?}, P1 ultra-low-latency, CBR)", cfg.codec);
        Ok(Encoder { nv, codec: cfg.codec, _device: device.clone() })
    }

    pub fn codec(&self) -> Codec {
        self.codec
    }

    fn error(&self) -> NvError {
        NvError(unsafe { CStr::from_ptr(aether_nvenc_error(self.nv)) }.to_string_lossy().into_owned())
    }

    pub fn submit(&self, nv12: &ID3D11Texture2D, force_idr: bool) -> Result<(), NvError> {
        match unsafe { aether_nvenc_submit(self.nv, nv12.as_raw(), force_idr as c_int) } {
            0 => Ok(()),
            _ => Err(self.error()),
        }
    }

    /// Changes the target bitrate between frames, without an IDR. Call from the submit thread.
    pub fn set_bitrate(&self, bps: u64) -> Result<(), NvError> {
        match unsafe { aether_nvenc_set_bitrate(self.nv, bps.min(u32::MAX as u64) as u32) } {
            0 => Ok(()),
            _ => Err(self.error()),
        }
    }

    pub fn collect(&self, _force_idr: bool, out: &mut Vec<u8>) -> Result<bool, NvError> {
        let mut data = std::ptr::null();
        let mut len = 0u32;
        let mut key = 0;
        if unsafe { aether_nvenc_lock(self.nv, &mut data, &mut len, &mut key) } != 0 {
            return Err(self.error());
        }
        out.clear();
        out.extend_from_slice(unsafe { std::slice::from_raw_parts(data, len as usize) });
        unsafe { aether_nvenc_unlock(self.nv) };
        Ok(key != 0)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe { aether_nvenc_close(self.nv) };
    }
}
