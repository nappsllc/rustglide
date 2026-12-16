//! Win32 window implementation: the overlay and the decorated `run_window`
//! (class registration, message pumps, input event delivery) and
//! framebuffer presentation (StretchDIBits).

use super::*;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    GetLastError, ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CombineRgn, CreateRectRgn, DeleteObject, EndPaint, GetMonitorInfoW, GetRegionData,
    GetUpdateRgn, InvalidateRect, InvalidateRgn, MonitorFromPoint, SetRectRgn, ScreenToClient, StretchDIBits, UpdateWindow,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    PAINTSTRUCT, RGNDATA, RGNDATAHEADER, RGN_OR, SRCCOPY,
};
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForMonitor, GetDpiForWindow, SetThreadDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::*;

/// The system cursor for `c`; `None`: no pointer (`Cursor::Hidden`).
fn cursor_id(c: Cursor) -> Option<PCWSTR> {
    Some(match c {
        Cursor::Arrow => IDC_ARROW,
        Cursor::Cross => IDC_CROSS,
        Cursor::IBeam => IDC_IBEAM,
        Cursor::SizeNS => IDC_SIZENS,
        Cursor::SizeWE => IDC_SIZEWE,
        Cursor::SizeNWSE => IDC_SIZENWSE,
        Cursor::SizeNESW => IDC_SIZENESW,
        Cursor::Move => IDC_SIZEALL,
        Cursor::Hidden => return None,
    })
}

/// Show cursor `c` (the pointer is over our window or we capture it):
/// `SetCursor(NULL)` hides it until a window sets one again.
unsafe fn apply_cursor(c: Cursor) {
    unsafe {
        match cursor_id(c) {
            None => {
                let _ = SetCursor(None);
            }
            Some(id) => {
                if let Ok(h) = LoadCursorW(None, id) {
                    let _ = SetCursor(Some(h));
                }
            }
        }
    }
}

/// The pointer is hidden (ours, see `Cursor::Hidden`): the arrow again,
/// before our window goes (hiding or destroying it does not ask the one
/// under the pointer for its cursor until the pointer moves).
fn show_pointer() {
    unsafe {
        if GetCursor().is_invalid() {
            apply_cursor(Cursor::Arrow);
        }
    }
}

static CLASS_REGISTERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

unsafe fn module_handle() -> windows::core::Result<*mut core::ffi::c_void> {
    unsafe {
        GetModuleHandleW(PCWSTR(core::ptr::null()))
            .map(|h| h.0)
    }
}

/// RegisterClassExW succeeded, or the class exists already (another thread
/// won the race): either way the class is usable.
unsafe fn class_ok(atom: u16) -> bool {
    atom != 0 || unsafe { GetLastError() } == ERROR_CLASS_ALREADY_EXISTS
}

