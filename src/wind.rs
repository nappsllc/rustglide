//! Window surface shared by every platform: input events, modifier state,
//! the framebuffer driver trait, and virtual-key constants. Two window
//! kinds share the `Driver` trait: the fullscreen overlay (`run`) and a
//! normal decorated top-level window (`run_window`, for dialogs/Settings).
//! Per-OS implementations live in `wind_win.rs` / `wind_linux.rs` /
//! `wind_macos.rs`.

use crate::pixbuf::PixBuf;

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Mods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

#[cfg(windows)]
impl Mods {
    pub fn current() -> Self {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            GetKeyState, VK_CONTROL, VK_MENU, VK_SHIFT,
        };
        unsafe {
            Mods {
                shift: GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000 != 0,
                ctrl: GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000 != 0,
                alt: GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000 != 0,
            }
        }
    }
}

impl Mods {
    /// The modifiers held now; none in tests (the test machine's keyboard
    /// must not steer them).
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn current_or_default() -> Self {
        if cfg!(test) { Mods::default() } else { Mods::current() }
    }
}

/// Whether a Win/Super key is held now (`Mods` has no meta state; the
/// Settings window's global-hotkey fields need it). False on macOS.
#[cfg(windows)]
pub fn meta_down() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_LWIN, VK_RWIN};
    unsafe { [VK_LWIN, VK_RWIN].iter().any(|k| GetKeyState(k.0 as i32) as u16 & 0x8000 != 0) }
}

#[cfg(target_os = "linux")]
pub fn meta_down() -> bool {
    imp::meta_down()
}

#[cfg(target_os = "macos")]
pub fn meta_down() -> bool {
    false
}

#[cfg(target_os = "linux")]
impl Mods {
    pub fn current() -> Self {
        imp::current_mods()
    }
}

