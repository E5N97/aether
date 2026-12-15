//! Direct AMD AMF binding (amfrt64.dll, shipped with the Radeon driver) — the lowest-latency path
//! to the VCN encoder. Hand-written against the official MIT-licensed AMF SDK C headers
//! (GPUOpen-LibrariesAndSDKs/AMF, include/core + components). Only the calls we need are bound;
//! every vtable slot index below was taken from the C `*Vtbl` structs in those headers.
//!
//! Hot path is zero-copy: our NV12 D3D11 texture is wrapped as an AMFSurface
//! (`CreateSurfaceFromDX11Native`) and read directly by VCN. Only the compressed bitstream
//! (tens of KB) ever touches the CPU.

use std::ffi::c_void;
use std::ptr::null_mut;
use windows::core::{s, w, Interface, PCWSTR};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

// ---- core types (Result.h, Variant.h, Data.h, Surface.h) --------------------------------------

pub type AmfResult = i32;
pub const AMF_OK: AmfResult = 0;
// Values computed from the AMF_RESULT enum in core/Result.h (SDK 1.5.3).
pub const AMF_EOF: AmfResult = 23;
pub const AMF_REPEAT: AmfResult = 24;
pub const AMF_INPUT_FULL: AmfResult = 25;
pub const AMF_NEED_MORE_INPUT: AmfResult = 44;

const AMF_VARIANT_BOOL: i32 = 1;
const AMF_VARIANT_INT64: i32 = 2;
const AMF_VARIANT_SIZE: i32 = 5;
const AMF_VARIANT_RATE: i32 = 7;

pub const AMF_MEMORY_DX11: i32 = 3;
pub const AMF_DX11_1: i32 = 111;
pub const AMF_SURFACE_NV12: i32 = 1;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct AmfSize {
    pub width: i32,
    pub height: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct AmfRate {
    pub num: u32,
    pub den: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union VariantValue {
    pub boolean: u8,
    pub int64: i64,
    pub size: AmfSize,
    pub rate: AmfRate,
    pub ptr: *mut c_void,
    _largest: [u64; 2], // AMFRect / AMFFloatVector4D
}

/// `AMFVariantStruct`: 4-byte type tag, 8-aligned union → 24 bytes. Passed by value.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Variant {
    pub ty: i32,
    pub value: VariantValue,
}
const _: () = assert!(std::mem::size_of::<Variant>() == 24);

impl Variant {
    pub fn bool(b: bool) -> Self {
        let mut v = Variant { ty: AMF_VARIANT_BOOL, value: VariantValue { _largest: [0; 2] } };
        v.value.boolean = b as u8;
        v
    }
    pub fn i64(i: i64) -> Self {
        Variant { ty: AMF_VARIANT_INT64, value: VariantValue { int64: i } }
    }
    pub fn size(width: i32, height: i32) -> Self {
        let mut v = Variant { ty: AMF_VARIANT_SIZE, value: VariantValue { _largest: [0; 2] } };
        v.value.size = AmfSize { width, height };
        v
    }
    pub fn rate(num: u32, den: u32) -> Self {
        let mut v = Variant { ty: AMF_VARIANT_RATE, value: VariantValue { _largest: [0; 2] } };
        v.value.rate = AmfRate { num, den };
        v
    }
    fn empty() -> Self {
        Variant { ty: 0, value: VariantValue { _largest: [0; 2] } }
    }
}

// ---- vtable plumbing -------------------------------------------------------------------------

/// Fetch slot `i` of a C-ABI object's vtable as fn type `F`.
unsafe fn slot<F: Copy>(obj: *mut c_void, i: usize) -> F {
    let vtbl = *(obj as *const *const usize);
    std::mem::transmute_copy::<usize, F>(&*vtbl.add(i))
}

// AMFPropertyStorage prefix shared by Context/Component/Data/Buffer/Surface.
const RELEASE: usize = 1;
const SET_PROPERTY: usize = 3;
const GET_PROPERTY: usize = 4;
// AMFFactory (no refcounting prefix).
const FACTORY_CREATE_CONTEXT: usize = 0;
const FACTORY_CREATE_COMPONENT: usize = 1;
// AMFContext.
const CONTEXT_TERMINATE: usize = 13;
const CONTEXT_INIT_DX11: usize = 18;
const CONTEXT_CREATE_SURFACE_FROM_DX11: usize = 49;
// AMFComponent.
const COMPONENT_INIT: usize = 17;
const COMPONENT_TERMINATE: usize = 19;
const COMPONENT_SUBMIT_INPUT: usize = 22;
const COMPONENT_QUERY_OUTPUT: usize = 23;
// AMFBuffer.
const BUFFER_GET_SIZE: usize = 24;
const BUFFER_GET_NATIVE: usize = 25;

type FnRelease = unsafe extern "system" fn(*mut c_void) -> i32;
type FnSetProperty = unsafe extern "system" fn(*mut c_void, PCWSTR, Variant) -> AmfResult;
type FnGetProperty = unsafe extern "system" fn(*mut c_void, PCWSTR, *mut Variant) -> AmfResult;

/// Owned AMF object pointer; Release()d on drop.
struct Obj(*mut c_void);
unsafe impl Send for Obj {}

impl Obj {
    fn set(&self, name: PCWSTR, v: Variant) -> AmfResult {
        unsafe { slot::<FnSetProperty>(self.0, SET_PROPERTY)(self.0, name, v) }
    }
    fn get(&self, name: PCWSTR) -> Option<Variant> {
        let mut v = Variant::empty();
        let r = unsafe { slot::<FnGetProperty>(self.0, GET_PROPERTY)(self.0, name, &mut v) };
        (r == AMF_OK).then_some(v)
    }
}

impl Drop for Obj {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { slot::<FnRelease>(self.0, RELEASE)(self.0) };
        }
    }
}

