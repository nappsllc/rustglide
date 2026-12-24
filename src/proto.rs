//! Wire messages and the shared state the hub owns.
//!
//! Everything is a small hand-rolled little-endian encoding: no schema
//! library, no allocation on the hot path beyond the frame buffer. Every
//! frame carries an [`Env`] (from, to) so the hub can route between
//! machines that only dial out (a corporate laptop never accepts a
//! connection; it reaches every other machine through the hub).

use std::collections::BTreeMap;

pub const VERSION: u16 = 2;
/// Default TCP + UDP port of the hub.
pub const PORT: u16 = 24850;
/// LAN discovery (UDP broadcast) port.
pub const DISCOVERY_PORT: u16 = 24851;

pub type MachineId = u64;
/// `Env::to` for "every machine" (state broadcasts).
pub const BROADCAST: MachineId = u64::MAX;
/// `Env::to` for "the hub itself" (state edits, pings).
pub const HUB: MachineId = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Os {
    #[default]
    Windows,
    Mac,
    Other,
}

impl Os {
    pub fn this() -> Os {
        if cfg!(windows) {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::Mac
        } else {
            Os::Other
        }
    }
    fn code(self) -> u8 {
        match self {
            Os::Windows => 0,
            Os::Mac => 1,
            Os::Other => 2,
        }
    }
    fn from_code(c: u8) -> Os {
        match c {
            0 => Os::Windows,
            1 => Os::Mac,
            _ => Os::Other,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Os::Windows => "Windows",
            Os::Mac => "macOS",
            Os::Other => "Linux",
        }
    }
}

/// One display of a machine, in that machine's own desktop coordinates
/// (physical pixels on Windows, points scaled to pixels on macOS).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Display {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub primary: bool,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Machine {
    pub id: MachineId,
    pub name: String,
    pub os: Os,
    pub displays: Vec<Display>,
    /// Connected to the hub right now (offline machines keep their place).
    pub online: bool,
    /// Round trip to the hub in microseconds (0 = unknown).
    pub rtt_us: u32,
    /// The fast path (UDP) works for this machine.
    pub udp: bool,
}

/// Everything every machine agrees on; the hub owns it and broadcasts it
/// on every change.
#[derive(Clone, Debug, PartialEq)]
pub struct Shared {
    pub rev: u32,
    pub machines: Vec<Machine>,
    /// Where each display sits in the global layout: (machine, display
    /// index) → top-left, in layout pixels.
    pub place: BTreeMap<(MachineId, u8), (i32, i32)>,
    /// The machine whose keyboard and mouse drive the others.
    pub main: MachineId,
    /// Pointer speed on each remote machine, percent (100 = same as local).
    pub speed: BTreeMap<MachineId, u16>,
    /// Map Ctrl ↔ Cmd when the keyboard's OS and the target's differ.
    pub swap_ctrl_cmd: bool,
    pub share_clipboard: bool,
    /// Pixels kept clear of switching at each display corner.
    pub corner_px: u16,
}

impl Default for Shared {
    fn default() -> Self {
        Shared {
            rev: 0,
            machines: Vec::new(),
            place: BTreeMap::new(),
            main: 0,
            speed: BTreeMap::new(),
            swap_ctrl_cmd: true,
            share_clipboard: true,
            corner_px: 0,
        }
    }
}

