//! The video encoder for a capture pipeline: AMF on AMD GPUs (tuned for VCN), direct NVENC on
//! NVIDIA, Media Foundation's hardware encoder otherwise (Intel Quick Sync) and as the fallback.
//! `AETHER_ENCODER=amf`, `=nvenc` or `=mf` forces one.

use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;

use crate::amf::{self, Codec, EncoderConfig};
use crate::mfenc;
use crate::nvenc;

const VENDOR_AMD: u32 = 0x1002;
const VENDOR_NVIDIA: u32 = 0x10de;

pub enum Encoder {
    Amf(amf::Encoder),
    Mf(mfenc::Encoder),
    Nv(nvenc::Encoder),
}

pub type Error = Box<dyn std::error::Error + Send + Sync>;

impl Encoder {
    pub fn new(device: &ID3D11Device, cfg: EncoderConfig) -> Result<Self, Error> {
        let vendor = unsafe { device.cast::<IDXGIDevice>()?.GetAdapter()?.GetDesc()?.VendorId };
        let forced = std::env::var("AETHER_ENCODER").ok().map(|s| s.to_ascii_lowercase());
        match forced.as_deref() {
            Some("mf") => return Ok(Encoder::Mf(mfenc::Encoder::new(device, cfg)?)),
            Some("amf") => return Ok(Encoder::Amf(amf::Encoder::new(device, cfg)?)),
            Some("nvenc") => return Ok(Encoder::Nv(nvenc::Encoder::new(device, cfg)?)),
            _ => {}
        }
        if vendor == VENDOR_AMD {
            match amf::Encoder::new(device, cfg) {
                Ok(e) => return Ok(Encoder::Amf(e)),
                Err(e) => println!("encoder: AMF unavailable ({e}); trying Media Foundation"),
            }
        }
        if vendor == VENDOR_NVIDIA {
            match nvenc::Encoder::new(device, cfg) {
                Ok(e) => return Ok(Encoder::Nv(e)),
                Err(e) => println!("encoder: NVENC unavailable ({e}); trying Media Foundation"),
            }
        }
        Ok(Encoder::Mf(mfenc::Encoder::new(device, cfg)?))
    }

    /// Re-encode the last frame over a still desktop so the GPU never drops to its idle clocks:
    /// on laptop NVIDIA GPUs the first frame after a pause took 16-22 ms to encode, against 9 ms
    /// at full rate. Not for AMF (the desktop 6800 XT stays fast). `AETHER_KEEP_WARM=0|1` overrides.
    pub fn keep_warm(&self) -> bool {
        match std::env::var("AETHER_KEEP_WARM").ok().as_deref() {
            Some("0") => false,
            Some("1") => true,
            _ => !matches!(self, Encoder::Amf(_)),
        }
    }

    pub fn codec(&self) -> Codec {
        match self {
            Encoder::Amf(e) => e.codec(),
            Encoder::Mf(e) => e.codec(),
            Encoder::Nv(e) => e.codec(),
        }
    }

    pub fn submit(&self, nv12: &ID3D11Texture2D, force_idr: bool) -> Result<(), Error> {
        match self {
            Encoder::Amf(e) => e.submit(nv12, force_idr).map_err(|e| e.to_string().into()),
            Encoder::Mf(e) => e.submit(nv12, force_idr).map_err(Into::into),
            Encoder::Nv(e) => e.submit(nv12, force_idr).map_err(Into::into),
        }
    }

    pub fn collect(&self, force_idr: bool, out: &mut Vec<u8>) -> Result<bool, Error> {
        match self {
            Encoder::Amf(e) => e.collect(force_idr, out).map_err(|e| e.to_string().into()),
            Encoder::Mf(e) => e.collect(force_idr, out).map_err(Into::into),
            Encoder::Nv(e) => e.collect(force_idr, out).map_err(Into::into),
        }
    }
}
