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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
}

#[derive(Clone, Copy, Debug)]
pub struct EncoderConfig {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u64,
}

/// Property names and enum values per codec. H.264: components/VideoEncoderVCE.h;
/// HEVC: components/VideoEncoderHEVC.h (note the different enum values, e.g. CBR = 3).
struct Props {
    component_id: PCWSTR,
    usage: PCWSTR,
    usage_ull: i64,
    profile: PCWSTR,
    profile_value: i64,
    quality_preset: PCWSTR,
    preset_speed: i64,
    framesize: PCWSTR,
    framerate: PCWSTR,
    rate_control: PCWSTR,
    rc_cbr: i64,
    target_bitrate: PCWSTR,
    peak_bitrate: PCWSTR,
    vbv_size: PCWSTR,
    vbv_fullness: PCWSTR,
    enforce_hrd: PCWSTR,
    filler: PCWSTR,
    skip_frame: PCWSTR,
    preencode: PCWSTR,
    vbaq: PCWSTR,
    query_timeout: PCWSTR,
    out_color_profile: PCWSTR,
    out_transfer: PCWSTR,
    out_primaries: PCWSTR,
    force_picture_type: PCWSTR,
    picture_type_idr: i64,
    output_data_type: PCWSTR,
    output_type_idr: i64,
}

const H264: Props = Props {
    component_id: w!("AMFVideoEncoderVCE_AVC"),
    usage: w!("Usage"),
    usage_ull: 1,
    profile: w!("Profile"),
    profile_value: 100, // High
    quality_preset: w!("QualityPreset"),
    preset_speed: 1,
    framesize: w!("FrameSize"),
    framerate: w!("FrameRate"),
    rate_control: w!("RateControlMethod"),
    rc_cbr: 1,
    target_bitrate: w!("TargetBitrate"),
    peak_bitrate: w!("PeakBitrate"),
    vbv_size: w!("VBVBufferSize"),
    vbv_fullness: w!("InitialVBVBufferFullness"),
    enforce_hrd: w!("EnforceHRD"),
    filler: w!("FillerDataEnable"),
    skip_frame: w!("RateControlSkipFrameEnable"),
    preencode: w!("RateControlPreanalysisEnable"),
    vbaq: w!("EnableVBAQ"),
    query_timeout: w!("QueryTimeout"),
    out_color_profile: w!("OutColorProfile"),
    out_transfer: w!("OutColorTransferChar"),
    out_primaries: w!("OutColorPrimaries"),
    force_picture_type: w!("ForcePictureType"),
    picture_type_idr: 2,
    output_data_type: w!("OutputDataType"),
    output_type_idr: 0,
};

const HEVC: Props = Props {
    component_id: w!("AMFVideoEncoderHW_HEVC"),
    usage: w!("HevcUsage"),
    usage_ull: 1,
    profile: w!("HevcProfile"),
    profile_value: 1, // Main (8-bit); Main10 = 2 for HDR later
    quality_preset: w!("HevcQualityPreset"),
    preset_speed: 10,
    framesize: w!("HevcFrameSize"),
    framerate: w!("HevcFrameRate"),
    rate_control: w!("HevcRateControlMethod"),
    rc_cbr: 3,
    target_bitrate: w!("HevcTargetBitrate"),
    peak_bitrate: w!("HevcPeakBitrate"),
    vbv_size: w!("HevcVBVBufferSize"),
    vbv_fullness: w!("HevcInitialVBVBufferFullness"),
    enforce_hrd: w!("HevcEnforceHRD"),
    filler: w!("HevcFillerDataEnable"),
    skip_frame: w!("HevcRateControlSkipFrameEnable"),
    preencode: w!("HevcRateControlPreAnalysisEnable"),
    vbaq: w!("HevcEnableVBAQ"),
    query_timeout: w!("HevcQueryTimeout"),
    out_color_profile: w!("HevcOutColorProfile"),
    out_transfer: w!("HevcOutColorTransferChar"),
    out_primaries: w!("HevcOutColorPrimaries"),
    force_picture_type: w!("HevcForcePictureType"),
    picture_type_idr: 2,
    output_data_type: w!("HevcOutputDataType"),
    output_type_idr: 0,
};

const LOWLATENCY_MODE: PCWSTR = w!("LowLatencyInternal");
const COLOR_PROFILE_709: i64 = 1; // studio range
const BT709: i64 = 1;

/// VCN encoder in ULTRA_LOW_LATENCY usage. One submit → one blocking query → one AU.
pub struct Encoder {
    codec: Codec,
    component: Obj,
    context: Obj,
    fps: u32,
    /// Access units still owed by the encoder after a collect timed out: the next collect drops
    /// them, so the stream doesn't run a frame behind for the rest of the session.
    owed: std::sync::atomic::AtomicU32,
    _lib: HMODULE,
}