unsafe fn register_class() {
    // Only a success is remembered: a failed registration is retried by
    // the next call.
    if CLASS_REGISTERED.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    unsafe {
        let h = module_handle().unwrap_or(core::ptr::null_mut());
        let mut wc: WNDCLASSEXW = std::mem::zeroed();
        wc.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
        wc.style = CS_HREDRAW | CS_VREDRAW;
        wc.lpfnWndProc = Some(wndproc);
        wc.hInstance = HINSTANCE(h);
        wc.hCursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        wc.lpszClassName = w!("rustshot_overlay");
        if class_ok(RegisterClassExW(&wc)) {
            CLASS_REGISTERED.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

unsafe fn x_of(lp: LPARAM) -> i32 {
    (lp.0 & 0xffff) as u16 as i16 as i32
}

unsafe fn y_of(lp: LPARAM) -> i32 {
    ((lp.0 >> 16) & 0xffff) as u16 as i16 as i32
}

/// Ask for a repaint of the window's client area.
pub fn invalidate(hwnd: HWND) {
    // A null handle would invalidate every window on the desktop.
    if hwnd.is_invalid() {
        return;
    }
    crate::perf::invalidated();
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// Invalidate rects `[x0, y0, x1, y1]` of the client area (no erase).
///
/// One InvalidateRgn of their union: a single InvalidateRect took 30 to
/// 400 us on a 5120x1440 overlay, so a dozen per mouse move at 1 kHz kept
/// the thread busy with moves (four per paint) and starved WM_PAINT.
pub fn invalidate_rects(hwnd: HWND, rects: &[[i32; 4]]) {
    if hwnd.is_invalid() || rects.is_empty() {
        return;
    }
    let _p = crate::perf::span(crate::perf::K::Inval);
    crate::perf::invalidated();
    let rc = |r: &[i32; 4]| RECT { left: r[0], top: r[1], right: r[2], bottom: r[3] };
    unsafe {
        if let [r] = rects {
            let _ = InvalidateRect(Some(hwnd), Some(&rc(r)), false);
            return;
        }
        let all = CreateRectRgn(rects[0][0], rects[0][1], rects[0][2], rects[0][3]);
        let one = CreateRectRgn(0, 0, 0, 0);
        if all.is_invalid() || one.is_invalid() {
            // Out of GDI handles: rect by rect.
            for r in rects {
                let _ = InvalidateRect(Some(hwnd), Some(&rc(r)), false);
            }
        } else {
            for r in &rects[1..] {
                let _ = SetRectRgn(one, r[0], r[1], r[2], r[3]);
                CombineRgn(Some(all), Some(all), Some(one), RGN_OR);
            }
            let _ = InvalidateRgn(hwnd, Some(all), false);
        }
        for g in [one, all] {
            if !g.is_invalid() {
                let _ = DeleteObject(g.into());
            }
        }
    }
}

/// The update region as rects (before `BeginPaint` validates it). A
/// region of many pieces (a drag's bands: the crosshair's full-height
/// line crosses every one) is coalesced into a few rects covering it,
/// never its bounding box (that would repaint the whole overlay).
unsafe fn update_rects(hwnd: HWND) -> Vec<[i32; 4]> {
    unsafe {
        let rgn = CreateRectRgn(0, 0, 0, 0);
        // 0 = ERROR, 1 = NULLREGION: nothing to read.
        let out = if GetUpdateRgn(hwnd, rgn, false).0 > 1 { region_rects(rgn) } else { Vec::new() };
        let _ = DeleteObject(rgn.into());
        coalesce(out, MAX_PAINT_RECTS)
    }
}

/// Tests and benches: `rects` invalidated as one region (as
/// [`invalidate_rects`] does) and read back as a paint would get them.
#[cfg(test)]
pub fn paint_rects_for(rects: &[[i32; 4]]) -> Vec<[i32; 4]> {
    if rects.is_empty() {
        return Vec::new();
    }
    unsafe {
        let all = CreateRectRgn(rects[0][0], rects[0][1], rects[0][2], rects[0][3]);
        let one = CreateRectRgn(0, 0, 0, 0);
        for r in &rects[1..] {
            let _ = SetRectRgn(one, r[0], r[1], r[2], r[3]);
            CombineRgn(Some(all), Some(all), Some(one), RGN_OR);
        }
        let out = region_rects(all);
        let _ = DeleteObject(one.into());
        let _ = DeleteObject(all.into());
        coalesce(out, MAX_PAINT_RECTS)
    }
}

/// The most rects a paint takes (more are coalesced).
const MAX_PAINT_RECTS: usize = 32;

/// The rects of region `rgn` (Windows' y-banded form).
unsafe fn region_rects(rgn: windows::Win32::Graphics::Gdi::HRGN) -> Vec<[i32; 4]> {
    unsafe {
        let mut out = Vec::new();
        let n = GetRegionData(rgn, 0, None);
        if n as usize >= std::mem::size_of::<RGNDATAHEADER>() {
            // u64 storage keeps the RECTs after the header aligned.
            let mut buf = vec![0u64; (n as usize).div_ceil(8)];
            let data = buf.as_mut_ptr() as *mut RGNDATA;
            if GetRegionData(rgn, n, Some(data)) != 0 {
                let hdr = &(*data).rdh;
                let rects = std::slice::from_raw_parts((*data).Buffer.as_ptr() as *const RECT, hdr.nCount as usize);
                out.extend(rects.iter().map(|r| [r.left, r.top, r.right, r.bottom]));
            }
        }
        out
    }
}

/// `rects` (disjoint, y-banded) as at most `max` rects covering them:
/// first the bands of one column joined top to bottom (same left and
/// right, touching), then the pair whose union adds the least area merged,
/// until few enough are left.
fn coalesce(rects: Vec<[i32; 4]>, max: usize) -> Vec<[i32; 4]> {
    if rects.len() <= max {
        return rects;
    }
    let mut v: Vec<[i32; 4]> = Vec::with_capacity(rects.len());
    let mut sorted = rects;
    crate::sort::by_key(&mut sorted, |r| (r[0], r[2], r[1]));
    for r in sorted {
        match v.last_mut() {
            Some(l) if l[0] == r[0] && l[2] == r[2] && l[3] == r[1] => l[3] = r[3],
            _ => v.push(r),
        }
    }
    let area = |r: &[i32; 4]| (r[2] - r[0]) as i64 * (r[3] - r[1]) as i64;
    let union = |a: &[i32; 4], b: &[i32; 4]| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])];
    while v.len() > max {
        let mut best = (i64::MAX, 0, 1);
        for i in 0..v.len() {
            for j in i + 1..v.len() {
                let cost = area(&union(&v[i], &v[j])) - area(&v[i]) - area(&v[j]);
                if cost < best.0 {
                    best = (cost, i, j);
                }
            }
        }
        let (_, i, j) = best;
        let u = union(&v[i], &v[j]);
        v.swap_remove(j);
        v[i] = u;
    }
    v
}

// --- the overlay's pointer moves: one frame per display refresh ---------
//
// A mouse reporting at 1-8 kHz sends a move far more often than the
// display shows a frame (60-240 Hz), and input outranks WM_PAINT in the
// queue: handled (and painted) one by one, the moves kept the thread busy
// and the paint waited behind them, so the loupe and crosshair trailed the
// pointer. The overlay's WM_MOUSEMOVE now only notes where the pointer
// is; the loop draws that, once per refresh, late in it (the freshest
// position, done before the compositor takes the frame). Any other input
// (a press, a key) first takes the noted move, so its order is kept.
//
// Drawing needs only the newest position, but a stroke, the lasso or the
// ruler needs every one the pointer passed: each move's position is
// kept (`TRAIL`), with the positions the system coalesced away between
// two WM_MOUSEMOVEs (a busy frame) taken back from its move history
// (GetMouseMovePointsEx), and the driver gets them in order as
// `Ev::Trail` before the newest as `Ev::Move`; still one paint.

/// Sent to the overlay by its loop: handle the noted move and paint now.
const WM_APP_MOVE: u32 = WM_APP + 0x31;

/// The overlay's noted move: its window, where, and the times of the
/// oldest and newest move behind it (`perf`).
#[derive(Clone, Copy)]
struct Noted {
    hwnd: isize,
    x: i32,
    y: i32,
    times: Option<(std::time::Instant, std::time::Instant)>,
}

/// The positions kept for one frame at most: past it (a frame stalled for
/// seconds) the newest replaces the last one kept.
const TRAIL_MAX: usize = 8192;

thread_local! {
    static NOTED: std::cell::Cell<Option<Noted>> = const { std::cell::Cell::new(None) };
    static PACER: std::cell::RefCell<Pacer> = const { std::cell::RefCell::new(Pacer::new()) };
    /// Every position (client px) since the noted move was last taken,
    /// oldest first; the last is the noted one.
    static TRAIL: std::cell::RefCell<Vec<(i32, i32)>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The last move or press: its window, screen position and message
    /// time (where the next move's gap in the history starts).
    static LAST_AT: std::cell::Cell<Option<(isize, i32, i32, u32)>> = const { std::cell::Cell::new(None) };
}

/// Note a move to `(x, y)` (at `t`, see `perf::move_time`), after the
/// positions `gap` it passed since the last one (oldest first).
fn note_move(hwnd: HWND, gap: &[(i32, i32)], x: i32, y: i32, t: Option<std::time::Instant>) {
    let prev = NOTED.get().filter(|n| n.hwnd == hwnd.0 as isize);
    let times = match (prev.and_then(|p| p.times), t) {
        (Some((first, _)), Some(t)) => Some((first, t)),
        (None, Some(t)) => Some((t, t)),
        (old, None) => old,
    };
    TRAIL.with_borrow_mut(|tr| {
        // Another window's positions are not this one's.
        if prev.is_none() {
            tr.clear();
        }
        for &p in gap.iter().chain(std::iter::once(&(x, y))) {
            if tr.len() < TRAIL_MAX {
                tr.push(p);
            } else if let Some(l) = tr.last_mut() {
                *l = p;
            }
        }
    });
    NOTED.set(Some(Noted { hwnd: hwnd.0 as isize, x, y, times }));
}

/// Hand the noted move of `hwnd` (if any) to the driver: the positions
/// passed on the way in order (`Ev::Trail`), then the newest (`Ev::Move`);
/// true when there was one.
unsafe fn take_move(hwnd: HWND, drv: &mut dyn Driver) -> bool {
    let Some(n) = NOTED.get().filter(|n| n.hwnd == hwnd.0 as isize) else { return false };
    NOTED.set(None);
    let trail = TRAIL.take();
    let _m = crate::perf::mouse_move(n.times);
    for &(x, y) in &trail[..trail.len().saturating_sub(1)] {
        drv.on_event(Ev::Trail { x, y });
    }
    drv.on_event(Ev::Move { x: n.x, y: n.y });
    // The buffer back for the next frame (no allocation per frame).
    TRAIL.with_borrow_mut(|tr| {
        if tr.is_empty() {
            let mut trail = trail;
            trail.clear();
            *tr = trail;
        }
    });
    true
}

/// A history point's coordinate: GMMP_USE_DISPLAY_POINTS reports a
/// negative one (a monitor left of or above the primary) as 16-bit
/// unsigned.
fn history_coord(v: i32) -> i32 {
    if v > 32767 { v - 65536 } else { v }
}

/// The positions the pointer passed between the move or press `last` and
/// the move `cur` (screen px, message times), oldest first, from the
/// system's move history `hist` (newest first, as GetMouseMovePointsEx
/// returns it: `cur` itself first). The history holds 64 points: a gap
/// longer than that keeps its newest 64.
fn history_gap(hist: &[(i32, i32, u32)], cur: (i32, i32, u32), last: (i32, i32, u32)) -> Vec<(i32, i32)> {
    let skip = usize::from(hist.first().is_some_and(|p| (p.0, p.1) == (cur.0, cur.1)));
    let mut out: Vec<(i32, i32)> = Vec::new();
    for &(x, y, t) in &hist[skip..] {
        // Reached the last move, or older than it (times wrap after 49 days).
        if (x, y, t) == last || (last.2.wrapping_sub(t) as i32) > 0 {
            break;
        }
        out.push((x, y));
    }
    out.reverse();
    out.dedup();
    // Neither end again.
    if out.last() == Some(&(cur.0, cur.1)) {
        out.pop();
    }
    if out.first() == Some(&(last.0, last.1)) {
        out.remove(0);
    }
    out
}

/// A move or press of `hwnd` at client `(x, y)`, the message being
/// handled: the positions the system's move history has between the last
/// one and this (client px, oldest first; empty for posted input, which
/// is not in the history), and this one remembered as the last.
unsafe fn history_since_last(hwnd: HWND, x: i32, y: i32) -> Vec<(i32, i32)> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetMouseMovePointsEx, GMMP_USE_DISPLAY_POINTS, MOUSEMOVEPOINT};
    unsafe {
        let mut o = POINT::default();
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut o);
        let cur = (x + o.x, y + o.y, GetMessageTime() as u32);
        let last = LAST_AT.replace(Some((hwnd.0 as isize, cur.0, cur.1, cur.2)));
        let Some((_, lx, ly, lt)) = last.filter(|l| l.0 == hwnd.0 as isize && (l.1, l.2) != (cur.0, cur.1)) else {
            return Vec::new();
        };
        // The point to look up is given as 16-bit coordinates.
        let at = MOUSEMOVEPOINT { x: cur.0 & 0xffff, y: cur.1 & 0xffff, time: cur.2, dwExtraInfo: 0 };
        let mut buf = [MOUSEMOVEPOINT::default(); 64];
        let n = GetMouseMovePointsEx(std::mem::size_of::<MOUSEMOVEPOINT>() as u32, &at, &mut buf, GMMP_USE_DISPLAY_POINTS);
        if n <= 0 {
            return Vec::new();
        }
        let hist: Vec<(i32, i32, u32)> = buf[..(n as usize).min(64)].iter().map(|p| (history_coord(p.x), history_coord(p.y), p.time)).collect();
        history_gap(&hist, cur, (lx, ly, lt)).into_iter().map(|(sx, sy)| (sx - o.x, sy - o.y)).collect()
    }
}

