//! The tray icon's menu in Windows 11's own look: the taskbar's dark or light colours, icons, a
//! status at the top, and switches that flip without closing it.
//!
//! It is still one of Windows' own popup menus, whose rows are drawn here. So the keyboard, screen
//! readers, submenus and closing by a click elsewhere work as in every menu. With a high-contrast
//! theme Windows draws it all.

use crate::sys::wstr;
use std::cell::{Cell, RefCell};
use windows::core::{w, BOOL, PCSTR, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::System::Registry::{RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, HKEY_USERS, RRF_RT_ANY};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODS_SELECTED, ODT_MENU};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::*;

mod panel;
pub use panel::show as window;
#[cfg(test)]
pub(crate) use panel::{chosen, open as hidden_window};

/// Glyphs of "Segoe Fluent Icons" (Windows 10: "Segoe MDL2 Assets", with the same numbers).
pub mod icon {
    pub const NONE: u16 = 0;
    pub const UPDATE: u16 = 0xE896;
    pub const WARNING: u16 = 0xE7BA;
    pub const GLOBE: u16 = 0xE774;
    pub const HOME: u16 = 0xE839;
    pub const COPY: u16 = 0xE8C8;
    pub const STOP: u16 = 0xE711;
    pub const SPEED: u16 = 0xEC4A;
    pub const DEVICES: u16 = 0xE772;
    pub const DISPLAY: u16 = 0xE7F4;
    pub const MUTE: u16 = 0xE74F;
    pub const FILES: u16 = 0xE8A5;
    pub const LOCK: u16 = 0xE72E;
    pub const SETTINGS: u16 = 0xE713;
    pub const SHIELD: u16 = 0xE83D;
    pub const START: u16 = 0xE768;
    pub const HISTORY: u16 = 0xE81C;
    pub const PAGE: u16 = 0xE7C3;
    pub const CALENDAR: u16 = 0xE787;
    pub const SEARCH: u16 = 0xE72C;
    pub const RESTART: u16 = 0xE777;
    pub const INFO: u16 = 0xE946;
    pub const POWER: u16 = 0xE7E8;
    pub const REMOVE: u16 = 0xE74D;
    pub const PORT: u16 = 0xE968;
    pub(super) const CHECK: u16 = 0xE73E;
}

enum Kind {
    /// A large icon (given its size), name and version.
    Title(fn(i32) -> HICON),
    /// Something to read: `detail` at the right is what `title` asks.
    Fact,
    /// Two lines and a dot: is a device connected?
    Header { live: bool },
    Item,
    Switch(Cell<bool>),
    Choice(bool),
    Sub(Menu),
    Note,
    Line,
}

/// Starts as a MSAAMENUINFO: what a screen reader looks for in a menu row that an app draws.
#[repr(C)]
struct Row {
    signature: u32,
    chars: u32,
    spoken: *const u16,
    name: Vec<u16>,
    kind: Kind,
    icon: u16,
    title: String,
    detail: String,
    id: usize,
    enabled: bool,
}

#[derive(Default)]
pub struct Menu(Vec<Row>);

impl Menu {
    fn row(&mut self, kind: Kind, icon: u16, title: &str, detail: &str, id: usize, enabled: bool) {
        let name = wstr(&if detail.is_empty() { title.to_string() } else { format!("{title}, {detail}") });
        let (chars, spoken) = (name.len() as u32 - 1, name.as_ptr());
        self.0.push(Row { signature: 0xAA0D_F00D, chars, spoken, name, kind, icon, title: title.into(), detail: detail.into(), id, enabled });
    }

    pub fn header(&mut self, live: bool, title: &str, detail: &str) {
        self.row(Kind::Header { live }, icon::NONE, title, detail, 0, false);
    }

    pub fn title(&mut self, icon: fn(i32) -> HICON, title: &str, detail: &str) {
        self.row(Kind::Title(icon), icon::NONE, title, detail, 0, false);
    }

    pub fn fact(&mut self, icon: u16, title: &str, detail: &str) {
        self.row(Kind::Fact, icon, title, detail, 0, false);
    }

    /// `detail` stands at the right, dimmed.
    pub fn item(&mut self, icon: u16, title: &str, detail: &str, id: usize) {
        self.row(Kind::Item, icon, title, detail, id, true);
    }

    pub fn switch(&mut self, icon: u16, title: &str, on: bool, id: usize) {
        self.row(Kind::Switch(Cell::new(on)), icon, title, "", id, true);
    }