#[cfg(target_os = "macos")]
impl Mods {
    pub fn current() -> Self {
        imp::current_mods()
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Ev {
    Move { x: i32, y: i32 },
    /// A position the pointer passed since the last frame, before the
    /// newest (which comes as `Move`): the overlay draws once per display
    /// refresh, so it hands every position in order first (Windows: the
    /// queued moves and the gaps the system's move history fills).
    /// Drags (strokes, the lasso, the ruler) follow it; hover and the
    /// loupe wait for the `Move`. Nothing to repaint for it alone.
    #[cfg_attr(not(windows), allow(dead_code))]
    Trail { x: i32, y: i32 },
    Down { x: i32, y: i32 },
    Up { x: i32, y: i32 },
    Wheel { delta: i32, x: i32, y: i32 },
    /// The middle button went down (or up): the Edit window pans with it.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    Middle { down: bool, x: i32, y: i32 },
    /// The right button went down (or up): the overlay's color ring.
    Right { down: bool, x: i32, y: i32 },
    Key { vk: u32, up: bool, repeat: bool, mods: Mods },
    /// Text input, one UTF-16 code unit per event (WM_CHAR parity on every
    /// backend). Characters outside the BMP arrive as two events, a high
    /// then a low surrogate: text consumers must buffer a high surrogate and
    /// combine it with the next unit (`char::decode_utf16`), dropping an
    /// unpaired one. Control codes (Backspace 0x08, Ctrl+letter, ...) also
    /// arrive here and are for the consumer to filter.
    Char(u16),
    Timer,
    /// `run_window` only: the close button (or Alt+F4 / WM_DELETE_WINDOW)
    /// was pressed. Nothing closes by itself: the driver calls
    /// `wind::close(hwnd)` to end the loop, or ignores it to stay open.
    #[cfg_attr(target_os = "macos", allow(dead_code))] // macOS: no decorated windows yet (main thread only)
    Close,
    /// `run_window` only: new client size in physical pixels. Also sent
    /// once right after `on_create`, so the driver always knows its size.
    #[cfg_attr(target_os = "macos", allow(dead_code))] // macOS: no decorated windows yet (main thread only)
    Resize(u32, u32),
    /// The window gained (true) or lost keyboard focus (a `run_window`
    /// window, and the overlay: its pointer shows again when it loses it).
    Focus(bool),
}

/// A normal decorated top-level window for `run_window`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", allow(dead_code))] // macOS: no decorated windows yet (main thread only)
pub struct WindowSpec {
    /// Title bar text (passed through as is).
    pub title: String,
    /// Initial client size in logical pixels (scaled by the monitor's DPI).
    pub w: u32,
    pub h: u32,
    /// Whether the user can resize/maximise the window.
    pub resizable: bool,
    /// Minimum client size in logical pixels (only enforced when resizable).
    pub min: (u32, u32),
    /// Which title-bar buttons the OS frame shows.
    pub controls: Controls,
    /// Create the window without showing it (shown later from the tray).
    pub hidden: bool,
}

/// The title-bar buttons of a `run_window` window. The title bar itself is
/// the OS's (the design boards: "the OS draws the title bar; everything
/// inside is ours"), so these are the real caption buttons: Snap Layouts,
/// Alt+F4, Win+Up/Down, the system menu and the window manager's own
/// shortcuts all work as in any other app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", allow(dead_code))] // macOS: no decorated windows yet (main thread only)
pub enum Controls {
    /// Minimize, maximize/restore and close: resizable windows (History,
    /// Edit).
    MinMaxClose,
    /// Minimize and close: fixed-size windows (Settings, the launcher, the
    /// update dialog). Windows still shows a disabled maximize button
    /// between them, as for every fixed-size window with a minimize box.
    MinClose,
    /// Close only: modal questions (a dialog to the window manager).
    Close,
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
impl Controls {
    pub fn minimize(self) -> bool {
        self != Controls::Close
    }
    pub fn maximize(self) -> bool {
        self == Controls::MinMaxClose
    }
}

/// `_MOTIF_WM_HINTS` (flags, functions, decorations, input mode, status)
/// for `controls`: the X window manager offers (and draws buttons for)
/// only these actions. Move and close always; minimize unless a dialog;
/// maximize and resize only for a resizable window.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn motif_hints(controls: Controls, resizable: bool) -> [u32; 5] {
    const FUNCTIONS: u32 = 1 << 0;
    const DECORATIONS: u32 = 1 << 1;
    // MWM_FUNC_* / MWM_DECOR_*.
    const F_RESIZE: u32 = 1 << 1;
    const F_MOVE: u32 = 1 << 2;
    const F_MINIMIZE: u32 = 1 << 3;
    const F_MAXIMIZE: u32 = 1 << 4;
    const F_CLOSE: u32 = 1 << 5;
    const D_BORDER: u32 = 1 << 1;
    const D_RESIZEH: u32 = 1 << 2;
    const D_TITLE: u32 = 1 << 3;
    const D_MENU: u32 = 1 << 4;
    const D_MINIMIZE: u32 = 1 << 5;
    const D_MAXIMIZE: u32 = 1 << 6;
    let (min, max) = (controls.minimize(), controls.maximize() && resizable);
    let pick = |on: bool, bit: u32| if on { bit } else { 0 };
    let functions = F_MOVE | F_CLOSE | pick(min, F_MINIMIZE) | pick(max, F_MAXIMIZE) | pick(resizable, F_RESIZE);
    let decorations = D_BORDER | D_TITLE | D_MENU | pick(min, D_MINIMIZE) | pick(max, D_MAXIMIZE) | pick(resizable, D_RESIZEH);
    [FUNCTIONS | DECORATIONS, functions, decorations, 0, 0]
}

/// Colours for the OS-drawn title bar and window border, so the caption
/// reads as part of the design surface under it (`Driver::frame_colors`).
/// They follow the app's own theme (Settings > Theme), never the OS's.
/// Windows 11: DWM immersive dark mode plus caption, title text and border
/// colours (Windows 10: dark mode only); Linux: a dark/light hint to the
/// window manager (`_GTK_THEME_VARIANT`); macOS: a transparent title bar
/// over the window background in the matching appearance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub struct FrameColors {
    pub dark: bool,
    /// Title bar background (`[r, g, b]`): the window's top surface.
    pub caption: [u8; 3],
    /// The title text (the design's `--tx`).
    pub text: [u8; 3],
    /// The 1 px window border: the caption colour, so the frame vanishes
    /// into the window (Windows 11).
    pub border: [u8; 3],
}

/// What the OS's title bar covers of a window whose content runs under
/// it (`Driver::under_titlebar`), in logical px: macOS's transparent
/// title bar over a full-size content view (the standard 28 px; the
/// traffic lights, 12 px dots centred at x 20, 40 and 60, y 14, in a
/// 72 px no-go zone at its left). Elsewhere the OS draws its title bar
/// above the client area and nothing is covered: layouts start at the
/// top of the client area and never bake a title bar in.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Overlap {
    /// The title bar's height over the content (the drag strip).
    pub top: f32,
    /// The window buttons' zone at the window's left edge (on screen, in
    /// right-to-left languages too: AppKit keeps them on the left).
    pub left: f32,
}