/// A move is noted (for any overlay on this thread).
fn move_noted() -> bool {
    NOTED.get().is_some()
}

/// Messages that must see the noted move first (they act where the
/// pointer is, or change what it is over).
fn takes_move_first(msg: u32) -> bool {
    matches!(
        msg,
        WM_LBUTTONDOWN
            | WM_LBUTTONUP
            | WM_MBUTTONDOWN
            | WM_MBUTTONUP
            | WM_RBUTTONDOWN
            | WM_RBUTTONUP
            | WM_MOUSEWHEEL
            | WM_KEYDOWN
            | WM_KEYUP
            | WM_CHAR
    )
}

/// The cursor the driver wants now, set when the pointer is over `hwnd`
/// (or it has the capture): after a deferred move nothing else asks
/// (WM_SETCURSOR came with the move, before it was handled).
unsafe fn refresh_cursor(hwnd: HWND, drv: &dyn Driver) {
    unsafe {
        let mut p = POINT::default();
        let over = windows::Win32::UI::Input::KeyboardAndMouse::GetCapture() == hwnd
            || (GetCursorPos(&mut p).is_ok() && WindowFromPoint(p) == hwnd);
        if over {
            apply_cursor(drv.cursor());
        }
    }
}

/// When to draw the noted move: once per display refresh, `lead` ms
/// before the vblank (what the last frames took, plus a margin), so the
/// frame is done in time and shows the freshest position.
pub(crate) struct Pacer {
    /// The vblank the last frame was made for (ms, QPC clock).
    made_for: Option<f64>,
    /// What a frame takes (ms, smoothed).
    cost: f64,
    /// The display's timing: the last vblank (ms) and the period (ms),
    /// and when they were read (ms).
    timing: Option<(f64, f64, f64)>,
}

/// Ready this long before the vblank besides the frame's cost (ms).
const PACE_MARGIN_MS: f64 = 1.5;
/// The timing is read again after this long (ms): the vblanks are
/// extrapolated from it in between.
const PACE_TIMING_MS: f64 = 500.0;
/// No DWM timing: frames this far apart (ms).
const PACE_FALLBACK_MS: f64 = 1000.0 / 120.0;

impl Pacer {
    pub(crate) const fn new() -> Pacer {
        Pacer { made_for: None, cost: 2.0, timing: None }
    }

    /// From `now` (ms), with a vblank at `vblank` and the refresh
    /// `period` (ms): how long to wait before drawing (0: now) and the
    /// vblank (its time) the frame will be for.
    pub(crate) fn plan(&self, now: f64, vblank: f64, period: f64) -> (f64, f64) {
        let period = period.max(1.0);
        let lead = (self.cost + PACE_MARGIN_MS).clamp(0.0, period);
        // The vblank that ends the interval `now` is in; one frame each.
        let mut target = vblank + (((now - vblank) / period).floor() + 1.0) * period;
        if self.made_for.is_some_and(|m| m > target - period / 2.0) {
            target += period;
        }
        ((target - lead - now).max(0.0), target)
    }

    /// A frame for the vblank at `target` was drawn; it took `ms`.
    pub(crate) fn made(&mut self, target: f64, ms: f64) {
        self.made_for = Some(target);
        // Up at once, down slowly: a slow frame is planned for again.
        let ms = ms.clamp(0.0, 50.0);
        self.cost = if ms > self.cost { ms } else { self.cost * 0.9 + ms * 0.1 };
    }