    /// A switch that can't be used, and why.
    pub fn fixed(&mut self, icon: u16, title: &str, why: &str, on: bool) {
        self.row(Kind::Switch(Cell::new(on)), icon, title, why, 0, false);
    }

    /// One of several, ticked if it is the one.
    pub fn choice(&mut self, title: &str, detail: &str, on: bool, id: usize) {
        self.row(Kind::Choice(on), icon::NONE, title, detail, id, true);
    }

    pub fn sub(&mut self, icon: u16, title: &str, detail: &str, menu: Menu) {
        self.row(Kind::Sub(menu), icon, title, detail, 0, true);
    }

    pub fn note(&mut self, text: &str) {
        self.row(Kind::Note, icon::NONE, text, "", 0, false);
    }

    pub fn line(&mut self) {
        self.row(Kind::Line, icon::NONE, "", "", 0, false);
    }

    /// Show it at `at` and wait. Returns what was chosen (0: nothing); switches are flipped on the
    /// way, each with a call to `flip`.
    ///
    /// # Safety
    /// `hwnd` belongs to this thread, and hands WM_MEASUREITEM, WM_DRAWITEM and WM_MENUCHAR to
    /// [`message`].
    pub unsafe fn show(&self, hwnd: HWND, at: POINT, flip: &dyn Fn(usize)) -> usize {
        let look = if high_contrast() { None } else { Look::new(dpi_at(at), light_taskbar()) };
        let drawn = look.is_some();
        if let Some(l) = &look {
            // (The other way round in a test, as if Windows had not listened.)
            theme_menus(l.light != (cfg!(test) && std::env::var_os("AETHER_MENU_WRONG_THEME").is_some()));
        }
        LOOK.set(look);
        let Ok(menu) = self.build(drawn) else { return 0 };
        let mut back = HBRUSH::default();
        LOOK.with_borrow(|l| {
            if let Some(l) = l {
                back = CreateSolidBrush(bgr(l.back));
                let info = MENUINFO { cbSize: size_of::<MENUINFO>() as u32, fMask: MIM_BACKGROUND | MIM_STYLE | MIM_APPLYTOSUBMENUS, dwStyle: MNS_NOCHECK, hbrBack: back, ..Default::default() };
                let _ = SetMenuInfo(menu, &info);
            }
        });
        // Only for as long as the menu is up, which is as long as `flip` lives.
        FLIP.set(Some(std::mem::transmute::<*const dyn Fn(usize), *const (dyn Fn(usize) + 'static)>(flip)));
        let hook = SetWindowsHookExW(WH_MSGFILTER, Some(clicked), None, GetCurrentThreadId()).ok();
        let _ = SetForegroundWindow(hwnd); // required so the menu closes when clicking elsewhere
        let id = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, at.x, at.y, None, hwnd, None).0 as usize;
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        if let Some(h) = hook {
            let _ = UnhookWindowsHookEx(h);
        }
        FLIP.set(None);
        let _ = DestroyMenu(menu); // its submenus too
        LOOK.set(None);
        let _ = DeleteObject(back.into());
        // From the keyboard a switch closes the menu.
        if id != 0 && self.is_switch(id) {
            flip(id);
            return 0;
        }
        id
    }

    fn is_switch(&self, id: usize) -> bool {
        self.0.iter().any(|r| match &r.kind {
            Kind::Switch(_) => r.id == id,
            Kind::Sub(m) => m.is_switch(id),
            _ => false,
        })
    }

    unsafe fn build(&self, drawn: bool) -> windows::core::Result<HMENU> {
        let menu = CreatePopupMenu()?;
        for (i, r) in self.0.iter().enumerate() {
            let mut info = MENUITEMINFOW { cbSize: size_of::<MENUITEMINFOW>() as u32, fMask: MIIM_FTYPE | MIIM_ID | MIIM_STATE | MIIM_DATA | MIIM_STRING, wID: r.id as u32, dwItemData: r as *const Row as usize, ..Default::default() };
            info.fType = if drawn { MFT_OWNERDRAW } else { MFT_STRING };
            info.dwTypeData = windows::core::PWSTR(r.name.as_ptr() as *mut _);
            info.fState = if r.enabled { MFS_ENABLED } else { MFS_DISABLED };
            match &r.kind {
                Kind::Line => {
                    info.fType |= MFT_SEPARATOR;
                    info.fMask &= !MIIM_STRING;
                }
                Kind::Sub(m) => {
                    info.fMask |= MIIM_SUBMENU;
                    info.hSubMenu = m.build(drawn)?;
                }
                Kind::Choice(true) => info.fState |= MFS_CHECKED,
                Kind::Switch(on) if on.get() => info.fState |= MFS_CHECKED,
                _ => {}
            }
            InsertMenuItemW(menu, i as u32, true, &info)?;
        }
        Ok(menu)
    }
}

thread_local! {
    static LOOK: RefCell<Option<Look>> = const { RefCell::new(None) };
    static FLIP: Cell<Option<*const dyn Fn(usize)>> = const { Cell::new(None) };
}

/// What the menu's window gets asked while it is up.
///
/// # Safety
/// The arguments are those of a window procedure.
pub unsafe fn message(msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    match msg {
        WM_MEASUREITEM => {
            let m = &mut *(lparam.0 as *mut MEASUREITEMSTRUCT);
            if m.CtlType != ODT_MENU || m.itemData == 0 {
                return None;
            }
            LOOK.with_borrow(|l| {
                if let Some(l) = l {
                    let (w, h) = l.measure(&*(m.itemData as *const Row));
                    (m.itemWidth, m.itemHeight) = (w as u32, h as u32);
                }
            });
            Some(LRESULT(1))
        }
        WM_DRAWITEM => {
            let d = &*(lparam.0 as *const DRAWITEMSTRUCT);
            if d.CtlType != ODT_MENU || d.itemData == 0 {
                return None;
            }
            LOOK.with_borrow(|l| {
                if let Some(l) = l {
                    let own = WindowFromDC(d.hDC);
                    if !own.is_invalid() {
                        frame(own, l.back);
                    }
                    l.draw(d.hDC, d.rcItem, &*(d.itemData as *const Row), d.itemState.0 & ODS_SELECTED.0 != 0);
                    // Windows would draw its own arrow over ours.
                    ExcludeClipRect(d.hDC, d.rcItem.left, d.rcItem.top, d.rcItem.right, d.rcItem.bottom);
                }
            });
            Some(LRESULT(1))
        }
        // Everything is drawn and the menu waits. (While it fades in, the rows are drawn elsewhere.)
        WM_ENTERIDLE if wparam.0 == MSGF_MENU as usize => {
            LOOK.with_borrow(|l| {
                if let Some(l) = l {
                    let _ = EnumThreadWindows(GetCurrentThreadId(), Some(frame_each), LPARAM(l.back as isize));
                }
            });
            None
        }
        // A letter goes to the next row that starts with it, as in any menu.
        WM_MENUCHAR => {
            let menu = HMENU(lparam.0 as *mut _);
            let key = char::from_u32((wparam.0 & 0xFFFF) as u32)?.to_lowercase().next()?;
            let n = GetMenuItemCount(Some(menu)).max(0) as u32;
            let at = (0..n).find(|i| GetMenuState(menu, *i, MF_BYPOSITION) & MF_HILITE.0 != 0 && GetMenuState(menu, *i, MF_BYPOSITION) != u32::MAX);
            let from = at.map_or(0, |i| i + 1);
            let next = (0..n).map(|i| (from + i) % n).find(|i| row(menu, *i).is_some_and(|r| r.enabled && r.title.to_lowercase().starts_with(key)))?;
            Some(LRESULT(((MNC_SELECT as isize) << 16) | next as isize))
        }
        _ => None,
    }
}

unsafe extern "system" fn frame_each(own: HWND, back: LPARAM) -> BOOL {
    if is_menu(own) && IsWindowVisible(own).as_bool() {
        frame(own, back.0 as u32);
    }
    true.into()
}

/// Around the rows Windows leaves a thin frame that it paints itself, light when the host runs as a
/// service whatever the theme, and an outline. Neither is wanted: the frame gets the rows' colour.
unsafe fn frame(own: HWND, back: u32) {
    let round = DWMWCP_ROUND;
    let _ = DwmSetWindowAttribute(own, DWMWA_WINDOW_CORNER_PREFERENCE, &round as *const _ as *const _, 4);
    no_outline(own);
    let (mut all, mut rows, mut at) = (RECT::default(), RECT::default(), POINT::default());
    let _ = GetWindowRect(own, &mut all);
    let _ = GetClientRect(own, &mut rows);
    let _ = ClientToScreen(own, &mut at);
    let (x, y) = (at.x - all.left, at.y - all.top);
    let dc = GetWindowDC(Some(own));
    ExcludeClipRect(dc, x, y, x + rows.right, y + rows.bottom);
    fill(dc, &RECT { left: 0, top: 0, right: all.right - all.left, bottom: all.bottom - all.top }, back);
    ReleaseDC(Some(own), dc);
}

unsafe fn no_outline(hwnd: HWND) {
    let none = DWMWA_COLOR_NONE;
    let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &none as *const _ as *const _, 4);
}

unsafe fn fill(dc: HDC, r: &RECT, color: u32) {
    let b = CreateSolidBrush(bgr(color));
    FillRect(dc, r, b);
    let _ = DeleteObject(b.into());
}

unsafe fn is_menu(hwnd: HWND) -> bool {
    let mut class = [0u16; 8];
    let n = GetClassNameW(hwnd, &mut class) as usize;
    String::from_utf16_lossy(&class[..n]) == "#32768"
}

unsafe fn row<'a>(menu: HMENU, index: u32) -> Option<&'a Row> {
    let mut info = MENUITEMINFOW { cbSize: size_of::<MENUITEMINFOW>() as u32, fMask: MIIM_DATA, ..Default::default() };
    GetMenuItemInfoW(menu, index, true, &mut info).ok()?;
    (info.dwItemData as *const Row).as_ref()
}

/// A click on a switch flips it and goes no further, so the menu stays.
pub(crate) unsafe extern "system" fn clicked(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let flipped = || {
        let m = &*(lparam.0 as *const MSG);
        if code != MSGF_MENU as i32 || ![WM_LBUTTONUP, WM_RBUTTONUP].contains(&m.message) {
            return None;
        }
        let over = WindowFromPoint(m.pt);
        if !is_menu(over) {
            return None;
        }
        const MN_GETHMENU: u32 = 0x01E1;
        let menu = HMENU(SendMessageW(over, MN_GETHMENU, None, None).0 as *mut _);
        let i = u32::try_from(MenuItemFromPoint(None, menu, m.pt)).ok()?;
        let r = row(menu, i).filter(|r| r.enabled)?;
        let Kind::Switch(on) = &r.kind else { return None };
        on.set(!on.get());
        CheckMenuItem(menu, i, (MF_BYPOSITION | if on.get() { MF_CHECKED } else { MF_UNCHECKED }).0);
        let _ = InvalidateRect(Some(over), None, false);
        if let Some(f) = FLIP.get() {
            (*f)(r.id);
        }
        Some(LRESULT(1))
    };
    flipped().unwrap_or_else(|| CallNextHookEx(None, code, wparam, lparam))
}

// ---- drawing ----

/// Colours are 0xRRGGBB, sizes those at 100%.
struct Look {
    light: bool,
    scale: f32,
    back: u32,
    ink: u32,
    dim: u32,
    off: u32,
    hover: u32,
    line: u32,
    accent: u32,
    on_accent: u32,
    text: HFONT,
    large: HFONT,
    strong: HFONT,
    small: HFONT,
    icons: HFONT,
}

impl Drop for Look {
    fn drop(&mut self) {
        for f in [self.text, self.large, self.strong, self.small, self.icons] {
            unsafe {
                let _ = DeleteObject(f.into());
            }
        }
    }
}

fn bgr(c: u32) -> COLORREF {
    COLORREF((c & 0xFF) << 16 | c & 0xFF00 | c >> 16 & 0xFF)
}

impl Look {
    const EDGE: f32 = 4.0;
    const PAD: f32 = 12.0;
    const TEXT_AT: f32 = Self::EDGE + Self::PAD + 16.0 + 12.0;
    const WIDTH: f32 = 316.0;
    const BIG: f32 = 48.0;

