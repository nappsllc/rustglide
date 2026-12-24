//! What happens to input. On the main machine: watch the local pointer,
//! and when it runs off the edge of a screen into another machine's screen
//! in the layout, take over: hide and freeze the local pointer, swallow
//! local input and steer a virtual pointer across the layout instead,
//! sending absolute positions to whichever machine's screen it is on.
//! On every other machine: put the pointer where the main machine says
//! and replay its buttons, wheel and keys.
//!
//! Absolute positions (not deltas) go over the wire, so a lost or late
//! packet can never make the remote pointer drift; the main machine's own
//! pointer acceleration shapes the motion everywhere, so the mouse feels
//! the same on every screen (times the per-machine speed setting).

use crate::keys;
use crate::layout::{self, Screen};
use crate::proto::{Button, MachineId, Msg, Os, Shared};
use std::collections::BTreeSet;
use std::sync::Arc;

/// What the engine needs from the OS.
pub trait Platform: Send {
    /// Where the local pointer is.
    fn cursor(&mut self) -> (i32, i32);
    /// The pointer is about to leave for another machine: get hold of the
    /// local input. `false`: not possible now (Linux: another program has
    /// the mouse or keyboard grabbed), so the pointer stays.
    fn take_over(&mut self) -> bool {
        true
    }
    /// Put the local pointer at (x, y) without generating input.
    fn warp(&mut self, x: i32, y: i32);
    /// Hide the local pointer (and freeze it where it is).
    fn hide(&mut self);
    fn show(&mut self);
    /// Replay input from the main machine.
    fn inject_move(&mut self, x: i32, y: i32);
    fn inject_button(&mut self, b: Button, down: bool);
    fn inject_wheel(&mut self, dx: i32, dy: i32);
    fn inject_key(&mut self, usage: u16, down: bool);
}

/// Sends a message: (to, message, fast path).
pub type Outlet = Arc<dyn Fn(MachineId, &Msg, bool) + Send + Sync>;

/// Clipboard work done off the input thread (clipboard calls can block).
#[derive(Debug, PartialEq)]
pub enum ClipJob {
    /// Send our clipboard text to this machine.
    PushTo(MachineId),
    /// Ask this machine for its clipboard text.
    Pull(MachineId),
    /// A chunk of a clipboard from `from`: once whole, put it on our
    /// clipboard (and forward it to `then`).
    Part { from: MachineId, id: u32, seq: u32, total: u32, data: Vec<u8>, then: Option<MachineId> },
    /// Answer a request from this machine.
    Answer(MachineId),
    /// `from` got chunk `seq` of our transfer `id`.
    Ack { from: MachineId, id: u32, seq: u32 },
}

#[derive(Clone, Debug, PartialEq)]
enum Mode {
    Local,
    Remote {
        machine: MachineId,
        /// Virtual pointer on the layout.
        gx: f64,
        gy: f64,
        /// Where the local pointer is held while away.
        park: (i32, i32),
    },
}

pub struct Engine {
    pub me: MachineId,
    os: Os,
    out: Outlet,
    plat: Box<dyn Platform>,
    clip: Box<dyn Fn(ClipJob) + Send>,
    shared: Shared,
    screens: Vec<Screen>,
    mode: Mode,
    /// Keys physically held on this machine (for the hotkeys).
    held: BTreeSet<u16>,
    /// Keys and buttons we pressed on the remote machine.
    sent_keys: BTreeSet<u16>,
    sent_buttons: Vec<Button>,
    seq: u32,
    /// The pointer last left this machine here (where it comes back to if
    /// the machine it went to disappears).
    exit: (i32, i32),
    // --- as a controlled machine ---
    controlled_by: Option<MachineId>,
    got_keys: BTreeSet<u16>,
    got_buttons: Vec<Button>,
    last_seq: Option<(MachineId, u32)>,
    /// Hotkey presses swallowed (their release is swallowed too).
    eaten: BTreeSet<u16>,
    /// Buttons held on this machine while the pointer is here (no edge
    /// switching in the middle of a drag).
    local_buttons: Vec<Button>,
}

