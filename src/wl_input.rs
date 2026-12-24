//! Wayland: a compositor lets no program watch or send input by itself;
//! the desktop portals do, once the user allowed it.
//!
//! - Main machine: the InputCapture portal. We give it *pointer barriers*
//!   along the edges other machines are behind ([`layout::borders`]). When
//!   the pointer pushes through one, the compositor stops using the mouse
//!   and keyboard, hides the pointer and sends us everything, until we
//!   `Release` it at the place where it comes back.
//! - Controlled machine: the RemoteDesktop portal, whose devices we move.
//!
//! The input itself runs over a socket of libei's protocol (`reis`), not
//! D-Bus, so replaying is one small write on the engine's thread. GNOME 45
//! and KDE Plasma 6.1 have both portals; Sway and Hyprland have neither.

use crate::dbus::{self, Bus, Conn, Kind, Message, Sender, Value};
use crate::engine::{Engine, Platform};
use crate::keys;
use crate::layout::{self, Border, Rect};
use crate::plat_linux::{self, set_status};
use crate::portal::{self, Cancelled, DESKTOP, DESKTOP_PATH, DIALOG, QUICK, SESSION};
use crate::proto::Button;
use anyhow::{Result, anyhow};
use enumflags2::BitFlags;
use reis::ei;
use reis::event::{Device, DeviceCapability, EiEvent};
use std::collections::BTreeSet;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const CAPTURE: &str = "org.freedesktop.portal.InputCapture";
const REMOTE: &str = "org.freedesktop.portal.RemoteDesktop";
/// Keyboard and pointer (the same bits in both portals).
const DEVICES: u32 = 1 | 2;
/// Keep the permission until the user takes it back.
const PERSIST: u32 = 2;
/// How often the session thread looks whether our part changed.
const TICK: Duration = Duration::from_millis(200);

/// evdev button codes.
fn button_code(b: Button) -> u32 {
    match b {
        Button::Left => 0x110,
        Button::Right => 0x111,
        Button::Middle => 0x112,
        Button::Back => 0x113,
        Button::Forward => 0x114,
    }
}

fn button_of(code: u32) -> Option<Button> {
    Some(match code {
        0x110 => Button::Left,
        0x111 => Button::Right,
        0x112 => Button::Middle,
        0x113 | 0x116 => Button::Back,    // BTN_SIDE, BTN_BACK
        0x114 | 0x115 => Button::Forward, // BTN_EXTRA, BTN_FORWARD
        _ => return None,
    })
}

// --- what the engine and the session thread share -----------------------------------

struct Shared {
    /// The compositor has handed us the input: its activation id.
    active: Option<u32>,
    /// Ends a capture: writes to the session's D-Bus connection.
    release: Option<(Sender, String)>,
    /// The devices we replay on, on a controlled machine.
    emu: Option<Emu>,
}

static SHARED: Mutex<Shared> = Mutex::new(Shared { active: None, release: None, emu: None });
/// The user said no: ask again only when told to ([`ask_again`]).
static REFUSED: AtomicBool = AtomicBool::new(false);

fn shared() -> MutexGuard<'static, Shared> {
    SHARED.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    /// Give the input back to the compositor, the pointer at `at`.
    fn release(&mut self, at: (i32, i32)) {
        let Some(id) = self.active.take() else { return };
        let Some((tx, session)) = self.release.as_mut() else { return };
        let pos = Value::Struct(vec![Value::F64(at.0.into()), Value::F64(at.1.into())]);
        let opts = Value::dict_sv(vec![("activation_id", Value::U32(id)), ("cursor_position", pos)]);
        if let Err(e) = tx.send(Message::call(DESKTOP, DESKTOP_PATH, CAPTURE, "Release", vec![Value::path(session), opts])) {
            eprintln!("rustglide: could not give the input back: {e:#}");
        }
    }
}

/// Ask the desktop's permission again (the button in the window).
pub fn ask_again() {
    REFUSED.store(false, Ordering::SeqCst);
    portal::ask_again();
}

// --- the engine's hands --------------------------------------------------------------

/// The devices of a RemoteDesktop session.
struct Emu {
    ctx: ei::Context,
    con: reis::event::Connection,
    /// Those the compositor lets us use now.
    devices: Vec<Device>,
    held: BTreeSet<u16>,
    start: Instant,
    sequence: u32,
}