    unsafe fn new(dpi: u32, light: bool) -> Option<Look> {
        let scale = dpi as f32 / 96.0;
        let font = |faces: [&str; 2], size: f32, weight: i32| {
            for face in faces {
                let name = wstr(face);
                let f = CreateFontW(-(size * scale).round() as i32, 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, FONT_QUALITY(CLEARTYPE_NATURAL_QUALITY as u8), 0, PCWSTR(name.as_ptr()));
                // Windows hands out another font for one that it doesn't have.
                let dc = CreateCompatibleDC(None);
                let old = SelectObject(dc, f.into());
                let mut got = [0u16; 64];
                let n = GetTextFaceW(dc, Some(&mut got)).max(1) as usize - 1;
                SelectObject(dc, old);
                let _ = DeleteDC(dc);
                if String::from_utf16_lossy(&got[..n]).eq_ignore_ascii_case(face) {
                    return f;
                }
                let _ = DeleteObject(f.into());
            }
            HFONT::default()
        };
        let ui = ["Segoe UI Variable Text", "Segoe UI"];
        let (text, strong) = (font(ui, 14.0, 400), font(["Segoe UI Variable Text Semibold", "Segoe UI Semibold"], 14.0, 600));
        let large = font(["Segoe UI Variable Display Semibold", "Segoe UI Semibold"], 20.0, 600);
        let (small, icons) = (font(["Segoe UI Variable Small", "Segoe UI"], 12.0, 400), font(["Segoe Fluent Icons", "Segoe MDL2 Assets"], 16.0, 400));
        let accent = accent(light);
        let l = if light {
            Look { light, scale, back: 0xF9F9F9, ink: 0x1B1B1B, dim: 0x5F5F5F, off: 0xA0A0A0, hover: 0xF0F0F0, line: 0xE5E5E5, accent: accent.unwrap_or(0x005FB8), on_accent: 0xFFFFFF, text, large, strong, small, icons }
        } else {
            Look { light, scale, back: 0x2C2C2C, ink: 0xFFFFFF, dim: 0xC5C5C5, off: 0x787878, hover: 0x383838, line: 0x414141, accent: accent.unwrap_or(0x60CDFF), on_accent: 0x000000, text, large, strong, small, icons }
        };
        // Without its fonts: Windows' own look (`l` lets go of those it has).
        (![text, large, strong, small, icons].iter().any(|f| f.is_invalid())).then_some(l)
    }

