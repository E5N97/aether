//! DXGI Desktop Duplication. Wakes the instant DWM composes a new desktop image and hands back
//! the GPU texture plus the QPC time it was presented: that is our capture timestamp. Cursor
//! position and shape changes come with it (the desktop image itself has no cursor).

use crate::cursor::Shape;
use windows::core::{Interface, Result};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::{
    IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_POINTER_SHAPE_INFO,
};

pub struct Capture {
    /// `None` while the desktop cannot be duplicated (switching desktops, secure desktop
    /// without SYSTEM rights); retried on every `next`.
    dup: Option<IDXGIOutputDuplication>,
    output: IDXGIOutput1,
    device: ID3D11Device,
    holding: bool,
    shape_buf: Vec<u8>,
    /// A failed desktop switch was logged (log once per episode).
    desktop_error: bool,
    rotation: windows::Win32::Graphics::Dxgi::Common::DXGI_MODE_ROTATION,
}

/// Cursor news from one acquire.
#[derive(Default)]
pub struct Pointer {
    /// (visible, x, y): new position (top-left of the cursor image), if it changed.
    pub position: Option<(bool, i32, i32)>,
    pub shape: Option<Shape>,
    /// When the cursor last changed (QPC), 0 if it did not.
    pub qpc: i64,
}

pub enum Next {
    /// New desktop image. Valid until `release()`; `present_qpc` = when DWM presented it.
    Frame { texture: ID3D11Texture2D, present_qpc: i64, pointer: Pointer, accumulated: u32 },
    /// Only the cursor changed.
    Pointer(Pointer),
    /// Nothing changed within the timeout.
    Idle,
}

impl Capture {
    pub fn new(device: &ID3D11Device, output: &IDXGIOutput1) -> Result<Self> {
        let mut c = Capture { dup: None, output: output.clone(), device: device.clone(), holding: false, shape_buf: Vec::new(), desktop_error: false, rotation: Default::default() };
        c.duplicate()?;
        Ok(c)
    }

    /// (Re)start duplication on whichever desktop has input now: the user's, or the secure
    /// desktop of a UAC prompt / the lock screen (SYSTEM only).
    fn duplicate(&mut self) -> Result<()> {
        self.dup = None;
        match crate::desktop::follow_input_desktop() {
            Ok(Some(name)) => {
                eprintln!("capture: now on the {name} desktop");
                self.desktop_error = false;
            }
            Ok(None) => self.desktop_error = false,
            // Not allowed onto the secure desktop (not SYSTEM): duplication fails until it is
            // gone, and the caller retries.
            Err(e) if !self.desktop_error => {
                eprintln!("capture: cannot switch to the input desktop: {e}");
                self.desktop_error = true;
            }
            Err(_) => {}
        }
        let dup = unsafe { self.output.DuplicateOutput(&self.device)? };
        self.rotation = unsafe { dup.GetDesc() }.Rotation;
        self.dup = Some(dup);
        Ok(())
    }

    /// How the display is turned: the captured picture is not, so the converter does it.
    pub fn rotation(&self) -> windows::Win32::Graphics::Dxgi::Common::DXGI_MODE_ROTATION {
        self.rotation
    }

    pub fn next(&mut self, timeout_ms: u32) -> Result<Next> {
        self.release();
        if self.dup.is_none() {
            self.duplicate()?;
        }
        let dup = self.dup.as_ref().unwrap();
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut res: Option<IDXGIResource> = None;
        match unsafe { dup.AcquireNextFrame(timeout_ms, &mut info, &mut res) } {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(Next::Idle),
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                // Mode change, UAC/secure desktop, fullscreen switch: follow the input desktop,
                // rebuild and carry on.
                self.duplicate()?;
                return Ok(Next::Idle);
            }
            Err(e) => {
                self.dup = None;
                return Err(e);
            }
        }
        self.holding = true;
        let dup = self.dup.as_ref().unwrap();

        let mut pointer = Pointer::default();
        if info.LastMouseUpdateTime != 0 {
            pointer.qpc = info.LastMouseUpdateTime;
            let p = info.PointerPosition;
            pointer.position = Some((p.Visible.as_bool(), p.Position.x, p.Position.y));
        }
        if info.PointerShapeBufferSize > 0 {
            self.shape_buf.resize(info.PointerShapeBufferSize as usize, 0);
            let mut needed = 0u32;
            let mut si = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
            let ok = unsafe {
                dup.GetFramePointerShape(
                    self.shape_buf.len() as u32,
                    self.shape_buf.as_mut_ptr() as *mut _,
                    &mut needed,
                    &mut si,
                )
            };
            if ok.is_ok() {
                pointer.shape = Some(Shape { kind: si.Type, width: si.Width, height: si.Height, pitch: si.Pitch, data: self.shape_buf.clone() });
            }
        }

        if info.LastPresentTime == 0 {
            return Ok(if pointer.position.is_some() || pointer.shape.is_some() { Next::Pointer(pointer) } else { Next::Idle });
        }
        let texture = res.unwrap().cast::<ID3D11Texture2D>()?;
        Ok(Next::Frame { texture, present_qpc: info.LastPresentTime, pointer, accumulated: info.AccumulatedFrames })
    }

    /// Give the image back to DWM. Call as soon as the GPU work reading it has been queued.
    pub fn release(&mut self) {
        if self.holding {
            if let Some(dup) = &self.dup {
                unsafe {
                    let _ = dup.ReleaseFrame();
                }
            }
            self.holding = false;
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.release();
    }
}
