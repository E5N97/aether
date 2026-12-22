//! BGRA desktop → NV12 (BT.709 studio range) on the GPU via the D3D11 video processor.
//! Output matches the iPad shader exactly. Reads the duplication texture directly (no copy);
//! falls back to one GPU copy if the driver refuses an input view on it.

use std::mem::ManuallyDrop;
use windows::core::{Interface, Result};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;

pub struct Converter {
    vdev: ID3D11VideoDevice,
    vctx: ID3D11VideoContext1,
    ctx: ID3D11DeviceContext,
    device: ID3D11Device,
    enumerator: ID3D11VideoProcessorEnumerator,
    vp: ID3D11VideoProcessor,
    outputs: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    next: usize,
    bgra_copy: Option<ID3D11Texture2D>,
    input_cache: Option<(usize, ID3D11VideoProcessorInputView)>,
    width: u32,
    height: u32,
    /// Size of the desktop image now: a game or the user can change the display's mode mid-session.
    source: (u32, u32),
    /// How the display is turned (Windows hands over the picture as the panel scans it).
    rotation: DXGI_MODE_ROTATION,
}

impl Converter {
    pub fn new(device: &ID3D11Device, ctx: &ID3D11DeviceContext, width: u32, height: u32, fps: u32, ring: usize) -> Result<Self> {
        unsafe {
            let vdev: ID3D11VideoDevice = device.cast()?;
            let vctx: ID3D11VideoContext1 = ctx.cast()?;
            let rate = DXGI_RATIONAL { Numerator: fps, Denominator: 1 };
            let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: width,
                InputHeight: height,
                OutputFrameRate: rate,
                OutputWidth: width,
                OutputHeight: height,
                Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
            };
            let enumerator = vdev.CreateVideoProcessorEnumerator(&desc)?;
            let vp = vdev.CreateVideoProcessor(&enumerator, 0)?;

            vctx.VideoProcessorSetStreamColorSpace1(&vp, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
            vctx.VideoProcessorSetOutputColorSpace1(&vp, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
            vctx.VideoProcessorSetStreamAutoProcessingMode(&vp, 0, false);
            vctx.VideoProcessorSetStreamFrameFormat(&vp, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            let full = RECT { left: 0, top: 0, right: width as i32, bottom: height as i32 };
            vctx.VideoProcessorSetStreamSourceRect(&vp, 0, true, Some(&full));
            vctx.VideoProcessorSetStreamDestRect(&vp, 0, true, Some(&full));
            vctx.VideoProcessorSetOutputTargetRect(&vp, true, Some(&full));

            let mut outputs = Vec::with_capacity(ring);
            for _ in 0..ring {
                let tdesc = D3D11_TEXTURE2D_DESC {
                    Width: width,
                    Height: height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_NV12,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut tex = None;
                device.CreateTexture2D(&tdesc, None, Some(&mut tex))?;
                let tex = tex.unwrap();
                let vdesc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
                };
                let mut view = None;
                vdev.CreateVideoProcessorOutputView(&tex, &enumerator, &vdesc, Some(&mut view))?;
                outputs.push((tex, view.unwrap()));
            }

            Ok(Converter {
                vdev,
                vctx,
                ctx: ctx.clone(),
                device: device.clone(),
                enumerator,
                vp,
                outputs,
                next: 0,
                bgra_copy: None,
                input_cache: None,
                width,
                height,
                source: (width, height),
                rotation: DXGI_MODE_ROTATION_IDENTITY,
            })
        }
    }

    /// Turn the picture upright for a portrait or upside-down display. Does nothing (and costs
    /// nothing) while the display is the ordinary way up.
    pub fn set_rotation(&mut self, r: DXGI_MODE_ROTATION) {
        let r = if r == DXGI_MODE_ROTATION_UNSPECIFIED { DXGI_MODE_ROTATION_IDENTITY } else { r };
        if r == self.rotation {
            return;
        }
        self.rotation = r;
        let turn = match r {
            DXGI_MODE_ROTATION_ROTATE90 => D3D11_VIDEO_PROCESSOR_ROTATION_90,
            DXGI_MODE_ROTATION_ROTATE180 => D3D11_VIDEO_PROCESSOR_ROTATION_180,
            DXGI_MODE_ROTATION_ROTATE270 => D3D11_VIDEO_PROCESSOR_ROTATION_270,
            _ => D3D11_VIDEO_PROCESSOR_ROTATION_IDENTITY,
        };
        eprintln!("capture: the display is turned {}°", turn.0 * 90);
        unsafe { self.vctx.VideoProcessorSetStreamRotation(&self.vp, 0, turn != D3D11_VIDEO_PROCESSOR_ROTATION_IDENTITY, turn) };
    }

    fn input_view(&self, tex: &ID3D11Texture2D) -> Result<ID3D11VideoProcessorInputView> {
        let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 } },
        };
        let mut view = None;
        unsafe { self.vdev.CreateVideoProcessorInputView(tex, &self.enumerator, &desc, Some(&mut view))? };
        Ok(view.unwrap())
    }

    /// Queue BGRA→NV12 on the GPU. Returns the NV12 texture (from a small ring so the encoder
    /// can still be reading the previous one).
    pub fn convert(&mut self, bgra: &ID3D11Texture2D) -> Result<ID3D11Texture2D> {
        let mut d = D3D11_TEXTURE2D_DESC::default();
        unsafe { bgra.GetDesc(&mut d) };
        // The desktop's pixels, evened as the stream's size is; the video keeps its size and the
        // whole desktop is scaled into it.
        let source = (d.Width & !1, d.Height & !1);
        if source != self.source {
            eprintln!("capture: the display is now {}×{}; scaling it into the {}×{} stream", d.Width, d.Height, self.width, self.height);
            self.source = source;
            self.bgra_copy = None;
            self.input_cache = None;
            let r = RECT { left: 0, top: 0, right: source.0 as i32, bottom: source.1 as i32 };
            unsafe { self.vctx.VideoProcessorSetStreamSourceRect(&self.vp, 0, true, Some(&r)) };
        }
        let source = if let Some(copy) = &self.bgra_copy {
            // Copy mode (driver refused a direct view earlier): one GPU→GPU copy, no CPU.
            unsafe { self.ctx.CopyResource(copy, bgra) };
            copy.clone()
        } else {
            bgra.clone()
        };
        let key = source.as_raw() as usize;
        if !matches!(&self.input_cache, Some((k, _)) if *k == key) {
            match self.input_view(&source) {
                Ok(v) => self.input_cache = Some((key, v)),
                Err(_) if self.bgra_copy.is_none() => {
                    let mut d = D3D11_TEXTURE2D_DESC::default();
                    unsafe { bgra.GetDesc(&mut d) };
                    d.BindFlags = (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32;
                    d.MiscFlags = 0;
                    d.Usage = D3D11_USAGE_DEFAULT;
                    d.CPUAccessFlags = 0;
                    let mut t = None;
                    unsafe { self.device.CreateTexture2D(&d, None, Some(&mut t))? };
                    self.bgra_copy = t;
                    return self.convert(bgra);
                }
                Err(e) => return Err(e),
            }
        }
        let view = self.input_cache.as_ref().unwrap().1.clone();
        self.blt(&view)
    }

    pub fn uses_copy(&self) -> bool {
        self.bgra_copy.is_some()
    }

    fn blt(&mut self, input: &ID3D11VideoProcessorInputView) -> Result<ID3D11Texture2D> {
        let (tex, out_view) = &self.outputs[self.next];
        self.next = (self.next + 1) % self.outputs.len();
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(Some(input.clone())),
            ..Default::default()
        };
        let r = unsafe { self.vctx.VideoProcessorBlt(&self.vp, out_view, 0, std::slice::from_ref(&stream)) };
        unsafe { ManuallyDrop::drop(&mut stream.pInputSurface) };
        r?;
        Ok(tex.clone())
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;

    /// One frame through the GPU: a 256×128 picture whose top-left quarter is white must come out
    /// 128×256 with the white where a panel turned a quarter clockwise shows it, the top right.
    #[test]
    fn a_turned_display_comes_out_upright() {
        unsafe {
            let (mut device, mut ctx) = (None, None);
            let made = D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), D3D11_CREATE_DEVICE_VIDEO_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut ctx));
            if made.is_err() {
                eprintln!("no GPU here: not tested");
                return;
            }
            let (device, ctx): (ID3D11Device, ID3D11DeviceContext) = (device.unwrap(), ctx.unwrap());
            let (w, h) = (256usize, 128usize);
            let mut px = vec![0xFF00_0000u32; w * h];
            for y in 0..h / 2 {
                px[y * w..y * w + w / 2].fill(0xFFFF_FFFF);
            }
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w as u32,
                Height: h as u32,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let init = D3D11_SUBRESOURCE_DATA { pSysMem: px.as_ptr() as *const _, SysMemPitch: (w * 4) as u32, SysMemSlicePitch: 0 };
            let mut src = None;
            device.CreateTexture2D(&desc, Some(&init), Some(&mut src)).unwrap();
            let mut c = Converter::new(&device, &ctx, h as u32, w as u32, 60, 1).unwrap();
            c.set_rotation(DXGI_MODE_ROTATION_ROTATE90);
            let out = c.convert(&src.unwrap()).unwrap();

            let mut d = D3D11_TEXTURE2D_DESC::default();
            out.GetDesc(&mut d);
            d.Usage = D3D11_USAGE_STAGING;
            d.BindFlags = 0;
            d.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            let mut read = None;
            device.CreateTexture2D(&d, None, Some(&mut read)).unwrap();
            let read = read.unwrap();
            ctx.CopyResource(&read, &out);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&read, 0, D3D11_MAP_READ, 0, Some(&mut m)).unwrap();
            let y = |x: usize, y: usize| *(m.pData as *const u8).add(y * m.RowPitch as usize + x);
            let got = [y(32, 64), y(96, 64), y(32, 192), y(96, 192)];
            ctx.Unmap(&read, 0);
            assert!(got[1] > 200 && [got[0], got[2], got[3]].iter().all(|&v| v < 40), "brightness top left, top right, bottom left, bottom right: {got:?}");
        }
    }
}
