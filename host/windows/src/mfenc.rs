//! Hardware video encoding through Media Foundation: the GPU vendor's own encoder MFT (NVIDIA
//! NVENC, Intel Quick Sync, AMD VCN) on the D3D11 device that owns the captured display. Used for
//! GPUs without AMF; AMF stays the encoder on AMD (see [`crate::encoder`]).
//!
//! Hardware MFTs are asynchronous: the encoder raises METransformNeedInput when it can take a
//! frame and METransformHaveOutput when an access unit is ready. `submit` and `collect` (which may
//! run on different threads, like AMF's) each wait for their own event; one lock guards the event
//! queue so neither steals the other's.

use std::mem::ManuallyDrop;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::core::{Interface, GUID};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};

use crate::amf::{Codec, EncoderConfig};

#[derive(Debug)]
pub struct MfError(pub String);

impl std::fmt::Display for MfError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for MfError {}

impl From<windows::core::Error> for MfError {
    fn from(e: windows::core::Error) -> Self {
        MfError(e.to_string())
    }
}

fn err(what: &str, e: windows::core::Error) -> MfError {
    MfError(format!("{what}: {e}"))
}

#[derive(Default)]
struct Events {
    need_input: u32,
    have_output: u32,
}

pub struct Encoder {
    codec: Codec,
    name: String,
    mft: IMFTransform,
    api: Option<ICodecAPI>,
    events: IMFMediaEventGenerator,
    _manager: IMFDXGIDeviceManager,
    provides_samples: bool,
    output_size: u32,
    frame_100ns: i64,
    state: Mutex<(Events, i64)>, // pending events, next sample time
}

// Media Foundation objects are free-threaded (MTA); the event queue is guarded by `state`.
unsafe impl Send for Encoder {}
unsafe impl Sync for Encoder {}

