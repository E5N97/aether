//! Draws the Windows cursor into the captured desktop (Desktop Duplication leaves it out).
//!
//! When the iPad locks its pointer to the stream it shows no cursor of its own, so the PC's
//! cursor has to be in the video: drawn here on the GPU, it moves together with whatever it
//! drags. Each desktop frame is copied once into `base`; `composed` = `base` + cursor is what the
//! converter encodes. A cursor-only move re-composes from `base` without a new desktop image.
//!
//! Cursor shapes: colour (straight alpha) is alpha-blended; monochrome and masked-colour
//! shapes have "invert the screen" pixels (the text I-beam), drawn with an inverting blend so
//! they stay visible on any background.

use windows::core::{s, Result, PCSTR};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME,
};

/// A cursor image as Desktop Duplication hands it over.
pub struct Shape {
    pub kind: u32,
    pub width: u32,
    /// For monochrome shapes: twice the cursor height (AND mask, then XOR mask).
    pub height: u32,
    pub pitch: u32,
    pub data: Vec<u8>,
}

const HLSL: &str = r#"
cbuffer C : register(b0) { float4 rect; };
struct V { float4 pos : SV_Position; float2 uv : TEXCOORD0; };
V vs(uint id : SV_VertexID) {
    float2 t = float2(id & 1, id >> 1);
    V o;
    o.pos = float4(lerp(rect.x, rect.z, t.x), lerp(rect.y, rect.w, t.y), 0, 1);
    o.uv = t;
    return o;
}
Texture2D tex : register(t0);
SamplerState smp : register(s0);
float4 ps(V i) : SV_Target { return tex.Sample(smp, i.uv); }
"#;

struct Images {
    color: ID3D11ShaderResourceView,
    invert: Option<ID3D11ShaderResourceView>,
    width: u32,
    height: u32,
}

pub struct Overlay {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    base: Option<ID3D11Texture2D>,
    composed: Option<(ID3D11Texture2D, ID3D11RenderTargetView)>,
    size: (u32, u32),
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    cb: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    alpha_blend: ID3D11BlendState,
    invert_blend: ID3D11BlendState,
    images: Option<Images>,
    pub visible: bool,
    /// Top-left of the cursor image, in desktop pixels of this output.
    pub pos: (i32, i32),
}

fn compile(entry: PCSTR, target: PCSTR) -> Result<ID3DBlob> {
    let mut code = None;
    let mut errors = None;
    let r = unsafe { D3DCompile(HLSL.as_ptr() as *const _, HLSL.len(), None, None, None, entry, target, 0, 0, &mut code, Some(&mut errors)) };
    if let (Err(e), Some(msg)) = (&r, &errors) {
        let text = unsafe { std::slice::from_raw_parts(msg.GetBufferPointer() as *const u8, msg.GetBufferSize()) };
        eprintln!("cursor shader: {}", String::from_utf8_lossy(text));
        return Err(e.clone());
    }
    r?;
    Ok(code.unwrap())
}

fn bytes(b: &ID3DBlob) -> &[u8] {
    unsafe { std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()) }
}

