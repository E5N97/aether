//! Easier window resizing from the iPad.
//!
//! Windows 11 resizes a window only from a thin band around its frame (about 8 points). On an
//! iPad that is roughly 1.5 mm, hard to hit with a finger or a trackpad. When a left press lands
//! just outside a resizable window's frame (within [`OUTSIDE`] points), or on its very edge, the
//! host moves the pointer onto that window's resize zone before pressing: to the nearest spot
//! that works, and not at all if it is on one already, so it is hardly seen to move.
//!
//! It never guesses: the new spot must answer `WM_NCHITTEST` with the resize code for that edge
//! or corner, asked of the window itself, or the press goes where it landed. Presses inside a
//! window's content, on the taskbar, or near a maximized or fixed-size window are left alone.

use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::*;

/// How far outside a window's frame a press still counts as aimed at its edge (points).
const OUTSIDE: i32 = 16;
/// The same with a mouse or trackpad, which shows where it is and aims better than a finger.
const OUTSIDE_MOUSE: i32 = 9;
/// How far inside the frame, for an edge (points): small, so scroll bars and content keep working.
const INSIDE_EDGE: i32 = 3;
/// How far inside the frame, for a corner (points).
const INSIDE_CORNER: i32 = 8;

/// Which edge or corner a press is aimed at: x and y each -1 (left/top), 0 or 1 (right/bottom).
pub fn aim(p: (i32, i32), frame: RECT, scale: f32, outside: i32) -> Option<(i32, i32)> {
    let px = |pt: i32| (pt as f32 * scale).round() as i32;
    let (out, edge, corner) = (px(outside), px(INSIDE_EDGE), px(INSIDE_CORNER));
    let (x, y) = p;
    if x < frame.left - out || x >= frame.right + out || y < frame.top - out || y >= frame.bottom + out {
        return None;
    }
    let out_x = x < frame.left || x >= frame.right;
    let out_y = y < frame.top || y >= frame.bottom;
    let side = |v: i32, lo: i32, hi: i32, tol: i32| {
        if v < lo { -1 } else if v >= hi { 1 } else if v - lo < tol { -1 } else if hi - 1 - v < tol { 1 } else { 0 }
    };
    let (sx, sy) = if out_x || out_y {
        // Outside the frame: the outside axis is decided; along the other, a corner if within reach.
        (
            side(x, frame.left, frame.right, if out_x { 0 } else { out }),
            side(y, frame.top, frame.bottom, if out_y { 0 } else { out }),
        )
    } else {
        // On the frame itself: a corner within `corner` of both edges, else an edge within `edge`.
        let (cx, cy) = (side(x, frame.left, frame.right, corner), side(y, frame.top, frame.bottom, corner));
        if cx != 0 && cy != 0 {
            (cx, cy)
        } else {
            (side(x, frame.left, frame.right, edge), side(y, frame.top, frame.bottom, edge))
        }
    };
    if sx == 0 && sy == 0 { None } else { Some((sx, sy)) }
}

/// The `WM_NCHITTEST` code for an edge or corner.
pub fn hit_code(sx: i32, sy: i32) -> u32 {
    match (sx, sy) {
        (-1, 0) => HTLEFT,
        (1, 0) => HTRIGHT,
        (0, -1) => HTTOP,
        (-1, -1) => HTTOPLEFT,
        (1, -1) => HTTOPRIGHT,
        (0, 1) => HTBOTTOM,
        (-1, 1) => HTBOTTOMLEFT,
        _ => HTBOTTOMRIGHT,
    }
}