    fn px(&self, v: f32) -> i32 {
        (v * self.scale).round() as i32
    }

    unsafe fn width(&self, s: &str, font: HFONT) -> i32 {
        let t: Vec<u16> = s.encode_utf16().collect();
        // Measured where it is drawn: letters are narrower on a plain memory DC, which has no colours.
        let Some(c) = Canvas::new(1, 1, 0) else { return 0 };
        let old = SelectObject(c.dc, font.into());
        let mut size = SIZE::default();
        let _ = GetTextExtentPoint32W(c.dc, &t, &mut size);
        SelectObject(c.dc, old);
        size.cx
    }

    unsafe fn measure(&self, r: &Row) -> (i32, i32) {
        let around = Self::TEXT_AT + Self::PAD + Self::EDGE;
        let (w, h) = match &r.kind {
            Kind::Line => return (0, self.px(9.0)),
            Kind::Title(_) => (self.width(&r.title, self.large).max(self.width(&r.detail, self.small)) + self.px(Self::BIG + 14.0 + 2.0 * (Self::EDGE + Self::PAD)), 72.0),
            Kind::Header { .. } => (self.width(&r.title, self.strong).max(self.width(&r.detail, self.small)) + self.px(around), 56.0),
            Kind::Note => (self.width(&r.title, self.small) + self.px(2.0 * (Self::EDGE + Self::PAD)), 28.0),
            k => {
                let right = match k {
                    Kind::Switch(_) => 40.0 + 16.0,
                    Kind::Sub(_) => 12.0 + 8.0,
                    _ => 0.0,
                };
                let detail = if r.detail.is_empty() { 0 } else { self.width(&r.detail, self.small) + self.px(20.0) };
                (self.width(&r.title, self.text) + detail + self.px(around + right), 36.0)
            }
        };
        (w.max(self.px(Self::WIDTH)), self.px(h))
    }