    /// The display's last vblank and period (ms), read from DWM now and
    /// then; a fixed cadence without it.
    fn timing(&mut self, now: f64) -> (f64, f64) {
        if let Some((vb, period, at)) = self.timing
            && now - at < PACE_TIMING_MS
        {
            return (vb, period);
        }
        let t = unsafe {
            let mut ti: windows::Win32::Graphics::Dwm::DWM_TIMING_INFO = std::mem::zeroed();
            ti.cbSize = std::mem::size_of_val(&ti) as u32;
            windows::Win32::Graphics::Dwm::DwmGetCompositionTimingInfo(HWND::default(), &mut ti).ok().and_then(|_| {
                let (vb, period) = (ti.qpcVBlank, ti.qpcRefreshPeriod);
                let f = qpc_freq();
                (period > 0 && f > 0.0).then(|| (vb as f64 * 1000.0 / f, period as f64 * 1000.0 / f))
            })
        };
        let (vb, period) = t.unwrap_or((0.0, PACE_FALLBACK_MS));
        self.timing = Some((vb, period, now));
        (vb, period)
    }
}

fn qpc_freq() -> f64 {
    let mut f = 0i64;
    // SAFETY: writes an i64 we own.
    unsafe {
        let _ = windows::Win32::System::Performance::QueryPerformanceFrequency(&mut f);
    }
    f as f64
}

/// The noted move's frame: how long until it is due (ms; 0 = now), or
/// `None` with no move noted.
fn move_wait() -> Option<(f64, f64)> {
    if !move_noted() {
        return None;
    }
    let now = crate::perf::qpc_ms();
    Some(PACER.with_borrow_mut(|p| {
        let (vb, period) = p.timing(now);
        p.plan(now, vb, period)
    }))
}

/// Draw the noted move now: the moves queued next are noted first (the
/// freshest position), then the overlay handles it and paints. Only the
/// moves at the head of the queue: one behind a press or a key is not
/// taken before it (its position would join the drag before the press).
unsafe fn draw_move(hwnd: HWND, target: f64) {
    unsafe {
        let mut m = MSG::default();
        while PeekMessageW(&mut m, None, 0, 0, PM_NOREMOVE).as_bool()
            && m.message == WM_MOUSEMOVE
            && m.hwnd == hwnd
            && PeekMessageW(&mut m, Some(hwnd), WM_MOUSEMOVE, WM_MOUSEMOVE, PM_REMOVE).as_bool()
        {
            DispatchMessageW(&m);
        }
        let t0 = std::time::Instant::now();
        crate::perf::frame_for(target);
        let _ = SendMessageW(hwnd, WM_APP_MOVE, None, None);
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        PACER.with_borrow_mut(|p| p.made(target, ms));
    }
}

/// Re-arm the window timer (same id replaces the old interval).
pub fn retime(hwnd: HWND, ms: u64) {
    if hwnd.is_invalid() {
        return;
    }
    unsafe {
        let _ = SetTimer(Some(hwnd), 1, ms as u32, None);
    }
}

unsafe extern "system" fn wndproc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    unsafe {
        if msg == WM_NCCREATE {
            let cs = &*(lp.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        let slot = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut *mut dyn Driver;
        if slot.is_null() {
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        let drv = &mut **slot;
        if let Some(r) = overlay_frame(hwnd, msg, wp, lp) {
            return r;
        }
        // Moves are noted and drawn once per refresh (see `Pacer`).
        if msg == WM_MOUSEMOVE {
            crate::perf::move_arrived();
            let (x, y) = (x_of(lp), y_of(lp));
            let gap = history_since_last(hwnd, x, y);
            note_move(hwnd, &gap, x, y, crate::perf::move_time(wp.0));
            return LRESULT(0);
        }
        if msg == WM_APP_MOVE {
            if take_move(hwnd, drv) {
                let _ = UpdateWindow(hwnd);
                refresh_cursor(hwnd, drv);
            }
            return LRESULT(0);
        }
        if takes_move_first(msg) {
            take_move(hwnd, drv);
        }
        // A press or release: the next move's gap starts here (the history
        // before it is not the drag's).
        if matches!(msg, WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MBUTTONDOWN | WM_MBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP) {
            let mut o = POINT::default();
            let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut o);
            LAST_AT.set(Some((hwnd.0 as isize, x_of(lp) + o.x, y_of(lp) + o.y, GetMessageTime() as u32)));
        }
        // Focus lost (another window activated) or back: the pointer shows
        // again, or hides, at once (the pointer may not move meanwhile).
        if msg == WM_ACTIVATE {
            drv.on_event(Ev::Focus((wp.0 & 0xffff) as u32 != WA_INACTIVE));
            refresh_cursor(hwnd, drv);
        }
        if msg == WM_DESTROY {
            show_pointer();
            NOTED.set(None);
            TRAIL.with_borrow_mut(Vec::clear);
            LAST_AT.set(None);
            unpin(hwnd);
            drv.on_quit();
            forget_tick(hwnd);
            PostQuitMessage(0);
            return LRESULT(0);
        }
        let r = common(hwnd, msg, wp, lp, drv).unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp));
        // A key can change the cursor without a move (Ctrl over an object
        // draws over it: the cross, not the move cursor), and so can a
        // button (a region drawn: its move cursor, the pointer back).
        if matches!(msg, WM_KEYDOWN | WM_KEYUP | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP) {
            refresh_cursor(hwnd, drv);
        }
        r
    }
}

/// A button went up: the mouse capture goes only once no button is held
/// (a right click during a left drag keeps the drag's capture).
unsafe fn release_capture(wp: WPARAM) {
    // MK_LBUTTON | MK_RBUTTON | MK_MBUTTON: the buttons still down.
    if wp.0 & (0x0001 | 0x0002 | 0x0010) == 0 {
        unsafe {
            let _ = ReleaseCapture();
        }
    }
}