/// Outcome of a local input event: swallow it (true) or let the OS have it.
pub type Swallow = bool;

impl Engine {
    pub fn new(me: MachineId, out: Outlet, plat: Box<dyn Platform>, clip: Box<dyn Fn(ClipJob) + Send>) -> Engine {
        Engine {
            me,
            os: Os::this(),
            out,
            plat,
            clip,
            shared: Shared::default(),
            screens: Vec::new(),
            mode: Mode::Local,
            held: BTreeSet::new(),
            sent_keys: BTreeSet::new(),
            sent_buttons: Vec::new(),
            seq: 0,
            exit: (0, 0),
            controlled_by: None,
            got_keys: BTreeSet::new(),
            got_buttons: Vec::new(),
            last_seq: None,
            eaten: BTreeSet::new(),
            local_buttons: Vec::new(),
        }
    }

    #[cfg(test)]
    fn with_os(mut self, os: Os) -> Engine {
        self.os = os;
        self
    }

    pub fn shared(&self) -> &Shared {
        &self.shared
    }

    pub fn is_main(&self) -> bool {
        self.shared.main == self.me
    }

    /// The machine the main machine's input is going to now (main only).
    pub fn active(&self) -> MachineId {
        match self.mode {
            Mode::Local => self.me,
            Mode::Remote { machine, .. } => machine,
        }
    }

    pub fn remote(&self) -> bool {
        self.mode != Mode::Local
    }

    pub fn controlled_by(&self) -> Option<MachineId> {
        self.controlled_by
    }

    fn send(&self, to: MachineId, m: &Msg, fast: bool) {
        (self.out)(to, m, fast)
    }

    // --- state -------------------------------------------------------------------

    pub fn set_shared(&mut self, s: Shared) {
        self.shared = s;
        self.screens = layout::screens(&self.shared);
        if let Mode::Remote { machine, gx, gy, .. } = self.mode.clone() {
            let still = self.shared.main == self.me && self.screens.iter().any(|s| s.machine == machine && s.online && s.g.contains(gx as i32, gy as i32));
            if !still {
                self.go_home(None);
            }
        }
    }

    /// The link is gone: nothing remote can be driven, and nobody drives us.
    pub fn offline(&mut self) {
        if self.remote() {
            self.go_home(None);
        }
        self.release_controlled();
        for m in &mut self.shared.machines {
            if m.id != self.me {
                m.online = false;
            }
        }
        self.screens = layout::screens(&self.shared);
    }

    // --- main machine: local input ----------------------------------------------------