impl Emu {
    fn new(ctx: ei::Context, con: reis::event::Connection) -> Emu {
        Emu { ctx, con, devices: Vec::new(), held: BTreeSet::new(), start: Instant::now(), sequence: 0 }
    }

    /// Send what `f` does on the first device that has `T`, as one frame.
    fn with<T: ei::Interface>(&self, pick: impl Fn(&Device) -> bool, f: impl Fn(&T)) -> bool {
        for d in self.devices.iter().filter(|d| pick(d)) {
            if let Some(i) = d.interface::<T>() {
                f(&i);
                d.device().frame(self.con.serial(), self.start.elapsed().as_micros() as u64);
                let _ = self.ctx.flush();
                return true;
            }
        }
        false
    }

    fn resumed(&mut self, d: Device) {
        self.sequence += 1;
        d.device().start_emulating(self.con.serial(), self.sequence);
        let _ = self.ctx.flush();
        self.devices.retain(|o| *o != d);
        self.devices.push(d);
    }
}

pub struct Wl {
    hidden: bool,
    at: (i32, i32),
}

impl Wl {
    pub fn new() -> Wl {
        Wl { hidden: false, at: (0, 0) }
    }
}

impl Platform for Wl {
    fn cursor(&mut self) -> (i32, i32) {
        self.at // Wayland tells nobody; the last place we know of
    }

    fn take_over(&mut self) -> bool {
        // Only the compositor starts a capture (the pointer reached a barrier).
        shared().active.is_some()
    }

    fn warp(&mut self, x: i32, y: i32) {
        self.at = (x, y); // `show` puts it there
    }

    fn hide(&mut self) {
        self.hidden = true; // the compositor did
    }

    fn show(&mut self) {
        if std::mem::take(&mut self.hidden) {
            shared().release(self.at);
        }
    }

    fn inject_move(&mut self, x: i32, y: i32) {
        self.at = (x, y);
        let on = |d: &Device| {
            d.regions().iter().any(|r| {
                let (rx, ry) = (r.x as i32, r.y as i32);
                x >= rx && x < rx + r.width as i32 && y >= ry && y < ry + r.height as i32
            })
        };
        if let Some(e) = shared().emu.as_ref() {
            e.with::<ei::PointerAbsolute>(on, |p| p.motion_absolute(x as f32 + 0.5, y as f32 + 0.5));
        }
    }

    fn inject_button(&mut self, b: Button, down: bool) {
        let s = if down { ei::button::ButtonState::Press } else { ei::button::ButtonState::Released };
        if let Some(e) = shared().emu.as_ref() {
            e.with::<ei::Button>(|_| true, |p| p.button(button_code(b), s));
        }
    }

    fn inject_wheel(&mut self, dx: i32, dy: i32) {
        // libei scrolls down for positive values, the engine up; 120 to a notch.
        if let Some(e) = shared().emu.as_ref() {
            e.with::<ei::Scroll>(|_| true, |p| p.scroll_discrete(dx, -dy));
        }
    }

    fn inject_key(&mut self, usage: u16, down: bool) {
        let Some(code) = keys::to_linux(usage) else { return };
        let s = if down { ei::keyboard::KeyState::Press } else { ei::keyboard::KeyState::Released };
        if let Some(e) = shared().emu.as_mut() {
            // Programs repeat held keys themselves here.
            let changed = if down { e.held.insert(usage) } else { e.held.remove(&usage) };
            if changed {
                e.with::<ei::Keyboard>(|_| true, |k| k.key(code.into(), s));
            }
        }
    }
}

// --- the session thread ----------------------------------------------------------------

/// This machine's part, which decides the portal it needs. Alone it needs
/// none, and the desktop asks the user nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Alone,
    Main,
    Controlled,
}

fn part(e: &Mutex<Engine>) -> Part {
    let g = e.lock().unwrap();
    let s = g.shared();
    if s.main == 0 || !s.machines.iter().any(|m| m.id != g.me && m.online) {
        Part::Alone
    } else if g.is_main() {
        Part::Main
    } else {
        Part::Controlled
    }
}

