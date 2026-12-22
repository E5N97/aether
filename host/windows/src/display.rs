//! Adapter/output enumeration and D3D11 device creation on the adapter that owns an output.

use windows::core::{Interface, Result};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1, IDXGIOutput1};
use windows::Win32::Graphics::Gdi::{EnumDisplaySettingsW, DEVMODEW, ENUM_CURRENT_SETTINGS};
use windows::core::PCWSTR;

#[derive(Clone, Debug)]
pub struct DisplayInfo {
    pub index: usize,
    pub adapter_index: u32,
    pub output_index: u32,
    pub adapter_name: String,
    pub device_name: String,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub x: i32,
    pub y: i32,
}

/// Real pixels everywhere: without this Windows scales a 150%-DPI display's coordinates (a
/// 2752×2064 iPad display reads as 1835×1376) and absolute pointer positions drift.
pub fn set_dpi_aware() {
    use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

fn wstr(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// Position and size of a display now, by device name (cheap: asks for its current mode only).
pub fn rect_of(device_name: &str) -> Option<(i32, i32, i32, i32)> {
    let name: Vec<u16> = device_name.encode_utf16().chain([0]).collect();
    let mut m = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
    if !unsafe { EnumDisplaySettingsW(PCWSTR(name.as_ptr()), ENUM_CURRENT_SETTINGS, &mut m) }.as_bool() || m.dmPelsWidth == 0 {
        return None;
    }
    let p = unsafe { m.Anonymous1.Anonymous2.dmPosition };
    Some((p.x, p.y, m.dmPelsWidth as i32, m.dmPelsHeight as i32))
}

/// The display being streamed, for the input thread to follow if it moves or changes size.
pub(crate) static STREAMED: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Every desktop-attached output across all adapters, in a stable flat order.
pub fn list() -> Result<Vec<DisplayInfo>> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
    let mut out = Vec::new();
    let mut a = 0;
    while let Ok(adapter) = unsafe { factory.EnumAdapters1(a) } {
        let adesc = unsafe { adapter.GetDesc1()? };
        let mut o = 0;
        while let Ok(output) = unsafe { adapter.EnumOutputs(o) } {
            let d = unsafe { output.GetDesc()? };
            if d.AttachedToDesktop.as_bool() {
                let mut mode = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
                let hz = unsafe {
                    if EnumDisplaySettingsW(PCWSTR(d.DeviceName.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode).as_bool() {
                        mode.dmDisplayFrequency
                    } else {
                        60
                    }
                };
                let r = d.DesktopCoordinates;
                out.push(DisplayInfo {
                    index: out.len(),
                    adapter_index: a,
                    output_index: o,
                    adapter_name: wstr(&adesc.Description),
                    device_name: wstr(&d.DeviceName),
                    width: (r.right - r.left) as u32,
                    height: (r.bottom - r.top) as u32,
                    refresh_hz: hz,
                    x: r.left,
                    y: r.top,
                });
            }
            o += 1;
        }
        a += 1;
    }
    Ok(out)
}

/// The same as [`list`] (on the Mac this one does not wake a sleeping screen).
pub fn peek() -> Result<Vec<DisplayInfo>> {
    list()
}

pub struct Gpu {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub output: IDXGIOutput1,
}

/// D3D11 device on the adapter that owns `display`, with video support (for the NV12 converter)
/// and multithread protection (AMF uses the device from its own threads).
pub fn open(display: &DisplayInfo) -> Result<Gpu> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let adapter: IDXGIAdapter1 = factory.EnumAdapters1(display.adapter_index)?;
        let output: IDXGIOutput1 = adapter.EnumOutputs(display.output_index)?.cast()?;
        let mut device = None;
        let mut context = None;
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_1]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
        let device: ID3D11Device = device.unwrap();
        let context = context.unwrap();
        let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
        // Highest GPU scheduling priority this process can request without admin: keeps capture
        // and conversion snappy even while a game saturates the 6800 XT.
        realtime_gpu_scheduling();
        let _ = device.cast::<IDXGIDevice>()?.SetGPUThreadPriority(7);
        Ok(Gpu { device, context, output })
    }
}

/// Put this process's GPU work (capture copies, colour conversion, cursor, and the VCN encode
/// queue) in the REALTIME scheduling class, as Sunshine does. Without it a game that keeps the GPU
/// busy (Marvel Rivals) pushed encode from 7 to 11-12 ms and capture→encoded to 15 ms. Needs the
/// "increase scheduling priority" privilege: the service (SYSTEM) and administrators have it;
/// otherwise HIGH is tried, then nothing changes. Once per process.
fn realtime_gpu_scheduling() {
    use std::sync::Once;
    use windows::core::s;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::Win32::System::Threading::GetCurrentProcess;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let Ok(gdi) = LoadLibraryW(windows::core::w!("gdi32.dll")) else { return };
        let Some(f) = GetProcAddress(gdi, s!("D3DKMTSetProcessSchedulingPriorityClass")) else { return };
        let set: unsafe extern "system" fn(windows::Win32::Foundation::HANDLE, i32) -> i32 = std::mem::transmute(f);
        const HIGH: i32 = 4;
        const REALTIME: i32 = 5;
        let process = GetCurrentProcess();
        let class = if set(process, REALTIME) == 0 { "realtime" } else if set(process, HIGH) == 0 { "high" } else { "normal (no privilege)" };
        println!("GPU scheduling priority: {class}");
    });
}

/// Is this display driven by an indirect display driver (a virtual display such as Zako VDD) rather
/// than a GPU output? Indirect adapters are root-enumerated, so their hardware ID is not `PCI\...`.
pub fn is_indirect(device_name: &str) -> bool {
    use windows::Win32::Graphics::Gdi::{EnumDisplayDevicesW, DISPLAY_DEVICEW};
    for i in 0.. {
        let mut dd = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
        if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), i, &mut dd, 0) }.as_bool() {
            break;
        }
        if String::from_utf16_lossy(&dd.DeviceName).trim_end_matches('\0') == device_name {
            let id = String::from_utf16_lossy(&dd.DeviceID);
            return !id.trim_end_matches('\0').to_ascii_uppercase().starts_with("PCI\\");
        }
    }
    false
}

/// Is a window being moved or resized right now (the foreground thread is in its move/size loop)?
/// On an indirect (virtual) display Windows draws the cursor into the desktop image for the whole
/// of a window drag, so a cursor of our own on top would show twice.
/// Requires the primary mouse button to be held as well: a drag cannot outlive it, whatever the
/// move/size flag says.
pub fn window_drag_active() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
    use windows::Win32::UI::WindowsAndMessaging::{GetGUIThreadInfo, GetSystemMetrics, GUITHREADINFO, GUI_INMOVESIZE, SM_SWAPBUTTON};
    let primary = if unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0 { VK_RBUTTON } else { VK_LBUTTON };
    if unsafe { GetAsyncKeyState(primary.0 as i32) } as u16 & 0x8000 == 0 {
        return false;
    }
    let mut gi = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
    unsafe { GetGUIThreadInfo(0, &mut gi) }.is_ok() && (gi.flags.0 & GUI_INMOVESIZE.0) != 0
}