impl Overlap {
    pub const NONE: Overlap = Overlap { top: 0.0, left: 0.0 };
    pub const MACOS: Overlap = Overlap { top: 28.0, left: 72.0 };

    /// This platform's.
    pub const fn native() -> Overlap {
        if cfg!(target_os = "macos") { Overlap::MACOS } else { Overlap::NONE }
    }

    /// The window buttons' zone as (leading, trailing) insets of a layout
    /// drawn left to right and mirrored in a right-to-left language (the
    /// zone stays at the window's left on screen, so it is the layout's
    /// trailing end there).
    pub fn sides(self, rtl: bool) -> (f32, f32) {
        if rtl { (0.0, self.left) } else { (self.left, 0.0) }
    }

    /// How far in from a window edge a row that starts `base` px in goes
    /// when a zone `zone` px wide is at that edge ([`Overlap::sides`]):
    /// 12 px past the zone (board 12: macOS rows start at x 84 instead of
    /// 18), never nearer the edge than `base`.
    pub fn past(base: f32, zone: f32) -> f32 {
        if zone > 0.0 { base.max(zone + 12.0) } else { base }
    }
}

/// A window's title with the unsaved-changes marker where the OS has no
/// other: a leading `*` on Windows and X11 ("*2026-10-05_14-32.png —
/// Rustshot"); macOS shows the document-edited dot in the close button
/// instead (`setDocumentEdited:`), so the text stays as it is there.
pub(crate) fn marked_title(title: &str, edited: bool) -> String {
    if edited && !cfg!(target_os = "macos") { format!("*{title}") } else { title.to_string() }
}

/// The title a `run_window` window shows, kept in step with its driver:
/// its title in the current language (`Driver::title`) and the unsaved
/// marker (`Driver::edited`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Title {
    base: String,
    edited: bool,
}

impl Title {
    pub(crate) fn new(base: &str) -> Title {
        Title { base: base.to_string(), edited: false }
    }

    /// The text to show.
    pub(crate) fn shown(&self) -> String {
        marked_title(&self.base, self.edited)
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn is_edited(&self) -> bool {
        self.edited
    }

    /// The language switched (`relocalize`'s `Some(title)`): the text to
    /// show when it changed.
    pub(crate) fn retitle(&mut self, title: Option<String>) -> Option<String> {
        let t = title?;
        (t != self.base).then(|| {
            self.base = t;
            self.shown()
        })
    }

    /// The unsaved state now: the text to show when it changed.
    pub(crate) fn set_edited(&mut self, on: bool) -> Option<String> {
        (on != self.edited).then(|| {
            self.edited = on;
            self.shown()
        })
    }
}

/// Logical size → physical pixels at `scale` (never below 1 px).
#[cfg_attr(target_os = "macos", allow(dead_code))] // macOS: no decorated windows yet (main thread only)
pub(crate) fn to_phys(v: u32, scale: f32) -> u32 {
    ((v as f32 * scale).round() as u32).max(1)
}

/// Top-left that centres a `w`×`h` outer rect inside `area` (x, y, w, h),
/// clamped so the title bar never starts above/left of the area.
#[cfg_attr(target_os = "macos", allow(dead_code))] // macOS: no decorated windows yet (main thread only)
pub(crate) fn centre_in(area: (i32, i32, i32, i32), w: i32, h: i32) -> (i32, i32) {
    let (ax, ay, aw, ah) = area;
    (ax + ((aw - w) / 2).max(0), ay + ((ah - h) / 2).max(0))
}

/// Top-left that keeps a `w`×`h` outer rect at `(x, y)` inside `area`
/// (x, y, w, h): moved only as far as needed; the top-left wins when it
/// does not fit.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(crate) fn keep_inside(area: (i32, i32, i32, i32), x: i32, y: i32, w: i32, h: i32) -> (i32, i32) {
    let (ax, ay, aw, ah) = area;
    (x.min(ax + aw - w).max(ax), y.min(ay + ah - h).max(ay))
}

