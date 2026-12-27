//! A real touch screen for Windows (Windows 10 1809 and later): ten fingers, no driver. Apps get
//! them as from a tablet's screen, so pinching, panning and edge swipes are Windows' own.

use aether_host_core::touch::{Contact, Step, MOST};
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Input::Pointer::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub struct Device(HSYNTHETICPOINTERDEVICE);

impl Device {
    pub fn new() -> windows::core::Result<Device> {
        unsafe { CreateSyntheticPointerDevice(PT_TOUCH, MOST as u32, POINTER_FEEDBACK_DEFAULT) }.map(Device)
    }

    /// Every finger there is, each with its place in pixels (0,0 is the main display's corner).
    pub fn send(&self, fingers: &[(Contact, POINT)]) -> windows::core::Result<()> {
        // Injected fingers count from the corner of the whole desktop, as pens do.
        let corner = unsafe { (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN)) };
        let all: Vec<POINTER_TYPE_INFO> = fingers
            .iter()
            .map(|(c, at)| {
                let at = POINT { x: at.x - corner.0, y: at.y - corner.1 };
                let flags = match c.step {
                    Step::Down => POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT | POINTER_FLAG_DOWN,
                    Step::Move => POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT | POINTER_FLAG_UPDATE,
                    Step::Up => POINTER_FLAG_UP,
                    // Never sent: see `Injector::touch_report`.
                    Step::Cancel => POINTER_FLAG_UP | POINTER_FLAG_CANCELED,
                };
                let info = POINTER_TOUCH_INFO {
                    pointerInfo: POINTER_INFO { pointerType: PT_TOUCH, pointerId: c.slot, pointerFlags: flags, ptPixelLocation: at, ..Default::default() },
                    touchFlags: TOUCH_FLAG_NONE,
                    touchMask: TOUCH_MASK_CONTACTAREA,
                    rcContact: RECT { left: at.x - 2, top: at.y - 2, right: at.x + 2, bottom: at.y + 2 },
                    ..Default::default()
                };
                POINTER_TYPE_INFO { r#type: PT_TOUCH, Anonymous: POINTER_TYPE_INFO_0 { touchInfo: info } }
            })
            .collect();
        unsafe { InjectSyntheticPointerInput(self.0, &all) }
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
    use aether_host_core::touch::Message;
    use std::cell::RefCell;
    use std::time::{Duration, Instant};
    use windows::core::w;
    use windows::Win32::Foundation::*;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::Pointer::*;
    use windows::Win32::UI::WindowsAndMessaging::*;

    thread_local!(static SEEN: RefCell<Vec<(u32, u32, POINTER_INFO)>> = const { RefCell::new(vec![]) });

    extern "system" fn window(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if [WM_POINTERDOWN, WM_POINTERUPDATE, WM_POINTERUP].contains(&m) {
            let (id, mut p) = ((w.0 & 0xFFFF) as u32, POINTER_INFO::default());
            if unsafe { GetPointerInfo(id, &mut p) }.is_ok() {
                SEEN.with_borrow_mut(|s| s.push((m, id, p)));
            }
            return LRESULT(0);
        }
        unsafe { DefWindowProcW(h, m, w, l) }
    }

    thread_local!(static MOUSE: RefCell<Vec<u32>> = const { RefCell::new(vec![]) });

    extern "system" fn plain(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if [WM_LBUTTONDOWN, WM_LBUTTONUP, WM_RBUTTONDOWN, WM_RBUTTONUP].contains(&m) {
            MOUSE.with_borrow_mut(|s| s.push(m));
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

    /// Two fingers spread, held and lifted, then one taken back, as an app sees them. Shows a small
    /// window for two seconds.
    #[test]
    #[ignore]
    fn an_app_sees_two_fingers() {
        const SIDE: i32 = 300;
        let _ = unsafe { windows::Win32::UI::HiDpi::SetThreadDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let side = std::env::var("AETHER_TEST_X").ok().and_then(|x| x.parse().ok()).unwrap_or(200);
        let t = |id: u32, phase: i32, x: f32| Message { id, phase, x, y: 0.5, ..Default::default() };
        unsafe {
            let inst: HINSTANCE = GetModuleHandleW(None).unwrap().into();
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(window), hInstance: inst, lpszClassName: w!("AetherTouchTest"), ..Default::default() });
            let ex = WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
            let h = CreateWindowExW(ex, w!("AetherTouchTest"), w!("Aether touch test"), WS_POPUP, side, 200, SIDE, SIDE, None, None, Some(inst), None).unwrap();
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
            pump(200);
            let mut inj = Injector::new(Rect { x: side, y: 200, width: SIDE, height: SIDE });
            inj.touch(&t(7, 0, 0.4));
            inj.touch(&t(8, 0, 0.6));
            for i in 1..=10 {
                inj.touch(&t(7, 1, 0.4 - i as f32 * 0.02));
                inj.touch(&t(8, 1, 0.6 + i as f32 * 0.02));
                pump(10);
            }
            // Held for a second with nothing from the device: they stay down. (Not before they moved:
            // Windows keeps two fingers to itself until one has gone some 7 pixels, and forgets them
            // if none has after 0.6 seconds.)
            for _ in 0..50 {
                inj.touch_tick();
                pump(20);
            }
            inj.touch(&t(7, 2, 0.2));
            inj.touch(&t(8, 2, 0.8));
            pump(100);
            inj.touch(&t(9, 0, 0.5));
            pump(30);
            inj.touch(&t(9, 3, 0.5));
            pump(100);
            let _ = DestroyWindow(h);
            // An app that knows nothing of touch: a tap is a click, a touch taken back is not.
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(plain), hInstance: inst, lpszClassName: w!("AetherTapTest"), ..Default::default() });
            let h = CreateWindowExW(ex, w!("AetherTapTest"), w!("Aether touch test"), WS_POPUP, side, 200, SIDE, SIDE, None, None, Some(inst), None).unwrap();
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
            pump(200);
            for (id, how) in [(10, 3), (11, 2)] {
                inj.touch(&t(id, 0, 0.5));
                pump(60);
                inj.touch(&t(id, how, 0.5));
                pump(700);
            }
            let _ = DestroyWindow(h);
        }
        let seen = SEEN.take();
        let of = |m: u32| seen.iter().filter(|s| s.0 == m).map(|s| (s.1, s.2.ptPixelLocation.x - side)).collect::<Vec<_>>();
        let (down, up) = (of(WM_POINTERDOWN), of(WM_POINTERUP));
        println!("down {down:?}\nup {up:?}\n{} updates", of(WM_POINTERUPDATE).len());
        assert_eq!((down.len(), up.len()), (3, 3), "each finger goes down and lifts once");
        assert!(seen.iter().all(|s| s.2.pointerType == PT_TOUCH));
        for (got, x) in down.iter().zip([120, 180, 150]).chain(up.iter().zip([60, 240, 150])) {
            assert!((got.1 - x).abs() <= 1, "{got:?}, not {x}");
        }
        assert_eq!((down[0].0, down[1].0), (up[0].0, up[1].0));
        assert!(down[0].0 != down[1].0);
        let clicks = MOUSE.take();
        println!("mouse messages for them: {clicks:x?}");
        assert_eq!(clicks, [WM_LBUTTONDOWN, WM_LBUTTONUP], "one tap, and nothing for the touch taken back");
    }
}
