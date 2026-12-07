//! Windows: low-level mouse and keyboard hooks (capture and swallow on the
//! main machine), `SendInput` (replay on a controlled machine), the
//! display list, and hiding the pointer while it is away.
//!
//! The hooks run on their own thread with nothing but a message loop, so
//! they answer within microseconds and Windows never drops them for being
//! slow (`LowLevelHooksTimeout`). Events we inject ourselves carry
//! [`MAGIC`] and are never captured back.

use crate::engine::{Engine, Platform};
use crate::keys;
use crate::proto::{Button, Display};
use std::sync::{Arc, Mutex, OnceLock};
use windows::Win32::Foundation::{LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::BOOL;

/// `dwExtraInfo` of every event Rustglide injects.
const MAGIC: usize = 0x5247_4C44; // "RGLD"

static ENGINE: OnceLock<Arc<Mutex<Engine>>> = OnceLock::new();

pub fn displays() -> Vec<Display> {
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        let out = unsafe { &mut *(data.0 as *mut Vec<Display>) };
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(m, &mut mi as *mut _ as *mut _) }.as_bool() {
            let r = mi.monitorInfo.rcMonitor;
            let n = mi.szDevice.iter().position(|&c| c == 0).unwrap_or(mi.szDevice.len());
            out.push(Display {
                x: r.left,
                y: r.top,
                w: (r.right - r.left).max(1) as u32,
                h: (r.bottom - r.top).max(1) as u32,
                primary: mi.monitorInfo.dwFlags & 1 != 0,
                name: String::from_utf16_lossy(&mi.szDevice[..n]).trim_start_matches("\\\\.\\").to_string(),
            });
        }
        BOOL(1)
    }
    let mut v: Vec<Display> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut v as *mut _ as isize));
    }
    // Stable order: left to right, top to bottom.
    v.sort_by_key(|d| (d.x, d.y));
    v
}

pub fn dpi_aware() {
    use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

// --- capture ------------------------------------------------------------------

/// Install the hooks on a thread of their own; every event goes to `e`.
pub fn start_capture(e: Arc<Mutex<Engine>>) {
    let _ = ENGINE.set(e);
    std::thread::Builder::new()
        .name("rglide-hooks".into())
        .spawn(|| unsafe {
            use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL};
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
            let m = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), None, 0);
            let k = SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_proc), None, 0);
            if m.is_err() || k.is_err() {
                eprintln!("rustglide: could not install input hooks");
            }
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        })
        .ok();
}

fn with_engine(f: impl FnOnce(&mut Engine) -> bool) -> bool {
    match ENGINE.get() {
        Some(e) => match e.lock() {
            Ok(mut g) => f(&mut g),
            Err(_) => false,
        },
        None => false,
    }
}

unsafe extern "system" fn mouse_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let h = unsafe { &*(lp.0 as *const MSLLHOOKSTRUCT) };
        if h.dwExtraInfo != MAGIC {
            let hi = (h.mouseData >> 16) as u16;
            let eat = with_engine(|e| match wp.0 as u32 {
                WM_MOUSEMOVE => e.on_local_move(h.pt.x, h.pt.y, None),
                WM_LBUTTONDOWN => e.on_local_button(Button::Left, true),
                WM_LBUTTONUP => e.on_local_button(Button::Left, false),
                WM_RBUTTONDOWN => e.on_local_button(Button::Right, true),
                WM_RBUTTONUP => e.on_local_button(Button::Right, false),
                WM_MBUTTONDOWN => e.on_local_button(Button::Middle, true),
                WM_MBUTTONUP => e.on_local_button(Button::Middle, false),
                WM_XBUTTONDOWN | WM_XBUTTONUP => {
                    let b = if hi == 1 { Button::Back } else { Button::Forward };
                    e.on_local_button(b, wp.0 as u32 == WM_XBUTTONDOWN)
                }
                WM_MOUSEWHEEL => e.on_local_wheel(0, hi as i16 as i32),
                WM_MOUSEHWHEEL => e.on_local_wheel(hi as i16 as i32, 0),
                _ => false,
            });
            if eat {
                return LRESULT(1);
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

fn usage_of(vk: u32, scan: u32, extended: bool) -> Option<u16> {
    let by_vk = match vk {
        0x13 => Some(keys::PAUSE),
        0xB3 => Some(keys::MEDIA_PLAY),
        0xB0 => Some(keys::MEDIA_NEXT),
        0xB1 => Some(keys::MEDIA_PREV),
        0xB2 => Some(keys::MEDIA_STOP),
        0xAD => Some(0x7F),
        0xAE => Some(0x81),
        0xAF => Some(0x80),
        0x90 => Some(keys::NUM_LOCK),
        _ => None,
    };
    if by_vk.is_some() {
        return by_vk;
    }
    let mut scan = scan as u16;
    let mut ext = extended;
    if scan == 0 {
        let v = unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC_EX) };
        scan = (v & 0xFF) as u16;
        ext = v & 0xFF00 == 0xE000;
    }
    keys::from_win(scan, ext)
}