/// For a `run_window` driver: the scale to draw at, and a resize to the
/// logical `w`×`h` when it differs from the one the window was sized for
/// (`sized_for`, 0 = not yet known): the UI size changed elsewhere (the
/// overlay's Ctrl+=) or the monitor's DPI did.
pub fn follow_scale(hwnd: Hwnd, sized_for: &mut f32, w: u32, h: u32) -> f32 {
    let k = scale(hwnd);
    if *sized_for == 0.0 {
        *sized_for = k;
    } else if (k - *sized_for).abs() > 1e-3 {
        *sized_for = k;
        resize(hwnd, w, h);
    }
    k
}

/// Window icon as `_NET_WM_ICON` data: `[w, h, ARGB pixels...]` decoded from
/// an embedded PNG (any 8-bit color type).
#[cfg(any(target_os = "linux", test))]
pub(crate) fn icon_argb(png_bytes: &[u8]) -> Option<Vec<u32>> {
    let im = crate::pngfile::decode(png_bytes).ok()?;
    let mut out = Vec::with_capacity(2 + (im.w * im.h) as usize);
    out.extend([im.w, im.h]);
    out.extend(im.rgba.as_chunks::<4>().0.iter().map(|p| (p[3] as u32) << 24 | (p[0] as u32) << 16 | (p[1] as u32) << 8 | p[2] as u32));
    Some(out)
}

