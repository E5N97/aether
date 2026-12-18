//! The video encoder for a capture pipeline: AMF on AMD GPUs (tuned for VCN), Media Foundation's
//! hardware encoder everywhere else (NVIDIA NVENC, Intel Quick Sync). `AETHER_ENCODER=mf` or `=amf`
//! forces one.

use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;

use crate::amf::{self, Codec, EncoderConfig};
use crate::mfenc;

const VENDOR_AMD: u32 = 0x1002;

pub enum Encoder {
    Amf(amf::Encoder),
    Mf(mfenc::Encoder),
}

pub type Error = Box<dyn std::error::Error + Send + Sync>;

impl Encoder {
    pub fn new(device: &ID3D11Device, cfg: EncoderConfig) -> Result<Self, Error> {
        let vendor = unsafe { device.cast::<IDXGIDevice>()?.GetAdapter()?.GetDesc()?.VendorId };
        let forced = std::env::var("AETHER_ENCODER").ok().map(|s| s.to_ascii_lowercase());
        match forced.as_deref() {
            Some("mf") => return Ok(Encoder::Mf(mfenc::Encoder::new(device, cfg)?)),
            Some("amf") => return Ok(Encoder::Amf(amf::Encoder::new(device, cfg)?)),
            _ => {}
        }
        if vendor == VENDOR_AMD {
            match amf::Encoder::new(device, cfg) {
                Ok(e) => return Ok(Encoder::Amf(e)),
                Err(e) => eprintln!("encoder: AMF unavailable ({e}); trying Media Foundation"),
            }
        }
        Ok(Encoder::Mf(mfenc::Encoder::new(device, cfg)?))
    }

    pub fn codec(&self) -> Codec {
        match self {
            Encoder::Amf(e) => e.codec(),
            Encoder::Mf(e) => e.codec(),
        }
    }

    pub fn submit(&self, nv12: &ID3D11Texture2D, force_idr: bool) -> Result<(), Error> {
        match self {
            Encoder::Amf(e) => e.submit(nv12, force_idr).map_err(|e| e.to_string().into()),
            Encoder::Mf(e) => e.submit(nv12, force_idr).map_err(Into::into),
        }
    }

    pub fn collect(&self, force_idr: bool, out: &mut Vec<u8>) -> Result<bool, Error> {
        match self {
            Encoder::Amf(e) => e.collect(force_idr, out).map_err(|e| e.to_string().into()),
            Encoder::Mf(e) => e.collect(force_idr, out).map_err(Into::into),
        }
    }
}