/// Input, timer and paint messages shared by the overlay and `run_window`;
/// `None` = not handled here.
unsafe fn common(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, drv: &mut dyn Driver) -> Option<LRESULT> {
    unsafe {
        Some(match msg {
            WM_MOUSEMOVE => {
                // No automatic repaint: the driver calls `invalidate` itself
                // when a move actually changes what should be on screen.
                crate::perf::move_arrived();
                let _m = crate::perf::mouse_move(crate::perf::move_time(wp.0).map(|t| (t, t)));
                drv.on_event(Ev::Move {
                    x: x_of(lp),
                    y: y_of(lp),
                });
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let _ = SetCapture(hwnd);
                drv.on_event(Ev::Down {
                    x: x_of(lp),
                    y: y_of(lp),
                });
                request(hwnd, drv);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                release_capture(wp);
                drv.on_event(Ev::Up {
                    x: x_of(lp),
                    y: y_of(lp),
                });
                request(hwnd, drv);
                LRESULT(0)
            }
            WM_MBUTTONDOWN | WM_MBUTTONUP => {
                let down = msg == WM_MBUTTONDOWN;
                if down {
                    let _ = SetCapture(hwnd);
                } else {
                    release_capture(wp);
                }
                drv.on_event(Ev::Middle { down, x: x_of(lp), y: y_of(lp) });
                request(hwnd, drv);
                LRESULT(0)
            }
            WM_RBUTTONDOWN | WM_RBUTTONUP => {
                let down = msg == WM_RBUTTONDOWN;
                if down {
                    let _ = SetCapture(hwnd);
                } else {
                    release_capture(wp);
                }
                drv.on_event(Ev::Right { down, x: x_of(lp), y: y_of(lp) });
                request(hwnd, drv);
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) & 0xffff) as u16 as i16 as i32;
                let mut pt = POINT {
                    x: x_of(lp),
                    y: y_of(lp),
                };
                let _ = ScreenToClient(hwnd, &mut pt);
                drv.on_event(Ev::Wheel {
                    delta,
                    x: pt.x,
                    y: pt.y,
                });
                request(hwnd, drv);
                LRESULT(0)
            }
            WM_KEYDOWN | WM_KEYUP => {
                let repeat = msg == WM_KEYDOWN && (lp.0 & (1 << 30)) != 0;
                drv.on_event(Ev::Key {
                    vk: wp.0 as u32,
                    up: msg == WM_KEYUP,
                    repeat,
                    mods: Mods::current(),
                });
                request(hwnd, drv);
                LRESULT(0)
            }
            WM_CHAR => {
                drv.on_event(Ev::Char(wp.0 as u16));
                request(hwnd, drv);
                LRESULT(0)
            }
            WM_TIMER => {
                // Idle ticks (nothing animating) cost no frame.
                if drv.on_event(Ev::Timer) {
                    request(hwnd, drv);
                }
                LRESULT(0)
            }
            WM_PAINT => {
                let t0 = std::time::Instant::now();
                let rects = update_rects(hwnd);
                let mut ps: PAINTSTRUCT = std::mem::zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                let rc = ps.rcPaint;
                let rects = if rects.is_empty() { vec![[rc.left, rc.top, rc.right, rc.bottom]] } else { rects };
                crate::perf::update(rects.len(), rects.iter().map(|r| (r[2] - r[0]) as u64 * (r[3] - r[1]) as u64).sum());
                if !drv.paint(hdc, &rects)
                    && let Some(fb) = drv.frame()
                {
                    present(hdc, fb);
                }
                let _ = EndPaint(hwnd, &ps);
                crate::perf::painted(t0);
                LRESULT(0)
            }
            WM_SETCURSOR => {
                // Hidden only over the client area (an edge keeps a pointer).
                let c = match drv.cursor() {
                    Cursor::Hidden if (lp.0 & 0xffff) as u32 != HTCLIENT => Cursor::Arrow,
                    c => c,
                };
                apply_cursor(c);
                LRESULT(1)
            }
            WM_ERASEBKGND => LRESULT(1),
            _ => return None,
        })
    }
}

/// RGBA <-> BGRA: swap the R and B bytes of every pixel in place (its own
/// inverse), one pass, no allocation.
/// (`BI_BITFIELDS` masks would let GDI read RGBA directly, but its
/// conversion path is ~40x slower than this swap plus a BI_RGB blit.)
pub(crate) fn swap_rb(buf: &mut [u8]) {
    // Two pixels per step (the release profile is size-optimised, so no
    // auto-vectorisation): keep G/A, exchange the R and B bytes.
    let (b8, bt) = buf.as_chunks_mut::<8>();
    for o in b8.iter_mut() {
        let v = u64::from_le_bytes(*o);
        let ga = v & 0xFF00_FF00_FF00_FF00;
        let r = v & 0x0000_00FF_0000_00FF;
        let b = v & 0x00FF_0000_00FF_0000;
        *o = (ga | (r << 16) | (b >> 16)).to_le_bytes();
    }
    for o in bt.as_chunks_mut::<4>().0.iter_mut() {
        *o = [o[2], o[1], o[0], o[3]];
    }
}

/// Present an unpremultiplied RGBA framebuffer as top-down BGRA.
///
/// Converts `fb` to BGRA in place (no staging copy), so its contents are
/// BGRA afterwards. Sound because every paint (WM_PAINT) calls
/// `Driver::frame()` first, which rewrites the whole buffer; nothing
/// presents the same frame twice.
fn present(hdc: windows::Win32::Graphics::Gdi::HDC, fb: &mut PixBuf) {
    let (w, h) = fb.dimensions();
    if w == 0 || h == 0 {
        return;
    }
    let mut bmi: BITMAPINFO = unsafe { std::mem::zeroed() };
    bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = w as i32;
    bmi.bmiHeader.biHeight = -(h as i32); // top-down
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB.0;
    swap_rb(fb.as_raw_mut());
    unsafe {
        StretchDIBits(
            hdc,
            0,
            0,
            w as i32,
            h as i32,
            0,
            0,
            w as i32,
            h as i32,
            Some(fb.as_raw().as_ptr() as *const _),
            &bmi,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
    }
}

/// Where each overlay belongs (`show_at`): `(hwnd, [x, y, w, h])`.
static PINS: std::sync::Mutex<Vec<(usize, [i32; 4])>> = std::sync::Mutex::new(Vec::new());

fn pins() -> std::sync::MutexGuard<'static, Vec<(usize, [i32; 4])>> {
    PINS.lock().unwrap_or_else(|e| e.into_inner())
}

fn pin(hwnd: HWND, at: [i32; 4]) {
    let mut p = pins();
    p.retain(|e| e.0 != hwnd.0 as usize);
    p.push((hwnd.0 as usize, at));
}

fn unpin(hwnd: HWND) {
    pins().retain(|e| e.0 != hwnd.0 as usize);
}

/// The overlay's frame is ours alone. Window-zoning tools (FancyZones,
/// VirtualZones: Shift+drag snaps the dragged window into a zone) and
/// Aero Snap move or resize foreground windows from outside; the overlay
/// must cover exactly the shot (a moved overlay drew the shot shifted and
/// half cut off). So: every position/size change is pinned back to the
/// `show_at` rect, hit tests are always client (no caption or border to
/// start a system move/size loop), the window menu's move/size/maximize/
/// minimize/restore do nothing, and a DPI change keeps the rect.
/// `None` = not an overlay frame message.
unsafe fn overlay_frame(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    match msg {
        WM_WINDOWPOSCHANGING => {
            let at = pins().iter().find(|e| e.0 == hwnd.0 as usize).map(|e| e.1)?;
            // SAFETY: lParam of WM_WINDOWPOSCHANGING is a valid WINDOWPOS.
            let pos = unsafe { &mut *(lp.0 as *mut WINDOWPOS) };
            if !pos.flags.contains(SWP_NOMOVE) {
                (pos.x, pos.y) = (at[0], at[1]);
            }
            if !pos.flags.contains(SWP_NOSIZE) {
                (pos.cx, pos.cy) = (at[2], at[3]);
            }
            Some(LRESULT(0))
        }
        WM_NCHITTEST => Some(LRESULT(HTCLIENT as isize)),
        WM_SYSCOMMAND => {
            let cmd = (wp.0 & 0xFFF0) as u32;
            [SC_MOVE, SC_SIZE, SC_MAXIMIZE, SC_MINIMIZE, SC_RESTORE].contains(&cmd).then_some(LRESULT(0))
        }
        WM_DPICHANGED => Some(LRESULT(0)),
        _ => None,
    }
}