    /// The local pointer moved to (x, y) (desktop coordinates). `delta`:
    /// the platform's own motion delta when it has one (macOS); otherwise
    /// the motion is measured from the parked point (Windows).
    pub fn on_local_move(&mut self, x: i32, y: i32, delta: Option<(f64, f64)>) -> Swallow {
        if !self.is_main() {
            return false;
        }
        match self.mode.clone() {
            Mode::Local => {
                let corner = i32::from(self.shared.corner_px);
                let Some((i, gx, gy)) = layout::crossing(&self.screens, self.me, x, y, corner) else { return false };
                if !self.local_buttons.is_empty() {
                    return false; // no crossing in the middle of a drag
                }
                if !self.plat.take_over() {
                    return false;
                }
                let target = self.screens[i].machine;
                self.exit = (x, y);
                let park = self.park_point();
                self.plat.warp(park.0, park.1);
                self.plat.hide();
                self.mode = Mode::Remote { machine: target, gx: gx as f64 + 0.5, gy: gy as f64 + 0.5, park };
                self.enter(target, gx, gy);
                true
            }
            Mode::Remote { machine, gx, gy, park } => {
                self.local_buttons.clear();
                let (dx, dy) = match delta {
                    Some(d) => d,
                    None => ((x - park.0) as f64, (y - park.1) as f64),
                };
                if dx == 0.0 && dy == 0.0 {
                    return true;
                }
                let k = self.shared.speed_of(machine);
                let (nx, ny) = layout::step(&self.screens, (gx, gy), (dx * k, dy * k));
                let (ix, iy) = (nx.floor() as i32, ny.floor() as i32);
                let Some(i) = layout::at(&self.screens, ix, iy) else { return true };
                let s = self.screens[i].clone();
                if s.machine == self.me {
                    // Back home: the local pointer appears where the virtual one is.
                    self.leave(machine);
                    let (ox, oy) = s.to_os(ix, iy);
                    let (ox, oy) = (ox.clamp(s.os.x + 1, s.os.right() - 2), oy.clamp(s.os.y + 1, s.os.bottom() - 2));
                    self.mode = Mode::Local;
                    self.plat.warp(ox, oy);
                    self.plat.show();
                    if self.shared.share_clipboard {
                        (self.clip)(ClipJob::Pull(machine));
                    }
                    return true;
                }
                if s.machine != machine {
                    self.leave(machine);
                    if self.shared.share_clipboard {
                        (self.clip)(ClipJob::Pull(machine));
                    }
                    self.mode = Mode::Remote { machine: s.machine, gx: nx, gy: ny, park };
                    self.enter(s.machine, ix, iy);
                    return true;
                }
                self.mode = Mode::Remote { machine, gx: nx, gy: ny, park };
                self.send_move(&s, ix, iy);
                true
            }
        }
    }

    fn park_point(&mut self) -> (i32, i32) {
        // The middle of the main machine's primary screen: far from every
        // edge, so the OS never clips the motion we measure.
        let mine = self.shared.machine(self.me);
        let d = mine.and_then(|m| m.displays.iter().find(|d| d.primary).or(m.displays.first()));
        match d {
            Some(d) => (d.x + d.w as i32 / 2, d.y + d.h as i32 / 2),
            None => self.plat.cursor(),
        }
    }

    fn enter(&mut self, target: MachineId, gx: i32, gy: i32) {
        if self.shared.share_clipboard {
            (self.clip)(ClipJob::PushTo(target));
        }
        if let Some(i) = layout::at(&self.screens, gx, gy) {
            let s = &self.screens[i];
            let (x, y) = (gx - s.g.x, gy - s.g.y);
            self.send(target, &Msg::Enter { display: s.index, x, y }, false);
        }
    }

    fn send_move(&mut self, s: &Screen, gx: i32, gy: i32) {
        self.seq = self.seq.wrapping_add(1);
        let m = Msg::Move { seq: self.seq, display: s.index, x: gx - s.g.x, y: gy - s.g.y };
        self.send(s.machine, &m, true);
    }

    /// Release everything we hold on `machine` and tell it we left.
    fn leave(&mut self, machine: MachineId) {
        for b in std::mem::take(&mut self.sent_buttons) {
            self.send(machine, &Msg::Button { button: b, down: false }, false);
        }
        for k in std::mem::take(&mut self.sent_keys) {
            self.send(machine, &Msg::Key { usage: k, down: false }, false);
        }
        self.send(machine, &Msg::Leave, false);
    }

    /// Take the pointer back to this machine (hotkey, or the remote
    /// machine went away): it reappears where it left.
    pub fn go_home(&mut self, at: Option<(i32, i32)>) {
        if let Mode::Remote { machine, .. } = self.mode {
            self.leave(machine);
            self.mode = Mode::Local;
            let (x, y) = at.unwrap_or(self.exit);
            let (x, y) = self.nudge_inside(x, y);
            self.plat.warp(x, y);
            self.plat.show();
        }
    }

    fn nudge_inside(&self, x: i32, y: i32) -> (i32, i32) {
        let mine: Vec<&Screen> = self.screens.iter().filter(|s| s.machine == self.me).collect();
        match mine.iter().find(|s| s.os.contains(x, y)) {
            Some(s) => (x.clamp(s.os.x + 8, s.os.right() - 9).max(s.os.x), y.clamp(s.os.y + 8, s.os.bottom() - 9).max(s.os.y)),
            None => (x, y),
        }
    }