unsafe extern "system" fn key_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let h = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        if h.dwExtraInfo != MAGIC {
            let up = h.flags.0 & LLKHF_UP.0 != 0;
            let ext = h.flags.0 & LLKHF_EXTENDED.0 != 0;
            if let Some(u) = usage_of(h.vkCode, h.scanCode, ext)
                && with_engine(|e| e.on_local_key(u, !up))
            {
                return LRESULT(1);
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

// --- the engine's hands --------------------------------------------------------------

pub struct Win {
    hidden: bool,
}

impl Win {
    pub fn new() -> Win {
        // A crash while the pointer was away would leave it invisible.
        restore_cursors();
        Win { hidden: false }
    }
}

fn restore_cursors() {
    unsafe {
        let _ = SystemParametersInfoW(SPI_SETCURSORS, 0, None, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }
}

fn send(inputs: &[INPUT]) {
    unsafe {
        SendInput(inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

fn mouse(dx: i32, dy: i32, data: u32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data, dwFlags: flags, time: 0, dwExtraInfo: MAGIC } },
    }
}

fn key(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: MAGIC } },
    }
}

impl Platform for Win {
    fn cursor(&mut self) -> (i32, i32) {
        let mut p = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut p);
        }
        (p.x, p.y)
    }

    fn warp(&mut self, x: i32, y: i32) {
        unsafe {
            let _ = SetCursorPos(x, y);
        }
    }

    fn hide(&mut self) {
        if self.hidden {
            return;
        }
        self.hidden = true;
        // Every system cursor becomes a blank one until `show`.
        let and = [0xFFu8; 128];
        let xor = [0u8; 128];
        const IDS: [u32; 14] = [32512, 32513, 32514, 32515, 32516, 32642, 32643, 32644, 32645, 32646, 32648, 32649, 32650, 32651];
        for id in IDS {
            unsafe {
                if let Ok(c) = CreateCursor(None, 0, 0, 32, 32, and.as_ptr().cast(), xor.as_ptr().cast()) {
                    let _ = SetSystemCursor(c, SYSTEM_CURSOR_ID(id));
                }
            }
        }
    }

    fn show(&mut self) {
        if self.hidden {
            self.hidden = false;
            restore_cursors();
        }
    }

    fn inject_move(&mut self, x: i32, y: i32) {
        // Absolute on the virtual desktop (0..65535 across all screens).
        let (vx, vy, vw, vh) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN).max(2),
                GetSystemMetrics(SM_CYVIRTUALSCREEN).max(2),
            )
        };
        let nx = (((x - vx) as i64 * 65535 + (vw as i64 - 1) / 2) / (vw as i64 - 1)) as i32;
        let ny = (((y - vy) as i64 * 65535 + (vh as i64 - 1) / 2) / (vh as i64 - 1)) as i32;
        send(&[mouse(nx, ny, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK)]);
    }

    fn inject_button(&mut self, b: Button, down: bool) {
        let (f, data) = match (b, down) {
            (Button::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
            (Button::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
            (Button::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
            (Button::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
            (Button::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
            (Button::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
            (Button::Back, true) => (MOUSEEVENTF_XDOWN, 1),
            (Button::Back, false) => (MOUSEEVENTF_XUP, 1),
            (Button::Forward, true) => (MOUSEEVENTF_XDOWN, 2),
            (Button::Forward, false) => (MOUSEEVENTF_XUP, 2),
        };
        send(&[mouse(0, 0, data, f)]);
    }

    fn inject_wheel(&mut self, dx: i32, dy: i32) {
        if dy != 0 {
            send(&[mouse(0, 0, dy as u32, MOUSEEVENTF_WHEEL)]);
        }
        if dx != 0 {
            send(&[mouse(0, 0, dx as u32, MOUSEEVENTF_HWHEEL)]);
        }
    }

    fn inject_key(&mut self, usage: u16, down: bool) {
        let up = if down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP };
        let by_vk = match usage {
            keys::PAUSE => Some(0x13),
            keys::MEDIA_PLAY => Some(0xB3),
            keys::MEDIA_NEXT => Some(0xB0),
            keys::MEDIA_PREV => Some(0xB1),
            keys::MEDIA_STOP => Some(0xB2),
            0x7F => Some(0xAD),
            0x81 => Some(0xAE),
            0x80 => Some(0xAF),
            _ => None,
        };
        if let Some(vk) = by_vk {
            let ext = if vk == 0x13 { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_EXTENDEDKEY };
            send(&[key(vk, 0, ext | up)]);
            return;
        }
        if let Some((scan, ext)) = keys::to_win(usage) {
            let e = if ext { KEYEVENTF_EXTENDEDKEY } else { KEYBD_EVENT_FLAGS(0) };
            send(&[key(0, scan, KEYEVENTF_SCANCODE | e | up)]);
        }
    }
}

/// Start at login (Run key) on or off.
pub fn set_autostart(on: bool) -> bool {
    use windows::Win32::System::Registry::*;
    use windows::core::{HSTRING, w};
    let Ok(exe) = std::env::current_exe() else { return false };
    unsafe {
        let mut k = HKEY::default();
        if RegCreateKeyW(HKEY_CURRENT_USER, w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"), &mut k).is_err() {
            return false;
        }
        let ok = if on {
            let v: Vec<u16> = format!("\"{}\" --hidden", exe.display()).encode_utf16().chain([0]).collect();
            let bytes = std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 2);
            RegSetValueExW(k, &HSTRING::from("Rustglide"), None, REG_SZ, Some(bytes)).is_ok()
        } else {
            let _ = RegDeleteValueW(k, &HSTRING::from("Rustglide"));
            true
        };
        let _ = RegCloseKey(k);
        ok
    }
}

pub fn autostart_enabled() -> bool {
    use windows::Win32::System::Registry::*;
    use windows::core::{HSTRING, w};
    unsafe { RegGetValueW(HKEY_CURRENT_USER, w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"), &HSTRING::from("Rustglide"), RRF_RT_REG_SZ, None, None, None).is_ok() }
}