pub fn start(e: Arc<Mutex<Engine>>) {
    std::thread::Builder::new()
        .name("rglide-portal".into())
        .spawn(move || {
            loop {
                let p = part(&e);
                if p == Part::Alone || REFUSED.load(Ordering::SeqCst) {
                    std::thread::sleep(TICK);
                    continue;
                }
                let r = if p == Part::Main { capture(&e) } else { remote(&e) };
                {
                    let mut s = shared();
                    s.emu = None;
                    s.release = None;
                    s.active = None;
                }
                e.lock().unwrap().go_home(None);
                match r {
                    Ok(()) => {}
                    Err(err) if err.is::<Cancelled>() => {
                        REFUSED.store(true, Ordering::SeqCst);
                        set_status(false, true, "Not allowed: your desktop's permission is needed to share the mouse and keyboard.");
                    }
                    Err(err) => {
                        set_status(false, false, &explain(&err));
                        std::thread::sleep(Duration::from_secs(3));
                    }
                }
            }
        })
        .ok();
}

/// The portal is there but too old.
#[derive(Debug)]
struct Unsupported;

impl std::fmt::Display for Unsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the desktop's portal is too old")
    }
}

impl std::error::Error for Unsupported {}

fn explain(e: &anyhow::Error) -> String {
    let missing = e.downcast_ref::<dbus::DbusError>().is_some_and(|d| {
        ["UnknownInterface", "UnknownMethod", "InvalidArgs", "UnknownProperty", "ServiceUnknown"].iter().any(|n| d.name.ends_with(n))
    });
    if missing || e.is::<Unsupported>() {
        "This Wayland desktop can't share input (GNOME 45+ and KDE Plasma 6.1+ can). Log in with an X11 session instead.".into()
    } else {
        format!("Can't share input: {e:#}.")
    }
}

/// `Closed` of our session: the user ended it from the desktop.
fn closed(m: &Message, session: &str) -> bool {
    m.is(SESSION, "Closed") && m.path.as_deref() == Some(session)
}

fn session_of(r: &Value) -> Result<String> {
    r.get("session_handle").and_then(Value::as_str).map(String::from).ok_or_else(|| anyhow!("the portal gave no session"))
}

fn eis(bus: &mut Conn, iface: &str, session: &str) -> Result<UnixStream> {
    let mut r = bus.call(
        Message::call(DESKTOP, DESKTOP_PATH, iface, "ConnectToEIS", vec![Value::path(session), Value::dict_sv(vec![])]),
        dbus::CALL_TIMEOUT,
    )?;
    let v = r.body.first().cloned().ok_or_else(|| anyhow!("ConnectToEIS: no socket"))?;
    let fd = r.take_fd(&v)?;
    Ok(UnixStream::from(fd))
}

/// A socket of input events, read on a thread of its own until it closes
/// or this is dropped.
struct Reader {
    sock: UnixStream,
    ended: Arc<AtomicBool>,
}

impl Reader {
    fn ended(&self) -> bool {
        self.ended.load(Ordering::SeqCst)
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        let _ = self.sock.shutdown(std::net::Shutdown::Both);
    }
}

/// Shake hands on `sock` as `ty`, take the devices with the capabilities
/// `caps` and give every other event to `f`. The thread also makes the
/// connection: its iterator cannot move between threads.
fn read_events(
    sock: UnixStream,
    ty: ei::handshake::ContextType,
    caps: BitFlags<DeviceCapability>,
    mut f: impl FnMut(&ei::Context, &reis::event::Connection, EiEvent) + Send + 'static,
) -> Result<Reader> {
    let ended = Arc::new(AtomicBool::new(false));
    let r = Reader { sock: sock.try_clone()?, ended: ended.clone() };
    std::thread::Builder::new().name("rglide-ei".into()).spawn(move || {
        let run = || -> Result<()> {
            let ctx = ei::Context::new(sock)?;
            let (con, events) = ctx.handshake_blocking("Rustglide", ty).map_err(|e| anyhow!("{e}"))?;
            for ev in events {
                match ev.map_err(|e| anyhow!("{e}"))? {
                    EiEvent::SeatAdded(s) => {
                        s.seat.bind_capabilities(caps);
                        con.flush()?;
                    }
                    EiEvent::Disconnected(d) => {
                        if let Some(why) = d.explanation {
                            eprintln!("rustglide: the desktop ended the input connection: {why}");
                        }
                        break;
                    }
                    ev => f(&ctx, &con, ev),
                }
            }
            Ok(())
        };
        if let Err(e) = run() {
            eprintln!("rustglide: the desktop's input connection: {e:#}");
        }
        ended.store(true, Ordering::SeqCst);
    })?;
    Ok(r)
}