    /// Jump to the next online machine's primary screen (hotkey).
    pub fn next_machine(&mut self) {
        if !self.is_main() {
            return;
        }
        let ids: Vec<MachineId> = self.shared.machines.iter().filter(|m| m.online && !m.displays.is_empty()).map(|m| m.id).collect();
        if ids.len() < 2 {
            return;
        }
        let cur = self.active();
        let pos = ids.iter().position(|&i| i == cur).unwrap_or(0);
        let next = ids[(pos + 1) % ids.len()];
        let Some(s) = self.screens.iter().find(|s| s.machine == next && self.shared.machine(next).and_then(|m| m.displays.get(s.index as usize)).is_some_and(|d| d.primary)).or_else(|| self.screens.iter().find(|s| s.machine == next)).cloned() else { return };
        let (gx, gy) = (s.g.x + s.g.w / 2, s.g.y + s.g.h / 2);
        if next == self.me {
            let (ox, oy) = s.to_os(gx, gy);
            self.go_home(Some((ox, oy)));
            return;
        }
        match self.mode.clone() {
            Mode::Local => {
                if !self.plat.take_over() {
                    return;
                }
                self.exit = self.plat.cursor();
                let park = self.park_point();
                self.plat.warp(park.0, park.1);
                self.plat.hide();
                self.mode = Mode::Remote { machine: next, gx: gx as f64, gy: gy as f64, park };
            }
            Mode::Remote { machine, park, .. } => {
                self.leave(machine);
                self.mode = Mode::Remote { machine: next, gx: gx as f64, gy: gy as f64, park };
            }
        }
        self.enter(next, gx, gy);
    }

    pub fn on_local_button(&mut self, b: Button, down: bool) -> Swallow {
        let Mode::Remote { machine, .. } = self.mode else {
            if down {
                self.local_buttons.push(b);
            } else {
                self.local_buttons.retain(|x| *x != b);
            }
            return false;
        };
        if down {
            if !self.sent_buttons.contains(&b) {
                self.sent_buttons.push(b);
            }
        } else if let Some(i) = self.sent_buttons.iter().position(|x| *x == b) {
            self.sent_buttons.remove(i);
        } else {
            return true; // pressed before we took over: not theirs to release
        }
        self.send(machine, &Msg::Button { button: b, down }, false);
        true
    }

    pub fn on_local_wheel(&mut self, dx: i32, dy: i32) -> Swallow {
        let Mode::Remote { machine, .. } = self.mode else { return false };
        self.send(machine, &Msg::Wheel { dx, dy }, false);
        true
    }

    /// A key went down/up on this machine's keyboard (HID usage).
    pub fn on_local_key(&mut self, usage: u16, down: bool) -> Swallow {
        if down {
            self.held.insert(usage);
        } else {
            self.held.remove(&usage);
        }
        if !down && self.eaten.remove(&usage) {
            return true;
        }
        if self.is_main() && down && self.hotkey(usage) {
            self.eaten.insert(usage);
            return true;
        }
        let Mode::Remote { machine, .. } = self.mode else { return false };
        let target_os = self.shared.machine(machine).map(|m| m.os).unwrap_or(self.os);
        let u = if self.shared.swap_ctrl_cmd && target_os != self.os && (self.os == Os::Mac || target_os == Os::Mac) { keys::swap_ctrl_gui(usage) } else { usage };
        if down {
            self.sent_keys.insert(u);
        } else if !self.sent_keys.remove(&u) {
            return true; // its press went to this machine
        }
        self.send(machine, &Msg::Key { usage: u, down }, false);
        true
    }