// ---- encoder ---------------------------------------------------------------------------------

#[derive(Debug)]
pub struct AmfError(pub &'static str, pub AmfResult);
impl std::fmt::Display for AmfError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AMF {} failed (AMF_RESULT {})", self.0, self.1)
    }
}
impl std::error::Error for AmfError {}

fn check(what: &'static str, r: AmfResult) -> Result<(), AmfError> {
    if r == AMF_OK { Ok(()) } else { Err(AmfError(what, r)) }
}

#[derive(Clone, Copy, Debug)]
pub struct EncoderConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u64,
}

pub struct EncodedBitstream {
    pub data: Vec<u8>,
    pub keyframe: bool,
}

/// H.264 VCE encoder in ULTRA_LOW_LATENCY usage. One submit → one blocking query → one AU.
pub struct Encoder {
    component: Obj,
    context: Obj,
    _lib: HMODULE,
}

// H.264 property names (components/VideoEncoderVCE.h).
mod prop {
    use windows::core::{w, PCWSTR};
    pub const USAGE: PCWSTR = w!("Usage");
    pub const PROFILE: PCWSTR = w!("Profile");
    pub const QUALITY_PRESET: PCWSTR = w!("QualityPreset");
    pub const FRAMESIZE: PCWSTR = w!("FrameSize");
    pub const FRAMERATE: PCWSTR = w!("FrameRate");
    pub const LOWLATENCY_MODE: PCWSTR = w!("LowLatencyInternal");
    pub const B_PIC_PATTERN: PCWSTR = w!("BPicturesPattern");
    pub const RATE_CONTROL_METHOD: PCWSTR = w!("RateControlMethod");
    pub const TARGET_BITRATE: PCWSTR = w!("TargetBitrate");
    pub const PEAK_BITRATE: PCWSTR = w!("PeakBitrate");
    pub const VBV_BUFFER_SIZE: PCWSTR = w!("VBVBufferSize");
    pub const INITIAL_VBV_FULLNESS: PCWSTR = w!("InitialVBVBufferFullness");
    pub const ENFORCE_HRD: PCWSTR = w!("EnforceHRD");
    pub const FILLER_DATA: PCWSTR = w!("FillerDataEnable");
    pub const SKIP_FRAME: PCWSTR = w!("RateControlSkipFrameEnable");
    pub const PREENCODE: PCWSTR = w!("RateControlPreanalysisEnable");
    pub const VBAQ: PCWSTR = w!("EnableVBAQ");
    pub const IDR_PERIOD: PCWSTR = w!("IDRPeriod");
    pub const HEADER_SPACING: PCWSTR = w!("HeaderInsertionSpacing");
    pub const QUERY_TIMEOUT: PCWSTR = w!("QueryTimeout");
    pub const OUT_COLOR_PROFILE: PCWSTR = w!("OutColorProfile");
    pub const OUT_TRANSFER: PCWSTR = w!("OutColorTransferChar");
    pub const OUT_PRIMARIES: PCWSTR = w!("OutColorPrimaries");
    pub const FULL_RANGE: PCWSTR = w!("FullRangeColor");
    // per-frame (set on the input surface)
    pub const FORCE_PICTURE_TYPE: PCWSTR = w!("ForcePictureType");
    pub const INSERT_SPS: PCWSTR = w!("InsertSPS");
    pub const INSERT_PPS: PCWSTR = w!("InsertPPS");
    // on output buffer
    pub const OUTPUT_DATA_TYPE: PCWSTR = w!("OutputDataType");
}