const WAITING: &str = "Waiting for you to allow it in your desktop's dialog.";

// --- controlled machine: RemoteDesktop -------------------------------------------------

fn remote(e: &Mutex<Engine>) -> Result<()> {
    const TOKEN: &str = "remote-desktop";
    let mut bus = Conn::session()?;
    if portal::version(&mut bus, REMOTE)? < 2 {
        return Err(anyhow::Error::new(Unsupported));
    }
    dbus::add_match(&mut bus, &dbus::signal_rule(DESKTOP, "", SESSION, "Closed"))?;
    let r = portal::request(&mut bus, REMOTE, "CreateSession", vec![], vec![("session_handle_token", Value::Str(portal::token()))], QUICK)?;
    let session = session_of(&r)?;
    let mut opts = vec![("types", Value::U32(DEVICES)), ("persist_mode", Value::U32(PERSIST))];
    if let Some(t) = portal::load_token(TOKEN) {
        opts.push(("restore_token", Value::Str(t)));
    }
    portal::request(&mut bus, REMOTE, "SelectDevices", vec![Value::path(&session)], opts, QUICK)?;
    set_status(false, true, WAITING);
    let r = portal::request(&mut bus, REMOTE, "Start", vec![Value::path(&session), Value::str("")], vec![], DIALOG)?;
    portal::save_token(TOKEN, r.get("restore_token").and_then(Value::as_str));
    if r.get("devices").and_then(Value::as_u32).unwrap_or(0) & DEVICES != DEVICES {
        // Allowed without the mouse or the keyboard: as good as a no.
        portal::save_token(TOKEN, None);
        return Err(anyhow::Error::new(Cancelled));
    }
    let sock = eis(&mut bus, REMOTE, &session)?;
    let caps = DeviceCapability::PointerAbsolute | DeviceCapability::Pointer | DeviceCapability::Button | DeviceCapability::Scroll | DeviceCapability::Keyboard;
    let reader = read_events(sock, ei::handshake::ContextType::Sender, caps, |ctx, con, ev| match ev {
        EiEvent::DeviceResumed(d) => shared().emu.get_or_insert_with(|| Emu::new(ctx.clone(), con.clone())).resumed(d.device),
        EiEvent::DevicePaused(d) => lost(&d.device),
        EiEvent::DeviceRemoved(d) => lost(&d.device),
        _ => {}
    })?;
    set_status(true, false, "Ready.");
    while part(e) != Part::Main && !reader.ended() {
        if let Some(m) = bus.wait_any(TICK)?
            && closed(&m, &session)
        {
            return Err(anyhow::Error::new(Cancelled)); // the user ended it
        }
    }
    drop(reader);
    close(&mut bus, &session);
    Ok(())
}

fn lost(d: &Device) {
    if let Some(e) = shared().emu.as_mut() {
        e.devices.retain(|o| o != d);
    }
}

fn close(bus: &mut Conn, session: &str) {
    let mut m = Message::call(DESKTOP, session, SESSION, "Close", vec![]);
    m.flags = dbus::NO_REPLY;
    let _ = bus.send(m);
}

// --- main machine: InputCapture ----------------------------------------------------------

/// The barriers as the portal has them: `list[n - 1]` is barrier `n`.
#[derive(Default)]
struct Barriers {
    /// What they were made from.
    made_for: Option<(Vec<Border>, Vec<Rect>)>,
    list: Vec<Border>,
}

