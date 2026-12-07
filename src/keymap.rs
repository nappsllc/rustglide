//! Key chords (from Rustshot's keymap/hotkey): SmoothKVM's own hotkeys
//! (switch machine, lock to this machine) are recorded with the Settings
//! kit's key caps.
#![allow(dead_code)]
use crate::wind::key;

#[cfg(windows)]
pub const META_NAME: &str = "Win";
#[cfg(target_os = "macos")]
pub const META_NAME: &str = "Cmd";
#[cfg(not(any(windows, target_os = "macos")))]
pub const META_NAME: &str = "Super";

/// One key plus modifiers. `vk` uses the Win32 numbering of `wind::key`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, PartialOrd, Ord)]
pub struct Chord {
    pub vk: u32,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub meta: bool,
}

impl Chord {
    pub fn key(&self) -> String {
        key_name(self.vk).unwrap_or_default()
    }

    /// "Ctrl+Alt+Right" style text (config file form).
    pub fn to_text(&self) -> String {
        let mut s = String::new();
        for (on, n) in [(self.ctrl, "Ctrl"), (self.alt, "Alt"), (self.shift, "Shift"), (self.meta, META_NAME)] {
            if on {
                s.push_str(n);
                s.push('+');
            }
        }
        s + &self.key()
    }

    pub fn parse(s: &str) -> Option<Chord> {
        let mut c = Chord { vk: 0, ctrl: false, shift: false, alt: false, meta: false };
        for part in s.split('+').map(str::trim) {
            match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => c.ctrl = true,
                "alt" | "option" => c.alt = true,
                "shift" => c.shift = true,
                "win" | "cmd" | "meta" | "super" => c.meta = true,
                _ => c.vk = (0u32..256).find(|&vk| key_name(vk).is_some_and(|n| n.eq_ignore_ascii_case(part)))?,
            }
        }
        (c.vk != 0).then_some(c)
    }
}

pub fn key_name(vk: u32) -> Option<String> {
    if (0x41..=0x5A).contains(&vk) || (0x30..=0x39).contains(&vk) {
        return Some(char::from_u32(vk)?.to_string());
    }
    if (0x70..=0x7B).contains(&vk) {
        return Some(format!("F{}", vk - 0x70 + 1));
    }
    let name = match vk {
        key::SPACE => "Space",
        key::RETURN => "Enter",
        key::ESCAPE => "Esc",
        key::TAB => "Tab",
        key::BACK => "Backspace",
        key::DELETE => "Del",
        key::INSERT => "Insert",
        key::HOME => "Home",
        key::END => "End",
        key::PAGEUP => "PageUp",
        key::PAGEDOWN => "PageDown",
        key::UP => "Up",
        key::DOWN => "Down",
        key::LEFT => "Left",
        key::RIGHT => "Right",
        key::PRINTSCREEN => "PrintScreen",
        key::EQUALS => "=",
        key::MINUS => "-",
        key::LBRACKET => "[",
        key::RBRACKET => "]",
        key::ADD => "NumpadAdd",
        key::SUBTRACT => "NumpadSubtract",
        k if (key::NUMPAD0..=key::NUMPAD0 + 9).contains(&k) => return Some(format!("Numpad{}", k - key::NUMPAD0)),
        _ => return None,
    };
    Some(name.into())
}

#[cfg(target_os = "macos")]
const MOD: &str = "⌘";
#[cfg(not(target_os = "macos"))]
const MOD: &str = "Ctrl";
#[cfg(target_os = "macos")]
const ALT: &str = "⌥";
#[cfg(not(target_os = "macos"))]
const ALT: &str = "Alt";
#[cfg(target_os = "macos")]
pub(crate) const SHIFT: &str = "⇧";
#[cfg(not(target_os = "macos"))]
pub(crate) const SHIFT: &str = "Shift";
#[cfg(target_os = "macos")]
const META: &str = "⌘";
#[cfg(not(target_os = "macos"))]
const META: &str = META_NAME;


/// Key caps for a chord: modifiers, then the key.
pub(crate) fn chord_caps(c: &Chord) -> Vec<String> {
    let mut out: Vec<String> = [(c.ctrl, MOD), (c.alt, ALT), (c.shift, SHIFT), (c.meta, META)]
        .iter()
        .filter(|(on, _)| *on)
        .map(|(_, s)| s.to_string())
        .collect();
    out.push(c.key());
    out
}
