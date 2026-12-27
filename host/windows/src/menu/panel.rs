//! A window with the look of the menu, for "About Aether". Its rows are real buttons and labels that
//! are only painted here, so Tab, Enter, Esc and screen readers work in it by themselves.

use super::*;
use windows::Win32::Graphics::Dwm::{DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{ODS_FOCUS, ODS_NOFOCUSRECT};
use windows::Win32::UI::HiDpi::AdjustWindowRectExForDpi;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};

struct Panel {
    look: Look,
    menu: Menu,
    rows: Vec<HWND>,
    /// The button under the pointer.
    hot: HWND,
}

thread_local! {
    static PANEL: RefCell<Option<Panel>> = const { RefCell::new(None) };
    static OPEN: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
    static CHOSEN: Cell<usize> = const { Cell::new(0) };
}

const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_POPUP.0 | WS_CAPTION.0 | WS_SYSMENU.0);
const PAD: f32 = 6.0;
const LEAVE: usize = 1;

/// Show `menu` as a window in the middle of the pointer's screen until it is closed; `act` is called for
/// each button pressed meanwhile. False: it can't be drawn (a high-contrast theme), show something else.
///
/// # Safety
/// On a thread that may run a message loop.
pub unsafe fn show(menu: Menu, title: &str, icon: HICON, act: &dyn Fn(usize)) -> bool {
    if !OPEN.get().is_invalid() {
        let _ = SetForegroundWindow(OPEN.get());
        return true;
    }
    let mut at = POINT::default();
    let _ = GetCursorPos(&mut at);
    if high_contrast() {
        return false;
    }
    let Some(hwnd) = open(menu, title, icon, at, light_taskbar()) else { return false };
    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = SetForegroundWindow(hwnd);
    let mut m = MSG::default();
    while IsWindow(Some(hwnd)).as_bool() {
        let r = GetMessageW(&mut m, None, 0, 0).0;
        if r <= 0 {
            if r == 0 {
                PostQuitMessage(m.wParam.0 as i32); // for the loop outside
            }
            break;
        }
        if !IsDialogMessageW(hwnd, &m).as_bool() {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
        // Not inside the window's procedure: it may take a while, or open something itself.
        let id = CHOSEN.replace(0);
        if id != 0 {
            act(id);
        }
    }
    if IsWindow(Some(hwnd)).as_bool() {
        let _ = DestroyWindow(hwnd);
    }
    true
}

/// The window, not shown yet.
pub(crate) unsafe fn open(menu: Menu, title: &str, icon: HICON, at: POINT, light: bool) -> Option<HWND> {
    let look = Look::new(dpi_at(at), light)?;
    let inst = GetModuleHandleW(None).ok()?;
    let class = w!("AetherPanel");
    RegisterClassExW(&WNDCLASSEXW { cbSize: size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(proc), hInstance: inst.into(), hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(), lpszClassName: class, ..Default::default() });
    let (text, back, ink) = (wstr(title), bgr(look.back), bgr(look.ink));
    let hwnd = CreateWindowExW(WS_EX_CONTROLPARENT, class, PCWSTR(text.as_ptr()), STYLE, at.x, at.y, 0, 0, None, None, Some(inst.into()), None).ok()?;
    SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_SMALL as usize)), Some(LPARAM(icon.0 as isize)));
    let dark = BOOL::from(!light);
    // The title bar is part of the same surface, with no outline. (Windows 10 only knows the first.)
    let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as *const _, 4);
    let _ = DwmSetWindowAttribute(hwnd, DWMWA_CAPTION_COLOR, &back as *const _ as *const _, 4);
    let _ = DwmSetWindowAttribute(hwnd, DWMWA_TEXT_COLOR, &ink as *const _ as *const _, 4);
    no_outline(hwnd);
    let rows = menu
        .0
        .iter()
        .map(|r| {
            let button = matches!(r.kind, Kind::Item);
            let style = WS_CHILD | WS_VISIBLE | if button { WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32) } else { WINDOW_STYLE(SS_OWNERDRAW) };
            CreateWindowExW(Default::default(), if button { w!("BUTTON") } else { w!("STATIC") }, PCWSTR(r.name.as_ptr()), style, 0, 0, 0, 0, Some(hwnd), Some(HMENU(r.id as *mut _)), Some(inst.into()), None).unwrap_or_default()
        })
        .collect();
    PANEL.set(Some(Panel { look, menu, rows, hot: HWND::default() }));
    OPEN.set(hwnd);
    place(hwnd, None);
    Some(hwnd)
}

const SS_OWNERDRAW: u32 = 0xD;

#[cfg(test)]
pub(crate) fn chosen() -> usize {
    CHOSEN.replace(0)
}