fn capture(e: &Arc<Mutex<Engine>>) -> Result<()> {
    const TOKEN: &str = "input-capture";
    let mut bus = Conn::session()?;
    let version = portal::version(&mut bus, CAPTURE)?;
    dbus::add_match(&mut bus, &dbus::signal_rule(DESKTOP, "", SESSION, "Closed"))?;
    for s in ["Activated", "Deactivated", "Disabled", "ZonesChanged"] {
        dbus::add_match(&mut bus, &dbus::signal_rule(DESKTOP, DESKTOP_PATH, CAPTURE, s))?;
    }
    set_status(false, true, WAITING);
    // Version 2 remembers the permission; the first way still works there.
    let newer = if version >= 2 { create_v2(&mut bus, TOKEN).map(Some) } else { Ok(None) };
    let (r, session) = match newer {
        Ok(Some(v)) => v,
        Err(err) if err.is::<Cancelled>() => return Err(err),
        other => {
            if let Err(err) = other {
                eprintln!("rustglide: {err:#}");
            }
            let opts = vec![("session_handle_token", Value::Str(portal::token())), ("capabilities", Value::U32(DEVICES))];
            let r = portal::request(&mut bus, CAPTURE, "CreateSession", vec![Value::str("")], opts, DIALOG)?;
            let s = session_of(&r)?;
            (r, s)
        }
    };
    if r.get("capabilities").and_then(Value::as_u32).unwrap_or(DEVICES) & DEVICES != DEVICES {
        portal::save_token(TOKEN, None);
        return Err(anyhow::Error::new(Cancelled));
    }
    let sock = eis(&mut bus, CAPTURE, &session)?;
    let caps = DeviceCapability::Pointer | DeviceCapability::Button | DeviceCapability::Scroll | DeviceCapability::Keyboard;
    let mut input = Captured { e: e.clone(), wheel: None, smooth: (0.0, 0.0) };
    let reader = read_events(sock, ei::handshake::ContextType::Receiver, caps, move |_, _, ev| input.on(ev))?;
    shared().release = Some((bus.sender()?, session.clone()));

    let mut bars = Barriers::default();
    let mut again = Instant::now();
    let mut enabled = false;
    while part(e) != Part::Controlled && !reader.ended() {
        let (want, away) = {
            let g = e.lock().unwrap();
            ((g.borders(), g.shared().machine(g.me).map(|m| m.displays.iter().map(layout::os_rect).collect::<Vec<_>>()).unwrap_or_default()), g.remote())
        };
        // Changing them ends a capture, so not while the pointer is away.
        if !away && Instant::now() >= again && ((!enabled && !want.0.is_empty()) || bars.made_for.as_ref() != Some(&want)) {
            match set_barriers(&mut bus, &session, &want.0, &want.1) {
                Ok(list) => {
                    enabled = !list.is_empty();
                    bars = Barriers { list, made_for: Some(want) };
                    if enabled || bars.made_for.as_ref().is_some_and(|m| m.0.is_empty()) {
                        set_status(true, false, "Ready.");
                    } else {
                        set_status(false, false, "Your desktop refused every screen edge next to another computer.");
                    }
                    if !enabled {
                        again = Instant::now() + Duration::from_secs(5);
                    }
                }
                Err(err) => {
                    eprintln!("rustglide: screen edges: {err:#}");
                    enabled = false;
                    again = Instant::now() + Duration::from_secs(2);
                }
            }
        }
        let Some(m) = bus.wait_any(TICK)? else { continue };
        if closed(&m, &session) {
            return Err(anyhow::Error::new(Cancelled));
        }
        if m.kind != Kind::Signal || m.iface.as_deref() != Some(CAPTURE) || m.body.first().and_then(Value::as_str) != Some(session.as_str()) {
            continue;
        }
        let opts = m.body.get(1);
        let id = opts.and_then(|o| o.get("activation_id")).and_then(Value::as_u32);
        match m.member.as_deref() {
            Some("Activated") => activated(e, id.unwrap_or(0), opts, &bars.list),
            Some("Deactivated") => deactivated(e, id),
            Some("Disabled") => {
                // Also after the desktop's own "give me my input back"
                // shortcut: leave it a moment.
                deactivated(e, None);
                enabled = false;
                again = Instant::now() + Duration::from_millis(500);
            }
            Some("ZonesChanged") => {
                deactivated(e, None);
                enabled = false;
                bars.made_for = None;
            }
            _ => {}
        }
    }
    drop(reader);
    close(&mut bus, &session);
    Ok(())
}

