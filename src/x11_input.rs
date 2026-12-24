//! X11: raw XInput2 events (capture on the main machine), pointer and
//! keyboard grabs (swallowing them while the pointer is away), XTEST
//! (replay on a controlled machine) and hiding the pointer.
//!
//! X11 has no hook that can eat single events, so the input is grabbed as
//! a whole when the pointer leaves and given back when it returns. Raw
//! events reach us either way, with the server's pointer acceleration
//! already applied, so the capture thread does not care who has the grab.

use crate::engine::{Engine, Platform};
use crate::keys;
use crate::plat_linux::{self, Notches};
use crate::proto::Button;
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::xfixes::ConnectionExt as _;
use x11rb::protocol::xinput::{self, ConnectionExt as _, DeviceClassData, Fp3232, KeyEventFlags, PointerEventFlags, ScrollType, ValuatorMode, XIEventMask};
use x11rb::protocol::xkb::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    self, AtomEnum, ConfigureWindowAux, ConnectionExt as _, CreateGCAux, CreateWindowAux, Cursor, EventMask, GrabMode, GrabStatus, ModMask, Rectangle, Window, WindowClass,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::CURRENT_TIME;

/// X keycodes are evdev codes plus this.
const EVDEV: u16 = 8;

fn button_code(b: Button) -> u8 {
    match b {
        Button::Left => 1,
        Button::Middle => 2,
        Button::Right => 3,
        Button::Back => 8,
        Button::Forward => 9,
    }
}

fn button_of(code: u32) -> Option<Button> {
    Some(match code {
        1 => Button::Left,
        2 => Button::Middle,
        3 => Button::Right,
        8 => Button::Back,
        9 => Button::Forward,
        _ => return None,
    })
}

// --- capture ---------------------------------------------------------------------

/// How a device's axes read.
#[derive(Clone, Default, Debug)]
struct Device {
    /// Axis 0 / 1 give positions, not motion (a tablet, a virtual
    /// machine's pointer): (minimum, maximum).
    abs: [Option<(f64, f64)>; 2],
    /// Scroll axes: (axis, horizontal, units per notch).
    scroll: Vec<(u16, bool, f64)>,
    /// The last position of an absolute device, 0..1.
    last: [Option<f64>; 2],
}

fn fp(v: Fp3232) -> f64 {
    f64::from(v.integral) + f64::from(v.frac) / 4_294_967_296.0
}

fn device(c: &RustConnection, id: u16) -> Device {
    let mut d = Device::default();
    let Some(r) = c.xinput_xi_query_device(id).ok().and_then(|k| k.reply().ok()) else { return d };
    for class in r.infos.iter().flat_map(|i| &i.classes) {
        match &class.data {
            DeviceClassData::Valuator(v) if v.number < 2 && v.mode == ValuatorMode::ABSOLUTE && fp(v.max) > fp(v.min) => {
                d.abs[v.number as usize] = Some((fp(v.min), fp(v.max)));
            }
            DeviceClassData::Scroll(s) if fp(s.increment) != 0.0 => d.scroll.push((s.number, s.scroll_type == ScrollType::HORIZONTAL, fp(s.increment))),
            _ => {}
        }
    }
    d
}

/// The values of a raw event by axis.
fn axes(mask: &[u32], values: &[Fp3232]) -> Vec<(u16, f64)> {
    let set = (0..mask.len() as u16 * 32).filter(|i| mask[*i as usize / 32] & (1 << (i % 32)) != 0);
    set.zip(values.iter().map(|v| fp(*v))).collect()
}

/// Watch the mouse and keyboard on a thread and a connection of their own.
pub fn start_capture(e: Arc<Mutex<Engine>>) {
    std::thread::Builder::new()
        .name("rglide-xinput".into())
        .spawn(move || {
            loop {
                if let Err(err) = capture(&e) {
                    plat_linux::set_status(false, false, &format!("Can't watch the mouse and keyboard: {err}."));
                }
                std::thread::sleep(Duration::from_secs(3));
            }
        })
        .ok();
}

