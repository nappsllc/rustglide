//! Windows notification-area icon. It lives on its own thread with a hidden
//! top-level window (message-only windows get no `TaskbarCreated` broadcast
//! and cannot take the foreground to dismiss the menu). Picked items go to
//! `tray::push`; the settings window's timer acts on them.
//!
//! Classic callback semantics: `lParam` of `WM_TRAYICON` is the mouse message.

use crate::tray::{self, Action, Item};
use std::sync::Mutex;
use std::sync::OnceLock;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const WM_TRAYICON: u32 = WM_APP + 1;
/// Posted by `refresh`: wParam = 1 when the icon (not only the tip) changed.
const WM_TRAY_STATE: u32 = WM_APP + 2;
const ICON_ID: u32 = 1;

/// The tray window (as isize; 0 = none).
static HWND_: Mutex<isize> = Mutex::new(0);
/// The current HICON (as usize; 0 = none).
static ICON: Mutex<usize> = Mutex::new(0);

fn taskbar_created() -> u32 {
    static MSG: OnceLock<u32> = OnceLock::new();
    *MSG.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) })
}

fn tray_hwnd() -> Option<HWND> {
    let h = *HWND_.lock().unwrap_or_else(|e| e.into_inner());
    (h != 0).then(|| HWND(h as *mut _))
}

pub fn start() {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("tray".into())
        .spawn(move || unsafe {
            let hinst = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
            let class = w!("SmoothKVMTray");
            let wc = WNDCLASSW { lpfnWndProc: Some(proc_), hInstance: hinst.into(), lpszClassName: class, ..Default::default() };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                w!("SmoothKVM tray"),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinst.into()),
                None,
            );
            let Ok(hwnd) = hwnd else {
                let _ = tx.send(());
                return;
            };
            *HWND_.lock().unwrap_or_else(|e| e.into_inner()) = hwnd.0 as isize;
            let _ = taskbar_created();
            add_icon(hwnd);
            let _ = tx.send(());
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        })
        .ok();
    // The icon is up before the settings window opens.
    let _ = rx.recv_timeout(std::time::Duration::from_secs(2));
}

pub fn stop() {
    let Some(h) = tray_hwnd() else { return };
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &base_data(h));
        let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

pub fn refresh(icon: bool) {
    if let Some(h) = tray_hwnd() {
        unsafe {
            let _ = PostMessageW(Some(h), WM_TRAY_STATE, WPARAM(icon as usize), LPARAM(0));
        }
    }
}

fn copy_wide<const N: usize>(dst: &mut [u16; N], s: &str) {
    let mut i = 0;
    for c in s.encode_utf16().take(N - 1) {
        dst[i] = c;
        i += 1;
    }
    dst[i] = 0;
}

fn base_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: ICON_ID, ..Default::default() }
}

/// The icon at the tray size for `hwnd`'s DPI, as a new HICON.
fn build_icon(hwnd: HWND) -> Option<HICON> {
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow, GetSystemMetricsForDpi};
    unsafe {
        let mut dpi = GetDpiForWindow(hwnd);
        if dpi == 0 {
            dpi = GetDpiForSystem();
        }
        let size = GetSystemMetricsForDpi(SM_CXSMICON, dpi.max(96)).max(16) as u32;
        let rgba = tray::icon_rgba(size, tray::state().1, false);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size as i32,
                biHeight: -(size as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let color = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        if bits.is_null() {
            let _ = DeleteObject(color.into());
            return None;
        }
        let dst = std::slice::from_raw_parts_mut(bits.cast::<u8>(), rgba.len());
        for (d, s) in dst.chunks_exact_mut(4).zip(rgba.chunks_exact(4)) {
            d.copy_from_slice(&[s[2], s[1], s[0], s[3]]);
        }
        let mask_bytes = vec![0u8; (size as usize).div_ceil(16) * 2 * size as usize];
        let mask = CreateBitmap(size as i32, size as i32, 1, 1, Some(mask_bytes.as_ptr().cast()));
        let info = ICONINFO { fIcon: true.into(), xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&info).ok();
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        icon
    }
}

/// Re-render the icon; returns the new one (the old one is destroyed).
fn new_icon(hwnd: HWND) -> HICON {
    let icon = build_icon(hwnd).unwrap_or_else(|| unsafe { LoadIconW(None, IDI_APPLICATION).unwrap_or_default() });
    let old = std::mem::replace(&mut *ICON.lock().unwrap_or_else(|e| e.into_inner()), icon.0 as usize);
    if old != 0 {
        unsafe {
            let _ = DestroyIcon(HICON(old as *mut _));
        }
    }
    icon
}

fn add_icon(hwnd: HWND) {
    unsafe {
        let mut nid = base_data(hwnd);
        nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        nid.uCallbackMessage = WM_TRAYICON;
        nid.hIcon = new_icon(hwnd);
        copy_wide(&mut nid.szTip, &tray::tip());
        if !Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
            eprintln!("SmoothKVM: could not add the notification-area icon");
        }
    }
}

fn update(hwnd: HWND, icon: bool) {
    unsafe {
        let mut nid = base_data(hwnd);
        nid.uFlags = NIF_TIP;
        copy_wide(&mut nid.szTip, &tray::tip());
        if icon {
            nid.uFlags |= NIF_ICON;
            nid.hIcon = new_icon(hwnd);
        }
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn show_menu(hwnd: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        for (i, item) in tray::MENU.iter().enumerate() {
            match item {
                Item::Separator => {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                }
                _ => {
                    let flags = if *item == Item::Status { MF_STRING | MF_GRAYED } else { MF_STRING };
                    let label: Vec<u16> = item.label().encode_utf16().chain(Some(0)).collect();
                    let _ = AppendMenuW(menu, flags, i + 1, PCWSTR(label.as_ptr()));
                }
            }
        }
        let _ = SetMenuDefaultItem(menu, 3, 0); // "Open SmoothKVM" in bold
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        // Required so the menu dismisses when the user clicks elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, Some(0), hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        if cmd.0 > 0
            && let Some(Item::Do(a)) = tray::MENU.get(cmd.0 as usize - 1)
        {
            tray::push(*a);
        }
    }
}

unsafe extern "system" fn proc_(hwnd: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match m {
        WM_TRAY_STATE => update(hwnd, wp.0 != 0),
        WM_DPICHANGED => update(hwnd, true),
        WM_TRAYICON => match lp.0 as u32 {
            WM_LBUTTONUP => tray::push(Action::Open),
            WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(hwnd),
            _ => {}
        },
        WM_CLOSE => unsafe {
            let _ = DestroyWindow(hwnd);
        },
        WM_DESTROY => unsafe {
            *HWND_.lock().unwrap_or_else(|e| e.into_inner()) = 0;
            PostQuitMessage(0);
        },
        // Explorer restarted: the notification area was recreated.
        _ if m == taskbar_created() => add_icon(hwnd),
        _ => return unsafe { DefWindowProcW(hwnd, m, wp, lp) },
    }
    LRESULT(0)
}
