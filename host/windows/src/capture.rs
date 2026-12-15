//! DXGI Desktop Duplication. Wakes the instant DWM composes a new desktop image and hands back
//! the GPU texture plus the QPC time it was presented — that is our capture timestamp.

use windows::core::{Interface, Result};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::{
    IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO,
};

pub struct Capture {
    dup: IDXGIOutputDuplication,
    output: IDXGIOutput1,
    device: ID3D11Device,
    holding: bool,
}

pub enum Next {
    /// New desktop image. Valid until `release()`; `present_qpc` = when DWM presented it.
    Frame { texture: ID3D11Texture2D, present_qpc: i64 },
    /// Nothing changed within the timeout (or only the pointer moved).
    Idle,
}

impl Capture {
    pub fn new(device: &ID3D11Device, output: &IDXGIOutput1) -> Result<Self> {
        let dup = unsafe { output.DuplicateOutput(device)? };
        Ok(Capture { dup, output: output.clone(), device: device.clone(), holding: false })
    }

    pub fn next(&mut self, timeout_ms: u32) -> Result<Next> {
        self.release();
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut res: Option<IDXGIResource> = None;
        match unsafe { self.dup.AcquireNextFrame(timeout_ms, &mut info, &mut res) } {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(Next::Idle),
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                // Mode change, UAC/secure desktop, fullscreen switch: rebuild and carry on.
                self.dup = unsafe { self.output.DuplicateOutput(&self.device)? };
                return Ok(Next::Idle);
            }
            Err(e) => return Err(e),
        }
        self.holding = true;
        if info.LastPresentTime == 0 {
            return Ok(Next::Idle); // pointer-only update; cursor is sent separately (M3)
        }
        let texture = res.unwrap().cast::<ID3D11Texture2D>()?;
        Ok(Next::Frame { texture, present_qpc: info.LastPresentTime })
    }

    /// Give the image back to DWM. Call as soon as the GPU work reading it has been queued.
    pub fn release(&mut self) {
        if self.holding {
            unsafe {
                let _ = self.dup.ReleaseFrame();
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