    /// Draw `r` in one piece, so nothing flickers.
    unsafe fn draw(&self, to: HDC, at: RECT, r: &Row, selected: bool) {
        let (w, h) = (at.right - at.left, at.bottom - at.top);
        let Some(mut c) = Canvas::new(w, h, self.back) else { return };
        let p = |v: f32| v * self.scale;
        let (fw, fh) = (w as f32, h as f32);
        if selected && r.enabled {
            c.round(p(Self::EDGE), p(2.0), fw - p(2.0 * Self::EDGE), fh - p(4.0), p(4.0), self.hover);
        }
        let ink = if r.enabled || matches!(r.kind, Kind::Fact) { self.ink } else { self.off };
        let (left, text_at, right) = (self.px(Self::EDGE + Self::PAD), self.px(Self::TEXT_AT), w - self.px(Self::EDGE + Self::PAD));
        let whole = |l: i32, r: i32| RECT { left: l, top: 0, right: r, bottom: h };
        const MIDDLE: DRAW_TEXT_FORMAT = DT_VCENTER;
        match &r.kind {
            Kind::Line => c.round(0.0, (fh / 2.0).floor(), fw, p(1.0).round().max(1.0), 0.0, self.line),
            Kind::Note => c.text(&r.title, self.small, self.dim, whole(left, right), MIDDLE),
            Kind::Title(icon) => {
                let (size, mid) = (self.px(Self::BIG), h / 2);
                let picture = icon(size);
                let _ = DrawIconEx(c.dc, left, (h - size) / 2, picture, size, size, 0, None, DI_NORMAL);
                let _ = DestroyIcon(picture);
                let x = left + size + self.px(14.0);
                c.text(&r.title, self.large, self.ink, RECT { left: x, top: 0, right, bottom: mid + self.px(4.0) }, DT_BOTTOM);
                c.text(&r.detail, self.small, self.dim, RECT { left: x, top: mid + self.px(6.0), right, bottom: h }, DT_TOP);
            }
            Kind::Header { live } => {
                let d = p(10.0);
                let (x, y) = (left as f32 + (p(16.0) - d) / 2.0, (fh - d) / 2.0);
                let green = if self.light { 0x0F7B0F } else { 0x6CCB5F };
                c.round(x, y, d, d, d / 2.0, if *live { green } else { self.accent });
                let mid = h / 2;
                c.text(&r.title, self.strong, self.ink, RECT { left: text_at, top: 0, right, bottom: mid + self.px(1.0) }, DT_BOTTOM);
                c.text(&r.detail, self.small, self.dim, RECT { left: text_at, top: mid + self.px(1.0), right, bottom: h }, DT_TOP);
            }
            k => {
                let mut end = right;
                let glyph = if matches!(k, Kind::Choice(true)) { icon::CHECK } else { r.icon };
                if glyph != icon::NONE {
                    let tint = if r.icon == icon::WARNING || r.icon == icon::UPDATE || r.icon == icon::NONE { self.accent } else { ink };
                    c.glyph(glyph, self.icons, tint, whole(left, left + self.px(16.0)));
                }
                match k {
                    Kind::Sub(_) => {
                        // The arrow is a small one.
                        c.chevron(right as f32 - p(5.0), fh / 2.0, p(4.0), p(1.2), self.dim);
                        end -= self.px(20.0);
                    }
                    Kind::Switch(on) => {
                        let (sw, sh) = (p(40.0), p(20.0));
                        let (x, y) = (right as f32 - sw, (fh - sh) / 2.0);
                        if on.get() {
                            c.round(x, y, sw, sh, sh / 2.0, if r.enabled { self.accent } else { self.off });
                            let d = p(if selected { 14.0 } else { 12.0 });
                            c.round(x + sw - sh / 2.0 - d / 2.0, y + (sh - d) / 2.0, d, d, d / 2.0, if r.enabled { self.on_accent } else { self.back });
                        } else {
                            let (ring, inside) = (if r.enabled { self.dim } else { self.off }, if selected && r.enabled { self.hover } else { self.back });
                            let e = p(1.0).max(1.0);
                            c.round(x, y, sw, sh, sh / 2.0, ring);
                            c.round(x + e, y + e, sw - 2.0 * e, sh - 2.0 * e, sh / 2.0 - e, inside);
                            let d = p(if selected { 14.0 } else { 12.0 });
                            c.round(x + sh / 2.0 - d / 2.0, y + (sh - d) / 2.0, d, d, d / 2.0, ring);
                        }
                        end -= self.px(40.0 + 16.0);
                    }
                    _ => {}
                }
                if !r.detail.is_empty() {
                    let need = self.width(&r.detail, self.small) + 2;
                    c.text(&r.detail, self.small, if r.enabled || matches!(k, Kind::Fact) { self.dim } else { self.off }, whole(end - need, end), MIDDLE);
                    end -= need + self.px(12.0);
                }
                c.text(&r.title, self.text, ink, whole(text_at, end), MIDDLE);
            }
        }
        let _ = BitBlt(to, at.left, at.top, w, h, Some(c.dc), 0, 0, SRCCOPY);
    }
}

/// A picture in memory: Windows draws the text, the shapes are ours (its own have jagged edges).
struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    pixels: *mut u32,
    w: i32,
    h: i32,
}

