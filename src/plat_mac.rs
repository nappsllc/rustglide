//! macOS: a Quartz event tap (capture and swallow on the main machine),
//! posted CGEvents (replay on a controlled machine), the display list,
//! and freezing + hiding the pointer while it is away.
//!
//! Both need the Accessibility permission (System Settings → Privacy &
//! Security → Accessibility); [`trusted`] asks for it.

#![allow(non_upper_case_globals)]

use crate::engine::{Engine, Platform};
use crate::keys;
use crate::proto::{Button, Display};
use core::ffi::c_void;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
struct CGPoint {
    x: f64,
    y: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
struct CGSize {
    width: f64,
    height: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

type CGEventRef = *mut c_void;
type TapCallback = extern "C" fn(proxy: *mut c_void, ty: u32, ev: CGEventRef, user: *mut c_void) -> CGEventRef;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn CGGetActiveDisplayList(max: u32, ids: *mut u32, count: *mut u32) -> i32;
    fn CGDisplayBounds(id: u32) -> CGRect;
    fn CGMainDisplayID() -> u32;
    fn CGEventTapCreate(tap: u32, place: u32, options: u32, mask: u64, cb: TapCallback, user: *mut c_void) -> *mut c_void;
    fn CGEventTapEnable(tap: *mut c_void, enable: bool);
    fn CGEventGetLocation(ev: CGEventRef) -> CGPoint;
    fn CGEventGetIntegerValueField(ev: CGEventRef, field: u32) -> i64;
    fn CGEventSetIntegerValueField(ev: CGEventRef, field: u32, v: i64);
    fn CGEventGetDoubleValueField(ev: CGEventRef, field: u32) -> f64;
    fn CGEventGetFlags(ev: CGEventRef) -> u64;
    fn CGEventSetFlags(ev: CGEventRef, flags: u64);
    fn CGEventSourceCreate(state: i32) -> *mut c_void;
    fn CGEventCreateMouseEvent(src: *mut c_void, ty: u32, at: CGPoint, button: u32) -> CGEventRef;
    fn CGEventCreateKeyboardEvent(src: *mut c_void, key: u16, down: bool) -> CGEventRef;
    fn CGEventCreateScrollWheelEvent2(src: *mut c_void, units: u32, count: u32, w1: i32, w2: i32, w3: i32) -> CGEventRef;
    fn CGEventCreate(src: *mut c_void) -> CGEventRef;
    fn CGEventPost(tap: u32, ev: CGEventRef);
    fn CGWarpMouseCursorPosition(p: CGPoint) -> i32;
    fn CGAssociateMouseAndMouseCursorPosition(connected: bool) -> i32;
    fn CGDisplayHideCursor(id: u32) -> i32;
    fn CGDisplayShowCursor(id: u32) -> i32;
    fn CGEventSourceSetLocalEventsSuppressionInterval(src: *mut c_void, seconds: f64);
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
    // Private but long-standing: lets a background app hide the pointer.
    fn _CGSDefaultConnection() -> i32;
    fn CGSSetConnectionProperty(cid: i32, target: i32, key: *const c_void, value: *const c_void) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFMachPortCreateRunLoopSource(alloc: *const c_void, port: *mut c_void, order: isize) -> *mut c_void;
    fn CFRunLoopGetCurrent() -> *mut c_void;
    fn CFRunLoopAddSource(rl: *mut c_void, src: *mut c_void, mode: *const c_void);
    fn CFRunLoopRun();
    fn CFRelease(p: *const c_void);
    fn CFStringCreateWithCString(alloc: *const c_void, s: *const core::ffi::c_char, enc: u32) -> *const c_void;
    fn CFDictionaryCreate(alloc: *const c_void, keys: *const *const c_void, values: *const *const c_void, n: isize, kcb: *const c_void, vcb: *const c_void) -> *const c_void;
    static kCFRunLoopCommonModes: *const c_void;
    static kCFBooleanTrue: *const c_void;
    static kCFTypeDictionaryKeyCallBacks: u8;
    static kCFTypeDictionaryValueCallBacks: u8;
}

const MAGIC: i64 = 0x5247_4C44;
// Event types.
const LEFT_DOWN: u32 = 1;
const LEFT_UP: u32 = 2;
const RIGHT_DOWN: u32 = 3;
const RIGHT_UP: u32 = 4;
const MOVED: u32 = 5;
const LEFT_DRAGGED: u32 = 6;
const RIGHT_DRAGGED: u32 = 7;
const KEY_DOWN: u32 = 10;
const KEY_UP: u32 = 11;
const FLAGS_CHANGED: u32 = 12;
const SCROLL: u32 = 22;
const OTHER_DOWN: u32 = 25;
const OTHER_UP: u32 = 26;
const OTHER_DRAGGED: u32 = 27;
const TAP_DISABLED_TIMEOUT: u32 = 0xFFFF_FFFE;
const TAP_DISABLED_USER: u32 = 0xFFFF_FFFF;
// Fields.
const F_CLICK_STATE: u32 = 1;
const F_BUTTON: u32 = 3;
const F_DELTA_X: u32 = 4;
const F_DELTA_Y: u32 = 5;
const F_KEYCODE: u32 = 9;
const F_SCROLL_Y: u32 = 11;
const F_SCROLL_X: u32 = 12;
const F_USER_DATA: u32 = 42;
const F_SCROLL_CONTINUOUS: u32 = 88;
const F_SCROLL_PT_Y: u32 = 96;
const F_SCROLL_PT_X: u32 = 97;
// Flags.
const FLAG_CAPS: u64 = 0x10000;
const FLAG_SHIFT: u64 = 0x20000;
const FLAG_CTRL: u64 = 0x40000;
const FLAG_ALT: u64 = 0x80000;
const FLAG_CMD: u64 = 0x100000;

static ENGINE: OnceLock<Arc<Mutex<Engine>>> = OnceLock::new();
static TAP: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub fn displays() -> Vec<Display> {
    let mut ids = [0u32; 32];
    let mut n = 0u32;
    let mut out = Vec::new();
    unsafe {
        if CGGetActiveDisplayList(32, ids.as_mut_ptr(), &mut n) != 0 {
            return out;
        }
        let main = CGMainDisplayID();
        for &id in &ids[..n as usize] {
            let b = CGDisplayBounds(id);
            out.push(Display {
                x: b.origin.x.round() as i32,
                y: b.origin.y.round() as i32,
                w: b.size.width.round().max(1.0) as u32,
                h: b.size.height.round().max(1.0) as u32,
                primary: id == main,
                name: format!("Display {id}"),
            });
        }
    }
    out.sort_by_key(|d| (d.x, d.y));
    out
}

/// Whether we have the Accessibility permission; `prompt` shows the
/// system's request (once per launch).
pub fn trusted(prompt: bool) -> bool {
    unsafe {
        if !prompt {
            return AXIsProcessTrustedWithOptions(core::ptr::null());
        }
        let k = CFStringCreateWithCString(core::ptr::null(), c"AXTrustedCheckOptionPrompt".as_ptr(), 0x0800_0100);
        let keys = [k];
        let vals = [kCFBooleanTrue];
        let d = CFDictionaryCreate(
            core::ptr::null(),
            keys.as_ptr(),
            vals.as_ptr(),
            1,
            &kCFTypeDictionaryKeyCallBacks as *const u8 as *const c_void,
            &kCFTypeDictionaryValueCallBacks as *const u8 as *const c_void,
        );
        let r = AXIsProcessTrustedWithOptions(d);
        CFRelease(d);
        CFRelease(k);
        r
    }
}

pub fn open_accessibility_settings() {
    let _ = std::process::Command::new("open").arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility").spawn();
}

// --- capture ------------------------------------------------------------------------

pub fn start_capture(e: Arc<Mutex<Engine>>) {
    let _ = ENGINE.set(e);
    std::thread::Builder::new()
        .name("rglide-tap".into())
        .spawn(|| unsafe {
            let mask: u64 = [LEFT_DOWN, LEFT_UP, RIGHT_DOWN, RIGHT_UP, MOVED, LEFT_DRAGGED, RIGHT_DRAGGED, KEY_DOWN, KEY_UP, FLAGS_CHANGED, SCROLL, OTHER_DOWN, OTHER_UP, OTHER_DRAGGED]
                .iter()
                .fold(0, |m, t| m | (1u64 << t));
            // Retry until the Accessibility permission is granted.
            let tap = loop {
                let t = CGEventTapCreate(1, 0, 0, mask, tap_cb, core::ptr::null_mut());
                if !t.is_null() {
                    break t;
                }
                std::thread::sleep(Duration::from_secs(2));
            };
            TAP.store(tap as usize, std::sync::atomic::Ordering::SeqCst);
            let src = CFMachPortCreateRunLoopSource(core::ptr::null(), tap, 0);
            CFRunLoopAddSource(CFRunLoopGetCurrent(), src, kCFRunLoopCommonModes);
            CGEventTapEnable(tap, true);
            CFRunLoopRun();
        })
        .ok();
}

pub fn capturing() -> bool {
    TAP.load(std::sync::atomic::Ordering::SeqCst) != 0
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

/// Modifier key (kVK) → the device-dependent flag bit that says it is down.
fn modifier_bit(kvk: u16) -> Option<u64> {
    Some(match kvk {
        0x3B => 0x1,    // left control
        0x38 => 0x2,    // left shift
        0x3C => 0x4,    // right shift
        0x37 => 0x8,    // left command
        0x36 => 0x10,   // right command
        0x3A => 0x20,   // left option
        0x3D => 0x40,   // right option
        0x3E => 0x2000, // right control
        _ => return None,
    })
}

extern "C" fn tap_cb(_proxy: *mut c_void, ty: u32, ev: CGEventRef, _user: *mut c_void) -> CGEventRef {
    unsafe {
        if ty == TAP_DISABLED_TIMEOUT || ty == TAP_DISABLED_USER {
            let t = TAP.load(std::sync::atomic::Ordering::SeqCst);
            if t != 0 {
                CGEventTapEnable(t as *mut c_void, true);
            }
            return ev;
        }
        if CGEventGetIntegerValueField(ev, F_USER_DATA) == MAGIC {
            return ev;
        }
        let eat = match ty {
            MOVED | LEFT_DRAGGED | RIGHT_DRAGGED | OTHER_DRAGGED => {
                let p = CGEventGetLocation(ev);
                let d = (CGEventGetIntegerValueField(ev, F_DELTA_X) as f64, CGEventGetIntegerValueField(ev, F_DELTA_Y) as f64);
                with_engine(|e| e.on_local_move(p.x.floor() as i32, p.y.floor() as i32, Some(d)))
            }
            LEFT_DOWN | LEFT_UP => with_engine(|e| e.on_local_button(Button::Left, ty == LEFT_DOWN)),
            RIGHT_DOWN | RIGHT_UP => with_engine(|e| e.on_local_button(Button::Right, ty == RIGHT_DOWN)),
            OTHER_DOWN | OTHER_UP => {
                let b = match CGEventGetIntegerValueField(ev, F_BUTTON) {
                    2 => Some(Button::Middle),
                    3 => Some(Button::Back),
                    4 => Some(Button::Forward),
                    _ => None,
                };
                b.is_some_and(|b| with_engine(|e| e.on_local_button(b, ty == OTHER_DOWN)))
            }
            SCROLL => {
                let (dx, dy) = if CGEventGetIntegerValueField(ev, F_SCROLL_CONTINUOUS) != 0 {
                    // Trackpad / smooth: points; ~12 pt per wheel notch.
                    let px = CGEventGetDoubleValueField(ev, F_SCROLL_PT_X);
                    let py = CGEventGetDoubleValueField(ev, F_SCROLL_PT_Y);
                    ((px * 10.0) as i32, (py * 10.0) as i32)
                } else {
                    (CGEventGetIntegerValueField(ev, F_SCROLL_X) as i32 * 120, CGEventGetIntegerValueField(ev, F_SCROLL_Y) as i32 * 120)
                };
                (dx != 0 || dy != 0) && with_engine(|e| e.on_local_wheel(dx, dy))
            }
            KEY_DOWN | KEY_UP => {
                let kvk = CGEventGetIntegerValueField(ev, F_KEYCODE) as u16;
                keys::from_mac(kvk).is_some_and(|u| with_engine(|e| e.on_local_key(u, ty == KEY_DOWN)))
            }
            FLAGS_CHANGED => {
                let kvk = CGEventGetIntegerValueField(ev, F_KEYCODE) as u16;
                let flags = CGEventGetFlags(ev);
                match (keys::from_mac(kvk), modifier_bit(kvk)) {
                    (Some(u), Some(bit)) => with_engine(|e| e.on_local_key(u, flags & bit != 0)),
                    // Caps Lock: one event per toggle; send a full press.
                    (Some(u), None) if kvk == 0x39 => with_engine(|e| {
                        let a = e.on_local_key(u, true);
                        e.on_local_key(u, false) || a
                    }),
                    _ => false,
                }
            }
            _ => false,
        };
        if eat { core::ptr::null_mut() } else { ev }
    }
}

// --- the engine's hands ----------------------------------------------------------------

pub struct Mac {
    src: usize,
    hidden: bool,
    /// Buttons held (moves become drags while one is).
    buttons: [bool; 5],
    pos: CGPoint,
    last_click: Option<(Button, Instant, CGPoint, i64)>,
    /// Modifier flags of the keys we hold down.
    flags: u64,
}

impl Mac {
    pub fn new() -> Mac {
        let src = unsafe { CGEventSourceCreate(1) }; // HID system state
        unsafe {
            if !src.is_null() {
                CGEventSourceSetLocalEventsSuppressionInterval(src, 0.0);
            }
        }
        Mac { src: src as usize, hidden: false, buttons: [false; 5], pos: CGPoint::default(), last_click: None, flags: 0 }
    }

    fn src(&self) -> *mut c_void {
        self.src as *mut c_void
    }

    fn post(&self, ev: CGEventRef) {
        if ev.is_null() {
            return;
        }
        unsafe {
            CGEventSetIntegerValueField(ev, F_USER_DATA, MAGIC);
            CGEventPost(0, ev);
            CFRelease(ev);
        }
    }
}

// The event source is only used from the thread that owns the engine lock.
unsafe impl Send for Mac {}

fn button_index(b: Button) -> usize {
    match b {
        Button::Left => 0,
        Button::Right => 1,
        Button::Middle => 2,
        Button::Back => 3,
        Button::Forward => 4,
    }
}

impl Platform for Mac {
    fn cursor(&mut self) -> (i32, i32) {
        unsafe {
            let e = CGEventCreate(core::ptr::null_mut());
            if e.is_null() {
                return (0, 0);
            }
            let p = CGEventGetLocation(e);
            CFRelease(e);
            (p.x as i32, p.y as i32)
        }
    }

    fn warp(&mut self, x: i32, y: i32) {
        unsafe {
            CGWarpMouseCursorPosition(CGPoint { x: x as f64, y: y as f64 });
            CGAssociateMouseAndMouseCursorPosition(true);
        }
    }

    fn hide(&mut self) {
        if self.hidden {
            return;
        }
        self.hidden = true;
        unsafe {
            let cid = _CGSDefaultConnection();
            let k = CFStringCreateWithCString(core::ptr::null(), c"SetsCursorInBackground".as_ptr(), 0x0800_0100);
            CGSSetConnectionProperty(cid, cid, k, kCFBooleanTrue);
            CFRelease(k);
            CGDisplayHideCursor(CGMainDisplayID());
            // Freeze the pointer; the tap still gets the motion deltas.
            CGAssociateMouseAndMouseCursorPosition(false);
        }
    }

    fn show(&mut self) {
        if !self.hidden {
            return;
        }
        self.hidden = false;
        unsafe {
            CGAssociateMouseAndMouseCursorPosition(true);
            CGDisplayShowCursor(CGMainDisplayID());
        }
    }

    fn inject_move(&mut self, x: i32, y: i32) {
        let p = CGPoint { x: x as f64, y: y as f64 };
        let (ty, btn) = if self.buttons[0] {
            (LEFT_DRAGGED, 0)
        } else if self.buttons[1] {
            (RIGHT_DRAGGED, 1)
        } else if self.buttons[2..].iter().any(|b| *b) {
            (OTHER_DRAGGED, 2)
        } else {
            (MOVED, 0)
        };
        unsafe {
            let ev = CGEventCreateMouseEvent(self.src(), ty, p, btn);
            if !ev.is_null() {
                CGEventSetIntegerValueField(ev, F_DELTA_X, (p.x - self.pos.x) as i64);
                CGEventSetIntegerValueField(ev, F_DELTA_Y, (p.y - self.pos.y) as i64);
            }
            self.post(ev);
        }
        self.pos = p;
    }

    fn inject_button(&mut self, b: Button, down: bool) {
        let i = button_index(b);
        self.buttons[i] = down;
        let (ty, num) = match (b, down) {
            (Button::Left, true) => (LEFT_DOWN, 0),
            (Button::Left, false) => (LEFT_UP, 0),
            (Button::Right, true) => (RIGHT_DOWN, 1),
            (Button::Right, false) => (RIGHT_UP, 1),
            (_, true) => (OTHER_DOWN, i as u32),
            (_, false) => (OTHER_UP, i as u32),
        };
        // Click count: double clicks need it on macOS.
        let mut count = 1;
        if down {
            if let Some((lb, t, p, c)) = self.last_click
                && lb == b
                && t.elapsed() < Duration::from_millis(500)
                && (p.x - self.pos.x).abs() < 5.0
                && (p.y - self.pos.y).abs() < 5.0
            {
                count = c + 1;
            }
            self.last_click = Some((b, Instant::now(), self.pos, count));
        } else if let Some((lb, _, _, c)) = self.last_click
            && lb == b
        {
            count = c;
        }
        unsafe {
            let ev = CGEventCreateMouseEvent(self.src(), ty, self.pos, num);
            if !ev.is_null() {
                CGEventSetIntegerValueField(ev, F_CLICK_STATE, count);
                if i >= 2 {
                    CGEventSetIntegerValueField(ev, F_BUTTON, i as i64);
                }
            }
            self.post(ev);
        }
    }

    fn inject_wheel(&mut self, dx: i32, dy: i32) {
        unsafe {
            let ev = if dx % 120 == 0 && dy % 120 == 0 {
                CGEventCreateScrollWheelEvent2(self.src(), 1, 2, dy / 120, dx / 120, 0)
            } else {
                // Fine-grained (trackpad, high-resolution wheel): pixels.
                CGEventCreateScrollWheelEvent2(self.src(), 0, 2, dy / 10, dx / 10, 0)
            };
            self.post(ev);
        }
    }

    fn inject_key(&mut self, usage: u16, down: bool) {
        let flag = match usage {
            keys::L_SHIFT | keys::R_SHIFT => FLAG_SHIFT,
            keys::L_CTRL | keys::R_CTRL => FLAG_CTRL,
            keys::L_ALT | keys::R_ALT => FLAG_ALT,
            keys::L_GUI | keys::R_GUI => FLAG_CMD,
            _ => 0,
        };
        if flag != 0 {
            if down {
                self.flags |= flag;
            } else {
                self.flags &= !flag;
            }
        }
        let Some(kvk) = keys::to_mac(usage) else { return };
        unsafe {
            let ev = CGEventCreateKeyboardEvent(self.src(), kvk, down);
            if !ev.is_null() {
                let keep = CGEventGetFlags(ev) & !(FLAG_SHIFT | FLAG_CTRL | FLAG_ALT | FLAG_CMD | FLAG_CAPS);
                CGEventSetFlags(ev, keep | self.flags);
            }
            self.post(ev);
        }
    }
}

/// Start at login: a LaunchAgent plist in ~/Library/LaunchAgents.
fn agent_path() -> Option<std::path::PathBuf> {
    Some(std::path::PathBuf::from(std::env::var_os("HOME")?).join("Library/LaunchAgents/app.rustglide.plist"))
}

pub fn set_autostart(on: bool) -> bool {
    let Some(p) = agent_path() else { return false };
    if !on {
        let _ = std::fs::remove_file(&p);
        return true;
    }
    let Ok(exe) = std::env::current_exe() else { return false };
    let plist = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict>\n<key>Label</key><string>app.rustglide</string>\n<key>ProgramArguments</key><array><string>{}</string><string>--hidden</string></array>\n<key>RunAtLoad</key><true/>\n</dict></plist>\n",
        exe.display()
    );
    let _ = std::fs::create_dir_all(p.parent().unwrap());
    std::fs::write(p, plist).is_ok()
}

pub fn autostart_enabled() -> bool {
    agent_path().is_some_and(|p| p.exists())
}