/// `Xft.dpi` from an X resource-manager string (`XResourceManagerString`)
/// as a scale factor (96 dpi = 1.0); `None` when absent or nonsensical.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn xft_scale(resources: &str) -> Option<f32> {
    resources.lines().find_map(|l| {
        let v = l.strip_prefix("Xft.dpi:")?.trim().parse::<f32>().ok()?;
        (48.0..=960.0).contains(&v).then_some(v / 96.0)
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cursor {
    Arrow,
    Cross,
    IBeam,
    SizeNS,
    SizeWE,
    SizeNWSE,
    SizeNESW,
    Move,
    /// No pointer over the window (the overlay's crosshair stands in for
    /// it): Windows `SetCursor(NULL)` on the client area, X11 a blank
    /// cursor on our window, macOS `[NSCursor hide]` balanced by `unhide`.
    Hidden,
}

#[cfg(windows)]
pub type Hwnd = windows::Win32::Foundation::HWND;

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Hwnd(pub u64);

#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Hwnd(pub usize);

pub trait Driver {
    /// Window created; stash the handle.
    fn on_create(&mut self, hwnd: Hwnd);
    /// Input/timer event (client coordinates). Returns whether the event
    /// needs a repaint. Backends invalidate after every input event (as a
    /// wndproc would) but after `Ev::Timer` only when this is true, so idle
    /// ticks cost no frame; mouse moves invalidate via `invalidate` instead.
    fn on_event(&mut self, ev: Ev) -> bool;
    /// Compose the current frame as unpremultiplied RGBA, top-down, into a
    /// buffer the driver keeps across frames (no per-frame allocation).
    ///
    /// The buffer is handed out mutably because the presenter converts it
    /// in place (R/B swap) instead of keeping a frame-sized staging copy.
    /// Contract: the driver fully rewrites it on every call, and backends
    /// present each returned frame at most once (every paint path calls
    /// `frame()` first), so its contents after presenting are dead.
    fn frame(&mut self) -> Option<&mut PixBuf>;
    /// What to repaint for the current state, asked wherever a repaint is
    /// requested: rects `[x0, y0, x1, y1]` (client coordinates, end
    /// exclusive; empty = nothing changed), or `None` for the whole window
    /// (the software renderer).
    fn damage(&mut self) -> Option<Vec<[i32; 4]>> {
        None
    }
    /// Windows GDI renderer: paint `rects` of the window into `hdc`
    /// directly. `false` = not handled (present `frame()` instead).
    #[cfg(windows)]
    fn paint(&mut self, _hdc: windows::Win32::Graphics::Gdi::HDC, _rects: &[[i32; 4]]) -> bool {
        false
    }
    /// Cursor for WM_SETCURSOR.
    fn cursor(&self) -> Cursor;
    /// `run_window` only: the title bar and border colours for the current
    /// theme (asked before every paint, applied when they change), or
    /// `None` for the OS defaults.
    fn frame_colors(&self) -> Option<FrameColors> {
        None
    }
    /// Window is being destroyed (loop ends after this).
    fn on_quit(&mut self) {}
    /// `run_window` only: the title in the current language, asked when
    /// the UI language switches (`None`: keep the one it has).
    fn title(&self) -> Option<String> {
        None
    }
    /// `run_window` only: the window's document has unsaved changes
    /// (asked after every repaint): the title's marker on Windows and
    /// X11, the document-edited dot on macOS ([`marked_title`]).
    fn edited(&self) -> bool {
        false
    }
    /// `run_window` only, asked once before the window is made: our
    /// content runs under the OS's title bar where it can be transparent
    /// (macOS: a full-size content view with the title hidden; the header
    /// row is the visual title), leaving [`Overlap::native`] clear.
    /// Windows and X11 keep their title bar above the client area either
    /// way.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn under_titlebar(&self) -> bool {
        false
    }
    /// `run_window` with [`Driver::under_titlebar`] only: whether a press
    /// at `(x, y)` (client px) in the title bar's drag strip moves the
    /// window (true: nothing of ours is there) or is ours (a button that
    /// reaches into the strip).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn drags_window(&self, _x: i32, _y: i32) -> bool {
        true
    }
}

/// The UI language switched since `seen` (a window's last look at
/// [`crate::i18n::generation`]): the driver lays itself out again (an
/// `Ev::Resize` to the same `size`) and its title in the new language, if
/// it has one, comes back (`Some(None)`: none; `None`: no switch).
pub fn relocalize(seen: &mut u64, drv: &mut dyn Driver, size: (u32, u32)) -> Option<Option<String>> {
    let g = crate::i18n::generation();
    if *seen == g {
        return None;
    }
    *seen = g;
    if size.0 > 0 && size.1 > 0 {
        drv.on_event(Ev::Resize(size.0, size.1));
    }
    Some(drv.title())
}

/// Virtual-key codes (Win32 numbering, shared by every platform backend).
pub mod key {
    pub const BACK: u32 = 0x08;
    pub const TAB: u32 = 0x09;
    pub const RETURN: u32 = 0x0D;
    pub const ESCAPE: u32 = 0x1B;
    pub const SPACE: u32 = 0x20;
    pub const PAGEUP: u32 = 0x21;
    pub const PAGEDOWN: u32 = 0x22;
    pub const END: u32 = 0x23;
    pub const HOME: u32 = 0x24;
    pub const LEFT: u32 = 0x25;
    pub const UP: u32 = 0x26;
    pub const RIGHT: u32 = 0x27;
    pub const DOWN: u32 = 0x28;
    pub const DELETE: u32 = 0x2E;
    pub const INSERT: u32 = 0x2D;
    pub const PRINTSCREEN: u32 = 0x2C;
    /// VK_NUMPAD0 (the keypad digits follow: 0x60..=0x69).
    pub const NUMPAD0: u32 = 0x60;
    /// VK_ADD / VK_SUBTRACT: the keypad's + and -.
    pub const ADD: u32 = 0x6B;
    pub const SUBTRACT: u32 = 0x6D;
    /// VK_OEM_PLUS: the =/+ key (US layout; the + key elsewhere).
    pub const EQUALS: u32 = 0xBB;
    /// VK_OEM_MINUS: the -/_ key.
    pub const MINUS: u32 = 0xBD;
    /// VK_OEM_4 / VK_OEM_6: the [ and ] keys (US layout).
    pub const LBRACKET: u32 = 0xDB;
    pub const RBRACKET: u32 = 0xDD;
}

