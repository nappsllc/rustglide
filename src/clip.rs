//! Plain-text clipboard (lifted from Rustshot's export backends).
#[cfg(windows)] pub use win::*;
#[cfg(target_os = "macos")] pub use mac::*;

#[cfg(windows)]
mod win {
use anyhow::{anyhow, Context, Result};
use std::time::Duration;
/// Run `f` with the system clipboard open (retries if another process holds it).
fn with_clipboard<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    use windows::Win32::System::DataExchange::{CloseClipboard, OpenClipboard};
    let mut last = String::new();
    for attempt in 0..6 {
        match unsafe { OpenClipboard(None) } {
            Ok(()) => {
                let r = f();
                let _ = unsafe { CloseClipboard() };
                return r;
            }
            Err(e) => {
                last = e.to_string();
                if attempt < 5 {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }
    Err(anyhow!("open clipboard: {last}"))
}

/// Place one buffer on the open clipboard as `format` (the OS takes ownership).
fn set_clip_data(format: u32, bytes: &[u8]) -> Result<()> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::DataExchange::SetClipboardData;
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    unsafe {
        let hglb = GlobalAlloc(GMEM_MOVEABLE, bytes.len()).context("GlobalAlloc")?;
        let ptr = GlobalLock(hglb);
        if ptr.is_null() {
            return Err(anyhow!("GlobalLock failed"));
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
        let _ = GlobalUnlock(hglb);
        SetClipboardData(format, Some(HANDLE(hglb.0))).context("SetClipboardData")?;
    }
    Ok(())
}

pub fn copy_text_to_clipboard(text: &str) -> Result<()> {
    use windows::Win32::System::DataExchange::EmptyClipboard;
    use windows::Win32::System::Ole::CF_UNICODETEXT;
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes: Vec<u8> = wide.iter().flat_map(|u| u.to_le_bytes()).collect();
    with_clipboard(|| unsafe {
        EmptyClipboard().context("empty clipboard")?;
        set_clip_data(CF_UNICODETEXT.0 as u32, &bytes)
    })
}

/// The clipboard's text (CF_UNICODETEXT), if any.
pub fn clipboard_text() -> Option<String> {
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::DataExchange::{GetClipboardData, IsClipboardFormatAvailable};
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    use windows::Win32::System::Ole::CF_UNICODETEXT;
    let fmt = CF_UNICODETEXT.0 as u32;
    unsafe { IsClipboardFormatAvailable(fmt) }.ok()?;
    with_clipboard(|| unsafe {
        let h = GetClipboardData(fmt).context("GetClipboardData")?;
        let hg = HGLOBAL(h.0);
        let ptr = GlobalLock(hg) as *const u16;
        if ptr.is_null() {
            return Err(anyhow!("GlobalLock failed"));
        }
        let max = GlobalSize(hg) / 2;
        let units = std::slice::from_raw_parts(ptr, max);
        let len = units.iter().position(|&u| u == 0).unwrap_or(max);
        let s = String::from_utf16_lossy(&units[..len]);
        let _ = GlobalUnlock(hg);
        Ok(s)
    })
    .ok()
}

use crate::clipdata::Clip;
use std::path::PathBuf;

fn registered(name: &str) -> u32 {
    use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
    let w: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    unsafe { RegisterClipboardFormatW(windows::core::PCWSTR(w.as_ptr())) }
}

/// The bytes of clipboard format `fmt` (clipboard open).
unsafe fn data_of(fmt: u32) -> Option<Vec<u8>> {
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::DataExchange::GetClipboardData;
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    unsafe {
        let h = GetClipboardData(fmt).ok()?;
        let hg = HGLOBAL(h.0);
        let ptr = GlobalLock(hg) as *const u8;
        if ptr.is_null() {
            return None;
        }
        let v = std::slice::from_raw_parts(ptr, GlobalSize(hg)).to_vec();
        let _ = GlobalUnlock(hg);
        Some(v)
    }
}

fn available(fmt: u32) -> bool {
    use windows::Win32::System::DataExchange::IsClipboardFormatAvailable;
    unsafe { IsClipboardFormatAvailable(fmt) }.is_ok()
}

/// What the clipboard holds: files first, then text, then an image.
pub fn get() -> Option<Clip> {
    use windows::Win32::System::Ole::{CF_DIB, CF_DIBV5, CF_HDROP};
    if available(CF_HDROP.0 as u32) {
        let files = with_clipboard(|| unsafe { Ok(drop_files()) }).ok().unwrap_or_default();
        if !files.is_empty() {
            return Some(Clip::Files(files));
        }
    }
    if let Some(t) = clipboard_text().filter(|t| !t.is_empty()) {
        return Some(Clip::Text(t));
    }
    let png = registered("PNG");
    if available(png)
        && let Ok(Some(b)) = with_clipboard(|| unsafe { Ok(data_of(png)) })
        && b.starts_with(&[0x89, b'P', b'N', b'G'])
    {
        return Some(Clip::Image(b));
    }
    for fmt in [CF_DIBV5.0 as u32, CF_DIB.0 as u32] {
        if available(fmt)
            && let Ok(Some(b)) = with_clipboard(|| unsafe { Ok(data_of(fmt)) })
            && let Some(p) = dib_to_png(&b)
        {
            return Some(Clip::Image(p));
        }
    }
    None
}

unsafe fn drop_files() -> Vec<PathBuf> {
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
    use windows::Win32::System::DataExchange::GetClipboardData;
    use windows::Win32::System::Ole::CF_HDROP;
    unsafe {
        let Ok(h) = GetClipboardData(CF_HDROP.0 as u32) else { return Vec::new() };
        let drop = HDROP(h.0);
        let n = DragQueryFileW(drop, u32::MAX, None);
        let mut out = Vec::new();
        for i in 0..n {
            let len = DragQueryFileW(drop, i, None) as usize;
            let mut buf = vec![0u16; len + 1];
            let got = DragQueryFileW(drop, i, Some(&mut buf)) as usize;
            out.push(PathBuf::from(String::from_utf16_lossy(&buf[..got])));
        }
        out
    }
}

/// A packed DIB (BITMAPINFOHEADER or V5 + pixels; 24/32-bit) as a PNG.
fn dib_to_png(b: &[u8]) -> Option<Vec<u8>> {
    let u32_at = |o: usize| b.get(o..o + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap()));
    let hsize = u32_at(0)? as usize;
    let w = u32_at(4)? as i32;
    let h = u32_at(8)? as i32;
    let bpp = u16::from_le_bytes(b.get(14..16)?.try_into().ok()?);
    let comp = u32_at(16)?;
    let colors = u32_at(32)? as usize;
    if w <= 0 || h == 0 || !(bpp == 24 || bpp == 32) || !(comp == 0 || comp == 3) {
        return None;
    }
    let (w, top_down, hh) = (w as usize, h < 0, h.unsigned_abs() as usize);
    if w * hh > 100_000_000 {
        return None;
    }
    // BI_BITFIELDS with a plain 40-byte header: three masks follow it.
    let masks = if comp == 3 && hsize == 40 { 12 } else { 0 };
    let off = hsize + masks + colors * 4;
    let stride = (w * bpp as usize / 8).div_ceil(4) * 4;
    let px = b.get(off..off + stride * hh)?;
    let mut rgba = vec![0u8; w * hh * 4];
    let mut any_alpha = false;
    for y in 0..hh {
        let sy = if top_down { y } else { hh - 1 - y };
        let row = &px[sy * stride..];
        for x in 0..w {
            let (bl, g, r, a) = if bpp == 32 {
                let p = &row[x * 4..x * 4 + 4];
                (p[0], p[1], p[2], p[3])
            } else {
                let p = &row[x * 3..x * 3 + 3];
                (p[0], p[1], p[2], 255)
            };
            any_alpha |= a != 0;
            rgba[(y * w + x) * 4..][..4].copy_from_slice(&[r, g, bl, a]);
        }
    }
    // Most 32-bit DIBs leave alpha at 0: those are opaque.
    if !any_alpha {
        for p in rgba.chunks_exact_mut(4) {
            p[3] = 255;
        }
    }
    crate::pngfile::encode(w as u32, hh as u32, crate::pngfile::Color::Rgba, &rgba).ok()
}

/// Put an image on the clipboard: as a DIB (every app) and as PNG (keeps
/// transparency in apps that read it).
pub fn set_png(png: &[u8]) -> Result<()> {
    use windows::Win32::System::DataExchange::EmptyClipboard;
    use windows::Win32::System::Ole::CF_DIB;
    let img = crate::pngfile::decode(png).map_err(|e| anyhow!("png: {}", e.0))?;
    let (w, h) = (img.w as usize, img.h as usize);
    let mut dib = Vec::with_capacity(40 + w * h * 4);
    dib.extend_from_slice(&40u32.to_le_bytes());
    dib.extend_from_slice(&(w as i32).to_le_bytes());
    dib.extend_from_slice(&(h as i32).to_le_bytes()); // bottom-up
    dib.extend_from_slice(&1u16.to_le_bytes());
    dib.extend_from_slice(&32u16.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    dib.extend_from_slice(&((w * h * 4) as u32).to_le_bytes());
    dib.extend_from_slice(&[0u8; 16]);
    for y in (0..h).rev() {
        for p in img.rgba[y * w * 4..(y + 1) * w * 4].chunks_exact(4) {
            dib.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
    }
    let png_fmt = registered("PNG");
    with_clipboard(|| unsafe {
        EmptyClipboard().context("empty clipboard")?;
        set_clip_data(CF_DIB.0 as u32, &dib)?;
        set_clip_data(png_fmt, png)
    })
}

/// Put files on the clipboard, as Explorer's Copy does (CF_HDROP).
pub fn set_files(paths: &[PathBuf]) -> Result<()> {
    use windows::Win32::System::DataExchange::EmptyClipboard;
    use windows::Win32::System::Ole::CF_HDROP;
    // DROPFILES: pFiles, pt.x, pt.y, fNC, fWide; then the names.
    let mut b = Vec::new();
    b.extend_from_slice(&20u32.to_le_bytes());
    b.extend_from_slice(&[0u8; 12]);
    b.extend_from_slice(&1u32.to_le_bytes());
    for p in paths {
        for u in p.as_os_str().to_string_lossy().encode_utf16().chain(Some(0)) {
            b.extend_from_slice(&u.to_le_bytes());
        }
    }
    b.extend_from_slice(&0u16.to_le_bytes());
    let effect = registered("Preferred DropEffect");
    with_clipboard(|| unsafe {
        EmptyClipboard().context("empty clipboard")?;
        set_clip_data(CF_HDROP.0 as u32, &b)?;
        set_clip_data(effect, &1u32.to_le_bytes()) // DROPEFFECT_COPY
    })
}

}

#[cfg(target_os = "macos")]
mod mac {
use anyhow::{anyhow, Result};
use crate::wind::{msg0, msg1, msg2, ns_string, objc_cls, objc_sel};
use core::ffi::{c_char, c_void, CStr};

#[link(name = "Foundation", kind = "framework")]
unsafe extern "C" {}

/// Per-call autorelease pool: export can run outside wind's per-pass pool
/// (`wait_upload` copies the URL after `run` has returned).
struct Pool(*mut c_void);

impl Pool {
    fn new() -> Self {
        unsafe {
            let cls = objc_cls(c"NSAutoreleasePool");
            if cls.is_null() {
                return Pool(core::ptr::null_mut());
            }
            Pool(msg0(cls, objc_sel(c"new"))) // alloc + init
        }
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _: () = msg0(self.0, objc_sel(c"drain"));
            }
        }
    }
}

/// Open the system clipboard and clear it; shared by the two copy fns.
fn open_pasteboard() -> Option<*mut c_void> {
    unsafe {
        let cls = objc_cls(c"NSPasteboard");
        if cls.is_null() {
            return None;
        }
        let pb: *mut c_void = msg0(cls, objc_sel(c"generalPasteboard"));
        if pb.is_null() {
            return None;
        }
        let _: i64 = msg0(pb, objc_sel(c"clearContents")); // NSInteger
        Some(pb)
    }
}

pub fn copy_text_to_clipboard(text: &str) -> Result<()> {
    let _pool = Pool::new();
    let pb = open_pasteboard()
        .ok_or_else(|| anyhow!("failed to reach the system pasteboard"))?;
    unsafe {
        let ok: i8 = msg2(
            pb,
            objc_sel(c"setString:forType:"),
            ns_string(text),
            ns_string("public.utf8-plain-text"),
        );
        if ok == 0 {
            return Err(anyhow!("pasteboard rejected text"));
        }
    }
    Ok(())
}

/// The pasteboard's plain text, if any.
pub fn clipboard_text() -> Option<String> {
    let _pool = Pool::new();
    unsafe {
        let cls = objc_cls(c"NSPasteboard");
        if cls.is_null() {
            return None;
        }
        let pb: *mut c_void = msg0(cls, objc_sel(c"generalPasteboard"));
        if pb.is_null() {
            return None;
        }
        let s: *mut c_void = msg1(pb, objc_sel(c"stringForType:"), ns_string("public.utf8-plain-text"));
        if s.is_null() {
            return None;
        }
        let p: *const c_char = msg0(s, objc_sel(c"UTF8String"));
        (!p.is_null()).then(|| CStr::from_ptr(p).to_string_lossy().into_owned())
    }
}


use crate::clipdata::Clip;
use crate::macos_objc as oc;
use std::path::PathBuf;

unsafe fn general() -> Option<*mut c_void> {
    unsafe {
        let cls = objc_cls(c"NSPasteboard");
        if cls.is_null() {
            return None;
        }
        let pb: *mut c_void = msg0(cls, objc_sel(c"generalPasteboard"));
        (!pb.is_null()).then_some(pb)
    }
}

unsafe fn nsdata_vec(d: *mut c_void) -> Option<Vec<u8>> {
    unsafe {
        if d.is_null() {
            return None;
        }
        let n: usize = msg0(d, objc_sel(c"length"));
        let p: *const u8 = msg0(d, objc_sel(c"bytes"));
        (!p.is_null() && n > 0).then(|| std::slice::from_raw_parts(p, n).to_vec())
    }
}

unsafe fn nsdata(b: &[u8]) -> *mut c_void {
    unsafe { msg2(objc_cls(c"NSData"), objc_sel(c"dataWithBytes:length:"), b.as_ptr(), b.len()) }
}

/// What the pasteboard holds: files first, then text, then an image.
pub fn get() -> Option<Clip> {
    let _pool = Pool::new();
    unsafe {
        let pb = general()?;
        // File URLs (Finder's Copy).
        let classes = oc::array(&[objc_cls(c"NSURL")]);
        let opts = oc::dict(&[(ns_string("NSPasteboardURLReadingFileURLsOnlyKey"), oc::num_bool(true))]);
        let urls: *mut c_void = msg2(pb, objc_sel(c"readObjectsForClasses:options:"), classes, opts);
        let files: Vec<PathBuf> = oc::items(urls)
            .into_iter()
            .filter_map(|u| {
                let p: *mut c_void = msg0(u, objc_sel(c"path"));
                (!p.is_null()).then(|| PathBuf::from(oc::string_of(p)))
            })
            .collect();
        if !files.is_empty() {
            return Some(Clip::Files(files));
        }
        if let Some(t) = clipboard_text().filter(|t| !t.is_empty()) {
            return Some(Clip::Text(t));
        }
        if let Some(png) = nsdata_vec(msg1(pb, objc_sel(c"dataForType:"), ns_string("public.png"))) {
            return Some(Clip::Image(png));
        }
        // TIFF (what most Mac apps copy) re-encoded as PNG.
        let tiff: *mut c_void = msg1(pb, objc_sel(c"dataForType:"), ns_string("public.tiff"));
        if !tiff.is_null() {
            let rep: *mut c_void = msg1(objc_cls(c"NSBitmapImageRep"), objc_sel(c"imageRepWithData:"), tiff);
            if !rep.is_null() {
                // NSBitmapImageFileTypePNG = 4.
                let png: *mut c_void = msg2(rep, objc_sel(c"representationUsingType:properties:"), 4usize, oc::dict(&[]));
                if let Some(p) = nsdata_vec(png) {
                    return Some(Clip::Image(p));
                }
            }
        }
        None
    }
}

/// Put an image on the pasteboard, as PNG and TIFF.
pub fn set_png(png: &[u8]) -> Result<()> {
    let _pool = Pool::new();
    let pb = open_pasteboard().ok_or_else(|| anyhow!("failed to reach the system pasteboard"))?;
    unsafe {
        let data = nsdata(png);
        let ok: i8 = msg2(pb, objc_sel(c"setData:forType:"), data, ns_string("public.png"));
        let img: *mut c_void = msg0(objc_cls(c"NSImage"), objc_sel(c"alloc"));
        let img: *mut c_void = msg1(img, objc_sel(c"initWithData:"), data);
        if !img.is_null() {
            let tiff: *mut c_void = msg0(img, objc_sel(c"TIFFRepresentation"));
            if !tiff.is_null() {
                let _: i8 = msg2(pb, objc_sel(c"setData:forType:"), tiff, ns_string("public.tiff"));
            }
            let _: () = msg0(img, objc_sel(c"release"));
        }
        if ok == 0 {
            return Err(anyhow!("pasteboard rejected the image"));
        }
    }
    Ok(())
}

/// Put files on the pasteboard, as Finder's Copy does.
pub fn set_files(paths: &[PathBuf]) -> Result<()> {
    let _pool = Pool::new();
    let pb = open_pasteboard().ok_or_else(|| anyhow!("failed to reach the system pasteboard"))?;
    unsafe {
        let urls: Vec<*mut c_void> = paths
            .iter()
            .map(|p| msg1(objc_cls(c"NSURL"), objc_sel(c"fileURLWithPath:"), ns_string(&p.to_string_lossy())))
            .collect();
        let ok: i8 = msg1(pb, objc_sel(c"writeObjects:"), oc::array(&urls));
        if ok == 0 {
            return Err(anyhow!("pasteboard rejected the files"));
        }
    }
    Ok(())
}

}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn copy_text_to_clipboard(_: &str) -> anyhow::Result<()> {
    Ok(())
}
#[cfg(not(any(windows, target_os = "macos")))]
pub fn clipboard_text() -> Option<String> {
    None
}
