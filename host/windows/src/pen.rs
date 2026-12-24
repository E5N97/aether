//! A real pen for Windows Ink (Windows 10 1809 and later): pressure, tilt, rotation and hover, with
//! no driver. Apps get it as they would from a Surface Pen.

use aether_host_core::pen::{Sample, Step};
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Input::Pointer::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub struct Device(HSYNTHETICPOINTERDEVICE);

impl Device {
    pub fn new() -> windows::core::Result<Device> {
        unsafe { CreateSyntheticPointerDevice(PT_PEN, 1, POINTER_FEEDBACK_DEFAULT) }.map(Device)
    }

    /// `at`: pixels, as everywhere else (0,0 is the main display's corner).
    pub fn send(&self, step: Step, s: &Sample, at: POINT) -> windows::core::Result<()> {
        // Injected pens count from the corner of the whole desktop, which is left of or above the
        // main display when another one is there.
        let corner = unsafe { (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN)) };
        let at = POINT { x: at.x - corner.0, y: at.y - corner.1 };
        let touching = POINTER_FLAG_INCONTACT | POINTER_FLAG_FIRSTBUTTON;
        let flags = POINTER_FLAG_PRIMARY
            | match step {
                Step::Hover => POINTER_FLAG_INRANGE | POINTER_FLAG_UPDATE,
                Step::Down => POINTER_FLAG_INRANGE | touching | POINTER_FLAG_DOWN,
                Step::Move => POINTER_FLAG_INRANGE | touching | POINTER_FLAG_UPDATE,
                Step::Up => POINTER_FLAG_INRANGE | POINTER_FLAG_UP,
                Step::Leave => POINTER_FLAG_UPDATE,
            };
        let touches = matches!(step, Step::Down | Step::Move);
        let info = POINTER_PEN_INFO {
            pointerInfo: POINTER_INFO { pointerType: PT_PEN, pointerFlags: flags, ptPixelLocation: at, ..Default::default() },
            penFlags: PEN_FLAG_NONE,
            penMask: PEN_MASK_PRESSURE | PEN_MASK_ROTATION | PEN_MASK_TILT_X | PEN_MASK_TILT_Y,
            // 0 would be a pen that touches without touching.
            pressure: if touches { ((s.pressure * 1024.0).round() as u32).clamp(1, 1024) } else { 0 },
            rotation: s.rotation as u32 % 360,
            tiltX: (s.tilt_x.round() as i32).clamp(-90, 90),
            tiltY: (s.tilt_y.round() as i32).clamp(-90, 90),
        };
        unsafe { InjectSyntheticPointerInput(self.0, &[POINTER_TYPE_INFO { r#type: PT_PEN, Anonymous: POINTER_TYPE_INFO_0 { penInfo: info } }]) }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        unsafe { DestroySyntheticPointerDevice(self.0) }
    }
}

#[cfg(test)]
mod tests {
    use crate::input::{Injector, Rect};
    use aether_host_core::pen::Message;
    use std::cell::RefCell;
    use std::time::{Duration, Instant};
    use windows::core::w;
    use windows::Win32::Foundation::*;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::Pointer::*;
    use windows::Win32::UI::WindowsAndMessaging::*;

    thread_local!(static SEEN: RefCell<Vec<(u32, POINTER_PEN_INFO)>> = const { RefCell::new(vec![]) });

    extern "system" fn window(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if [WM_POINTERENTER, WM_POINTERLEAVE, WM_POINTERDOWN, WM_POINTERUPDATE, WM_POINTERUP].contains(&m) {
            let (id, mut p) = ((w.0 & 0xFFFF) as u32, POINTER_PEN_INFO::default());
            if unsafe { GetPointerPenInfo(id, &mut p) }.is_ok() {
                SEEN.with_borrow_mut(|s| s.push((m, p)));
            }
            return LRESULT(0);
        }
        unsafe { DefWindowProcW(h, m, w, l) }
    }

    fn pump(ms: u64) {
        let until = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < until {
            let mut m = MSG::default();
            while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {
                unsafe { DispatchMessageW(&m) };
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    thread_local!(static MOUSE: RefCell<Vec<(u32, i32, i32)>> = const { RefCell::new(vec![]) });

    /// An app that knows nothing of pens: Windows makes mouse messages for it.
    extern "system" fn plain(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if [WM_LBUTTONDOWN, WM_LBUTTONUP, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_CONTEXTMENU].contains(&m) {
            MOUSE.with_borrow_mut(|s| s.push((m, l.0 as i16 as i32, (l.0 >> 16) as i16 as i32)));
        }
        unsafe { DefWindowProcW(h, m, w, l) }
    }

    /// Held still, the pen is a right click by Windows' own doing; and the mouse's right button
    /// works while the pen hovers (a squeeze on the device). Shows a small window for three seconds.
    #[test]
    #[ignore]
    fn right_clicks_with_the_pen() {
        const SIDE: i32 = 300;
        let _ = unsafe { windows::Win32::UI::HiDpi::SetThreadDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let side = std::env::var("AETHER_TEST_X").ok().and_then(|x| x.parse().ok()).unwrap_or(200);
        let at = |x: f32, pressure: f32, hovering: bool, phase: i32| Message { x, y: 0.5, pressure, hovering, phase, ..Default::default() };
        let (held, squeezed);
        unsafe {
            let inst: HINSTANCE = GetModuleHandleW(None).unwrap().into();
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(plain), hInstance: inst, lpszClassName: w!("AetherPlainTest"), ..Default::default() });
            let ex = WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
            let h = CreateWindowExW(ex, w!("AetherPlainTest"), w!("Aether pen test"), WS_POPUP, side, 200, SIDE, SIDE, None, None, Some(inst), None).unwrap();
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
            pump(200);
            let mut inj = Injector::new(Rect { x: side, y: 200, width: SIDE, height: SIDE });
            inj.pen(&at(0.3, 0.0, true, 0));
            pump(50);
            inj.pen(&at(0.3, 0.4, false, 0));
            for _ in 0..75 {
                inj.pen(&at(0.3, 0.4, false, 1));
                pump(20);
            }
            inj.pen(&at(0.3, 0.0, false, 2));
            pump(300);
            held = MOUSE.take();
            for _ in 0..5 {
                inj.pen(&at(0.7, 0.0, true, 1));
                pump(20);
            }
            inj.move_abs(0.7, 0.5);
            inj.button(1, true);
            inj.button(1, false);
            for _ in 0..10 {
                inj.pen(&at(0.7, 0.0, true, 1));
                pump(20);
            }
            inj.pen(&at(0.7, 0.0, true, 2));
            pump(100);
            squeezed = MOUSE.take();
            let _ = DestroyWindow(h);
        }
        println!("held {held:x?}\nsqueezed {squeezed:x?}");
        for (what, seen, x) in [("held", held, 90), ("squeezed", squeezed, 210)] {
            let right = seen.iter().find(|s| s.0 == WM_RBUTTONUP).unwrap_or_else(|| panic!("{what}: no right click"));
            assert!((right.1 - x).abs() <= 3 && (right.2 - 150).abs() <= 3, "{what}: {right:?}");
            assert!(!seen.iter().any(|s| s.0 == WM_LBUTTONDOWN), "{what}: a left click too");
        }
    }

    /// As a drawing app sees it. Shows a small window for a second.
    #[test]
    #[ignore]
    fn an_app_sees_the_pen() {
        const SIDE: i32 = 300;
        let _ = unsafe { windows::Win32::UI::HiDpi::SetThreadDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let side = std::env::var("AETHER_TEST_X").ok().and_then(|x| x.parse().ok()).unwrap_or(200);
        unsafe {
            let inst: HINSTANCE = GetModuleHandleW(None).unwrap().into();
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(window), hInstance: inst, lpszClassName: w!("AetherPenTest"), ..Default::default() });
            let ex = WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
            let h = CreateWindowExW(ex, w!("AetherPenTest"), w!("Aether pen test"), WS_POPUP, side, 200, SIDE, SIDE, None, None, Some(inst), None).unwrap();
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
            pump(200);
            let mut inj = Injector::new(Rect { x: side, y: 200, width: SIDE, height: SIDE });
            let at = |x: f32, pressure: f32, hovering: bool, phase: i32| Message { x, y: 0.5, pressure, hovering, phase, altitude: std::f32::consts::FRAC_PI_4, roll: 1.0, ..Default::default() };
            inj.pen(&at(0.2, 0.0, true, 0));
            pump(30);
            inj.pen(&at(0.25, 0.1, false, 0));
            for i in 0..20 {
                inj.pen(&at(0.25 + i as f32 * 0.02, 0.1 + i as f32 * 0.04, false, 1));
                pump(5);
            }
            inj.pen(&at(0.63, 0.0, false, 2));
            pump(30);
            inj.pen(&at(0.7, 0.0, true, 1));
            pump(30);
            inj.pen(&at(0.7, 0.0, true, 2));
            pump(100);
            let _ = DestroyWindow(h);
        }
        let seen = SEEN.take();
        for (m, p) in &seen {
            println!("{m:#x} at {:?} pressure {} tilt {},{} rotation {}", p.pointerInfo.ptPixelLocation, p.pressure, p.tiltX, p.tiltY, p.rotation);
        }
        let first = seen.iter().find(|s| s.0 == WM_POINTERDOWN).expect("touches").1;
        assert_eq!(first.pointerInfo.pointerType, PT_PEN);
        assert!((first.pointerInfo.ptPixelLocation.x - (side + 75)).abs() <= 1 && (first.pointerInfo.ptPixelLocation.y - 350).abs() <= 1);
        assert_eq!((first.tiltX, first.tiltY, first.rotation), (45, 0, 57));
        let drawn: Vec<u32> = seen.iter().filter(|s| s.0 == WM_POINTERUPDATE && s.1.pressure > 0).map(|s| s.1.pressure).collect();
        assert!(drawn.windows(2).all(|w| w[0] <= w[1]) && *drawn.last().unwrap() > 850, "{drawn:?}");
        assert!(seen.iter().any(|s| s.0 == WM_POINTERUP) && seen.last().unwrap().0 == WM_POINTERLEAVE);
    }
}