impl Encoder {
    /// `device` must be the D3D11 device that owns the input textures (multithread-protected).
    pub fn new(device: &ID3D11Device, cfg: EncoderConfig) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let p = match cfg.codec {
            Codec::H264 => &H264,
            Codec::Hevc => &HEVC,
        };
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
            check("CreateComponent", slot::<FnCreateComponent>(factory, FACTORY_CREATE_COMPONENT)(factory, ctx, p.component_id, &mut comp))?;
            let c = Obj(comp);

            // Usage first: it resets every other parameter to that usage's defaults.
            check("Usage", c.set(p.usage, Variant::i64(p.usage_ull)))?;
            check("Profile", c.set(p.profile, Variant::i64(p.profile_value)))?;
            check("FrameSize", c.set(p.framesize, Variant::size(cfg.width as i32, cfg.height as i32)))?;
            check("FrameRate", c.set(p.framerate, Variant::rate(cfg.fps, 1)))?;
            check("QualityPreset", c.set(p.quality_preset, Variant::i64(p.preset_speed)))?;
            let _ = c.set(LOWLATENCY_MODE, Variant::bool(true));
            let _ = c.set(p.preencode, Variant::i64(0));
            check("RateControl", c.set(p.rate_control, Variant::i64(p.rc_cbr)))?;
            check("TargetBitrate", c.set(p.target_bitrate, Variant::i64(cfg.bitrate_bps as i64)))?;
            let _ = c.set(p.peak_bitrate, Variant::i64(cfg.bitrate_bps as i64));
            // VBV ≈ one frame: caps each frame's size so no frame ever takes longer than a frame
            // interval to send — the core of "smooth".
            let _ = c.set(p.vbv_size, Variant::i64((cfg.bitrate_bps / cfg.fps as u64) as i64));
            let _ = c.set(p.vbv_fullness, Variant::i64(64));
            let _ = c.set(p.enforce_hrd, Variant::bool(true));
            let _ = c.set(p.filler, Variant::bool(false));
            let _ = c.set(p.skip_frame, Variant::bool(false));
            let _ = c.set(p.vbaq, Variant::bool(false));
            let _ = c.set(p.out_color_profile, Variant::i64(COLOR_PROFILE_709));
            let _ = c.set(p.out_transfer, Variant::i64(BT709));
            let _ = c.set(p.out_primaries, Variant::i64(BT709));
            // Infinite GOP: IDRs only on start or request (loss recovery), never on a timer, so
            // there are no periodic bitrate spikes.
            match cfg.codec {
                Codec::H264 => {
                    let _ = c.set(w!("BPicturesPattern"), Variant::i64(0));
                    let _ = c.set(w!("IDRPeriod"), Variant::i64(0));
                    let _ = c.set(w!("HeaderInsertionSpacing"), Variant::i64(0));
                    let _ = c.set(w!("FullRangeColor"), Variant::bool(false));
                }
                Codec::Hevc => {
                    let _ = c.set(w!("HevcTier"), Variant::i64(0)); // Main tier
                    let _ = c.set(w!("HevcGOPSPerIDR"), Variant::i64(0)); // never auto-insert IDR
                    let _ = c.set(w!("HevcGOPSize"), Variant::i64(0x7FFF_FFFF));
                    let _ = c.set(w!("HevcHeaderInsertionMode"), Variant::i64(2)); // IDR-aligned VPS/SPS/PPS
                    let _ = c.set(w!("HevcNominalRange"), Variant::i64(0)); // studio
                    let _ = c.set(w!("HevcMaxNumRefFrames"), Variant::i64(1));
                }
            }
            // Experiments (bench only): AETHER_AMF_SET="Name=int,Name=bool,…" sets extra encoder
            // properties after the defaults above, to measure speed options without a rebuild.
            if let Ok(spec) = std::env::var("AETHER_AMF_SET") {
                for item in spec.split(',').filter(|s| !s.is_empty()) {
                    let Some((name, value)) = item.split_once('=') else { continue };
                    let wide: Vec<u16> = name.trim().encode_utf16().chain(std::iter::once(0)).collect();
                    let v = match value.trim() {
                        "true" => Variant::bool(true),
                        "false" => Variant::bool(false),
                        n => match n.parse::<i64>() { Ok(i) => Variant::i64(i), Err(_) => continue },
                    };
                    let r = c.set(PCWSTR(wide.as_ptr()), v);
                    eprintln!("AMF experiment: {name} = {value} -> {}", if r == AMF_OK { "ok" } else { "refused" });
                }
            }            // Blocking QueryOutput (driver waits on VCN) measured equal to a tight poll on the
            // 6800 XT (~4.5 ms @1440p either way) at far less CPU. AETHER_AMF_POLL=1 to compare.
            let poll = std::env::var_os("AETHER_AMF_POLL").is_some();
            let _ = c.set(p.query_timeout, Variant::i64(if poll { 0 } else { 50 }));

