//! The Windows clipboard for the shared clipboard ([`aether_host_core::clipboard::HostClipboard`]).
//!
//! One thread owns a hidden message-only window registered with `AddClipboardFormatListener`;
//! every clipboard access happens there. `WM_CLIPBOARDUPDATE` is debounced (apps often change the
//! clipboard in several steps), then the content is read and handed to the listener:
//! CF_UNICODETEXT as UTF-8, plus an image as PNG (the registered "PNG" format as is, otherwise
//! CF_DIBV5 / CF_DIB converted). Writing sets CF_UNICODETEXT, and for images both "PNG" and CF_DIB,
//! so Paint, Office, browsers and Discord all paste. Our own writes are recognised by the
//! clipboard sequence number and never reported.
//!
//! The clipboard belongs to the window station (WinSta0), not to a desktop, so this works from
//! the SYSTEM host on the Default desktop whatever the input desktop is. Capture, encode and input
//! threads never wait for it: callers reach it through [`WinClipboard::read`] / `write` on a
//! blocking task.

use aether_host_core::clipboard::{self as clip, ChangeListener, ClipItem, HostClipboard};
use anyhow::{anyhow, bail, Context, Result};
use std::path::PathBuf;
use std::cell::{Cell, OnceCell};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::core::w;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, RemoveClipboardFormatListener, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, KillTimer, PostMessageW, RegisterClassW, SetTimer,
    HWND_MESSAGE, MSG, WINDOW_STYLE, WM_APP, WM_CLIPBOARDUPDATE, WM_TIMER, WNDCLASSW,
};

const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;
const CF_DIBV5: u32 = 17;
const WM_REQUEST: u32 = WM_APP + 7;
const DEBOUNCE_TIMER: usize = 1;
/// Wait this long after the last change before reading: lets the copying app finish.
const DEBOUNCE_MS: u32 = 60;

enum Req {
    Read(mpsc::SyncSender<Result<Vec<ClipItem>>>),
    Write(Vec<ClipItem>, mpsc::SyncSender<Result<()>>),
    Files(mpsc::SyncSender<Result<Vec<PathBuf>>>),
}

#[derive(Default)]
struct Shared {
    listener: Mutex<Option<ChangeListener>>,
}

/// Process-wide: start once, share between sessions.
pub struct WinClipboard {
    shared: Arc<Shared>,
    hwnd: isize,
    requests: Mutex<mpsc::Sender<Req>>,
}

thread_local! {
    static THREAD: OnceCell<(Arc<Shared>, mpsc::Receiver<Req>, u32)> = const { OnceCell::new() };
    /// Clipboard sequence number right after our own last write.
    static OWN_SEQ: Cell<u32> = const { Cell::new(0) };
}

impl WinClipboard {
    pub fn start() -> Result<Arc<WinClipboard>> {
        let shared = Arc::new(Shared::default());
        let (req_tx, req_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<isize>>(1);
        let sh = shared.clone();
        std::thread::Builder::new().name("aether-clipboard".into()).spawn(move || unsafe { run(sh, req_rx, ready_tx) })?;
        let hwnd = ready_rx.recv_timeout(Duration::from_secs(5)).map_err(|_| anyhow!("clipboard thread did not start"))??;
        Ok(Arc::new(WinClipboard { shared, hwnd, requests: Mutex::new(req_tx) }))
    }

    fn call<T>(&self, make: impl FnOnce(mpsc::SyncSender<Result<T>>) -> Req) -> Result<T> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.requests.lock().unwrap().send(make(tx)).map_err(|_| anyhow!("clipboard thread gone"))?;
        unsafe { PostMessageW(Some(HWND(self.hwnd as *mut _)), WM_REQUEST, WPARAM(0), LPARAM(0))? };
        // Converting a big image takes a moment; never wait forever.
        rx.recv_timeout(Duration::from_secs(10)).map_err(|_| anyhow!("clipboard thread did not answer"))?
    }
}

impl HostClipboard for WinClipboard {
    fn read(&self) -> Result<Vec<ClipItem>> {
        self.call(Req::Read)
    }

    fn write(&self, items: &[ClipItem]) -> Result<()> {
        let items = items.to_vec();
        self.call(move |tx| Req::Write(items, tx))
    }