impl Canvas {
    unsafe fn new(w: i32, h: i32, back: u32) -> Option<Canvas> {
        if w <= 0 || h <= 0 {
            return None;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bitmap = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        let dc = CreateCompatibleDC(None);
        let old = SelectObject(dc, bitmap.into());
        SetBkMode(dc, TRANSPARENT);
        let mut c = Canvas { dc, bitmap, old, pixels: bits as *mut u32, w, h };
        c.pixels().fill(back);
        Some(c)
    }

    fn pixels(&mut self) -> &mut [u32] {
        unsafe {
            let _ = GdiFlush();
            std::slice::from_raw_parts_mut(self.pixels, (self.w * self.h) as usize)
        }
    }

    /// Paint `color` where `cover` (0..1, at a pixel's centre) says so.
    fn paint(&mut self, x: f32, y: f32, w: f32, h: f32, color: u32, cover: impl Fn(f32, f32) -> f32) {
        let (width, height) = (self.w, self.h);
        let clip = |v: f32, most: i32| (v as i32).clamp(0, most);
        let (x0, x1, y0, y1) = (clip(x - 1.0, width), clip(x + w + 2.0, width), clip(y - 1.0, height), clip(y + h + 2.0, height));
        let px = self.pixels();
        for j in y0..y1 {
            for i in x0..x1 {
                let a = cover(i as f32 + 0.5, j as f32 + 0.5).clamp(0.0, 1.0);
                if a > 0.0 {
                    let p = &mut px[(j * width + i) as usize];
                    let mix = |s: u32| {
                        let (under, over) = ((*p >> s & 0xFF) as f32, (color >> s & 0xFF) as f32);
                        ((under + (over - under) * a).round() as u32) << s
                    };
                    *p = mix(16) | mix(8) | mix(0);
                }
            }
        }
    }

    /// A rectangle with corners of radius `r`; a circle when that is half its side.
    fn round(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, color: u32) {
        self.paint(x, y, w, h, color, |px, py| {
            let (dx, dy) = ((px - x - w / 2.0).abs() - w / 2.0 + r, (py - y - h / 2.0).abs() - h / 2.0 + r);
            0.5 - (dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - r)
        });
    }

    /// ">" with its point at `x`, `y`.
    fn chevron(&mut self, x: f32, y: f32, size: f32, thick: f32, color: u32) {
        self.paint(x - size, y - size, size, 2.0 * size, color, |px, py| {
            // Distance to the arm above or below, which run at 45 degrees.
            let (dx, dy) = (px - x, (py - y).abs());
            let along = ((dy - dx) / 2.0).clamp(0.0, size);
            thick / 2.0 + 0.5 - (dx + along).hypot(dy - along)
        });
    }

    unsafe fn text(&mut self, s: &str, font: HFONT, color: u32, mut at: RECT, place: DRAW_TEXT_FORMAT) {
        let mut t: Vec<u16> = s.encode_utf16().collect();
        if t.is_empty() {
            return;
        }
        let old = SelectObject(self.dc, font.into());
        SetTextColor(self.dc, bgr(color));
        DrawTextW(self.dc, &mut t, &mut at, place | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
        SelectObject(self.dc, old);
    }

    unsafe fn glyph(&mut self, g: u16, font: HFONT, color: u32, mut at: RECT) {
        let old = SelectObject(self.dc, font.into());
        SetTextColor(self.dc, bgr(color));
        DrawTextW(self.dc, &mut [g], &mut at, DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_NOPREFIX | DT_NOCLIP);
        SelectObject(self.dc, old);
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteDC(self.dc);
            let _ = DeleteObject(self.bitmap.into());
        }
    }
}

// ---- how the signed-in user has set up Windows ----

unsafe fn dpi_at(p: POINT) -> u32 {
    let (mut x, mut y) = (96, 96);
    let _ = GetDpiForMonitor(MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST), MDT_EFFECTIVE_DPI, &mut x, &mut y);
    x.max(96)
}

