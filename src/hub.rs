//! The hub's bookkeeping: who is connected, their displays, the layout and
//! the shared settings. It saves the layout and broadcasts the state on
//! every change; machines that drop keep their place for when they return.

use crate::layout;
use crate::proto::{Display, Machine, MachineId, Msg, Os, Shared};

pub struct Hub {
    pub shared: Shared,
    me: MachineId,
}

impl Hub {
    pub fn new(me: MachineId, name: &str, displays: Vec<Display>) -> Hub {
        let mut shared = crate::config::load_layout().unwrap_or_default();
        for m in &mut shared.machines {
            m.online = false;
            m.rtt_us = 0;
            m.udp = false;
        }
        let mut h = Hub { shared, me };
        h.upsert(me, name, Os::this(), displays);
        if h.shared.main == 0 || h.shared.machine(h.shared.main).is_none() {
            h.shared.main = me;
        }
        layout::place_missing(&mut h.shared);
        h
    }

    fn upsert(&mut self, id: MachineId, name: &str, os: Os, displays: Vec<Display>) {
        let me = self.me;
        match self.shared.machine_mut(id) {
            Some(m) => {
                m.name = name.into();
                m.os = os;
                if m.displays.len() != displays.len() {
                    // Display set changed shape: re-place that machine.
                    self.shared.place.retain(|k, _| k.0 != id);
                }
                let m = self.shared.machine_mut(id).unwrap();
                m.displays = displays;
                m.online = true;
            }
            None => self.shared.machines.push(Machine { id, name: name.into(), os, displays, online: true, rtt_us: 0, udp: id == me }),
        }
        if id == me
            && let Some(m) = self.shared.machine_mut(id)
        {
            m.udp = true;
        }
    }

    /// Handle one message for the hub. Returns whether the state changed
    /// (the caller broadcasts it) and a reply for the sender, if any.
    pub fn on_msg(&mut self, from: MachineId, m: &Msg, my_hello: &Msg) -> (bool, Option<Msg>) {
        match m {
            Msg::Hello { id, name, os, displays, .. } if *id == from => {
                self.upsert(from, name, *os, displays.clone());
                layout::place_missing(&mut self.shared);
                (true, (from != self.me).then(|| my_hello.clone()))
            }
            Msg::Displays(ds) => {
                let Some(mm) = self.shared.machine(from) else { return (false, None) };
                if mm.displays == *ds {
                    return (false, None);
                }
                let (name, os) = (mm.name.clone(), mm.os);
                self.upsert(from, &name, os, ds.clone());
                layout::place_missing(&mut self.shared);
                (true, None)
            }
            Msg::Edit(e) => {
                let s = &mut self.shared;
                s.place = e.place.clone();
                if e.main != 0 && s.machine(e.main).is_some() {
                    s.main = e.main;
                }
                s.speed = e.speed.clone();
                s.swap_ctrl_cmd = e.swap_ctrl_cmd;
                s.share_clipboard = e.share_clipboard;
                s.corner_px = e.corner_px;
                // Forget machines the editor removed (offline only).
                let keep: Vec<MachineId> = e.machines.iter().map(|m| m.id).collect();
                s.machines.retain(|m| m.online || keep.contains(&m.id));
                layout::place_missing(s);
                (true, None)
            }
            _ => (false, None),
        }
    }

    pub fn peer_down(&mut self, id: MachineId) -> bool {
        match self.shared.machine_mut(id) {
            Some(m) if m.online => {
                m.online = false;
                m.rtt_us = 0;
                m.udp = false;
                true
            }
            _ => false,
        }
    }

    pub fn rtt(&mut self, id: MachineId, rtt: u32, udp: bool) -> bool {
        let Some(m) = self.shared.machine_mut(id) else { return false };
        // Only report changes the window would show.
        let changed = m.udp != udp || m.rtt_us == 0 || (m.rtt_us as i64 - rtt as i64).abs() > (m.rtt_us as i64 / 4).max(300);
        if changed {
            m.rtt_us = rtt.max(1);
            m.udp = udp;
        }
        changed
    }

    /// The state to broadcast (saved first).
    pub fn publish(&mut self) -> Msg {
        self.shared.rev = self.shared.rev.wrapping_add(1);
        crate::config::save_layout(&self.shared);
        Msg::State(self.shared.clone())
    }
}