            type FnInit = unsafe extern "system" fn(*mut c_void, i32, i32, i32) -> AmfResult;
            check("Encoder Init", slot::<FnInit>(comp, COMPONENT_INIT)(comp, AMF_SURFACE_NV12, cfg.width as i32, cfg.height as i32))?;

            Ok(Encoder { codec: cfg.codec, component: c, context, fps: cfg.fps.max(1), owed: Default::default(), _lib: lib })
        }
    }

    pub fn codec(&self) -> Codec {
        self.codec
    }

    /// Changes the target bitrate between frames (dynamic properties: no reset, no IDR). The VBV
    /// stays one frame at the new rate.
    pub fn set_bitrate(&self, bps: u64) -> Result<(), AmfError> {
        let p = match self.codec {
            Codec::H264 => &H264,
            Codec::Hevc => &HEVC,
        };
        let c = &self.component;
        check("TargetBitrate", c.set(p.target_bitrate, Variant::i64(bps as i64)))?;
        let _ = c.set(p.peak_bitrate, Variant::i64(bps as i64));
        let _ = c.set(p.vbv_size, Variant::i64((bps / self.fps as u64) as i64));
        Ok(())
    }

    /// Encode one NV12 texture. Blocks until VCN returns the access unit (Annex-B).
    pub fn encode(&mut self, nv12: &ID3D11Texture2D, force_idr: bool, out: &mut Vec<u8>) -> Result<bool, AmfError> {
        self.submit(nv12, force_idr)?;
        self.collect(force_idr, out)
    }

    /// Queue one NV12 texture on the encoder without waiting for its output. Pair every
    /// successful `submit` with one `collect`, in order (no B-frames: output order = input order).
    /// `submit` and `collect` may run on different threads.
    pub fn submit(&self, nv12: &ID3D11Texture2D, force_idr: bool) -> Result<(), AmfError> {
        let p = match self.codec {
            Codec::H264 => &H264,
            Codec::Hevc => &HEVC,
        };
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
                surface.set(p.force_picture_type, Variant::i64(p.picture_type_idr));
                match self.codec {
                    Codec::H264 => {
                        surface.set(w!("InsertSPS"), Variant::bool(true));
                        surface.set(w!("InsertPPS"), Variant::bool(true));
                    }
                    Codec::Hevc => {
                        surface.set(w!("HevcInsertHeader"), Variant::bool(true));
                    }
                }
            }

            let comp = self.component.0;
            type FnSubmit = unsafe extern "system" fn(*mut c_void, *mut c_void) -> AmfResult;
            // The encoder's input queue is shallow: when it is full the oldest frame is still on
            // VCN. Wait for room (a collector thread is draining it) rather than fail.
            let mut r = slot::<FnSubmit>(comp, COMPONENT_SUBMIT_INPUT)(comp, surf);
            let mut tries = 0;
            while r == AMF_INPUT_FULL && tries < 50 {
                std::thread::sleep(std::time::Duration::from_micros(500));
                r = slot::<FnSubmit>(comp, COMPONENT_SUBMIT_INPUT)(comp, surf);
                tries += 1;
            }
            check("SubmitInput", r)
        }
    }

    /// Wait for the oldest submitted frame's access unit. `force_idr`: what `submit` was told
    /// (the answer if the driver does not report the picture type).
    pub fn collect(&self, force_idr: bool, out: &mut Vec<u8>) -> Result<bool, AmfError> {
        let p = match self.codec {
            Codec::H264 => &H264,
            Codec::Hevc => &HEVC,
        };
        unsafe {
            let comp = self.component.0;
            type FnQuery = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> AmfResult;
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
            while std::time::Instant::now() < deadline {
                let mut data = null_mut();
                let r = slot::<FnQuery>(comp, COMPONENT_QUERY_OUTPUT)(comp, &mut data);
                if !data.is_null() {
                    let buf = Obj(data); // output AMFData is an AMFBuffer
                    let owed = &self.owed;
                    if owed.load(std::sync::atomic::Ordering::Relaxed) > 0 {
                        owed.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                        continue; // a late frame from a collect that gave up (that one forced an IDR)
                    }
                    let keyframe = buf
                        .get(p.output_data_type)
                        .map(|v| v.value.int64 == p.output_type_idr)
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
            self.owed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Err(AmfError("QueryOutput timeout", -1))
        }
    }
}

// AMF components are thread-safe: the SDK's own samples submit from one thread and query from another.
unsafe impl Sync for Encoder {}
unsafe impl Send for Encoder {}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            type FnTerm = unsafe extern "system" fn(*mut c_void) -> AmfResult;
            slot::<FnTerm>(self.component.0, COMPONENT_TERMINATE)(self.component.0);
            slot::<FnTerm>(self.context.0, CONTEXT_TERMINATE)(self.context.0);
        }
    }
}
