//! Linux: which session this is, and what X11 and Wayland share.
//!
//! - X11 ([`crate::x11_input`]): raw XInput2 events and grabs on the main
//!   machine, XTEST on a controlled one.
//! - Wayland ([`crate::wl_input`]): the desktop portals (InputCapture on
//!   the main machine, RemoteDesktop on a controlled one) and libei's
//!   protocol. The desktop asks the user once.

use crate::engine::{Engine, Platform};
use crate::proto::Display;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Whether this is a Wayland session (XWayland's `$DISPLAY` sees only X
/// programs there, so X11 input would work in some windows only).
pub fn wayland() -> bool {
    static W: OnceLock<bool> = OnceLock::new();
    *W.get_or_init(|| is_wayland(std::env::var("WAYLAND_DISPLAY").ok().as_deref(), std::env::var("XDG_SESSION_TYPE").ok().as_deref()))
}

fn is_wayland(display: Option<&str>, session: Option<&str>) -> bool {
    match session {
        Some("x11") => false,
        _ => display.is_some_and(|d| !d.is_empty()),
    }
}

pub fn platform() -> Box<dyn Platform> {
    if wayland() { Box::new(crate::wl_input::Wl::new()) } else { Box::new(crate::x11_input::X11::new()) }
}

pub fn displays() -> Vec<Display> {
    let mut v = if wayland() { crate::wl::displays() } else { Vec::new() };
    if v.is_empty() {
        v = crate::x11::monitors()
            .into_iter()
            .map(|m| Display { x: m.x, y: m.y, w: m.w as u32, h: m.h as u32, primary: m.primary, name: m.name })
            .collect();
    }
    if !v.iter().any(|d| d.primary)
        && let Some(d) = v.first_mut()
    {
        d.primary = true;
    }
    v
}

pub fn start_capture(e: Arc<Mutex<Engine>>) {
    start_repeat(e.clone());
    if wayland() {
        crate::wl_input::start(e);
    } else {
        crate::x11_input::start_capture(e);
    }
}

// --- what the window says about it --------------------------------------------

/// How sharing input stands on this desktop, for the General section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub ok: bool,
    pub text: String,
    /// Asking the desktop (again) can help.
    pub ask: bool,
}

static STATUS: Mutex<Option<Status>> = Mutex::new(None);

pub fn status() -> Status {
    STATUS.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or(Status {
        ok: true,
        text: if wayland() { "Your desktop asks for permission when another computer connects.".into() } else { "Ready.".into() },
        ask: false,
    })
}

pub fn set_status(ok: bool, ask: bool, text: &str) {
    let new = Status { ok, text: text.into(), ask };
    let mut s = STATUS.lock().unwrap_or_else(|e| e.into_inner());
    if s.as_ref() != Some(&new) {
        if !ok {
            eprintln!("rustglide: {text}");
        }
        *s = Some(new);
    }
}

// --- key repeat ------------------------------------------------------------------

/// Captured keys come as one press and one release; Windows and macOS
/// expect the sender to repeat a held key, so we do, as a keyboard would.
struct Repeat {
    /// (usage, when it repeats next).
    key: Mutex<Option<(u16, Instant)>>,
    changed: Condvar,
    timing: OnceLock<(Duration, Duration)>,
}

static REPEAT: Repeat = Repeat { key: Mutex::new(None), changed: Condvar::new(), timing: OnceLock::new() };

/// The desktop's own repeat delay and interval, where it is known.
pub fn set_repeat_timing(delay_ms: u16, interval_ms: u16) {
    if delay_ms > 0 && interval_ms > 0 {
        let _ = REPEAT.timing.set((Duration::from_millis(delay_ms.into()), Duration::from_millis(interval_ms.into())));
    }
}

fn repeat_timing() -> (Duration, Duration) {
    REPEAT.timing.get().copied().unwrap_or((Duration::from_millis(500), Duration::from_millis(33)))
}

fn repeats(usage: u16) -> bool {
    !crate::keys::is_modifier(usage) && !matches!(usage, 0x39 | crate::keys::NUM_LOCK | crate::keys::SCROLL_LOCK)
}

/// A key of this machine's keyboard went down or up: tell the engine and
/// keep the key repeating while it is held for another machine.
pub fn local_key(e: &Mutex<Engine>, usage: u16, down: bool) -> bool {
    let (eat, remote) = {
        let mut g = e.lock().unwrap();
        (g.on_local_key(usage, down), g.remote())
    };
    let mut k = REPEAT.key.lock().unwrap();
    if down {
        *k = (eat && remote && repeats(usage)).then(|| (usage, Instant::now() + repeat_timing().0));
        REPEAT.changed.notify_one();
    } else if k.is_some_and(|(u, _)| u == usage) {
        *k = None;
    }
    eat
}