impl Encoder {
    /// The first hardware encoder MFT for `cfg.codec` on the adapter that owns `device`.
    pub fn new(device: &ID3D11Device, cfg: EncoderConfig) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_FULL).map_err(|e| err("MFStartup", e))?;

            let subtype = match cfg.codec {
                Codec::H264 => MFVideoFormat_H264,
                Codec::Hevc => MFVideoFormat_HEVC,
            };
            let adesc = device.cast::<IDXGIDevice>()?.GetAdapter()?.GetDesc()?;
            let gpu = String::from_utf16_lossy(&adesc.Description).trim_end_matches('\0').to_string();
            println!("encoder: capture GPU {gpu} (vendor 0x{:04x})", adesc.VendorId);
            let candidates = find_encoders(subtype, adesc.AdapterLuid)?;
            let mut failures = Vec::new();
            for (activate, name, on_adapter) in candidates {
                println!("encoder: trying {name}{}", if on_adapter { " (capture GPU)" } else { " (another GPU)" });
                match Self::open(device, &cfg, subtype, &activate, name.clone()) {
                    Ok(e) => return Ok(e),
                    Err(e) => {
                        println!("encoder: {name} failed: {e}");
                        let _ = activate.ShutdownObject();
                        failures.push(format!("{name}: {e}"));
                    }
                }
            }
            Err(Box::new(MfError(format!("no hardware encoder would start on {gpu} ({})", failures.join("; ")))))
        }
    }

    unsafe fn open(device: &ID3D11Device, cfg: &EncoderConfig, subtype: GUID, activate: &IMFActivate, name: String) -> Result<Self, MfError> {
        unsafe {
            let cfg = *cfg;
            let mft: IMFTransform = activate.ActivateObject().map_err(|e| err("start the hardware encoder", e))?;
            let attrs = mft.GetAttributes().map_err(|e| err("encoder attributes", e))?;
            attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1).map_err(|e| err("unlock async encoder", e))?;
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);

            let mut token = 0u32;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager).map_err(|e| err("DXGI device manager", e))?;
            let manager = manager.ok_or_else(|| MfError("no DXGI device manager".into()))?;
            manager.ResetDevice(device, token).map_err(|e| err("DXGI device manager", e))?;
            mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
                .map_err(|e| err("give the encoder the D3D11 device", e))?;

            // Rate control and latency, before the media types (some encoders read them then).
            let api = mft.cast::<ICodecAPI>().ok();
            if let Some(api) = &api {
                let set = |g: &GUID, v: VARIANT| {
                    let _ = api.SetValue(g, &v);
                };
                set(&CODECAPI_AVLowLatencyMode, VARIANT::from(true));
                set(&CODECAPI_AVEncCommonRateControlMode, VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32));
                set(&CODECAPI_AVEncCommonMeanBitRate, VARIANT::from(cfg.bitrate_bps.min(u32::MAX as u64) as u32));
                set(&CODECAPI_AVEncMPVDefaultBPictureCount, VARIANT::from(0u32));
                // One keyframe at the start; after that only when the client asks (loss it can't repair).
                set(&CODECAPI_AVEncMPVGOPSize, VARIANT::from(0u32));
                set(&CODECAPI_AVEncCommonQualityVsSpeed, VARIANT::from(0u32)); // fastest
            }

            let out = MFCreateMediaType().map_err(|e| err("media type", e))?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, cfg.bitrate_bps.min(u32::MAX as u64) as u32)?;
            out.SetUINT64(&MF_MT_FRAME_SIZE, ((cfg.width as u64) << 32) | cfg.height as u64)?;
            out.SetUINT64(&MF_MT_FRAME_RATE, ((cfg.fps as u64) << 32) | 1)?;
            out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
            out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            let profile = match cfg.codec {
                Codec::H264 => eAVEncH264VProfile_High.0 as u32,
                Codec::Hevc => eAVEncH265VProfile_Main_420_8.0 as u32,
            };
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, profile)?;
            mft.SetOutputType(0, &out, 0).map_err(|e| err("encoder output type", e))?;

            let input = MFCreateMediaType().map_err(|e| err("media type", e))?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            input.SetUINT64(&MF_MT_FRAME_SIZE, ((cfg.width as u64) << 32) | cfg.height as u64)?;
            input.SetUINT64(&MF_MT_FRAME_RATE, ((cfg.fps as u64) << 32) | 1)?;
            input.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
            input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            mft.SetInputType(0, &input, 0).map_err(|e| err("encoder input type (NV12)", e))?;

            let info = mft.GetOutputStreamInfo(0).map_err(|e| err("output stream info", e))?;
            let provides_samples = info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32) != 0;

            let events = mft.cast::<IMFMediaEventGenerator>().map_err(|e| err("encoder events", e))?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).map_err(|e| err("begin streaming", e))?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0).map_err(|e| err("start of stream", e))?;

            println!("encoder: {name} (Media Foundation, {:?})", cfg.codec);
            Ok(Encoder {
                codec: cfg.codec,
                name,
                mft,
                api,
                events,
                _manager: manager,
                provides_samples,
                output_size: info.cbSize.max(cfg.width * cfg.height),
                frame_100ns: 10_000_000 / cfg.fps.max(1) as i64,
                state: Mutex::new((Events::default(), 0)),
            })
        }
    }

    pub fn codec(&self) -> Codec {
        self.codec
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Drain the encoder's event queue into the counters (never blocks).
    fn pump(&self, ev: &mut Events) -> Result<(), MfError> {
        loop {
            match unsafe { self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(e) => match unsafe { e.GetType() }.map_err(|e| err("event type", e))? {
                    t if t == METransformNeedInput.0 as u32 => ev.need_input += 1,
                    t if t == METransformHaveOutput.0 as u32 => ev.have_output += 1,
                    t if t == METransformDrainComplete.0 as u32 => {}
                    t if t == MEError.0 as u32 => {
                        let hr = unsafe { e.GetStatus() }.map(|h| h.0).unwrap_or(0);
                        return Err(MfError(format!("encoder error event 0x{hr:08x}")));
                    }
                    _ => {}
                },
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(()),
                Err(e) => return Err(err("encoder events", e)),
            }
        }
    }

    /// Wait (up to 500 ms) for an event counted by `take`, then consume one. `advance`: hand out
    /// the next sample time (submit only, so samples stay one frame apart).
    fn wait_for(&self, take: impl Fn(&mut Events) -> bool, advance: bool, what: &str) -> Result<i64, MfError> {
        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            {
                let mut st = self.state.lock().unwrap();
                self.pump(&mut st.0)?;
                if take(&mut st.0) {
                    let t = st.1;
                    if advance {
                        st.1 += self.frame_100ns;
                    }
                    return Ok(t);
                }
            }
            if Instant::now() > deadline {
                return Err(MfError(format!("encoder timed out waiting for {what}")));
            }
            std::thread::sleep(Duration::from_micros(200));
        }
    }

    /// Queue one NV12 texture. Pair every successful `submit` with one `collect`, in order.
    pub fn submit(&self, nv12: &ID3D11Texture2D, force_idr: bool) -> Result<(), MfError> {
        let time = self.wait_for(
            |e| {
                let ok = e.need_input > 0;
                if ok {
                    e.need_input -= 1;
                }
                ok
            },
            true,
            "room for a frame",
        )?;
        unsafe {
            if force_idr {
                if let Some(api) = &self.api {
                    let _ = api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32));
                }
            }
            let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, nv12, 0, false).map_err(|e| err("surface buffer", e))?;
            let sample = MFCreateSample().map_err(|e| err("sample", e))?;
            sample.AddBuffer(&buffer).map_err(|e| err("sample", e))?;
            sample.SetSampleTime(time).map_err(|e| err("sample time", e))?;
            sample.SetSampleDuration(self.frame_100ns).map_err(|e| err("sample time", e))?;
            self.mft.ProcessInput(0, &sample, 0).map_err(|e| err("ProcessInput", e))
        }
    }

    /// Wait for the oldest submitted frame's access unit (Annex-B) into `out`. True for a keyframe.
    pub fn collect(&self, force_idr: bool, out: &mut Vec<u8>) -> Result<bool, MfError> {
        self.wait_for(
            |e| {
                let ok = e.have_output > 0;
                if ok {
                    e.have_output -= 1;
                }
                ok
            },
            false,
            "an encoded frame",
        )?;
        // A format change answers once with no frame; the frame itself is ready straight after.
        for attempt in 0..2 {
            match self.output(force_idr, out) {
                Err(e) if attempt == 0 && e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    unsafe {
                        if let Ok(t) = self.mft.GetOutputAvailableType(0, 0) {
                            let _ = self.mft.SetOutputType(0, &t, 0);
                        }
                    }
                }
                Err(e) => return Err(err("ProcessOutput", e)),
                Ok(k) => return Ok(k),
            }
        }
        Err(MfError("the encoder changed its output format twice in a row".into()))
    }

    /// Changes the target bitrate between frames, if this encoder allows it mid-stream.
    pub fn set_bitrate(&self, bps: u64) -> Result<(), MfError> {
        let api = self.api.as_ref().ok_or_else(|| MfError("this encoder has no rate controls".into()))?;
        unsafe {
            if api.IsModifiable(&CODECAPI_AVEncCommonMeanBitRate).is_err() {
                return Err(MfError("this encoder can't change its bitrate mid-stream".into()));
            }
            api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(bps.min(u32::MAX as u64) as u32))
                .map_err(|e| err("change the bitrate", e))
        }
    }

    /// One ProcessOutput call: the frame into `out`, or the raw error.
    fn output(&self, force_idr: bool, out: &mut Vec<u8>) -> windows::core::Result<bool> {
        unsafe {
            let own = if self.provides_samples {
                None
            } else {
                let s = MFCreateSample()?;
                let b = MFCreateMemoryBuffer(self.output_size)?;
                s.AddBuffer(&b)?;
                Some(s)
            };
            let mut buf = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: ManuallyDrop::new(own), dwStatus: 0, pEvents: ManuallyDrop::new(None) }];
            let mut status = 0u32;
            let r = self.mft.ProcessOutput(0, &mut buf, &mut status);
            let sample = ManuallyDrop::take(&mut buf[0].pSample);
            drop(ManuallyDrop::take(&mut buf[0].pEvents));
            r?;
            let sample = sample.ok_or_else(|| windows::core::Error::new(windows::Win32::Foundation::E_UNEXPECTED, "encoder returned no sample"))?;
            let keyframe = sample.GetUINT32(&MFSampleExtension_CleanPoint).map(|v| v != 0).unwrap_or(force_idr);
            let mb = sample.ConvertToContiguousBuffer()?;
            let mut ptr = std::ptr::null_mut();
            let mut len = 0u32;
            mb.Lock(&mut ptr, None, Some(&mut len))?;
            out.clear();
            out.extend_from_slice(std::slice::from_raw_parts(ptr, len as usize));
            let _ = mb.Unlock();
            Ok(keyframe)
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = MFShutdown();
        }
    }
}