    /// A held key repeats, for platforms whose capture reports only the
    /// press and the release. `false`: it is not held on a remote machine.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn repeat_key(&mut self, usage: u16) -> bool {
        self.held.contains(&usage) && !self.eaten.contains(&usage) && self.remote() && {
            let n = self.sent_keys.len();
            self.on_local_key(usage, true);
            // Not sent before (its press went elsewhere): it would be new there.
            self.sent_keys.len() == n
        }
    }

    /// Everywhere the pointer can leave this machine (none unless it is the
    /// main one).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn borders(&self) -> Vec<layout::Border> {
        if self.is_main() { layout::borders(&self.screens, self.me, self.shared.corner_px.into()) } else { Vec::new() }
    }

    /// Forget which keys and buttons are down here, for platforms that see
    /// them only while the pointer is away (Wayland).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn forget_held(&mut self) {
        self.held.clear();
        self.eaten.clear();
        self.local_buttons.clear();
    }

    /// Ctrl+Alt+Home: pointer home. Ctrl+Alt+End: next machine.
    fn hotkey(&mut self, usage: u16) -> bool {
        let ctrl = self.held.contains(&keys::L_CTRL) || self.held.contains(&keys::R_CTRL);
        let alt = self.held.contains(&keys::L_ALT) || self.held.contains(&keys::R_ALT);
        if !(ctrl && alt) {
            return false;
        }
        match usage {
            keys::HOME if self.remote() => {
                self.go_home(None);
                true
            }
            0x4D => {
                // End
                self.next_machine();
                true
            }
            _ => false,
        }
    }

    // --- every machine: network input ---------------------------------------------------

    pub fn on_msg(&mut self, from: MachineId, m: Msg) {
        match m {
            Msg::State(s) => self.set_shared(s),
            Msg::Enter { display, x, y } => {
                if self.controlled_by.is_some_and(|c| c != from) {
                    self.release_controlled();
                }
                self.controlled_by = Some(from);
                self.last_seq = None;
                if self.remote() {
                    // Someone else is main now.
                    self.go_home(None);
                }
                if let Some((ox, oy)) = self.my_point(display, x, y) {
                    self.plat.inject_move(ox, oy);
                }
            }
            Msg::Move { seq, display, x, y } => {
                if self.controlled_by != Some(from) {
                    return;
                }
                // UDP may reorder: never go back to an older position.
                if let Some((f, last)) = self.last_seq
                    && f == from
                    && (seq.wrapping_sub(last) as i32) <= 0
                {
                    return;
                }
                self.last_seq = Some((from, seq));
                if let Some((ox, oy)) = self.my_point(display, x, y) {
                    self.plat.inject_move(ox, oy);
                }
            }
            Msg::Button { button, down } => {
                if self.controlled_by != Some(from) {
                    return;
                }
                if down {
                    self.got_buttons.push(button);
                } else {
                    self.got_buttons.retain(|b| *b != button);
                }
                self.plat.inject_button(button, down);
            }
            Msg::Wheel { dx, dy } => {
                if self.controlled_by == Some(from) {
                    self.plat.inject_wheel(dx, dy);
                }
            }
            Msg::Key { usage, down } => {
                if self.controlled_by != Some(from) {
                    return;
                }
                if down {
                    self.got_keys.insert(usage);
                } else {
                    self.got_keys.remove(&usage);
                }
                self.plat.inject_key(usage, down);
            }
            Msg::Leave => {
                if self.controlled_by == Some(from) {
                    self.release_controlled();
                }
            }
            Msg::Clip { id, seq, total, data } => {
                // Main forwards what it pulls to where the pointer is now.
                let then = match self.mode {
                    Mode::Remote { machine, .. } if machine != from => Some(machine),
                    _ => None,
                };
                (self.clip)(ClipJob::Part { from, id, seq, total, data: data.clone(), then });
            }
            Msg::ClipboardReq => (self.clip)(ClipJob::Answer(from)),
            Msg::ClipAck { id, seq } => (self.clip)(ClipJob::Ack { from, id, seq }),
            _ => {}
        }
    }

    /// A peer vanished (hub reports it offline): forget its control.
    pub fn release_controlled(&mut self) {
        for b in std::mem::take(&mut self.got_buttons) {
            self.plat.inject_button(b, false);
        }
        for k in std::mem::take(&mut self.got_keys) {
            self.plat.inject_key(k, false);
        }
        self.controlled_by = None;
    }

    fn my_point(&self, display: u8, x: i32, y: i32) -> Option<(i32, i32)> {
        let d = self.shared.machine(self.me)?.displays.get(display as usize)?;
        Some((d.x + x.clamp(0, d.w as i32 - 1), d.y + y.clamp(0, d.h as i32 - 1)))
    }

    /// Settings say a different machine is main now: give back control.
    pub fn check_main(&mut self) {
        if !self.is_main() && self.remote() {
            self.go_home(None);
        }
    }

    /// Send edited settings or layout to the hub (any machine may edit).
    pub fn edit(&self, s: Shared) {
        self.send(crate::proto::HUB, &Msg::Edit(s), false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{Display, Machine};
    use std::sync::Mutex;

    #[derive(Default)]
    struct Log {
        sent: Vec<(MachineId, Msg)>,
        ops: Vec<String>,
        clip: Vec<ClipJob>,
    }

    struct Mock(Arc<Mutex<Log>>, (i32, i32));

    impl Platform for Mock {
        fn cursor(&mut self) -> (i32, i32) {
            self.1
        }
        fn warp(&mut self, x: i32, y: i32) {
            self.1 = (x, y);
            self.0.lock().unwrap().ops.push(format!("warp {x},{y}"));
        }
        fn hide(&mut self) {
            self.0.lock().unwrap().ops.push("hide".into());
        }
        fn show(&mut self) {
            self.0.lock().unwrap().ops.push("show".into());
        }
        fn inject_move(&mut self, x: i32, y: i32) {
            self.0.lock().unwrap().ops.push(format!("move {x},{y}"));
        }
        fn inject_button(&mut self, b: Button, down: bool) {
            self.0.lock().unwrap().ops.push(format!("button {b:?} {down}"));
        }
        fn inject_wheel(&mut self, dx: i32, dy: i32) {
            self.0.lock().unwrap().ops.push(format!("wheel {dx},{dy}"));
        }
        fn inject_key(&mut self, u: u16, down: bool) {
            self.0.lock().unwrap().ops.push(format!("key {u:#x} {down}"));
        }
    }

    fn disp(x: i32, w: u32, primary: bool) -> Display {
        Display { x, y: 0, w, h: 1000, primary, name: String::new() }
    }

    fn shared() -> Shared {
        let mut s = Shared::default();
        s.machines.push(Machine { id: 1, name: "main".into(), os: Os::Windows, displays: vec![disp(0, 2000, true)], online: true, rtt_us: 0, udp: true });
        s.machines.push(Machine { id: 2, name: "mac".into(), os: Os::Mac, displays: vec![disp(0, 1500, true)], online: true, rtt_us: 0, udp: true });
        s.machines.push(Machine { id: 3, name: "corp".into(), os: Os::Windows, displays: vec![disp(0, 1000, true)], online: true, rtt_us: 0, udp: true });
        layout::place_missing(&mut s);
        s.main = 1;
        s.share_clipboard = false;
        s
    }

    fn engine(me: MachineId) -> (Engine, Arc<Mutex<Log>>) {
        let log = Arc::new(Mutex::new(Log::default()));
        let l2 = log.clone();
        let l3 = log.clone();
        let out: Outlet = Arc::new(move |to, m: &Msg, _| l2.lock().unwrap().sent.push((to, m.clone())));
        let mut e = Engine::new(me, out, Box::new(Mock(log.clone(), (500, 500))), Box::new(move |j| l3.lock().unwrap().clip.push(j))).with_os(Os::Windows);
        e.set_shared(shared());
        (e, log)
    }

    #[test]
    fn crosses_to_mac_then_corp_then_home() {
        let (mut e, log) = engine(1);
        assert!(!e.on_local_move(1000, 500, None));
        assert!(e.on_local_move(1999, 500, None));
        assert_eq!(e.active(), 2);
        {
            let l = log.lock().unwrap();
            assert_eq!(l.sent.last().unwrap(), &(2, Msg::Enter { display: 0, x: 0, y: 500 }));
            assert!(l.ops.contains(&"hide".to_string()));
        }
        // Parked at (1000, 500): a 100 px move right.
        assert!(e.on_local_move(1100, 500, None));
        assert!(matches!(log.lock().unwrap().sent.last().unwrap(), (2, Msg::Move { x: 100, y: 500, .. })));
        // Keys swap Ctrl → Cmd for the Mac.
        assert!(e.on_local_key(keys::L_CTRL, true));
        assert_eq!(log.lock().unwrap().sent.last().unwrap(), &(2, Msg::Key { usage: keys::L_GUI, down: true }));
        // Far right onto corp: the Mac gets its keys released and a Leave.
        e.on_local_move(1000 + 1500, 500, None);
        assert_eq!(e.active(), 3);
        {
            let l = log.lock().unwrap();
            let n = l.sent.len();
            assert_eq!(l.sent[n - 3], (2, Msg::Key { usage: keys::L_GUI, down: false }));
            assert_eq!(l.sent[n - 2], (2, Msg::Leave));
            assert!(matches!(l.sent[n - 1], (3, Msg::Enter { .. })));
        }
        // Ctrl is still physically held: its release is not sent anywhere.
        assert!(e.on_local_key(keys::L_CTRL, false));
        // Ctrl+Alt+Home: home, pointer back where it left.
        e.on_local_key(keys::L_CTRL, true);
        e.on_local_key(keys::L_ALT, true);
        assert!(e.on_local_key(keys::HOME, true));
        assert!(!e.remote());
        assert!(e.on_local_key(keys::HOME, false));
        let l = log.lock().unwrap();
        assert_eq!(l.ops.last().unwrap(), "show");
        assert!(l.ops.contains(&"warp 1991,500".to_string()));
    }

    #[test]
    fn coming_back_left_lands_on_local_edge() {
        let (mut e, log) = engine(1);
        e.on_local_move(1999, 500, None);
        e.on_local_move(1000 - 50, 500, None);
        assert!(!e.remote());
        assert!(log.lock().unwrap().ops.iter().any(|o| o.starts_with("warp 19")));
    }

    #[test]
    fn offline_target_sends_pointer_home() {
        let (mut e, _log) = engine(1);
        e.on_local_move(1999, 500, None);
        let mut s = shared();
        s.machines[1].online = false;
        e.set_shared(s);
        assert!(!e.remote());
    }

    #[test]
    fn controlled_machine_replays_and_releases() {
        let (mut e, log) = engine(2);
        e.on_msg(1, Msg::Enter { display: 0, x: 0, y: 10 });
        e.on_msg(1, Msg::Move { seq: 5, display: 0, x: 20, y: 30 });
        e.on_msg(1, Msg::Move { seq: 4, display: 0, x: 99, y: 99 }); // stale
        e.on_msg(9, Msg::Key { usage: 4, down: true }); // not in control
        e.on_msg(1, Msg::Key { usage: 5, down: true });
        e.on_msg(1, Msg::Button { button: Button::Left, down: true });
        e.offline();
        let ops = log.lock().unwrap().ops.clone();
        assert_eq!(ops, vec!["move 0,10", "move 20,30", "key 0x5 true", "button Left true", "button Left false", "key 0x5 false"]);
        assert_eq!(e.controlled_by(), None);
    }

    #[test]
    fn not_main_never_captures() {
        let (mut e, _) = engine(3);
        assert!(!e.on_local_move(999, 500, None));
        assert!(!e.on_local_key(4, true));
    }
}