impl Overlay {
    pub fn new(device: &ID3D11Device, ctx: &ID3D11DeviceContext) -> Result<Overlay> {
        unsafe {
            let vsb = compile(s!("vs"), s!("vs_5_0"))?;
            let psb = compile(s!("ps"), s!("ps_5_0"))?;
            let mut vs = None;
            device.CreateVertexShader(bytes(&vsb), None, Some(&mut vs))?;
            let mut ps = None;
            device.CreatePixelShader(bytes(&psb), None, Some(&mut ps))?;
            let mut cb = None;
            device.CreateBuffer(
                &D3D11_BUFFER_DESC { ByteWidth: 16, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default() },
                None,
                Some(&mut cb),
            )?;
            let mut sampler = None;
            device.CreateSamplerState(
                &D3D11_SAMPLER_DESC {
                    Filter: D3D11_FILTER_MIN_MAG_MIP_POINT,
                    AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                    MaxLOD: f32::MAX,
                    ..Default::default()
                },
                Some(&mut sampler),
            )?;
            let blend = |src: D3D11_BLEND, dst: D3D11_BLEND| -> Result<ID3D11BlendState> {
                let mut d = D3D11_BLEND_DESC::default();
                d.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                    BlendEnable: true.into(),
                    SrcBlend: src,
                    DestBlend: dst,
                    BlendOp: D3D11_BLEND_OP_ADD,
                    SrcBlendAlpha: D3D11_BLEND_ZERO,
                    DestBlendAlpha: D3D11_BLEND_ONE,
                    BlendOpAlpha: D3D11_BLEND_OP_ADD,
                    RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
                };
                let mut s = None;
                device.CreateBlendState(&d, Some(&mut s))?;
                Ok(s.unwrap())
            };
            Ok(Overlay {
                device: device.clone(),
                ctx: ctx.clone(),
                base: None,
                composed: None,
                size: (0, 0),
                vs: vs.unwrap(),
                ps: ps.unwrap(),
                cb: cb.unwrap(),
                sampler: sampler.unwrap(),
                // Straight alpha: src·a + dst·(1−a).
                alpha_blend: blend(D3D11_BLEND_SRC_ALPHA, D3D11_BLEND_INV_SRC_ALPHA)?,
                // White where the mask is set: src·(1−dst) + dst·(1−src) = inverted screen.
                invert_blend: blend(D3D11_BLEND_INV_DEST_COLOR, D3D11_BLEND_INV_SRC_COLOR)?,
                images: None,
                visible: false,
                pos: (0, 0),
            })
        }
    }

    /// New desktop image: keep a copy to draw on (and to redraw on when only the cursor moves).
    pub fn set_desktop(&mut self, desktop: &ID3D11Texture2D) -> Result<()> {
        unsafe {
            let mut d = D3D11_TEXTURE2D_DESC::default();
            desktop.GetDesc(&mut d);
            if self.size != (d.Width, d.Height) || self.base.is_none() {
                d.BindFlags = (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32;
                d.MiscFlags = 0;
                d.Usage = D3D11_USAGE_DEFAULT;
                d.CPUAccessFlags = 0;
                let mut base = None;
                self.device.CreateTexture2D(&d, None, Some(&mut base))?;
                let mut composed = None;
                self.device.CreateTexture2D(&d, None, Some(&mut composed))?;
                let composed: ID3D11Texture2D = composed.unwrap();
                let mut rtv = None;
                self.device.CreateRenderTargetView(&composed, None, Some(&mut rtv))?;
                self.base = base;
                self.composed = Some((composed, rtv.unwrap()));
                self.size = (d.Width, d.Height);
            }
            self.ctx.CopyResource(self.base.as_ref().unwrap(), desktop);
        }
        Ok(())
    }

    pub fn has_desktop(&self) -> bool {
        self.base.is_some()
    }

    pub fn set_shape(&mut self, s: &Shape) -> Result<()> {
        let (w, h, color, invert) = decode(s);
        if w == 0 || h == 0 {
            self.images = None;
            return Ok(());
        }
        let color = self.image(w, h, &color)?;
        let invert = match invert {
            Some(px) => Some(self.image(w, h, &px)?),
            None => None,
        };
        self.images = Some(Images { color, invert, width: w, height: h });
        Ok(())
    }

    fn image(&self, w: u32, h: u32, px: &[u8]) -> Result<ID3D11ShaderResourceView> {
        unsafe {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_IMMUTABLE,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                ..Default::default()
            };
            let init = D3D11_SUBRESOURCE_DATA { pSysMem: px.as_ptr() as *const _, SysMemPitch: w * 4, SysMemSlicePitch: 0 };
            let mut t = None;
            self.device.CreateTexture2D(&desc, Some(&init), Some(&mut t))?;
            let mut v = None;
            self.device.CreateShaderResourceView(&t.unwrap(), None, Some(&mut v))?;
            Ok(v.unwrap())
        }
    }

    /// Desktop + cursor, ready for the converter.
    pub fn compose(&mut self) -> Result<ID3D11Texture2D> {
        let (Some(base), Some((composed, rtv))) = (&self.base, &self.composed) else {
            return Err(windows::core::Error::from(windows::Win32::Foundation::E_FAIL));
        };
        // No cursor to draw: encode the desktop copy as it is, without another full-frame copy.
        if !(self.visible && self.images.is_some()) {
            return Ok(base.clone());
        }
        unsafe {
            self.ctx.CopyResource(composed, base);
            if let (true, Some(img)) = (self.visible, &self.images) {
                let (w, h) = (self.size.0 as f32, self.size.1 as f32);
                let (x, y) = (self.pos.0 as f32, self.pos.1 as f32);
                let rect = [x / w * 2.0 - 1.0, 1.0 - y / h * 2.0, (x + img.width as f32) / w * 2.0 - 1.0, 1.0 - (y + img.height as f32) / h * 2.0];
                self.ctx.UpdateSubresource(&self.cb, 0, None, rect.as_ptr() as *const _, 0, 0);
                self.ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
                self.ctx.RSSetViewports(Some(&[D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: w, Height: h, MinDepth: 0.0, MaxDepth: 1.0 }]));
                self.ctx.IASetInputLayout(None);
                self.ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
                self.ctx.VSSetShader(&self.vs, None);
                self.ctx.VSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
                self.ctx.PSSetShader(&self.ps, None);
                self.ctx.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
                self.ctx.PSSetShaderResources(0, Some(&[Some(img.color.clone())]));
                self.ctx.OMSetBlendState(&self.alpha_blend, None, 0xFFFF_FFFF);
                self.ctx.Draw(4, 0);
                if let Some(inv) = &img.invert {
                    self.ctx.PSSetShaderResources(0, Some(&[Some(inv.clone())]));
                    self.ctx.OMSetBlendState(&self.invert_blend, None, 0xFFFF_FFFF);
                    self.ctx.Draw(4, 0);
                }
                // Leave the context clean for the video processor.
                self.ctx.OMSetRenderTargets(None, None);
                self.ctx.PSSetShaderResources(0, Some(&[None]));
            }
        }
        Ok(composed.clone())
    }
}