fn high_contrast() -> bool {
    let mut h = HIGHCONTRASTW { cbSize: size_of::<HIGHCONTRASTW>() as u32, ..Default::default() };
    unsafe { SystemParametersInfoW(SPI_GETHIGHCONTRAST, h.cbSize, Some(&mut h as *mut _ as *mut _), Default::default()) }.is_ok() && h.dwFlags.contains(HCF_HIGHCONTRASTON)
}

unsafe fn value(root: HKEY, path: &str, name: PCWSTR) -> Option<Vec<u8>> {
    let (path, mut buf, mut len) = (wstr(path), [0u8; 64], 64u32);
    RegGetValueW(root, PCWSTR(path.as_ptr()), name, RRF_RT_ANY, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut len)).ok().ok()?;
    Some(buf[..len as usize].to_vec())
}

/// The setting of the person at the PC: the service's own registry is SYSTEM's.
fn user_value(path: &str, name: PCWSTR) -> Option<Vec<u8>> {
    unsafe {
        if crate::sys::is_system() {
            value(HKEY_USERS, &format!("{}\\{path}", crate::sys::console_user_sid()?), name)
        } else {
            value(HKEY_CURRENT_USER, path, name)
        }
    }
}

fn light_taskbar() -> bool {
    user_value("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize", w!("SystemUsesLightTheme")).is_some_and(|v| v.first() == Some(&1))
}