/// Points to try, nearest the press first: along each aimed axis from a little inside the
/// frame to the end of the invisible border; along an edge, the press's own position.
fn probes(p: (i32, i32), frame: RECT, (sx, sy): (i32, i32), scale: f32) -> Vec<(i32, i32)> {
    let reach = ((OUTSIDE as f32) * scale).round() as i32;
    let base = |s: i32, v: i32, lo: i32, hi: i32| match s {
        -1 => lo,
        1 => hi - 1,
        _ => v.clamp(lo + reach, (hi - 1 - reach).max(lo + reach)),
    };
    let (bx, by) = (base(sx, p.0, frame.left, frame.right), base(sy, p.1, frame.top, frame.bottom));
    let mut out = Vec::new();
    for d in [2, 1, 3, 0, 4, -1, 5, 6, 7, -2, 8, 10, 12] {
        let d = (d as f32 * scale).round() as i32;
        out.push((bx + sx * d, by + sy * d));
    }
    out.sort_by_key(|&(x, y)| (x - p.0).pow(2) + (y - p.1).pow(2));
    out.dedup();
    out
}

/// Does this `WM_NCHITTEST` answer resize the window?
fn resizes(code: u32) -> bool {
    (HTLEFT..=HTBOTTOMRIGHT).contains(&code)
}

/// Where to press instead of `p`, if `p` is aimed at a resizable window's edge or corner. `mouse`:
/// the device moves the pointer, rather than placing it with a finger.
pub fn target(p: POINT, mouse: bool) -> Option<POINT> {
    let outside = if mouse { OUTSIDE_MOUSE } else { OUTSIDE };
    unsafe {
        let hit = GetAncestor(WindowFromPoint(p), GA_ROOT);
        if is_taskbar(hit) {
            return None;
        }
        let mut dpi = (96u32, 96u32);
        let mon = MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi.0, &mut dpi.1);
        let scale = dpi.0.max(96) as f32 / 96.0;
        let reach = (outside as f32 * scale).round() as i32;
        // Top to bottom: the first window near the press decides.
        for w in top_level_windows() {
            if !IsWindowVisible(w).as_bool() || IsIconic(w).as_bool() || cloaked(w) {
                continue;
            }
            let Some(f) = frame(w) else { continue };
            let near = p.x >= f.left - reach && p.x < f.right + reach && p.y >= f.top - reach && p.y < f.bottom + reach;
            if !near {
                continue;
            }
            let inside = p.x >= f.left && p.x < f.right && p.y >= f.top && p.y < f.bottom;
            let style = GetWindowLongW(w, GWL_STYLE) as u32;
            let ex = GetWindowLongW(w, GWL_EXSTYLE) as u32;
            let resizable = style & WS_THICKFRAME.0 != 0 && !IsZoomed(w).as_bool() && ex & WS_EX_TOOLWINDOW.0 == 0;
            if !resizable {
                // Its content, or a window we must not resize. A press that passes through it
                // (an overlay that ignores clicks) goes on to the windows below.
                if inside && hit == w { return None; }
                continue;
            }
            let Some(aimed) = aim((p.x, p.y), f, scale, outside) else { return None };
            let code = hit_code(aimed.0, aimed.1);
            // On a resize zone already: with a mouse the cursor shows which one, so that one is meant.
            if hit == w && nchittest(w, p.x, p.y).is_some_and(|c| c == code || mouse && resizes(c)) {
                return None;
            }
            for (x, y) in probes((p.x, p.y), f, aimed, scale) {
                if nchittest(w, x, y) == Some(code) {
                    return Some(POINT { x, y });
                }
            }
            return None;
        }
        None
    }
}

unsafe fn nchittest(w: HWND, x: i32, y: i32) -> Option<u32> {
    let lp = LPARAM(((y as u16 as isize) << 16) | (x as u16 as isize));
    let mut r = 0usize;
    let ok = SendMessageTimeoutW(w, WM_NCHITTEST, WPARAM(0), lp, SMTO_ABORTIFHUNG | SMTO_BLOCK, 50, Some(&mut r as *mut usize));
    (ok.0 != 0).then_some(r as u32)
}