impl Shared {
    pub fn machine(&self, id: MachineId) -> Option<&Machine> {
        self.machines.iter().find(|m| m.id == id)
    }
    pub fn machine_mut(&mut self, id: MachineId) -> Option<&mut Machine> {
        self.machines.iter_mut().find(|m| m.id == id)
    }
    pub fn speed_of(&self, id: MachineId) -> f64 {
        f64::from(*self.speed.get(&id).unwrap_or(&100)) / 100.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

impl Button {
    fn code(self) -> u8 {
        self as u8
    }
    fn from_code(c: u8) -> Option<Button> {
        Some(match c {
            0 => Button::Left,
            1 => Button::Right,
            2 => Button::Middle,
            3 => Button::Back,
            4 => Button::Forward,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    /// First message after the handshake, both ways.
    Hello { version: u16, id: MachineId, name: String, os: Os, displays: Vec<Display> },
    /// The hub's state (hub → everyone).
    State(Shared),
    /// A machine edited the shared settings or layout (→ hub).
    Edit(Shared),
    /// This machine's displays changed (→ hub).
    Displays(Vec<Display>),
    Ping { t_us: u64 },
    Pong { t_us: u64 },
    /// The pointer arrived on one of your displays (main → target).
    Enter { display: u8, x: i32, y: i32 },
    /// The pointer left you: release everything held (main → target).
    Leave,
    /// Pointer at (x, y) on display `display` (target's own coordinates
    /// relative to that display's top-left). Sent on the fast path.
    Move { seq: u32, display: u8, x: i32, y: i32 },
    Button { button: Button, down: bool },
    /// Wheel in 1/120 notches.
    Wheel { dx: i32, dy: i32 },
    /// USB HID usage (page 7) of a key.
    Key { usage: u16, down: bool },
    /// One chunk of a clipboard blob (`clipdata`): transfer `id`, chunk
    /// `seq` of `total`.
    Clip { id: u32, seq: u32, total: u32, data: Vec<u8> },
    /// Ask the machine for its clipboard (answered with `Clip` chunks).
    ClipboardReq,
    /// Chunk `seq` of clipboard transfer `id` arrived (paces the sender).
    ClipAck { id: u32, seq: u32 },
    /// Keeps the radios of a Wi-Fi link awake while a computer is being
    /// driven (power saving would otherwise delay the next move).
    Nop,
}

/// Routing header of every frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Env {
    pub from: MachineId,
    pub to: MachineId,
}

// --- encoding --------------------------------------------------------------

pub struct W(pub Vec<u8>);

impl W {
    pub fn new() -> W {
        W(Vec::with_capacity(64))
    }
    pub fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    pub fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub fn i32(&mut self, v: i32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub fn bool(&mut self, v: bool) {
        self.u8(v as u8);
    }
    pub fn bytes(&mut self, b: &[u8]) {
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
    }
    pub fn str(&mut self, s: &str) {
        let b = s.as_bytes();
        let n = b.len().min(u32::MAX as usize);
        self.u32(n as u32);
        self.0.extend_from_slice(&b[..n]);
    }
}

impl Default for W {
    fn default() -> Self {
        W::new()
    }
}

pub struct R<'a> {
    b: &'a [u8],
    at: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Short;

impl<'a> R<'a> {
    pub fn new(b: &'a [u8]) -> R<'a> {
        R { b, at: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], Short> {
        let end = self.at.checked_add(n).ok_or(Short)?;
        let s = self.b.get(self.at..end).ok_or(Short)?;
        self.at = end;
        Ok(s)
    }
    pub fn u8(&mut self) -> Result<u8, Short> {
        Ok(self.take(1)?[0])
    }
    pub fn u16(&mut self) -> Result<u16, Short> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    pub fn u32(&mut self) -> Result<u32, Short> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub fn i32(&mut self) -> Result<i32, Short> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub fn u64(&mut self) -> Result<u64, Short> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    pub fn bool(&mut self) -> Result<bool, Short> {
        Ok(self.u8()? != 0)
    }
    pub fn bytes(&mut self) -> Result<Vec<u8>, Short> {
        let n = self.u32()? as usize;
        Ok(self.take(n)?.to_vec())
    }
    pub fn str(&mut self) -> Result<String, Short> {
        let n = self.u32()? as usize;
        Ok(String::from_utf8_lossy(self.take(n)?).into_owned())
    }
    pub fn rest(&self) -> usize {
        self.b.len() - self.at
    }
}

fn put_displays(w: &mut W, ds: &[Display]) {
    w.u8(ds.len().min(255) as u8);
    for d in ds.iter().take(255) {
        w.i32(d.x);
        w.i32(d.y);
        w.u32(d.w);
        w.u32(d.h);
        w.bool(d.primary);
        w.str(&d.name);
    }
}

fn get_displays(r: &mut R) -> Result<Vec<Display>, Short> {
    let n = r.u8()?;
    (0..n)
        .map(|_| Ok(Display { x: r.i32()?, y: r.i32()?, w: r.u32()?, h: r.u32()?, primary: r.bool()?, name: r.str()? }))
        .collect()
}

fn put_shared(w: &mut W, s: &Shared) {
    w.u32(s.rev);
    w.u16(s.machines.len() as u16);
    for m in &s.machines {
        w.u64(m.id);
        w.str(&m.name);
        w.u8(m.os.code());
        put_displays(w, &m.displays);
        w.bool(m.online);
        w.u32(m.rtt_us);
        w.bool(m.udp);
    }
    w.u16(s.place.len() as u16);
    for (&(id, i), &(x, y)) in &s.place {
        w.u64(id);
        w.u8(i);
        w.i32(x);
        w.i32(y);
    }
    w.u64(s.main);
    w.u16(s.speed.len() as u16);
    for (&id, &v) in &s.speed {
        w.u64(id);
        w.u16(v);
    }
    w.bool(s.swap_ctrl_cmd);
    w.bool(s.share_clipboard);
    w.u16(s.corner_px);
}

fn get_shared(r: &mut R) -> Result<Shared, Short> {
    let rev = r.u32()?;
    let n = r.u16()?;
    let mut machines = Vec::with_capacity(n as usize);
    for _ in 0..n {
        machines.push(Machine {
            id: r.u64()?,
            name: r.str()?,
            os: Os::from_code(r.u8()?),
            displays: get_displays(r)?,
            online: r.bool()?,
            rtt_us: r.u32()?,
            udp: r.bool()?,
        });
    }
    let mut place = BTreeMap::new();
    for _ in 0..r.u16()? {
        let k = (r.u64()?, r.u8()?);
        place.insert(k, (r.i32()?, r.i32()?));
    }
    let main = r.u64()?;
    let mut speed = BTreeMap::new();
    for _ in 0..r.u16()? {
        let id = r.u64()?;
        speed.insert(id, r.u16()?);
    }
    Ok(Shared {
        rev,
        machines,
        place,
        main,
        speed,
        swap_ctrl_cmd: r.bool()?,
        share_clipboard: r.bool()?,
        corner_px: r.u16()?,
    })
}

pub fn encode(env: Env, m: &Msg) -> Vec<u8> {
    let mut w = W::new();
    encode_into(&mut w, env, m);
    w.0
}

pub fn encode_into(w: &mut W, env: Env, m: &Msg) {
    w.u64(env.from);
    w.u64(env.to);
    match m {
        Msg::Hello { version, id, name, os, displays } => {
            w.u8(1);
            w.u16(*version);
            w.u64(*id);
            w.str(name);
            w.u8(os.code());
            put_displays(w, displays);
        }
        Msg::State(s) => {
            w.u8(2);
            put_shared(w, s);
        }
        Msg::Edit(s) => {
            w.u8(3);
            put_shared(w, s);
        }
        Msg::Displays(d) => {
            w.u8(4);
            put_displays(w, d);
        }
        Msg::Ping { t_us } => {
            w.u8(5);
            w.u64(*t_us);
        }
        Msg::Pong { t_us } => {
            w.u8(6);
            w.u64(*t_us);
        }
        Msg::Enter { display, x, y } => {
            w.u8(7);
            w.u8(*display);
            w.i32(*x);
            w.i32(*y);
        }
        Msg::Leave => w.u8(8),
        Msg::Move { seq, display, x, y } => {
            w.u8(9);
            w.u32(*seq);
            w.u8(*display);
            w.i32(*x);
            w.i32(*y);
        }
        Msg::Button { button, down } => {
            w.u8(10);
            w.u8(button.code());
            w.bool(*down);
        }
        Msg::Wheel { dx, dy } => {
            w.u8(11);
            w.i32(*dx);
            w.i32(*dy);
        }
        Msg::Key { usage, down } => {
            w.u8(12);
            w.u16(*usage);
            w.bool(*down);
        }
        Msg::Clip { id, seq, total, data } => {
            w.u8(13);
            w.u32(*id);
            w.u32(*seq);
            w.u32(*total);
            w.bytes(data);
        }
        Msg::ClipboardReq => w.u8(14),
        Msg::Nop => w.u8(15),
        Msg::ClipAck { id, seq } => {
            w.u8(16);
            w.u32(*id);
            w.u32(*seq);
        }
    }
}

pub fn decode(b: &[u8]) -> Result<(Env, Msg), Short> {
    let mut r = R::new(b);
    let env = Env { from: r.u64()?, to: r.u64()? };
    let m = match r.u8()? {
        1 => Msg::Hello { version: r.u16()?, id: r.u64()?, name: r.str()?, os: Os::from_code(r.u8()?), displays: get_displays(&mut r)? },
        2 => Msg::State(get_shared(&mut r)?),
        3 => Msg::Edit(get_shared(&mut r)?),
        4 => Msg::Displays(get_displays(&mut r)?),
        5 => Msg::Ping { t_us: r.u64()? },
        6 => Msg::Pong { t_us: r.u64()? },
        7 => Msg::Enter { display: r.u8()?, x: r.i32()?, y: r.i32()? },
        8 => Msg::Leave,
        9 => Msg::Move { seq: r.u32()?, display: r.u8()?, x: r.i32()?, y: r.i32()? },
        10 => Msg::Button { button: Button::from_code(r.u8()?).ok_or(Short)?, down: r.bool()? },
        11 => Msg::Wheel { dx: r.i32()?, dy: r.i32()? },
        12 => Msg::Key { usage: r.u16()?, down: r.bool()? },
        13 => Msg::Clip { id: r.u32()?, seq: r.u32()?, total: r.u32()?, data: r.bytes()? },
        14 => Msg::ClipboardReq,
        16 => Msg::ClipAck { id: r.u32()?, seq: r.u32()? },
        15 => Msg::Nop,
        _ => return Err(Short),
    };
    Ok((env, m))
}

/// Peek the routing header without decoding the body (the hub forwards
/// frames it does not need to understand).
pub fn peek_env(b: &[u8]) -> Option<Env> {
    let mut r = R::new(b);
    Some(Env { from: r.u64().ok()?, to: r.u64().ok()? })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rt(m: Msg) {
        let env = Env { from: 7, to: BROADCAST };
        let b = encode(env, &m);
        assert_eq!(decode(&b).unwrap(), (env, m));
        // Truncation never panics.
        for n in 0..b.len() {
            let _ = decode(&b[..n]);
        }
    }

    #[test]
    fn roundtrips() {
        let d = Display { x: -1920, y: 0, w: 1920, h: 1080, primary: true, name: "DELL".into() };
        rt(Msg::Hello { version: VERSION, id: 42, name: "Surface".into(), os: Os::Windows, displays: vec![d.clone()] });
        let mut s = Shared::default();
        s.machines.push(Machine { id: 1, name: "a".into(), os: Os::Mac, displays: vec![d], online: true, rtt_us: 300, udp: true });
        s.place.insert((1, 0), (10, -20));
        s.speed.insert(1, 150);
        s.main = 1;
        rt(Msg::State(s.clone()));
        rt(Msg::Edit(s));
        rt(Msg::Move { seq: 9, display: 1, x: -5, y: 7 });
        rt(Msg::Button { button: Button::Forward, down: true });
        rt(Msg::Wheel { dx: 0, dy: -120 });
        rt(Msg::Key { usage: 0x04, down: false });
        rt(Msg::Clip { id: 3, seq: 1, total: 2, data: vec![1, 2, 3] });
        rt(Msg::Leave);
        rt(Msg::ClipboardReq);
        rt(Msg::ClipAck { id: 9, seq: 4 });
        rt(Msg::Nop);
        rt(Msg::Enter { display: 0, x: 1, y: 2 });
        rt(Msg::Ping { t_us: 5 });
        rt(Msg::Pong { t_us: 5 });
        rt(Msg::Displays(vec![]));
    }
}