    fn files(&self) -> Vec<PathBuf> {
        if unsafe { IsClipboardFormatAvailable(CF_HDROP) }.is_err() {
            return Vec::new();
        }
        self.call(Req::Files).unwrap_or_default()
    }

    fn set_listener(&self, listener: Option<ChangeListener>) {
        *self.shared.listener.lock().unwrap() = listener;
    }
}

unsafe fn run(shared: Arc<Shared>, requests: mpsc::Receiver<Req>, ready: mpsc::SyncSender<Result<isize>>) {
    let hwnd = match create_window() {
        Ok(h) => h,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let png = RegisterClipboardFormatW(w!("PNG"));
    THREAD.with(|t| {
        let _ = t.set((shared, requests, png));
    });
    if let Err(e) = AddClipboardFormatListener(hwnd) {
        let _ = ready.send(Err(anyhow!("AddClipboardFormatListener: {e}")));
        return;
    }
    let _ = ready.send(Ok(hwnd.0 as isize));
    let mut msg = MSG::default();
    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
        DispatchMessageW(&msg);
    }
    let _ = RemoveClipboardFormatListener(hwnd);
}

unsafe fn create_window() -> Result<HWND> {
    let hinst = GetModuleHandleW(None)?;
    let class = w!("AetherClipboardWindow");
    let wc = WNDCLASSW { lpfnWndProc: Some(wnd_proc), hInstance: hinst.into(), lpszClassName: class, ..Default::default() };
    RegisterClassW(&wc); // fails harmlessly if already registered
    CreateWindowExW(Default::default(), class, w!("Aether clipboard"), WINDOW_STYLE::default(), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(hinst.into()), None)
        .context("clipboard window")
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_CLIPBOARDUPDATE => {
            SetTimer(Some(hwnd), DEBOUNCE_TIMER, DEBOUNCE_MS, None); // restarts the timer
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == DEBOUNCE_TIMER => {
            let _ = KillTimer(Some(hwnd), DEBOUNCE_TIMER);
            changed(hwnd);
            LRESULT(0)
        }
        WM_REQUEST => {
            serve_requests(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn png_format() -> u32 {
    THREAD.with(|t| t.get().map_or(0, |s| s.2))
}

/// Someone changed the clipboard: read it and tell the listener, unless it was our own write.
unsafe fn changed(hwnd: HWND) {
    let Some(shared) = THREAD.with(|t| t.get().map(|s| s.0.clone())) else { return };
    if shared.listener.lock().unwrap().is_none() {
        return; // nobody streaming: don't touch other apps' clipboard data
    }
    if GetClipboardSequenceNumber() == OWN_SEQ.get() {
        return; // the change was ours
    }
    match read_now(hwnd) {
        // Empty: the clipboard now holds something we cannot share (files, say). Still news.
        Ok(items) => {
            if let Some(l) = shared.listener.lock().unwrap().as_ref() {
                l(items);
            }
        }
        Err(e) => println!("  clipboard: {e:#}"),
    }
}

unsafe fn serve_requests(hwnd: HWND) {
    loop {
        let req = THREAD.with(|t| t.get().and_then(|s| s.1.try_recv().ok()));
        match req {
            Some(Req::Read(reply)) => {
                let _ = reply.send(read_now(hwnd));
            }
            Some(Req::Write(items, reply)) => {
                let _ = reply.send(write_now(hwnd, &items));
            }
            Some(Req::Files(reply)) => {
                let _ = reply.send(files_now(hwnd));
            }
            None => break,
        }
    }
}

/// Holds the clipboard open; closes it on drop.
struct Open;

impl Open {
    /// Another app may have it open for a moment: retry briefly (~0.25 s in all).
    unsafe fn new(hwnd: HWND) -> Result<Open> {
        for i in 0..15 {
            if OpenClipboard(Some(hwnd)).is_ok() {
                return Ok(Open);
            }
            std::thread::sleep(Duration::from_millis(if i < 5 { 5 } else { 20 }));
        }
        bail!("the clipboard is busy (another app holds it open)")
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

/// The bytes of one clipboard format, if present.
unsafe fn get_bytes(format: u32) -> Option<Vec<u8>> {
    IsClipboardFormatAvailable(format).ok()?;
    let h = GetClipboardData(format).ok()?;
    let g = HGLOBAL(h.0);
    let size = GlobalSize(g);
    let p = GlobalLock(g) as *const u8;
    if p.is_null() {
        return None;
    }
    let v = std::slice::from_raw_parts(p, size).to_vec();
    let _ = GlobalUnlock(g);
    Some(v)
}

enum Image {
    Png(Vec<u8>),
    Dib(Vec<u8>),
}

unsafe fn read_now(hwnd: HWND) -> Result<Vec<ClipItem>> {
    let png = png_format();
    let (text, image) = {
        let _open = Open::new(hwnd)?;
        let text = get_bytes(CF_UNICODETEXT).map(|b| {
            let w: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
            String::from_utf16_lossy(&w).replace("\r\n", "\n")
        });
        // An image the app offers as PNG is meant to travel. One only offered as a bitmap next to
        // text (an Excel range, say) is a rendering of that text: send just the text.
        let image = if png != 0 && IsClipboardFormatAvailable(png).is_ok() {
            get_bytes(png).map(Image::Png)
        } else if text.is_none() {
            get_bytes(CF_DIBV5).or_else(|| get_bytes(CF_DIB)).map(Image::Dib)
        } else {
            None
        };
        (text, image)
    }; // clipboard closed: convert without holding it
    let mut items = Vec::new();
    if let Some(t) = text.filter(|t| !t.is_empty()) {
        items.push(clip::text(t));
    }
    match image {
        Some(Image::Png(p)) => items.push(clip::png(trim_png(p))),
        Some(Image::Dib(d)) => match dib_to_png(&d) {
            Ok(p) => items.push(clip::png(p)),
            Err(e) => eprintln!("clipboard: image not shared: {e:#}"),
        },
        None => {}
    }
    Ok(items)
}

/// The files copied in Explorer.
unsafe fn files_now(hwnd: HWND) -> Result<Vec<PathBuf>> {
    use std::os::windows::ffi::OsStringExt;
    let _open = Open::new(hwnd)?;
    let drop = HDROP(GetClipboardData(CF_HDROP)?.0);
    let mut paths = Vec::new();
    for i in 0..DragQueryFileW(drop, u32::MAX, None) {
        let mut name = vec![0u16; DragQueryFileW(drop, i, None) as usize + 1];
        let n = DragQueryFileW(drop, i, Some(&mut name)) as usize;
        if n > 0 {
            paths.push(std::ffi::OsString::from_wide(&name[..n]).into());
        }
    }
    Ok(paths)
}

unsafe fn global(bytes: &[u8]) -> Result<HGLOBAL> {
    let g = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1))?;
    let p = GlobalLock(g) as *mut u8;
    if p.is_null() {
        let _ = GlobalFree(Some(g));
        bail!("GlobalLock failed");
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
    let _ = GlobalUnlock(g);
    Ok(g)
}

unsafe fn write_now(hwnd: HWND, items: &[ClipItem]) -> Result<()> {
    // Everything converted before the clipboard is opened.
    let mut formats: Vec<(u32, Vec<u8>)> = Vec::new();
    if let Some(t) = clip::item(items, clip::MIME_TEXT) {
        let s = String::from_utf8_lossy(&t.data).replace("\r\n", "\n").replace('\n', "\r\n");
        let mut b: Vec<u8> = s.encode_utf16().chain([0]).flat_map(|c| c.to_le_bytes()).collect();
        b.shrink_to_fit();
        formats.push((CF_UNICODETEXT, b));
    }
    if let Some(p) = clip::item(items, clip::MIME_PNG) {
        match png_to_dib(&p.data) {
            Ok(dib) => formats.push((CF_DIB, dib)),
            Err(e) => eprintln!("clipboard: image from the device not decodable as a bitmap: {e:#}"),
        }
        let png = png_format();
        if png != 0 {
            formats.push((png, p.data.clone()));
        }
    }
    if formats.is_empty() {
        bail!("nothing this host can put on the clipboard ({})", clip::describe(items));
    }
    let _open = Open::new(hwnd)?;
    EmptyClipboard()?;
    for (format, bytes) in &formats {
        let g = global(bytes)?;
        if SetClipboardData(*format, Some(HANDLE(g.0))).is_err() {
            let _ = GlobalFree(Some(g)); // the clipboard did not take ownership
        }
    }
    drop(_open);
    OWN_SEQ.set(GetClipboardSequenceNumber());
    Ok(())
}

/// Does the clipboard offer a CF_DIB bitmap now (what Paint and most older apps paste)?
pub fn has_bitmap() -> bool {
    unsafe { IsClipboardFormatAvailable(CF_DIB).is_ok() }
}

// ---- image conversion (pure, tested) ----

/// The PNG proper: clipboard memory is often rounded up past the IEND chunk.
fn trim_png(mut p: Vec<u8>) -> Vec<u8> {
    let mut at = 8;
    while at + 12 <= p.len() {
        let len = u32::from_be_bytes(p[at..at + 4].try_into().unwrap()) as usize;
        let end = at + 12 + len;
        if &p[at + 4..at + 8] == b"IEND" {
            if end <= p.len() {
                p.truncate(end);
            }
            break;
        }
        at = end;
    }
    p
}

/// Largest image converted (pixels); beyond this an image is not shared.
const MAX_PIXELS: u64 = 100_000_000;

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

/// CF_DIB / CF_DIBV5 (a packed DIB: header, masks/palette, pixels) → PNG.
/// 24 and 32 bpp (BI_RGB or BI_BITFIELDS) and palettised 1/4/8 bpp.
pub fn dib_to_png(dib: &[u8]) -> Result<Vec<u8>> {
    const BI_RGB: u32 = 0;
    const BI_BITFIELDS: u32 = 3;
    const BI_ALPHABITFIELDS: u32 = 6;
    if dib.len() < 40 {
        bail!("bitmap header too short");
    }
    let hsize = u32_at(dib, 0) as usize;
    if hsize < 40 || hsize > dib.len() {
        bail!("bad bitmap header size {hsize}");
    }
    let width = u32_at(dib, 4) as i32;
    let height = u32_at(dib, 8) as i32;
    let bpp = u16_at(dib, 14) as u32;
    let compression = u32_at(dib, 16);
    let clr_used = u32_at(dib, 32) as usize;
    if width <= 0 || height == 0 {
        bail!("empty bitmap");
    }
    let (w, h) = (width as u32, height.unsigned_abs());
    if w as u64 * h as u64 > MAX_PIXELS {
        bail!("bitmap {w}×{h} is too large");
    }
    let top_down = height < 0;
    // Channel masks: inside a V4/V5 header, else right after a plain BITMAPINFOHEADER.
    let mut masks = [0x00FF_0000u32, 0x0000_FF00, 0x0000_00FF, 0];
    let mut offset = hsize;
    match compression {
        BI_RGB => {}
        BI_BITFIELDS | BI_ALPHABITFIELDS if bpp == 32 => {
            let n = if compression == BI_ALPHABITFIELDS { 4 } else { 3 };
            let at = if hsize >= 56 { 40 } else { hsize };
            if at + 4 * n > dib.len() {
                bail!("bitmap masks missing");
            }
            for (i, m) in masks.iter_mut().enumerate().take(n) {
                *m = u32_at(dib, at + 4 * i);
            }
            if hsize >= 56 {
                masks[3] = u32_at(dib, 52);
            } else {
                offset += 4 * n;
            }
        }
        c => bail!("unsupported bitmap compression {c} at {bpp} bpp"),
    }
    let palette: Vec<[u8; 3]> = if bpp <= 8 {
        let n = if clr_used > 0 { clr_used.min(256) } else { 1 << bpp };
        if offset + 4 * n > dib.len() {
            bail!("bitmap palette missing");
        }
        let p = (0..n).map(|i| {
            let o = offset + 4 * i;
            [dib[o + 2], dib[o + 1], dib[o]]
        });
        let p = p.collect();
        offset += 4 * n;
        p
    } else {
        Vec::new()
    };
    if !matches!(bpp, 1 | 4 | 8 | 24 | 32) {
        bail!("unsupported bitmap depth {bpp} bpp");
    }
    let stride = (w as usize * bpp as usize).div_ceil(32) * 4;
    if offset + stride * h as usize > dib.len() {
        bail!("bitmap data truncated");
    }
    let channel = |px: u32, mask: u32| -> u8 {
        if mask == 0 {
            return 255;
        }
        let shift = mask.trailing_zeros();
        let max = mask >> shift;
        let v = (px & mask) >> shift;
        if max == 255 { v as u8 } else { ((v * 255 + max / 2) / max) as u8 }
    };
    let mut rgba = vec![0u8; w as usize * h as usize * 4];
    let mut any_alpha = false;
    for y in 0..h as usize {
        let src_row = if top_down { y } else { h as usize - 1 - y };
        let row = &dib[offset + src_row * stride..][..stride];
        let out = &mut rgba[y * w as usize * 4..][..w as usize * 4];
        for x in 0..w as usize {
            let px: [u8; 4] = match bpp {
                32 => {
                    let v = u32_at(row, x * 4);
                    let a = if masks[3] != 0 { channel(v, masks[3]) } else { 255 };
                    [channel(v, masks[0]), channel(v, masks[1]), channel(v, masks[2]), a]
                }
                24 => [row[x * 3 + 2], row[x * 3 + 1], row[x * 3], 255],
                _ => {
                    let per = 8 / bpp as usize;
                    let byte = row[x / per];
                    let shift = 8 - bpp as usize * (x % per + 1);
                    let i = ((byte >> shift) & ((1u16 << bpp) - 1) as u8) as usize;
                    let c = palette.get(i).copied().unwrap_or([0, 0, 0]);
                    [c[0], c[1], c[2], 255]
                }
            };
            any_alpha |= px[3] != 0;
            out[x * 4..x * 4 + 4].copy_from_slice(&px);
        }
    }
    // An alpha mask of all zeros means the app never filled it in: the image is opaque.
    let opaque = masks[3] == 0 || !any_alpha || rgba.chunks_exact(4).all(|p| p[3] == 255);
    encode_png(w, h, &rgba, opaque)
}

pub fn encode_png(w: u32, h: u32, rgba: &[u8], opaque: bool) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let mut wr;
        if opaque {
            enc.set_color(png::ColorType::Rgb);
            wr = enc.write_header()?;
            let rgb: Vec<u8> = rgba.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
            wr.write_image_data(&rgb)?;
        } else {
            enc.set_color(png::ColorType::Rgba);
            wr = enc.write_header()?;
            wr.write_image_data(rgba)?;
        }
        wr.finish()?;
    }
    Ok(out)
}

/// Decode a PNG to 8-bit RGBA.
pub fn decode_png(data: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    let mut dec = png::Decoder::new_with_limits(std::io::Cursor::new(data), png::Limits { bytes: 1 << 30 });
    dec.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = dec.read_info()?;
    let (w, h) = (reader.info().width, reader.info().height);
    if w as u64 * h as u64 > MAX_PIXELS {
        bail!("image {w}×{h} is too large");
    }
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf)?;
    buf.truncate(info.buffer_size());
    let rgba: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        png::ColorType::GrayscaleAlpha => buf.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        png::ColorType::Grayscale => buf.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => bail!("palette not expanded"),
    };
    Ok((w, h, rgba))
}

/// PNG → CF_DIB: BITMAPINFOHEADER, 32 bpp BI_RGB, bottom-up. Transparency is flattened onto
/// white, because most apps that read CF_DIB ignore alpha (transparent areas would turn black);
/// the PNG next to it keeps the real alpha for apps that read that.
pub fn png_to_dib(data: &[u8]) -> Result<Vec<u8>> {
    let (w, h, rgba) = decode_png(data)?;
    let mut out = Vec::with_capacity(40 + rgba.len());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes()); // positive: bottom-up
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&(rgba.len() as u32).to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes()); // 72 dpi
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    let row = w as usize * 4;
    for y in (0..h as usize).rev() {
        for p in rgba[y * row..(y + 1) * row].chunks_exact(4) {
            let a = p[3] as u32;
            let over = |c: u8| ((c as u32 * a + 255 * (255 - a) + 127) / 255) as u8;
            out.extend_from_slice(&[over(p[2]), over(p[1]), over(p[0]), 255]);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_image(w: u32, h: u32, alpha: bool) -> Vec<u8> {
        (0..w * h)
            .flat_map(|i| {
                let (x, y) = (i % w, i / w);
                [(x * 37) as u8, (y * 91) as u8, (x ^ y) as u8, if alpha { (x * 255 / w.max(1)) as u8 } else { 255 }]
            })
            .collect()
    }

    #[test]
    fn png_dib_roundtrip() {
        let (w, h) = (7, 5); // odd width: no accidental row alignment
        let rgba = test_image(w, h, false);
        let png = encode_png(w, h, &rgba, true).unwrap();
        let dib = png_to_dib(&png).unwrap();
        assert_eq!(dib.len(), 40 + (w * h * 4) as usize);
        assert_eq!(u32_at(&dib, 4), w);
        let back = dib_to_png(&dib).unwrap();
        let (bw, bh, again) = decode_png(&back).unwrap();
        assert_eq!((bw, bh), (w, h));
        assert_eq!(again, rgba);
    }

    #[test]
    fn transparency_flattens_onto_white_in_dib() {
        let rgba = vec![0, 0, 0, 0, 255, 0, 0, 255]; // transparent, opaque red
        let png = encode_png(2, 1, &rgba, false).unwrap();
        let dib = png_to_dib(&png).unwrap();
        assert_eq!(&dib[40..48], &[255, 255, 255, 255, 0, 0, 255, 255]); // BGRA: white, red
    }

    #[test]
    fn dib_variants() {
        // 24 bpp, top-down, 3 px wide (row padded to 12 bytes).
        let mut d = vec![0u8; 40];
        d[0..4].copy_from_slice(&40u32.to_le_bytes());
        d[4..8].copy_from_slice(&3i32.to_le_bytes());
        d[8..12].copy_from_slice(&(-2i32).to_le_bytes());
        d[12..14].copy_from_slice(&1u16.to_le_bytes());
        d[14..16].copy_from_slice(&24u16.to_le_bytes());
        d.extend_from_slice(&[0, 0, 255, 0, 255, 0, 255, 0, 0, 0, 0, 0]); // red green blue + pad
        d.extend_from_slice(&[255, 255, 255, 0, 0, 0, 128, 128, 128, 0, 0, 0]);
        let (w, h, px) = decode_png(&dib_to_png(&d).unwrap()).unwrap();
        assert_eq!((w, h), (3, 2));
        assert_eq!(&px[0..12], &[255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255]);
        assert_eq!(&px[12..16], &[255, 255, 255, 255]);

        // 32 bpp V5 with an alpha mask (what Chrome and Firefox write), bottom-up, 1×1.
        let mut v5 = vec![0u8; 124];
        v5[0..4].copy_from_slice(&124u32.to_le_bytes());
        v5[4..8].copy_from_slice(&1i32.to_le_bytes());
        v5[8..12].copy_from_slice(&1i32.to_le_bytes());
        v5[14..16].copy_from_slice(&32u16.to_le_bytes());
        v5[16..20].copy_from_slice(&3u32.to_le_bytes()); // BI_BITFIELDS
        for (i, m) in [0x00FF_0000u32, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000].iter().enumerate() {
            v5[40 + 4 * i..44 + 4 * i].copy_from_slice(&m.to_le_bytes());
        }
        v5.extend_from_slice(&[10, 20, 30, 128]);
        let (_, _, px) = decode_png(&dib_to_png(&v5).unwrap()).unwrap();
        assert_eq!(px, vec![30, 20, 10, 128]);

        // 32 bpp BI_RGB with garbage-free zero alpha: opaque.
        let mut z = d[..40].to_vec();
        z[4..8].copy_from_slice(&1i32.to_le_bytes());
        z[8..12].copy_from_slice(&1i32.to_le_bytes());
        z[14..16].copy_from_slice(&32u16.to_le_bytes());
        z.extend_from_slice(&[1, 2, 3, 0]);
        let (_, _, px) = decode_png(&dib_to_png(&z).unwrap()).unwrap();
        assert_eq!(px, vec![3, 2, 1, 255]);

        assert!(dib_to_png(&[0; 10]).is_err());
    }

    #[test]
    fn trims_clipboard_padding() {
        let png = encode_png(1, 1, &[1, 2, 3, 255], true).unwrap();
        let mut padded = png.clone();
        padded.extend_from_slice(&[0; 13]);
        assert_eq!(trim_png(padded), png);
    }
}