fn capture(e: &Mutex<Engine>) -> anyhow::Result<()> {
    let (c, root) = crate::x11::connect().ok_or_else(|| anyhow::anyhow!("no X server"))?;
    let v = c.xinput_xi_query_version(2, 2)?.reply()?;
    if (v.major_version, v.minor_version) < (2, 1) {
        anyhow::bail!("the X server has no XInput 2.1");
    }
    // The desktop's own key repeat setting (see `plat_linux::local_key`).
    if c.xkb_use_extension(1, 0)?.reply().is_ok()
        && let Ok(r) = c.xkb_get_controls(xkb::ID::USE_CORE_KBD.into())?.reply()
    {
        plat_linux::set_repeat_timing(r.repeat_delay, r.repeat_interval);
    }
    let mask = XIEventMask::RAW_MOTION | XIEventMask::RAW_BUTTON_PRESS | XIEventMask::RAW_BUTTON_RELEASE | XIEventMask::RAW_KEY_PRESS | XIEventMask::RAW_KEY_RELEASE;
    let sel = [
        xinput::EventMask { deviceid: xinput::Device::ALL_MASTER.into(), mask: vec![mask] },
        xinput::EventMask { deviceid: xinput::Device::ALL.into(), mask: vec![XIEventMask::HIERARCHY] },
    ];
    c.xinput_xi_select_events(root, &sel)?.check()?;
    plat_linux::set_status(true, false, "Ready: this X11 session can share its mouse and keyboard.");
    let mut devices: HashMap<u16, Device> = HashMap::new();
    let mut down: BTreeSet<u32> = BTreeSet::new();
    loop {
        // While the pointer is here only its latest position matters: one
        // look for everything that is queued.
        let mut look = false;
        let mut next = Some(c.wait_for_event()?);
        while let Some(ev) = next {
            match ev {
                Event::XinputHierarchy(_) => devices.clear(),
                Event::XinputRawMotion(m) => {
                    let d = devices.entry(m.sourceid).or_insert_with(|| device(&c, m.sourceid));
                    let mut mv = [0.0f64; 2];
                    let mut wheel = [0.0f64; 2];
                    for (axis, v) in axes(&m.valuator_mask, &m.axisvalues) {
                        if let Some(&(_, horizontal, unit)) = d.scroll.iter().find(|s| s.0 == axis) {
                            wheel[usize::from(!horizontal)] += v / unit * 120.0;
                        } else if axis < 2 {
                            let i = axis as usize;
                            mv[i] = match d.abs[i] {
                                None => v,
                                Some((lo, hi)) => {
                                    let p = (v - lo) / (hi - lo);
                                    let was = d.last[i].replace(p);
                                    let g = c.setup().roots.iter().find(|r| r.root == root);
                                    let size = g.map_or(1920, |r| if i == 0 { r.width_in_pixels } else { r.height_in_pixels });
                                    was.map_or(0.0, |w| (p - w) * f64::from(size))
                                }
                            };
                        }
                    }
                    let mut g = e.lock().unwrap();
                    if mv != [0.0; 2] {
                        if g.remote() {
                            g.on_local_move(0, 0, Some((mv[0], mv[1])));
                        } else {
                            look = true;
                        }
                    }
                    if wheel != [0.0; 2] {
                        // X scrolls down for positive values, the engine up.
                        g.on_local_wheel(wheel[0].round() as i32, -wheel[1].round() as i32);
                    }
                }
                Event::XinputRawButtonPress(b) => raw_button(&c, e, &mut devices, &b, true),
                Event::XinputRawButtonRelease(b) => raw_button(&c, e, &mut devices, &b, false),
                Event::XinputRawKeyPress(k) if !k.flags.contains(KeyEventFlags::KEY_REPEAT) && down.insert(k.detail) => {
                    if let Some(u) = usage(k.detail) {
                        plat_linux::local_key(e, u, true);
                    }
                }
                Event::XinputRawKeyRelease(k) if down.remove(&k.detail) => {
                    if let Some(u) = usage(k.detail) {
                        plat_linux::local_key(e, u, false);
                    }
                }
                _ => {}
            }
            next = c.poll_for_event()?;
        }
        if look && let Some((x, y)) = crate::x11::pointer(&c, root) {
            let mut g = e.lock().unwrap();
            if !g.remote() {
                g.on_local_move(x, y, None);
            }
        }
    }
}

fn usage(keycode: u32) -> Option<u16> {
    keys::from_linux(u16::try_from(keycode).ok()?.checked_sub(EVDEV)?)
}

fn raw_button(c: &RustConnection, e: &Mutex<Engine>, devices: &mut HashMap<u16, Device>, b: &xinput::RawButtonPressEvent, down: bool) {
    if let Some(b) = button_of(b.detail) {
        e.lock().unwrap().on_local_button(b, down);
        return;
    }
    // The wheel as buttons 4 to 7, unless its scroll axis said it already.
    let d = devices.entry(b.sourceid).or_insert_with(|| device(c, b.sourceid));
    if !down || !d.scroll.is_empty() || b.flags.contains(PointerEventFlags::POINTER_EMULATED) {
        return;
    }
    let (dx, dy) = match b.detail {
        4 => (0, 120),
        5 => (0, -120),
        6 => (-120, 0),
        7 => (120, 0),
        _ => return,
    };
    e.lock().unwrap().on_local_wheel(dx, dy);
}