#[cfg(windows)]
#[path = "wind_win.rs"]
mod imp;
#[cfg(target_os = "linux")]
#[path = "wind_linux.rs"]
mod imp;
#[cfg(target_os = "macos")]
#[path = "wind_macos.rs"]
mod imp;

pub use imp::*;

/// Request a repaint of whatever `drv` reports as damaged.
pub fn request(hwnd: Hwnd, drv: &mut dyn Driver) {
    match drv.damage() {
        None => invalidate(hwnd),
        #[cfg(windows)]
        Some(rects) => imp::invalidate_rects(hwnd, &rects),
        #[cfg(not(windows))]
        Some(rects) => {
            if !rects.is_empty() {
                invalidate(hwnd)
            }
        }
    }
}

/// Idle cadence (hotkey/upload polling, caret blink).
pub const SLOW_TICK_MS: u64 = 150;
/// Cadence while an animation runs.
pub const FAST_TICK_MS: u64 = 16;

/// Per-window timer cadence: the windows currently on the fast tick (keyed
/// by raw handle). Every window starts slow, so the overlay and a dialog on
/// another thread switch independently.
#[derive(Default, Debug)]
pub(crate) struct Cadence {
    fast: Vec<u64>,
}

impl Cadence {
    pub(crate) const fn new() -> Self {
        Cadence { fast: Vec::new() }
    }

    /// Record `on` for `win`; true when its cadence changed.
    pub(crate) fn set(&mut self, win: u64, on: bool) -> bool {
        let pos = self.fast.iter().position(|&w| w == win);
        match (pos, on) {
            (None, true) => self.fast.push(win),
            (Some(i), false) => {
                self.fast.swap_remove(i);
            }
            _ => return false,
        }
        true
    }

    pub(crate) fn tick_ms(&self, win: u64) -> u64 {
        if self.fast.contains(&win) { FAST_TICK_MS } else { SLOW_TICK_MS }
    }

    /// The window is gone (its handle may be reused): drop its entry.
    pub(crate) fn forget(&mut self, win: u64) {
        self.set(win, false);
    }
}

static CADENCE: std::sync::Mutex<Cadence> = std::sync::Mutex::new(Cadence::new());

fn cadence() -> std::sync::MutexGuard<'static, Cadence> {
    CADENCE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Raw handle as the cadence key.
fn win_key(hwnd: Hwnd) -> u64 {
    #[cfg(windows)]
    {
        hwnd.0 as usize as u64
    }
    #[cfg(target_os = "linux")]
    {
        hwnd.0
    }
    #[cfg(target_os = "macos")]
    {
        hwnd.0 as u64
    }
}

/// Current timer cadence of `hwnd` (each window has its own).
pub fn tick_ms(hwnd: Hwnd) -> u64 {
    cadence().tick_ms(win_key(hwnd))
}

/// Switch `hwnd`'s timer between 16 ms (animating) and 150 ms (idle);
/// other windows keep their cadence.
pub fn set_fast_timer(hwnd: Hwnd, on: bool) {
    let changed = cadence().set(win_key(hwnd), on);
    if changed {
        imp::retime(hwnd, tick_ms(hwnd));
    }
}

/// Backends call this when a window is destroyed.
pub(crate) fn forget_tick(hwnd: Hwnd) {
    cadence().forget(win_key(hwnd));
}