/// Position + show the overlay at an exact physical rect and take focus.
pub fn show_at(hwnd: HWND, x: i32, y: i32, w: i32, h: i32) {
    if hwnd.is_invalid() {
        return;
    }
    pin(hwnd, [x, y, w, h]);
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_SHOWWINDOW);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
}

pub fn hide(hwnd: HWND) {
    show_pointer();
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

pub fn close(hwnd: HWND) {
    show_pointer();
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

/// Create the (initially hidden) overlay and pump messages until quit.
/// Returns when the window is destroyed.
pub fn run(driver: &mut dyn Driver) -> i32 {
    unsafe {
        register_class();
        let h = module_handle().unwrap_or(core::ptr::null_mut());
        let slot: Box<*mut dyn Driver> = Box::new(driver);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            w!("rustshot_overlay"),
            w!("Rustshot"),
            WS_POPUP,
            -32000,
            -32000,
            400,
            300,
            None,
            None,
            Some(HINSTANCE(h)),
            Some((&raw const *slot) as *const core::ffi::c_void),
        );
        match hwnd {
            Ok(hwnd) => {
                driver.on_create(hwnd);
                let _ = SetTimer(Some(hwnd), 1, tick_ms(hwnd) as u32, None);
                overlay_loop(hwnd);
                let _ = DestroyWindow(hwnd);
                0
            }
            Err(e) => {
                eprintln!("failed to create overlay window: {e}");
                1
            }
        }
    }
}

/// The overlay's message loop until WM_QUIT: everything queued is
/// handled as it comes; a noted move is drawn when its frame is due, also
/// in the middle of a stream of input (a fast mouse never starves it).
unsafe fn overlay_loop(hwnd: HWND) {
    use windows::Win32::System::Threading::{CreateWaitableTimerExW, SetWaitableTimer, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, TIMER_ALL_ACCESS};
    unsafe {
        // A wait's timeout follows the system tick (15.6 ms by default):
        // a high-resolution timer wakes the loop on time for the frame.
        let timer = CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)
            .or_else(|_| CreateWaitableTimerExW(None, PCWSTR::null(), 0, TIMER_ALL_ACCESS.0))
            .ok();
        let mut msg = MSG::default();
        'outer: loop {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    break 'outer;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
                if let Some((wait, target)) = move_wait()
                    && wait <= 0.0
                {
                    draw_move(hwnd, target);
                }
            }
            match move_wait() {
                Some((wait, target)) if wait <= 0.0 => draw_move(hwnd, target),
                Some((wait, _)) => {
                    // Until the next message, or the move's frame.
                    let due = -((wait * 10_000.0).ceil() as i64).max(1);
                    match timer.filter(|t| SetWaitableTimer(*t, &due, 0, None, None, false).is_ok()) {
                        Some(t) => MsgWaitForMultipleObjectsEx(Some(&[t]), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE),
                        None => MsgWaitForMultipleObjectsEx(None, (wait.ceil() as u32).max(1), QS_ALLINPUT, MWMO_INPUTAVAILABLE),
                    };
                }
                None => {
                    MsgWaitForMultipleObjectsEx(None, INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                }
            }
        }
        if let Some(t) = timer {
            let _ = windows::Win32::Foundation::CloseHandle(t);
        }
    }
}

// --- decorated window (run_window) ----------------------------------------

/// State behind GWLP_USERDATA of a `run_window` window (lives on
/// `run_window`'s stack frame for the whole loop).
struct WinState<'a> {
    drv: *mut (dyn Driver + 'a),
    /// Set right before `on_create`: CreateWindowEx already sends WM_SIZE
    /// etc., which must not reach a driver that has no handle yet.
    ready: core::cell::Cell<bool>,
    /// WM_DESTROY seen: the loop ends.
    done: core::cell::Cell<bool>,
    /// Last size sent as `Ev::Resize` (WM_SIZE repeats it on show/restore).
    size: core::cell::Cell<(u32, u32)>,
    min: (u32, u32),
    resizable: bool,
    style: WINDOW_STYLE,
    ex_style: WINDOW_EX_STYLE,
    /// The title bar colours last applied (`Driver::frame_colors`).
    frame: core::cell::Cell<Option<FrameColors>>,
    /// The UI language generation the window last drew in.
    lang: core::cell::Cell<u64>,
    /// The title shown: the driver's, with its unsaved marker.
    title: core::cell::RefCell<crate::wind::Title>,
}

/// The native frame for `controls`: always a caption with a system menu
/// (close, Alt+F4, Alt+Space); a minimize box and a maximize box where
/// asked; a sizing border only for resizable windows. On the taskbar and
/// in Alt+Tab (`WS_EX_APPWINDOW`) with the class icon.
pub(crate) fn frame_style(controls: Controls, resizable: bool) -> (WINDOW_STYLE, WINDOW_EX_STYLE) {
    let mut style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU;
    if controls.minimize() {
        style |= WS_MINIMIZEBOX;
    }
    if controls.maximize() && resizable {
        style |= WS_MAXIMIZEBOX;
    }
    if resizable {
        style |= WS_THICKFRAME;
    }
    (style, WS_EX_APPWINDOW)
}

/// `0x00BBGGRR` for DWM.
pub(crate) fn colorref([r, g, b]: [u8; 3]) -> u32 {
    u32::from_le_bytes([r, g, b, 0])
}

/// Theme the OS title bar: dark/light caption buttons (Windows 10 2004+
/// and 11), the caption, its title text and the border in the design's
/// colours (Windows 11 22000+; older builds refuse those attributes and
/// keep theirs). The caption stays the system's (its buttons, Snap
/// Layouts, the icon and title on the left); only its colours are ours.
/// `None`: the OS defaults again.
unsafe fn apply_frame(hwnd: HWND, c: Option<&FrameColors>) {
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
    };
    /// DWMWA_COLOR_DEFAULT.
    const DEFAULT: u32 = 0xFFFF_FFFF;
    unsafe {
        let set = |a, v: u32| DwmSetWindowAttribute(hwnd, a, (&raw const v).cast(), 4);
        let _ = set(DWMWA_USE_IMMERSIVE_DARK_MODE, u32::from(c.is_some_and(|c| c.dark)));
        let _ = set(DWMWA_CAPTION_COLOR, c.map_or(DEFAULT, |c| colorref(c.caption)));
        let _ = set(DWMWA_TEXT_COLOR, c.map_or(DEFAULT, |c| colorref(c.text)));
        let _ = set(DWMWA_BORDER_COLOR, c.map_or(DEFAULT, |c| colorref(c.border)));
    }
}