/// Size the window to its rows, in the middle of its screen or at `at`.
unsafe fn place(hwnd: HWND, at: Option<POINT>) {
    let Some((rows, sizes, pad, dpi)) = PANEL.with_borrow(|p| {
        p.as_ref().map(|p| (p.rows.clone(), p.menu.0.iter().map(|r| p.look.measure(r)).collect::<Vec<_>>(), p.look.px(PAD), (p.look.scale * 96.0).round() as u32))
    }) else {
        return;
    };
    let (w, h) = (sizes.iter().map(|s| s.0).max().unwrap_or(0), sizes.iter().map(|s| s.1).sum::<i32>() + 2 * pad);
    let mut r = RECT { left: 0, top: 0, right: w, bottom: h };
    let _ = AdjustWindowRectExForDpi(&mut r, STYLE, false, WS_EX_CONTROLPARENT, dpi);
    let (ow, oh) = (r.right - r.left, r.bottom - r.top);
    let at = at.unwrap_or_else(|| {
        let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut m);
        POINT { x: (m.rcWork.left + m.rcWork.right - ow) / 2, y: (m.rcWork.top + m.rcWork.bottom - oh) / 2 }
    });
    let _ = SetWindowPos(hwnd, None, at.x, at.y, ow, oh, SWP_NOZORDER | SWP_NOACTIVATE);
    let mut y = pad;
    for (k, s) in rows.iter().zip(&sizes) {
        let _ = SetWindowPos(*k, None, 0, y, w, s.1, SWP_NOZORDER | SWP_NOACTIVATE);
        y += s.1;
    }
    let _ = InvalidateRect(Some(hwnd), None, true);
}

/// The pointer is over `now` (a button or nothing).
unsafe fn heat(now: HWND) {
    let before = PANEL.with_borrow_mut(|p| p.as_mut().map(|p| std::mem::replace(&mut p.hot, now))).unwrap_or(now);
    for k in [before, now] {
        if before != now && !k.is_invalid() {
            let _ = InvalidateRect(Some(k), None, false);
        }
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_DRAWITEM => {
            let d = &*(lparam.0 as *const DRAWITEMSTRUCT);
            PANEL.with_borrow(|p| {
                let Some(p) = p else { return };
                let Some(r) = p.rows.iter().position(|k| *k == d.hwndItem).and_then(|i| p.menu.0.get(i)) else { return };
                // By keyboard the button that has the focus is lit; after a click only the one under the pointer.
                let focus = d.itemState.0 & ODS_FOCUS.0 != 0 && d.itemState.0 & ODS_NOFOCUSRECT.0 == 0;
                p.look.draw(d.hDC, d.rcItem, r, focus || d.hwndItem == p.hot);
            });
            LRESULT(1)
        }
        WM_ERASEBKGND => {
            let back = PANEL.with_borrow(|p| p.as_ref().map(|p| p.look.back));
            if let Some(b) = back {
                let mut r = RECT::default();
                let _ = GetClientRect(hwnd, &mut r);
                fill(HDC(wparam.0 as *mut _), &r, b);
            }
            LRESULT(1)
        }
        WM_SETCURSOR => {
            let over = HWND(wparam.0 as *mut _);
            let button = PANEL.with_borrow(|p| p.as_ref().is_some_and(|p| p.rows.iter().zip(&p.menu.0).any(|(k, r)| *k == over && matches!(r.kind, Kind::Item))));
            heat(if button { over } else { HWND::default() });
            if button {
                SetTimer(Some(hwnd), LEAVE, 60, None); // nobody says when it leaves
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_TIMER if wparam.0 == LEAVE => {
            let mut at = POINT::default();
            let _ = GetCursorPos(&mut at);
            let hot = PANEL.with_borrow(|p| p.as_ref().map_or(HWND::default(), |p| p.hot));
            if WindowFromPoint(at) != hot {
                heat(HWND::default());
                let _ = KillTimer(Some(hwnd), LEAVE);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            match wparam.0 & 0xFFFF {
                2 => {
                    let _ = DestroyWindow(hwnd); // Esc
                }
                1 => {
                    let on = GetFocus(); // Enter
                    if PANEL.with_borrow(|p| p.as_ref().is_some_and(|p| p.rows.contains(&on))) {
                        SendMessageW(on, BM_CLICK, None, None);
                    }
                }
                id if wparam.0 >> 16 == BN_CLICKED as usize => CHOSEN.set(id),
                _ => {}
            }
            LRESULT(0)
        }
        // Tab starts at the first button.
        WM_SETFOCUS => {
            let first = PANEL.with_borrow(|p| p.as_ref().and_then(|p| p.rows.iter().zip(&p.menu.0).find(|(_, r)| matches!(r.kind, Kind::Item)).map(|(k, _)| *k)));
            if let Some(k) = first {
                let _ = SetFocus(Some(k));
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let light = PANEL.with_borrow(|p| p.as_ref().is_some_and(|p| p.look.light));
            if let Some(look) = Look::new((wparam.0 & 0xFFFF) as u32, light) {
                PANEL.with_borrow_mut(|p| {
                    if let Some(p) = p {
                        p.look = look;
                    }
                });
            }
            let r = &*(lparam.0 as *const RECT);
            place(hwnd, Some(POINT { x: r.left, y: r.top }));
            LRESULT(0)
        }
        WM_DESTROY => {
            OPEN.set(HWND::default());
            PANEL.set(None);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