const USAGE_ULTRA_LOW_LATENCY: i64 = 1;
const PROFILE_HIGH: i64 = 100;
const QUALITY_PRESET_SPEED: i64 = 1;
const RC_CBR: i64 = 1;
const PICTURE_TYPE_IDR: i64 = 2;
const OUTPUT_DATA_TYPE_IDR: i64 = 0;
const COLOR_PROFILE_709: i64 = 1; // studio range
const BT709: i64 = 1;

impl Encoder {
    /// `device` must be the D3D11 device that owns the input textures (multithread-protected).
    pub fn new(device: &ID3D11Device, cfg: EncoderConfig) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        unsafe {
            let lib = LoadLibraryW(w!("amfrt64.dll")).map_err(|e| format!("AMF runtime not found (AMD driver): {e}"))?;
            let query_version: unsafe extern "C" fn(*mut u64) -> AmfResult =
                std::mem::transmute(GetProcAddress(lib, s!("AMFQueryVersion")).ok_or("AMFQueryVersion missing")?);
            let init: unsafe extern "C" fn(u64, *mut *mut c_void) -> AmfResult =
                std::mem::transmute(GetProcAddress(lib, s!("AMFInit")).ok_or("AMFInit missing")?);

            let mut runtime_version = 0u64;
            check("QueryVersion", query_version(&mut runtime_version))?;
            // SDK headers are 1.5.3; ask for whichever is older so new SDK + old driver still works.
            let sdk_version: u64 = (1 << 48) | (5 << 32) | (3 << 16);
            let mut factory = null_mut();
            check("Init", init(sdk_version.min(runtime_version), &mut factory))?;

            let mut ctx = null_mut();
            type FnCreateContext = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> AmfResult;
            check("CreateContext", slot::<FnCreateContext>(factory, FACTORY_CREATE_CONTEXT)(factory, &mut ctx))?;
            let context = Obj(ctx);

            type FnInitDx11 = unsafe extern "system" fn(*mut c_void, *mut c_void, i32) -> AmfResult;
            check("InitDX11", slot::<FnInitDx11>(ctx, CONTEXT_INIT_DX11)(ctx, device.as_raw(), AMF_DX11_1))?;

            let mut comp = null_mut();
            type FnCreateComponent = unsafe extern "system" fn(*mut c_void, *mut c_void, PCWSTR, *mut *mut c_void) -> AmfResult;
            check(
                "CreateComponent(AVC)",
                slot::<FnCreateComponent>(factory, FACTORY_CREATE_COMPONENT)(factory, ctx, w!("AMFVideoEncoderVCE_AVC"), &mut comp),
            )?;
            let component = Obj(comp);

            // Usage first: it resets every other parameter to that usage's defaults.
            check("Usage", component.set(prop::USAGE, Variant::i64(USAGE_ULTRA_LOW_LATENCY)))?;
            check("Profile", component.set(prop::PROFILE, Variant::i64(PROFILE_HIGH)))?;
            check("FrameSize", component.set(prop::FRAMESIZE, Variant::size(cfg.width as i32, cfg.height as i32)))?;
            check("FrameRate", component.set(prop::FRAMERATE, Variant::rate(cfg.fps, 1)))?;
            check("QualityPreset", component.set(prop::QUALITY_PRESET, Variant::i64(QUALITY_PRESET_SPEED)))?;
            check("BPictures", component.set(prop::B_PIC_PATTERN, Variant::i64(0)))?;
            let _ = component.set(prop::LOWLATENCY_MODE, Variant::bool(true));
            let _ = component.set(prop::PREENCODE, Variant::i64(0));
            check("RateControl", component.set(prop::RATE_CONTROL_METHOD, Variant::i64(RC_CBR)))?;
            check("TargetBitrate", component.set(prop::TARGET_BITRATE, Variant::i64(cfg.bitrate_bps as i64)))?;
            let _ = component.set(prop::PEAK_BITRATE, Variant::i64(cfg.bitrate_bps as i64));
            // VBV ≈ one frame: caps each frame's size so no frame ever takes longer than a frame
            // interval to send — the core of "smooth".
            let _ = component.set(prop::VBV_BUFFER_SIZE, Variant::i64((cfg.bitrate_bps / cfg.fps as u64) as i64));
            let _ = component.set(prop::INITIAL_VBV_FULLNESS, Variant::i64(64));
            let _ = component.set(prop::ENFORCE_HRD, Variant::bool(true));
            let _ = component.set(prop::FILLER_DATA, Variant::bool(false));
            let _ = component.set(prop::SKIP_FRAME, Variant::bool(false));
            let _ = component.set(prop::VBAQ, Variant::bool(false));
            // Infinite GOP: IDRs only on start or request (loss recovery), never on a timer.
            let _ = component.set(prop::IDR_PERIOD, Variant::i64(0));
            let _ = component.set(prop::HEADER_SPACING, Variant::i64(0));
            let _ = component.set(prop::OUT_COLOR_PROFILE, Variant::i64(COLOR_PROFILE_709));
            let _ = component.set(prop::OUT_TRANSFER, Variant::i64(BT709));
            let _ = component.set(prop::OUT_PRIMARIES, Variant::i64(BT709));
            let _ = component.set(prop::FULL_RANGE, Variant::bool(false));
            // Blocking QueryOutput (driver waits on VCN) measured equal to a tight poll on the
            // 6800 XT (~4.5 ms @1440p either way) at far less CPU. AETHER_AMF_POLL=1 to compare.
            let poll = std::env::var_os("AETHER_AMF_POLL").is_some();
            let _ = component.set(prop::QUERY_TIMEOUT, Variant::i64(if poll { 0 } else { 50 }));

            type FnInit = unsafe extern "system" fn(*mut c_void, i32, i32, i32) -> AmfResult;
            check("Encoder Init", slot::<FnInit>(comp, COMPONENT_INIT)(comp, AMF_SURFACE_NV12, cfg.width as i32, cfg.height as i32))?;

            Ok(Encoder { component, context, _lib: lib })
        }
    }

    /// Encode one NV12 texture. Blocks until VCN returns the access unit (Annex-B H.264).
    pub fn encode(&mut self, nv12: &ID3D11Texture2D, force_idr: bool, out: &mut Vec<u8>) -> Result<bool, AmfError> {
        unsafe {
            let ctx = self.context.0;
            let mut surf = null_mut();
            type FnFromDx11 = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void, *mut c_void) -> AmfResult;
            check(
                "CreateSurfaceFromDX11Native",
                slot::<FnFromDx11>(ctx, CONTEXT_CREATE_SURFACE_FROM_DX11)(ctx, nv12.as_raw(), &mut surf, null_mut()),
            )?;
            let surface = Obj(surf);
            if force_idr {
                surface.set(prop::FORCE_PICTURE_TYPE, Variant::i64(PICTURE_TYPE_IDR));
                surface.set(prop::INSERT_SPS, Variant::bool(true));
                surface.set(prop::INSERT_PPS, Variant::bool(true));
            }

            let comp = self.component.0;
            type FnSubmit = unsafe extern "system" fn(*mut c_void, *mut c_void) -> AmfResult;
            check("SubmitInput", slot::<FnSubmit>(comp, COMPONENT_SUBMIT_INPUT)(comp, surf))?;
            drop(surface);

            type FnQuery = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> AmfResult;
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
            while std::time::Instant::now() < deadline {
                let mut data = null_mut();
                let r = slot::<FnQuery>(comp, COMPONENT_QUERY_OUTPUT)(comp, &mut data);
                if !data.is_null() {
                    let buf = Obj(data); // output AMFData is an AMFBuffer
                    let keyframe = buf
                        .get(prop::OUTPUT_DATA_TYPE)
                        .map(|v| v.value.int64 == OUTPUT_DATA_TYPE_IDR)
                        .unwrap_or(force_idr);
                    type FnSize = unsafe extern "system" fn(*mut c_void) -> usize;
                    type FnNative = unsafe extern "system" fn(*mut c_void) -> *mut c_void;
                    let size = slot::<FnSize>(data, BUFFER_GET_SIZE)(data);
                    let ptr = slot::<FnNative>(data, BUFFER_GET_NATIVE)(data) as *const u8;
                    out.clear();
                    out.extend_from_slice(std::slice::from_raw_parts(ptr, size));
                    return Ok(keyframe);
                }
                // AMF_REPEAT / AMF_OK-with-null = "not ready yet" (QueryTimeout already waited).
                if r != AMF_OK && r != AMF_REPEAT && r != AMF_NEED_MORE_INPUT {
                    return Err(AmfError("QueryOutput", r));
                }
                std::hint::spin_loop();
            }
            Err(AmfError("QueryOutput timeout", -1))
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            type FnTerm = unsafe extern "system" fn(*mut c_void) -> AmfResult;
            slot::<FnTerm>(self.component.0, COMPONENT_TERMINATE)(self.component.0);
            slot::<FnTerm>(self.context.0, CONTEXT_TERMINATE)(self.context.0);
        }
    }
}