/// Apply the driver's title bar colours when they changed since the last
/// time (a theme switch in Settings repaints, so this runs on paint).
unsafe fn sync_frame(hwnd: HWND, st: &WinState<'_>, drv: &dyn Driver) {
    let want = drv.frame_colors();
    if st.frame.get() != want {
        st.frame.set(want);
        unsafe { apply_frame(hwnd, want.as_ref()) };
    }
    // The unsaved marker ("*name — Rustshot") follows the document.
    let marked = st.title.borrow_mut().set_edited(drv.edited());
    if let Some(t) = marked {
        set_title(hwnd, &t);
    }
}

const WINDOW_CLASS: PCWSTR = w!("rustshot_window");
/// Registered successfully (a failure is not cached: the next call retries).
static WINDOW_CLASS_OK: std::sync::Mutex<bool> = std::sync::Mutex::new(false);

/// Register the decorated-window class once (any thread may be first).
/// Icons come from the exe's icon resource (ID 1, embedded by build.rs);
/// shared handles, so nothing is destroyed. Builds without the resource
/// (tests, non-MSVC) fall back to the default icon.
unsafe fn register_window_class(h: HINSTANCE) -> anyhow::Result<()> {
    let mut ok = WINDOW_CLASS_OK.lock().unwrap_or_else(|e| e.into_inner());
    if *ok {
        return Ok(());
    }
    unsafe {
        let icon = |cx, cy| {
            LoadImageW(Some(h), PCWSTR(std::ptr::without_provenance(1)) /* MAKEINTRESOURCE(1) */, IMAGE_ICON, cx, cy, LR_SHARED)
                .map(|i| HICON(i.0))
                .unwrap_or_default()
        };
        let mut wc: WNDCLASSEXW = std::mem::zeroed();
        wc.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
        wc.style = CS_HREDRAW | CS_VREDRAW;
        wc.lpfnWndProc = Some(wndproc_window);
        wc.hInstance = h;
        wc.hCursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        wc.hIcon = icon(GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CYICON));
        wc.hIconSm = icon(GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON));
        wc.lpszClassName = WINDOW_CLASS;
        if !class_ok(RegisterClassExW(&wc)) {
            anyhow::bail!("RegisterClassExW failed: {}", windows::core::Error::from_thread());
        }
    }
    *ok = true;
    Ok(())
}

/// UI scale of a `run_window` window: its DPI (1.0 = 96 dpi) times the
/// UI size; the logical -> physical px factor its driver draws at.
pub fn scale(hwnd: HWND) -> f32 {
    crate::uisize::apply(match unsafe { GetDpiForWindow(hwnd) } {
        0 => 1.0,
        dpi => dpi as f32 / 96.0,
    })
}

/// Posted by [`resize`]: the new client size (logical px) in the params.
const WM_RESIZE_CLIENT: u32 = WM_APP + 0x31;

/// Give a `run_window` window the client size `w`×`h` (logical px) at its
/// current [`scale`] (the UI size changed), keeping its centre on its
/// monitor's work area. Posted, so it is safe from a driver callback:
/// the `Ev::Resize` follows from the message loop.
pub fn resize(hwnd: HWND, w: u32, h: u32) {
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_RESIZE_CLIENT, WPARAM(w as usize), LPARAM(h as isize));
    }
}

