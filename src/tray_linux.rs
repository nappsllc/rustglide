//! The Linux tray icon: runs the StatusNotifierItem (`sni`) on its own
//! session-bus connection, on a thread of its own (from Rustshot).
//!
//! The item registers with `org.kde.StatusNotifierWatcher` and registers
//! again whenever a watcher appears (the panel restarted). Without one (a
//! desktop with no tray, such as GNOME without the AppIndicator
//! extension) there is no icon: starting Rustglide again opens its window.
//! A broken connection is made again.

use crate::dbus::{self, Bus, Conn, Kind};
use crate::sni::{self, Ask, Sni, View};
use crate::tray::{self, Action};
use anyhow::Result;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// How long one wait for the bus lasts (changes are looked at in between).
const TICK: Duration = Duration::from_millis(200);
/// Before connecting again after the connection broke.
const RECONNECT: Duration = Duration::from_secs(5);

/// Whether a panel shows the icon now.
static SHOWN: AtomicBool = AtomicBool::new(false);

pub fn start() {
    std::thread::Builder::new()
        .name("rglide-tray".into())
        .spawn(|| {
            loop {
                if let Err(e) = Conn::session().and_then(session) {
                    eprintln!("rustglide: tray: {e:#}");
                }
                SHOWN.store(false, Ordering::Relaxed);
                std::thread::sleep(RECONNECT);
            }
        })
        .ok();
}

/// The icon goes with our bus connection when the process ends.
pub fn stop() {}

/// The tray thread looks for changes by itself (`TICK`).
pub fn refresh(_icon: bool) {}

/// Whether a tray shows our icon (else closing the window leaves only a
/// second launch to open it again).
pub fn shown() -> bool {
    SHOWN.load(Ordering::Relaxed)
}

fn session(mut c: Conn) -> Result<()> {
    dbus::add_match(&mut c, &sni::watcher_rule())?;
    let mut sni = Sni::new(View::current());
    let name = sni::claim_name(&mut c, &sni::item_name(std::process::id()));
    let mut register = true;
    loop {
        if register {
            register = false;
            match sni::register(&mut c, &name) {
                Ok(on) => SHOWN.store(on, Ordering::Relaxed),
                Err(e) => eprintln!("rustglide: tray: could not register the icon: {e:#}"),
            }
        }
        for s in sni.update(View::current()) {
            c.send(s)?;
        }
        let Some(m) = c.wait_any(TICK)? else { continue };
        match m.kind {
            Kind::Call => {
                let (reply, ask) = sni.handle(&m);
                if let Some(r) = reply {
                    c.send(r)?;
                }
                match ask {
                    Some(Ask::Activate) => tray::push(Action::Open),
                    Some(Ask::Item(a)) => tray::push(a),
                    None => {}
                }
            }
            Kind::Signal => {
                if let Some(appeared) = sni::watcher_change(&m) {
                    register = appeared;
                    SHOWN.store(false, Ordering::Relaxed);
                }
            }
            _ => {}
        }
    }
}