unsafe fn frame(w: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    DwmGetWindowAttribute(w, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut _, std::mem::size_of::<RECT>() as u32).ok()?;
    (r.right > r.left && r.bottom > r.top).then_some(r)
}

unsafe fn cloaked(w: HWND) -> bool {
    let mut c = 0u32;
    DwmGetWindowAttribute(w, DWMWA_CLOAKED, &mut c as *mut _ as *mut _, 4).is_ok() && c != 0
}

unsafe fn is_taskbar(w: HWND) -> bool {
    let mut buf = [0u16; 64];
    let n = GetClassNameW(w, &mut buf).max(0) as usize;
    let class = String::from_utf16_lossy(&buf[..n]);
    class == "Shell_TrayWnd" || class == "Shell_SecondaryTrayWnd"
}

fn top_level_windows() -> Vec<HWND> {
    unsafe extern "system" fn add(w: HWND, l: LPARAM) -> BOOL {
        (*(l.0 as *mut Vec<HWND>)).push(w);
        true.into()
    }
    let mut v: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(add), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    const F: RECT = RECT { left: 1000, top: 500, right: 2000, bottom: 1300 };

    #[test]
    fn presses_just_outside_aim_at_the_nearest_edge_or_corner() {
        // 200% scale: 16 points outside = 32 px, 3 px inside an edge = 6 px, corner 16 px.
        let s = 2.0;
        assert_eq!(aim((2010, 1310), F, s, OUTSIDE), Some((1, 1)), "below and right of the corner");
        assert_eq!(aim((1990, 1310), F, s, OUTSIDE), Some((1, 1)), "below, within reach of the right edge");
        assert_eq!(aim((1500, 1310), F, s, OUTSIDE), Some((0, 1)), "below the middle");
        assert_eq!(aim((990, 1305), F, s, OUTSIDE), Some((-1, 1)), "bottom-left corner");
        assert_eq!(aim((2025, 900), F, s, OUTSIDE), Some((1, 0)), "right of the middle");
        assert_eq!(aim((1500, 490), F, s, OUTSIDE), Some((0, -1)), "above the top edge");
    }

    #[test]
    fn presses_inside_only_snap_right_at_the_edge() {
        let s = 2.0;
        assert_eq!(aim((1995, 1295), F, s, OUTSIDE), Some((1, 1)), "inside the corner");
        assert_eq!(aim((1997, 900), F, s, OUTSIDE), Some((1, 0)), "on the right edge");
        assert_eq!(aim((1990, 900), F, s, OUTSIDE), None, "a scroll bar's width inside the right edge");
        assert_eq!(aim((1500, 900), F, s, OUTSIDE), None, "content");
        assert_eq!(aim((1500, 1290), F, s, OUTSIDE), None, "near, but not on, the bottom edge");
    }

    #[test]
    fn presses_out_of_reach_are_left_alone() {
        assert_eq!(aim((2040, 1310), F, 2.0, OUTSIDE), None);
        assert_eq!(aim((1500, 1340), F, 2.0, OUTSIDE), None);
        assert_eq!(aim((2020, 1310), F, 1.0, OUTSIDE), None, "20 px is out of reach at 100%");
    }

    #[test]
    fn edges_and_corners_map_to_their_hit_codes() {
        assert_eq!(hit_code(1, 1), HTBOTTOMRIGHT);
        assert_eq!(hit_code(-1, 1), HTBOTTOMLEFT);
        assert_eq!(hit_code(0, -1), HTTOP);
        assert_eq!(hit_code(-1, 0), HTLEFT);
        assert!([HTLEFT, HTRIGHT, HTTOP, HTBOTTOM, HTTOPLEFT, HTBOTTOMRIGHT].into_iter().all(resizes));
        assert!(![HTCLIENT, HTCAPTION, HTNOWHERE, HTBORDER].into_iter().any(resizes));
    }

    #[test]
    fn probes_start_nearest_the_press() {
        let p = probes((2010, 1310), F, (1, 1), 2.0);
        assert_eq!(p[0], (1999 + 10, 1299 + 10));
        assert_eq!(probes((2030, 1330), F, (1, 1), 2.0)[0], (1999 + 24, 1299 + 24));
        assert!(p.iter().all(|&(x, y)| x - 1999 == y - 1299), "along the diagonal");
        let e = probes((1500, 1310), F, (0, 1), 2.0);
        assert!(e.iter().all(|&(x, _)| x == 1500), "an edge keeps the press's own x");
    }

    /// Opens a real window for a moment (on this PC's desktop) and presses around it.
    /// `cargo test -p aether-host-windows -- --ignored live_window`
    #[test]
    #[ignore]
    fn live_window_edges_and_corners() {
        use windows::core::w;
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        unsafe extern "system" fn proc_(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> windows::Win32::Foundation::LRESULT {
            DefWindowProcW(h, m, wp, lp)
        }
        unsafe {
            let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let inst = GetModuleHandleW(None).unwrap();
            let wc = WNDCLASSW { lpfnWndProc: Some(proc_), hInstance: inst.into(), lpszClassName: w!("AetherSnapTest"), ..Default::default() };
            RegisterClassW(&wc);
            let h = CreateWindowExW(WS_EX_TOPMOST, w!("AetherSnapTest"), w!("Aether resize test"), WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                300, 300, 600, 400, None, None, Some(inst.into()), None).unwrap();
            let mut msg = MSG::default();
            for _ in 0..20 { while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() { let _ = DispatchMessageW(&msg); } std::thread::sleep(std::time::Duration::from_millis(15)); }
            let f = frame(h).unwrap();
            let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(h) as f32 / 96.0;
            let cases = |d: i32| [
                ("bottom-right", POINT { x: f.right + d, y: f.bottom + d }, HTBOTTOMRIGHT),
                ("bottom-left", POINT { x: f.left - d, y: f.bottom + d }, HTBOTTOMLEFT),
                ("bottom", POINT { x: (f.left + f.right) / 2, y: f.bottom + d }, HTBOTTOM),
                ("right", POINT { x: f.right + d, y: (f.top + f.bottom) / 2 }, HTRIGHT),
                ("left", POINT { x: f.left - d, y: (f.top + f.bottom) / 2 }, HTLEFT),
                ("top-right", POINT { x: f.right + d, y: f.top - d }, HTTOPRIGHT),
            ];
            let mut failed = Vec::new();
            for (mouse, out) in [(false, 10.0), (true, 8.0)] {
                for (name, p, code) in cases((out * dpi) as i32) {
                    // The zone reaches about 5 points out of the frame, except at the top.
                    let most = if name.starts_with("top") { out + 1.0 } else { out - 4.0 };
                    match target(p, mouse) {
                        Some(t) if nchittest(h, t.x, t.y) == Some(code) && (t.x - p.x).abs().max((t.y - p.y).abs()) <= (most * dpi) as i32 => eprintln!("{name}: ({}, {}) -> ({}, {}) ok", p.x, p.y, t.x, t.y),
                        other => { eprintln!("{name}: ({}, {}) -> {other:?}", p.x, p.y); failed.push(name); }
                    }
                }
            }
            // On the zone already: stays.
            let on = POINT { x: (f.left + f.right) / 2, y: f.bottom + (3.0 * dpi) as i32 };
            assert_eq!(nchittest(h, on.x, on.y), Some(HTBOTTOM));
            if target(on, true).is_some() || target(on, false).is_some() { failed.push("already there"); }
            let inside = POINT { x: (f.left + f.right) / 2, y: (f.top + f.bottom) / 2 };
            let content = target(inside, true).or(target(inside, false));
            let _ = DestroyWindow(h);
            assert!(content.is_none(), "a press in the content must not move");
            assert!(failed.is_empty(), "no snap for {failed:?} (frame {f:?}, scale {dpi})");
        }
    }
}