/// Shape → (width, height, colour BGRA straight alpha, optional invert mask as BGRA white).
fn decode(s: &Shape) -> (u32, u32, Vec<u8>, Option<Vec<u8>>) {
    let w = s.width as usize;
    let p = s.pitch as usize;
    if s.kind == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 as u32 {
        let h = s.height as usize;
        let mut out = vec![0u8; w * h * 4];
        for y in 0..h {
            let row = s.data.get(y * p..y * p + w * 4).unwrap_or(&[]);
            out[y * w * 4..y * w * 4 + row.len()].copy_from_slice(row);
        }
        return (w as u32, h as u32, out, None);
    }
    if s.kind == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32 {
        let h = s.height as usize / 2;
        let bit = |y: usize, x: usize| s.data.get(y * p + x / 8).map_or(0, |b| (b >> (7 - x % 8)) & 1);
        let mut color = vec![0u8; w * h * 4];
        let mut invert = vec![0u8; w * h * 4];
        let mut any_invert = false;
        for y in 0..h {
            for x in 0..w {
                let (and, xor) = (bit(y, x), bit(y + h, x));
                let i = (y * w + x) * 4;
                match (and, xor) {
                    (0, 0) => color[i..i + 4].copy_from_slice(&[0, 0, 0, 255]),
                    (0, 1) => color[i..i + 4].copy_from_slice(&[255, 255, 255, 255]),
                    (1, 1) => {
                        invert[i..i + 4].copy_from_slice(&[255, 255, 255, 255]);
                        any_invert = true;
                    }
                    _ => {} // transparent
                }
            }
        }
        return (w as u32, h as u32, color, any_invert.then_some(invert));
    }
    if s.kind == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 as u32 {
        let h = s.height as usize;
        let mut color = vec![0u8; w * h * 4];
        let mut invert = vec![0u8; w * h * 4];
        let mut any_invert = false;
        for y in 0..h {
            for x in 0..w {
                let Some(px) = s.data.get(y * p + x * 4..y * p + x * 4 + 4) else { continue };
                let i = (y * w + x) * 4;
                if px[3] == 0 {
                    color[i..i + 4].copy_from_slice(&[px[0], px[1], px[2], 255]); // replace
                } else if px[0] | px[1] | px[2] != 0 {
                    invert[i..i + 4].copy_from_slice(&[255, 255, 255, 255]); // XOR ≈ invert
                    any_invert = true;
                }
            }
        }
        return (w as u32, h as u32, color, any_invert.then_some(invert));
    }
    (0, 0, Vec::new(), None)
}