/// The user's accent colour, in the shade Windows takes for this theme.
fn accent(light: bool) -> Option<u32> {
    let v = user_value("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Accent", w!("AccentPalette"))?;
    let c = v.chunks(4).nth(if light { 4 } else { 1 })?;
    Some((*c.first()? as u32) << 16 | (*c.get(1)? as u32) << 8 | *c.get(2)? as u32)
}

/// The frame around the rows is Windows' own: dark or light with them. uxtheme has had this for
/// every menu since Windows 10 1903, under a number instead of a name; without it only the thin
/// frame is off.
unsafe fn theme_menus(light: bool) {
    let build = value(HKEY_LOCAL_MACHINE, "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion", w!("CurrentBuildNumber"))
        .map(|v| v.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|c| *c != 0).collect::<Vec<_>>())
        .and_then(|v| String::from_utf16_lossy(&v).parse::<u32>().ok());
    if build.is_none_or(|b| b < 18362) {
        return;
    }
    let Ok(lib) = LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else { return };
    let (set, flush) = (GetProcAddress(lib, PCSTR(135 as *const u8)), GetProcAddress(lib, PCSTR(136 as *const u8)));
    if let (Some(set), Some(flush)) = (set, flush) {
        const FORCE_DARK: i32 = 2;
        const FORCE_LIGHT: i32 = 3;
        std::mem::transmute::<_, unsafe extern "system" fn(i32) -> i32>(set)(if light { FORCE_LIGHT } else { FORCE_DARK });
        std::mem::transmute::<_, unsafe extern "system" fn()>(flush)();
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// `menu` as a picture (0xRRGGBB): its rows below each other, `selected` under the pointer.
    pub unsafe fn picture(menu: &Menu, dpi: u32, light: bool, selected: usize) -> (i32, i32, Vec<u32>) {
        let l = Look::new(dpi, light).expect("fonts");
        let sizes: Vec<_> = menu.0.iter().map(|r| l.measure(r)).collect();
        let (w, h) = (sizes.iter().map(|s| s.0).max().unwrap(), sizes.iter().map(|s| s.1).sum());
        let mut c = Canvas::new(w, h, 0xFF00FF).unwrap();
        let mut y = 0;
        for (i, (r, s)) in menu.0.iter().zip(&sizes).enumerate() {
            l.draw(c.dc, RECT { left: 0, top: y, right: w, bottom: y + s.1 }, r, i == selected);
            y += s.1;
        }
        let px = c.pixels().to_vec();
        (w, h, px)
    }

    fn sample() -> Menu {
        let mut m = Menu::default();
        m.header(true, "iPad Pro M4", "2752×2064 @ 120 Hz");
        m.line();
        m.item(icon::GLOBE, "100.64.0.1", "Tailscale", 1);
        m.switch(icon::MUTE, "Silence", false, 2);
        m.fixed(icon::LOCK, "Lock", "Needs the service", false);
        let mut s = Menu::default();
        s.choice("Automatic", "", true, 3);
        s.switch(icon::CALENDAR, "Daily", true, 4);
        m.sub(icon::SPEED, "Bitrate", "Automatic", s);
        m
    }

    #[test]
    fn rows_are_drawn_whole() {
        unsafe {
            for (dpi, light) in [(96, false), (144, true), (192, false)] {
                let (w, h, px) = picture(&sample(), dpi, light, 3);
                assert_eq!(w, (Look::WIDTH * dpi as f32 / 96.0) as i32);
                assert!(!px.contains(&0xFF00FF), "a hole at {dpi} dpi");
                let back = if light { 0xF9F9F9 } else { 0x2C2C2C };
                // Nothing runs into the edges.
                for y in 0..h {
                    let x = y * w;
                    assert!(px[x as usize] == back || px[x as usize] == if light { 0xE5E5E5 } else { 0x414141 });
                }
            }
        }
    }

    #[test]
    fn a_switch_is_told_from_an_item() {
        let m = sample();
        assert!(m.is_switch(2) && m.is_switch(4));
        assert!(!m.is_switch(1) && !m.is_switch(3) && !m.is_switch(0xFFFF));
        // What a screen reader says.
        let r = &m.0[2];
        assert_eq!(unsafe { PCWSTR(r.spoken).to_string() }.unwrap(), "100.64.0.1, Tailscale");
        assert_eq!(r.chars as usize, "100.64.0.1, Tailscale".len());
    }
}