/// [`resize`]'s message: the outer rect for the client size, centred where
/// the window was.
unsafe fn resize_client(hwnd: HWND, st: &WinState<'_>, w: u32, h: u32) {
    unsafe {
        let dpi = GetDpiForWindow(hwnd).max(96);
        let s = scale(hwnd);
        let mut rc = RECT { left: 0, top: 0, right: to_phys(w, s) as i32, bottom: to_phys(h, s) as i32 };
        let _ = AdjustWindowRectExForDpi(&mut rc, st.style, false, st.ex_style, dpi);
        let (ow, oh) = (rc.right - rc.left, rc.bottom - rc.top);
        let mut wr = RECT::default();
        let _ = GetWindowRect(hwnd, &mut wr);
        let (cx, cy) = ((wr.left + wr.right) / 2, (wr.top + wr.bottom) / 2);
        let mon = MonitorFromPoint(POINT { x: cx, y: cy }, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let wa = mi.rcWork;
        let x = (cx - ow / 2).min(wa.right - ow).max(wa.left);
        let y = (cy - oh / 2).min(wa.bottom - oh).max(wa.top);
        let _ = SetWindowPos(hwnd, None, x, y, ow, oh, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

unsafe extern "system" fn wndproc_window(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_NCCREATE {
            let cs = &*(lp.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        let st = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WinState<'static>;
        if st.is_null() {
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        let st = &*st;
        match msg {
            WM_GETMINMAXINFO => {
                if st.resizable {
                    let dpi = GetDpiForWindow(hwnd).max(96);
                    let s = crate::uisize::apply(dpi as f32 / 96.0);
                    let mut rc = RECT {
                        left: 0,
                        top: 0,
                        right: to_phys(st.min.0, s) as i32,
                        bottom: to_phys(st.min.1, s) as i32,
                    };
                    let _ = AdjustWindowRectExForDpi(&mut rc, st.style, false, st.ex_style, dpi);
                    let mmi = &mut *(lp.0 as *mut MINMAXINFO);
                    mmi.ptMinTrackSize = POINT { x: rc.right - rc.left, y: rc.bottom - rc.top };
                }
                return LRESULT(0);
            }
            WM_DPICHANGED => {
                // Moved onto a monitor with another scale: take the size
                // Windows suggests (keeps the logical size); WM_SIZE follows.
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                return LRESULT(0);
            }
            // DefWindowProc maximizes on any SC_MAXIMIZE, even without a
            // maximize box (a fixed-size window filling the screen): the
            // shell's own paths (Win+Up, a title double-click) honour the
            // style, posted/sent commands from other tools do not.
            WM_SYSCOMMAND if (wp.0 & 0xFFF0) as u32 == SC_MAXIMIZE && st.style.0 & WS_MAXIMIZEBOX.0 == 0 => {
                return LRESULT(0);
            }
            WM_RESIZE_CLIENT => {
                resize_client(hwnd, st, wp.0 as u32, lp.0 as u32);
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                // The state dies with run_window's frame: never reach it again.
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            _ => {}
        }
        if !st.ready.get() {
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        let drv = &mut *st.drv;
        match msg {
            WM_CLOSE => {
                // Never DefWindowProc (it would destroy): the driver decides.
                drv.on_event(Ev::Close);
                if !st.done.get() {
                    request(hwnd, drv);
                }
                LRESULT(0)
            }
            WM_SIZE => {
                if wp.0 != SIZE_MINIMIZED as usize {
                    let size = ((lp.0 & 0xffff) as u32, ((lp.0 >> 16) & 0xffff) as u32);
                    if st.size.replace(size) != size {
                        drv.on_event(Ev::Resize(size.0, size.1));
                    }
                    invalidate(hwnd);
                }
                LRESULT(0)
            }
            WM_SETFOCUS | WM_KILLFOCUS => {
                drv.on_event(Ev::Focus(msg == WM_SETFOCUS));
                request(hwnd, drv);
                LRESULT(0)
            }
            WM_TIMER if crate::i18n::generation() != st.lang.get() => {
                // The UI language switched: lay out again, retitle, repaint.
                let mut seen = st.lang.get();
                if let Some(title) = crate::wind::relocalize(&mut seen, drv, st.size.get()) {
                    let retitled = st.title.borrow_mut().retitle(title);
                    if let Some(t) = retitled {
                        set_title(hwnd, &t);
                    }
                    invalidate(hwnd);
                }
                st.lang.set(seen);
                common(hwnd, msg, wp, lp, drv).unwrap_or_default()
            }
            WM_PAINT => {
                sync_frame(hwnd, st, drv);
                common(hwnd, msg, wp, lp, drv).unwrap_or_default()
            }
            // Borders/caption keep their resize/arrow cursors.
            WM_SETCURSOR if (lp.0 & 0xffff) as u32 != HTCLIENT => DefWindowProcW(hwnd, msg, wp, lp),
            WM_DESTROY => {
                st.done.set(true);
                drv.on_quit();
                forget_tick(hwnd);
                LRESULT(0)
            }
            _ => common(hwnd, msg, wp, lp, drv).unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp)),
        }
    }
}

/// Set a `run_window` window's title bar text.
pub fn set_title(hwnd: HWND, title: &str) {
    let w: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowTextW(hwnd, PCWSTR(w.as_ptr()));
    }
}

/// Bring a `run_window` window to the front, showing it if hidden and
/// restoring it if minimised (best effort: Windows may only flash its
/// taskbar button).
pub fn raise(hwnd: HWND) {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        }
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        bring_to_front(hwnd);
    }
}

/// In front of every other window and focused. Windows refuses
/// `SetForegroundWindow` to a process the user is not using (only the
/// taskbar button flashes), so the window is lifted topmost and back,
/// which puts it on top either way, and the foreground is asked for while
/// attached to the current foreground thread's input.
fn bring_to_front(hwnd: HWND) {
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    unsafe {
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW;
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
        let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags);
        let fg = GetForegroundWindow();
        let fg_thread = GetWindowThreadProcessId(fg, None);
        let me = GetCurrentThreadId();
        let attached = fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, true).as_bool();
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        if attached {
            let _ = AttachThreadInput(me, fg_thread, false);
        }
    }
}

/// Open a normal decorated, per-monitor-DPI-aware top-level window centred
/// on the monitor under the cursor and pump this thread's messages until
/// it is destroyed. Callable from any thread (each thread has its own
/// queue): the close button only sends `Ev::Close`; the driver ends the
/// loop with `wind::close(hwnd)` from one of its callbacks. The driver
/// gets `Ev::Resize` (physical px) right after `on_create` and on every
/// resize; `wind::scale(hwnd)` gives the DPI factor. A `WM_QUIT` that
/// arrives meanwhile (another window on this thread quitting) closes the
/// window and is re-posted for the caller's own loop.
pub fn run_window(spec: WindowSpec, drv: &mut dyn Driver) -> anyhow::Result<()> {
    unsafe {
        // Per thread, so it holds even where the process never opted in.
        let prev = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let r = window_loop(&spec, drv);
        if !prev.0.is_null() {
            SetThreadDpiAwarenessContext(prev);
        }
        r
    }
}

unsafe fn window_loop(spec: &WindowSpec, drv: &mut dyn Driver) -> anyhow::Result<()> {
    unsafe {
        let h = HINSTANCE(module_handle()?);
        register_window_class(h)?;
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        let dpi = if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() { dx.max(96) } else { 96 };
        // The UI size on top of the monitor's DPI (as `scale` gives it).
        let s = crate::uisize::apply(dpi as f32 / 96.0);
        let (style, ex_style) = frame_style(spec.controls, spec.resizable);
        let mut rc = RECT { left: 0, top: 0, right: to_phys(spec.w, s) as i32, bottom: to_phys(spec.h, s) as i32 };
        let _ = AdjustWindowRectExForDpi(&mut rc, style, false, ex_style, dpi);
        let (ow, oh) = (rc.right - rc.left, rc.bottom - rc.top);
        let wa = mi.rcWork;
        let (x, y) = centre_in((wa.left, wa.top, wa.right - wa.left, wa.bottom - wa.top), ow, oh);
        let title: Vec<u16> = spec.title.encode_utf16().chain(Some(0)).collect();
        let st = WinState {
            drv: drv as *mut (dyn Driver + '_),
            ready: core::cell::Cell::new(false),
            done: core::cell::Cell::new(false),
            size: core::cell::Cell::new((0, 0)),
            min: spec.min,
            resizable: spec.resizable,
            style,
            ex_style,
            frame: core::cell::Cell::new(None),
            lang: core::cell::Cell::new(crate::i18n::generation()),
            title: core::cell::RefCell::new(crate::wind::Title::new(&spec.title)),
        };
        let hwnd = CreateWindowExW(
            ex_style,
            WINDOW_CLASS,
            PCWSTR(title.as_ptr()),
            style,
            x,
            y,
            ow,
            oh,
            None,
            None,
            Some(h),
            Some(&raw const st as *const core::ffi::c_void),
        )?;
        st.ready.set(true);
        {
            // Rounded corners on Windows 11 (the default for a captioned
            // window, asked for so small dialogs get them too).
            use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND};
            let round = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, (&raw const round).cast(), 4);
        }
        (*st.drv).on_create(hwnd);
        if !st.done.get() {
            let mut cr = RECT::default();
            let _ = GetClientRect(hwnd, &mut cr);
            let size = (cr.right.max(0) as u32, cr.bottom.max(0) as u32);
            st.size.set(size);
            (*st.drv).on_event(Ev::Resize(size.0, size.1));
        }
        if !st.done.get() {
            // Themed before it is first shown: no white title bar flash.
            sync_frame(hwnd, &st, &*st.drv);
            let _ = SetTimer(Some(hwnd), 1, tick_ms(hwnd) as u32, None);
            // Tests never steal the user's focus.
            if spec.hidden {
            } else if cfg!(test) {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            } else {
                let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
                bring_to_front(hwnd);
            }
            let _ = UpdateWindow(hwnd);
        }
        let mut quit = None;
        let mut failed = None;
        let mut msg = MSG::default();
        while !st.done.get() {
            match GetMessageW(&mut msg, None, 0, 0).0 {
                0 => {
                    quit = Some(msg.wParam.0 as i32);
                    break;
                }
                -1 => {
                    failed = Some(windows::core::Error::from_thread());
                    break;
                }
                _ => {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
        if !st.done.get() {
            let _ = DestroyWindow(hwnd);
        }
        if let Some(code) = quit {
            PostQuitMessage(code);
        }
        if let Some(e) = failed {
            anyhow::bail!("run_window message loop failed: {e}");
        }
        Ok(())
    }
}

