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

}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn copy_text_to_clipboard(_: &str) -> anyhow::Result<()> {
    Ok(())
}
#[cfg(not(any(windows, target_os = "macos")))]
pub fn clipboard_text() -> Option<String> {
    None
}