/// Hardware encoder MFTs for `subtype` from NV12, the one on the adapter `luid` first.
unsafe fn find_encoders(subtype: GUID, luid: LUID) -> Result<Vec<(IMFActivate, String, bool)>, MfError> {
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype };
    let take = |list: *mut Option<IMFActivate>, count: u32| -> Vec<IMFActivate> {
        let v = (0..count as usize).filter_map(|i| (*list.add(i)).take()).collect();
        if !list.is_null() {
            CoTaskMemFree(Some(list as *const _));
        }
        v
    };
    let flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER;
    // The encoders on the capture GPU (MFTEnum2 filters by adapter LUID)...
    let mut on_gpu = Vec::new();
    if let Ok(attrs) = {
        let mut a = None;
        MFCreateAttributes(&mut a, 1).map(|_| a)
    } {
        if let Some(attrs) = attrs {
            let lb: Vec<u8> = luid.LowPart.to_le_bytes().into_iter().chain(luid.HighPart.to_le_bytes()).collect();
            let _ = attrs.SetBlob(&MFT_ENUM_ADAPTER_LUID, &lb);
            let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count = 0u32;
            if MFTEnum2(MFT_CATEGORY_VIDEO_ENCODER, flags, Some(&input), Some(&output), &attrs, &mut list, &mut count).is_ok() {
                on_gpu = take(list, count);
            }
        }
    }
    // ...then every hardware encoder, as a last resort.
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, flags, Some(&input), Some(&output), &mut list, &mut count)
        .map_err(|e| err("list hardware encoders", e))?;
    let others = take(list, count);
    let mine = on_gpu.len();
    let activates: Vec<IMFActivate> = on_gpu.into_iter().chain(others).collect();
    let out: Vec<(IMFActivate, String, bool)> = activates
        .into_iter()
        .enumerate()
        .map(|(i, a)| {
            let name = {
                let mut p = windows::core::PWSTR::null();
                let mut n = 0u32;
                if a.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut p, &mut n).is_ok() && !p.is_null() {
                    let s = p.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(p.0 as *const _));
                    s
                } else {
                    "hardware encoder".into()
                }
            };
            (a, name, i < mine)
        })
        .collect();
    if out.is_empty() {
        return Err(MfError("no hardware video encoder for this codec on this PC (Media Foundation)".into()));
    }
    Ok(out)
}