/// A session by version 2 of the portal: what `Start` answered, and its path.
fn create_v2(bus: &mut Conn, token: &str) -> Result<(Value, String)> {
    let opts = Value::dict_sv(vec![("session_handle_token", Value::Str(portal::token()))]);
    let r = bus.call(Message::call(DESKTOP, DESKTOP_PATH, CAPTURE, "CreateSession2", vec![opts]), dbus::CALL_TIMEOUT)?;
    let session = session_of(r.body.first().ok_or_else(|| anyhow!("CreateSession2: empty reply"))?)?;
    let mut opts = vec![("capabilities", Value::U32(DEVICES)), ("persist_mode", Value::U32(PERSIST))];
    if let Some(t) = portal::load_token(token) {
        opts.push(("restore_token", Value::Str(t)));
    }
    let r = portal::request(bus, CAPTURE, "Start", vec![Value::path(&session), Value::str("")], opts, DIALOG)?;
    portal::save_token(token, r.get("restore_token").and_then(Value::as_str));
    Ok((r, session))
}

/// Give the portal the edges and switch the capture on; the accepted ones.
fn set_barriers(bus: &mut Conn, session: &str, borders: &[Border], screens: &[Rect]) -> Result<Vec<Border>> {
    let zones = portal::request(bus, CAPTURE, "GetZones", vec![Value::path(session)], vec![], QUICK)?;
    let set = zones.get("zone_set").and_then(Value::as_u32).ok_or_else(|| anyhow!("GetZones: no zone set"))?;
    let mut list = borders.to_vec();
    let mut failed = send_barriers(bus, session, &list, set)?;
    if !failed.is_empty() {
        // Some desktops take only a screen's whole edge. The pointer then
        // also stops at its other parts, and is let go there at once.
        for n in &failed {
            if let Some(b) = list.get_mut((*n as usize).wrapping_sub(1)) {
                *b = whole_edge(b, screens);
            }
        }
        list.sort_by_key(|b| (b.vertical, b.at, b.from, b.to));
        list.dedup();
        failed = send_barriers(bus, session, &list, set)?;
    }
    let ok = list.iter().enumerate().any(|(i, _)| !failed.contains(&(i as u32 + 1)));
    if !ok {
        return Ok(Vec::new());
    }
    bus.call(Message::call(DESKTOP, DESKTOP_PATH, CAPTURE, "Enable", vec![Value::path(session), Value::dict_sv(vec![])]), dbus::CALL_TIMEOUT)?;
    // KDE says `Disabled` for each change of the barriers: that was us.
    let ours = |m: &Message| m.is(CAPTURE, "Disabled") && m.body.first().and_then(Value::as_str) == Some(session);
    while bus.wait_signal(&ours, Duration::ZERO)?.is_some() {}
    Ok(list)
}

fn send_barriers(bus: &mut Conn, session: &str, list: &[Border], set: u32) -> Result<Vec<u32>> {
    let items = list
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let (x1, y1, x2, y2) = barrier(b);
            let pos = Value::Struct([x1, y1, x2, y2].map(Value::I32).to_vec());
            Value::dict_sv(vec![("barrier_id", Value::U32(i as u32 + 1)), ("position", pos)])
        })
        .collect();
    let args = vec![Value::path(session), Value::dict_sv(vec![]), Value::Array("a{sv}".into(), items), Value::U32(set)];
    // The options come before the barriers in this method.
    let r = portal::request_at(bus, CAPTURE, "SetPointerBarriers", args, 1, QUICK)?;
    Ok(r.get("failed_barriers").map(|f| f.items().iter().filter_map(Value::as_u32).collect()).unwrap_or_default())
}

/// The portal's (x1, y1, x2, y2), both ends included.
fn barrier(b: &Border) -> (i32, i32, i32, i32) {
    if b.vertical { (b.at, b.from, b.at, b.to) } else { (b.from, b.at, b.to, b.at) }
}

fn whole_edge(b: &Border, screens: &[Rect]) -> Border {
    let hit = screens.iter().find(|r| {
        if b.vertical {
            (b.at == r.x || b.at == r.right()) && b.from >= r.y && b.to < r.bottom()
        } else {
            (b.at == r.y || b.at == r.bottom()) && b.from >= r.x && b.to < r.right()
        }
    });
    match hit {
        Some(r) if b.vertical => Border { from: r.y, to: r.bottom() - 1, ..*b },
        Some(r) => Border { from: r.x, to: r.right() - 1, ..*b },
        None => *b,
    }
}