// --- the engine's hands --------------------------------------------------------------

pub struct X11 {
    con: Option<Con>,
    /// Keys we hold down (X repeats them itself; the sender's own repeats
    /// must not double that).
    held: BTreeSet<u16>,
    wheel: [Notches; 2],
}

struct Con {
    c: RustConnection,
    root: Window,
    /// One invisible pixel: the pointer is confined to it while away, so
    /// it cannot set off hot corners or panels.
    pen: Window,
    blank: Cursor,
    xfixes: bool,
    /// We have the pointer and keyboard grabs.
    grabbed: bool,
    hidden: bool,
}

impl X11 {
    pub fn new() -> X11 {
        X11 { con: Con::open(), held: BTreeSet::new(), wheel: Default::default() }
    }

    fn con(&mut self) -> Option<&mut Con> {
        if self.con.is_none() {
            self.con = Con::open();
        }
        let ok = self.con.as_ref().is_some_and(|c| {
            // Nothing here reads events: drop them, and see a lost server.
            loop {
                match c.c.poll_for_event() {
                    Ok(Some(_)) => {}
                    Ok(None) => break true,
                    Err(_) => break false,
                }
            }
        });
        if !ok {
            self.con = None;
        }
        self.con.as_mut()
    }

    /// Send XTEST input: event type, button or keycode, position.
    fn fake(&mut self, inputs: &[(u8, u8)], at: (i32, i32)) {
        let Some(c) = self.con() else { return };
        for &(ty, detail) in inputs {
            let _ = c.c.xtest_fake_input(ty, detail, CURRENT_TIME, c.root, at.0 as i16, at.1 as i16, 0);
        }
        let _ = c.c.flush();
    }
}

impl Con {
    fn open() -> Option<Con> {
        let (c, root) = crate::x11::connect()?;
        let open = || -> anyhow::Result<(Window, Cursor, bool)> {
            c.xtest_get_version(2, 2)?.reply()?;
            let pen = c.generate_id()?;
            c.create_window(0, pen, root, 0, 0, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &CreateWindowAux::new().override_redirect(1))?;
            c.change_property(xproto::PropMode::REPLACE, pen, AtomEnum::WM_NAME, AtomEnum::STRING, 8, 9, b"rustglide")?;
            // A cursor with an empty mask shows nothing.
            let (pix, gc, blank) = (c.generate_id()?, c.generate_id()?, c.generate_id()?);
            c.create_pixmap(1, pix, root, 1, 1)?;
            c.create_gc(gc, pix, &CreateGCAux::new().foreground(0))?;
            c.poly_fill_rectangle(pix, gc, &[Rectangle { x: 0, y: 0, width: 1, height: 1 }])?;
            c.create_cursor(blank, pix, pix, 0, 0, 0, 0, 0, 0, 0, 0)?;
            c.free_gc(gc)?;
            c.free_pixmap(pix)?;
            let xfixes = c.extension_information(x11rb::protocol::xfixes::X11_EXTENSION_NAME)?.is_some() && c.xfixes_query_version(4, 0)?.reply().is_ok();
            // Ctrl+Alt+End (next computer) is ours, whatever Caps, Num or
            // Scroll Lock say; the raw events tell the engine about it. A
            // key another program has already is left alone.
            let end = (keys::to_linux(0x4D).unwrap_or(107) + EVDEV) as u8;
            for locks in 0..8u16 {
                let mut m = ModMask::CONTROL | ModMask::M1;
                for (bit, l) in [ModMask::LOCK, ModMask::M2, ModMask::M3].into_iter().enumerate() {
                    if locks & (1 << bit) != 0 {
                        m |= l;
                    }
                }
                c.grab_key(false, root, m, end, GrabMode::ASYNC, GrabMode::ASYNC)?.ignore_error();
            }
            c.flush()?;
            Ok((pen, blank, xfixes))
        };
        match open() {
            Ok((pen, blank, xfixes)) => Some(Con { c, root, pen, blank, xfixes, grabbed: false, hidden: false }),
            Err(e) => {
                plat_linux::set_status(false, false, &format!("This X server can't share input: {e}."));
                None
            }
        }
    }