fn start_repeat(e: Arc<Mutex<Engine>>) {
    std::thread::Builder::new()
        .name("rglide-repeat".into())
        .spawn(move || {
            let mut k = REPEAT.key.lock().unwrap();
            loop {
                let Some((usage, at)) = *k else {
                    k = REPEAT.changed.wait(k).unwrap();
                    continue;
                };
                let now = Instant::now();
                if now < at {
                    k = REPEAT.changed.wait_timeout(k, at - now).unwrap().0;
                    continue;
                }
                *k = Some((usage, now + repeat_timing().1));
                drop(k);
                let still = {
                    let mut g = e.lock().unwrap();
                    g.remote() && g.repeat_key(usage)
                };
                k = REPEAT.key.lock().unwrap();
                if !still && k.is_some_and(|(u, _)| u == usage) {
                    *k = None;
                }
            }
        })
        .ok();
}

// --- wheel -------------------------------------------------------------------------

/// Turns fine wheel steps (120 to a notch) into whole notches.
#[derive(Default)]
pub struct Notches(i32);

impl Notches {
    pub fn add(&mut self, d: i32) -> i32 {
        // A change of direction starts afresh.
        if self.0.signum() * d.signum() < 0 {
            self.0 = 0;
        }
        self.0 += d;
        let n = self.0 / 120;
        self.0 -= n * 120;
        n
    }
}

// --- start at login ----------------------------------------------------------------

fn autostart_path() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|d| !d.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| Some(std::path::PathBuf::from(std::env::var_os("HOME")?).join(".config")))?;
    Some(base.join("autostart").join("rustglide.desktop"))
}

/// `Exec=` quoting (Desktop Entry spec): in double quotes, with `"`, `` ` ``,
/// `$` and `\` escaped, then backslashes doubled again for the string value
/// and `%` doubled for the field codes.
fn exec_quote(s: &str) -> String {
    let mut q = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '`' | '$' => {
                q.push_str("\\\\");
                q.push(c);
            }
            '\\' => q.push_str("\\\\\\\\"),
            '%' => q.push_str("%%"),
            _ => q.push(c),
        }
    }
    q.push('"');
    q
}

pub fn set_autostart(on: bool) -> bool {
    let Some(p) = autostart_path() else { return false };
    if !on {
        return std::fs::remove_file(&p).is_ok() || !p.exists();
    }
    // An AppImage runs from a mount that is gone after it: start the file itself.
    let exe = std::env::var_os("APPIMAGE").map(std::path::PathBuf::from).or_else(|| std::env::current_exe().ok());
    let Some(exe) = exe else { return false };
    let text = format!(
        "[Desktop Entry]\nType=Application\nName=Rustglide\nComment=Share one keyboard and mouse between computers\nExec={} --hidden\nIcon=rustglide\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
        exec_quote(&exe.to_string_lossy())
    );
    p.parent().is_some_and(|d| std::fs::create_dir_all(d).is_ok()) && std::fs::write(&p, text).is_ok()
}

pub fn autostart_enabled() -> bool {
    autostart_path().is_some_and(|p| p.exists())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_kind() {
        assert!(is_wayland(Some("wayland-0"), Some("wayland")));
        assert!(is_wayland(Some("wayland-0"), None));
        assert!(!is_wayland(None, Some("wayland")), "no compositor to talk to");
        assert!(!is_wayland(Some("wayland-0"), Some("x11")), "a nested compositor in an X session");
        assert!(!is_wayland(None, None) && !is_wayland(Some(""), None));
    }

    #[test]
    fn whole_notches() {
        let mut n = Notches::default();
        assert_eq!([n.add(120), n.add(60), n.add(60), n.add(-60), n.add(-60), n.add(-240)], [1, 0, 1, 0, -1, -2]);
        // Turning back mid-notch does not eat the first step the other way.
        let mut n = Notches::default();
        assert_eq!([n.add(100), n.add(-120)], [0, -1]);
    }

    #[test]
    fn exec_line_quoting() {
        assert_eq!(exec_quote("/opt/My App/rustglide"), "\"/opt/My App/rustglide\"");
        assert_eq!(exec_quote("/a$b/100%"), "\"/a\\\\$b/100%%\"");
    }
}