/// The pixel of ours the pointer is on when it was stopped at `at`, by
/// `b` when the desktop said which: the positions reported are up to a
/// push past the edge, or not quite at it.
fn stopped_at(at: (f64, f64), b: Option<&Border>, screens: &[Rect]) -> (i32, i32) {
    let (mut x, mut y) = (at.0.floor() as i32, at.1.floor() as i32);
    if let Some(b) = b {
        let far = |r: &Rect| if b.vertical { r.right() } else { r.bottom() };
        let line = if screens.iter().any(|r| far(r) == b.at) && !screens.iter().any(|r| (if b.vertical { r.x } else { r.y }) == b.at) { b.at - 1 } else { b.at };
        // Two screens can share the line's coordinate without touching: go
        // by the side the pointer is on then.
        if b.vertical {
            x = if screens.iter().any(|r| r.right() == b.at) && x < b.at { b.at - 1 } else { line };
        } else {
            y = if screens.iter().any(|r| r.bottom() == b.at) && y < b.at { b.at - 1 } else { line };
        }
    }
    let off = |r: &&Rect| (r.x - x).max(x - (r.right() - 1)).max(0) + (r.y - y).max(y - (r.bottom() - 1)).max(0);
    match screens.iter().min_by_key(off) {
        Some(r) => (x.clamp(r.x, r.right() - 1), y.clamp(r.y, r.bottom() - 1)),
        None => (x, y),
    }
}

/// The compositor stopped the pointer at one of our edges and gives us the
/// input from here on.
fn activated(e: &Mutex<Engine>, id: u32, opts: Option<&Value>, list: &[Border]) {
    let pos = opts.and_then(|o| o.get("cursor_position")).map(|p| p.items().iter().filter_map(as_f64).collect::<Vec<_>>());
    let b = opts.and_then(|o| o.get("barrier_id")).and_then(Value::as_u32).and_then(|n| list.get((n as usize).checked_sub(1)?));
    let mut g = e.lock().unwrap();
    let screens: Vec<Rect> = g.shared().machine(g.me).map(|m| m.displays.iter().map(layout::os_rect).collect()).unwrap_or_default();
    let at = match pos.as_deref() {
        Some([x, y]) => (*x, *y),
        _ => b.map(|b| barrier(b)).map_or((0.0, 0.0), |(x1, y1, x2, y2)| (f64::from(x1 + x2) / 2.0, f64::from(y1 + y2) / 2.0)),
    };
    let (x, y) = stopped_at(at, b, &screens);
    shared().active = Some(id);
    // What was pressed or let go since the last time went to this desktop.
    g.forget_held();
    g.on_local_move(x, y, None);
    if !g.remote() {
        // Nobody behind this spot (or gone just now): carry on here.
        let inside = screens.iter().find(|r| r.contains(x, y)).map_or((x, y), |r| (x.clamp(r.x + 2, r.right() - 3), y.clamp(r.y + 2, r.bottom() - 3)));
        shared().release(inside);
    }
}

/// The compositor took the input back by itself.
fn deactivated(e: &Mutex<Engine>, id: Option<u32>) {
    let mut g = e.lock().unwrap();
    {
        let mut s = shared();
        if s.active.is_none() || (id.is_some() && s.active != id) {
            return; // our own release, or an older one
        }
        s.active = None;
    }
    g.go_home(None);
}

fn as_f64(v: &Value) -> Option<f64> {
    match v.inner() {
        Value::F64(f) => Some(*f),
        _ => None,
    }
}

/// Pixels of smooth scrolling (touchpads) to a wheel notch.
const NOTCH_PX: f32 = 10.0;

/// The captured input on its way to the engine.
struct Captured {
    e: Arc<Mutex<Engine>>,
    /// Wheel steps and smooth scrolling of the current frame: a desktop
    /// may describe one turn of the wheel in both ways.
    wheel: Option<(i32, i32)>,
    smooth: (f32, f32),
}