    fn grab_pointer(&self, confine: Window) -> bool {
        let mask = EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION;
        self.c
            .grab_pointer(false, self.root, mask, GrabMode::ASYNC, GrabMode::ASYNC, confine, self.blank, CURRENT_TIME)
            .ok()
            .and_then(|k| k.reply().ok())
            .is_some_and(|r| r.status == GrabStatus::SUCCESS)
    }

    fn take(&mut self) -> bool {
        if self.grabbed {
            return true;
        }
        if !self.grab_pointer(x11rb::NONE) {
            return false; // a menu is open, or a game has the mouse
        }
        let kb = self.c.grab_keyboard(false, self.root, CURRENT_TIME, GrabMode::ASYNC, GrabMode::ASYNC);
        self.grabbed = kb.ok().and_then(|k| k.reply().ok()).is_some_and(|r| r.status == GrabStatus::SUCCESS);
        if !self.grabbed {
            let _ = self.c.ungrab_pointer(CURRENT_TIME);
            let _ = self.c.flush();
        }
        self.grabbed
    }
}

impl Platform for X11 {
    fn cursor(&mut self) -> (i32, i32) {
        self.con().and_then(|c| crate::x11::pointer(&c.c, c.root)).unwrap_or((0, 0))
    }

    fn take_over(&mut self) -> bool {
        self.con().is_some_and(|c| c.take())
    }

    fn warp(&mut self, x: i32, y: i32) {
        let Some(c) = self.con() else { return };
        if c.hidden {
            c.grab_pointer(x11rb::NONE); // out of the pen first
        }
        let _ = c.c.warp_pointer(x11rb::NONE, c.root, 0, 0, 0, 0, x as i16, y as i16);
        let _ = c.c.flush();
    }

    fn hide(&mut self) {
        let Some(c) = self.con() else { return };
        if c.hidden {
            return;
        }
        c.hidden = true;
        if let Some((x, y)) = crate::x11::pointer(&c.c, c.root) {
            let _ = c.c.configure_window(c.pen, &ConfigureWindowAux::new().x(x).y(y).stack_mode(xproto::StackMode::ABOVE));
            let _ = c.c.map_window(c.pen);
            c.grab_pointer(c.pen);
        }
        if c.xfixes {
            // Also over programs that draw their own cursor through XFixes.
            let _ = c.c.xfixes_hide_cursor(c.root);
        }
        let _ = c.c.flush();
    }

    fn show(&mut self) {
        let Some(c) = self.con() else { return };
        if c.hidden {
            c.hidden = false;
            if c.xfixes {
                let _ = c.c.xfixes_show_cursor(c.root);
            }
            let _ = c.c.unmap_window(c.pen);
        }
        if c.grabbed {
            c.grabbed = false;
            let _ = c.c.ungrab_keyboard(CURRENT_TIME);
            let _ = c.c.ungrab_pointer(CURRENT_TIME);
        }
        let _ = c.c.flush();
    }

    fn inject_move(&mut self, x: i32, y: i32) {
        self.fake(&[(xproto::MOTION_NOTIFY_EVENT, 0)], (x, y));
    }

    fn inject_button(&mut self, b: Button, down: bool) {
        let ty = if down { xproto::BUTTON_PRESS_EVENT } else { xproto::BUTTON_RELEASE_EVENT };
        self.fake(&[(ty, button_code(b))], (0, 0));
    }

    fn inject_wheel(&mut self, dx: i32, dy: i32) {
        // XTEST only has whole notches: buttons 4/5 (up/down), 6/7 (left/right).
        let (nx, ny) = (self.wheel[0].add(dx), self.wheel[1].add(dy));
        for (n, plus, minus) in [(ny, 4, 5), (nx, 7, 6)] {
            let b = if n > 0 { plus } else { minus };
            for _ in 0..n.unsigned_abs().min(50) {
                self.fake(&[(xproto::BUTTON_PRESS_EVENT, b), (xproto::BUTTON_RELEASE_EVENT, b)], (0, 0));
            }
        }
    }

    fn inject_key(&mut self, usage: u16, down: bool) {
        let Some(code) = keys::to_linux(usage).and_then(|c| u8::try_from(c + EVDEV).ok()) else { return };
        let changed = if down { self.held.insert(usage) } else { self.held.remove(&usage) };
        if changed {
            self.fake(&[(if down { xproto::KEY_PRESS_EVENT } else { xproto::KEY_RELEASE_EVENT }, code)], (0, 0));
        }
    }
}