impl Captured {
    fn on(&mut self, ev: EiEvent) {
        match ev {
            EiEvent::PointerMotion(m) => {
                let mut g = self.e.lock().unwrap();
                if g.remote() {
                    g.on_local_move(0, 0, Some((m.dx.into(), m.dy.into())));
                }
            }
            EiEvent::Button(b) => {
                let mut g = self.e.lock().unwrap();
                if let Some(which) = button_of(b.button)
                    && g.remote()
                {
                    g.on_local_button(which, b.state == ei::button::ButtonState::Press);
                }
            }
            EiEvent::ScrollDiscrete(s) => {
                let w = self.wheel.get_or_insert((0, 0));
                *w = (w.0 + s.discrete_dx, w.1 + s.discrete_dy);
            }
            EiEvent::ScrollDelta(s) => self.smooth = (self.smooth.0 + s.dx, self.smooth.1 + s.dy),
            EiEvent::Frame(_) => {
                let d = scrolled(self.wheel.take(), &mut self.smooth);
                if d != (0, 0) {
                    self.e.lock().unwrap().on_local_wheel(d.0, d.1);
                }
            }
            EiEvent::KeyboardKey(k) => {
                if let Some(usage) = u16::try_from(k.key).ok().and_then(keys::from_linux)
                    && self.e.lock().unwrap().remote()
                {
                    plat_linux::local_key(&self.e, usage, k.state == ei::keyboard::KeyState::Press);
                }
            }
            _ => {}
        }
    }
}

/// The engine's wheel units (120 to a notch, up positive) for a frame;
/// what is less than one unit stays in `smooth`.
fn scrolled(wheel: Option<(i32, i32)>, smooth: &mut (f32, f32)) -> (i32, i32) {
    if let Some((dx, dy)) = wheel {
        *smooth = (0.0, 0.0);
        return (dx, -dy);
    }
    let k = 120.0 / NOTCH_PX;
    let (x, y) = ((smooth.0 * k).trunc(), (smooth.1 * k).trunc());
    *smooth = (smooth.0 - x / k, smooth.1 - y / k);
    (x as i32, -(y as i32))
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: [Rect; 2] = [Rect { x: 0, y: 0, w: 1600, h: 900 }, Rect { x: 1600, y: 0, w: 1000, h: 800 }];

    #[test]
    fn barrier_ends_are_included() {
        assert_eq!(barrier(&Border { vertical: true, at: 2600, from: 0, to: 799 }), (2600, 0, 2600, 799));
        assert_eq!(barrier(&Border { vertical: false, at: 900, from: 10, to: 1589 }), (10, 900, 1589, 900));
    }

    #[test]
    fn whole_edges() {
        let b = Border { vertical: true, at: 2600, from: 100, to: 300 };
        assert_eq!(whole_edge(&b, &S), Border { from: 0, to: 799, ..b });
        let b = Border { vertical: false, at: 0, from: 1700, to: 1800 };
        assert_eq!(whole_edge(&b, &S), Border { from: 1600, to: 2599, ..b });
    }

    #[test]
    fn stopped_on_the_edge_pixel() {
        let right = Border { vertical: true, at: 2600, from: 0, to: 799 };
        for x in [2590.0, 2599.9, 2600.0, 2640.5] {
            assert_eq!(stopped_at((x, 50.2), Some(&right), &S), (2599, 50));
        }
        let left = Border { vertical: true, at: 0, from: 0, to: 899 };
        assert_eq!(stopped_at((-3.0, 50.0), Some(&left), &S), (0, 50));
        assert_eq!(stopped_at((0.7, 50.0), Some(&left), &S), (0, 50));
        // Without the barrier's name: the nearest pixel of ours.
        assert_eq!(stopped_at((2600.0, 850.0), None, &S), (2599, 799));
    }

    #[test]
    fn wheel_and_smooth_scrolling() {
        // One notch down told in both ways counts once.
        let mut s = (0.0, 10.0);
        assert_eq!(scrolled(Some((0, 120)), &mut s), (0, -120));
        assert_eq!(s, (0.0, 0.0));
        // Small smooth steps add up.
        let mut got = 0;
        let mut s = (0.0, 0.0);
        for _ in 0..100 {
            s.1 -= 0.05;
            got += scrolled(None, &mut s).1;
        }
        assert!((59..=60).contains(&got), "{got}");
    }

    #[test]
    fn buttons_there_and_back() {
        for b in [Button::Left, Button::Right, Button::Middle, Button::Back, Button::Forward] {
            assert_eq!(button_of(button_code(b)), Some(b));
        }
    }
}
