//! xdg-desktop-portal requests over the hand-written D-Bus client
//! ([`crate::dbus`], from Rustshot): a call answers on a Request object's
//! `Response` signal, which is subscribed to *before* the call, on the
//! path computed from our unique name and the `handle_token`.
//!
//! Also the restore tokens (`$XDG_STATE_HOME/rustglide/<name>`, mode
//! 0600), which let a permission outlive the program.

use crate::dbus::{self, Bus, Message, Value};
use anyhow::{Context, Result, anyhow};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

pub const DESKTOP: &str = "org.freedesktop.portal.Desktop";
pub const DESKTOP_PATH: &str = "/org/freedesktop/portal/desktop";
pub const SESSION: &str = "org.freedesktop.portal.Session";
const REQUEST: &str = "org.freedesktop.portal.Request";

/// How long a request without a dialog may take.
pub const QUICK: Duration = Duration::from_secs(20);
/// How long the user may take in a dialog (nobody may be at this machine).
pub const DIALOG: Duration = Duration::from_secs(3600);

/// The user said no in the dialog, or closed it.
#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("not allowed in the desktop's dialog")
    }
}

impl std::error::Error for Cancelled {}

/// Counts the user's wishes to be asked afresh.
static AGAIN: AtomicU32 = AtomicU32::new(0);

/// Give up on the dialog now open, so that the caller can ask once more.
pub fn ask_again() {
    AGAIN.fetch_add(1, Ordering::SeqCst);
}

/// A token for `handle_token` / `session_handle_token`.
pub fn token() -> String {
    static N: AtomicU32 = AtomicU32::new(0);
    format!("rustglide_{}_{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed))
}

/// Call the portal's `iface.method` with `args` and an options dict, then
/// wait up to `timeout` for the results.
pub fn request(bus: &mut dyn Bus, iface: &str, method: &str, mut args: Vec<Value>, options: Vec<(&str, Value)>, timeout: Duration) -> Result<Value> {
    args.push(Value::dict_sv(options));
    let at = args.len() - 1;
    request_at(bus, iface, method, args, at, timeout)
}

/// [`request`] for a method whose options dict is argument `at`.
pub fn request_at(bus: &mut dyn Bus, iface: &str, method: &str, mut args: Vec<Value>, at: usize, timeout: Duration) -> Result<Value> {
    // Only the portal's own signals count: anyone may send on the bus.
    let owner = dbus::bus_call(bus, "GetNameOwner", vec![Value::str(DESKTOP)])?;
    let owner = owner.body.first().and_then(Value::as_str).map(String::from).ok_or_else(|| anyhow!("GetNameOwner: no name"))?;
    let tok = token();
    let path = format!("{DESKTOP_PATH}/request/{}/{tok}", dbus::sender_elem(bus.unique_name()));
    if let Some(Value::Dict(_, _, items)) = args.get_mut(at) {
        items.push((Value::str("handle_token"), Value::variant(Value::Str(tok))));
    }
    let rule = dbus::signal_rule(DESKTOP, &path, REQUEST, "Response");
    dbus::add_match(bus, &rule)?;
    let sig = bus.call(Message::call(DESKTOP, DESKTOP_PATH, iface, method, args), dbus::CALL_TIMEOUT).and_then(|_| {
        let want = |m: &Message| m.is(REQUEST, "Response") && m.sender.as_deref() == Some(owner.as_str()) && m.path.as_deref() == Some(path.as_str());
        // The user may have lost sight of the dialog and ask for another.
        let before = AGAIN.load(Ordering::SeqCst);
        let until = Instant::now() + timeout;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let got = bus.wait_signal(&want, left.min(Duration::from_millis(500)))?;
            if got.is_some() || left.is_zero() || AGAIN.load(Ordering::SeqCst) != before {
                return Ok(got);
            }
        }
    });
    let _ = dbus::remove_match(bus, &rule);
    let Some(sig) = sig? else {
        // Take the dialog down rather than leave it waiting for nobody.
        let mut m = Message::call(DESKTOP, &path, REQUEST, "Close", Vec::new());
        m.flags = dbus::NO_REPLY;
        let _ = bus.send(m);
        return Err(anyhow!("{method}: the desktop did not answer"));
    };
    match sig.body.first().and_then(Value::as_u32) {
        Some(0) => Ok(sig.body.get(1).cloned().unwrap_or(Value::Dict("s".into(), "v".into(), Vec::new()))),
        Some(1) => Err(anyhow::Error::new(Cancelled)),
        code => Err(anyhow!("{method}: refused by the desktop (response {code:?})")),
    }
}

/// The version of a portal interface (starting the portal when needed).
pub fn version(bus: &mut dyn Bus, iface: &str) -> Result<u32> {
    // The first call may have to start the portal and its backends.
    dbus::bus_call(bus, "StartServiceByName", vec![Value::str(DESKTOP), Value::U32(0)]).context("xdg-desktop-portal is not installed")?;
    dbus::get_property(bus, DESKTOP, DESKTOP_PATH, iface, "version")?.as_u32().ok_or_else(|| anyhow!("{iface}: no version"))
}

fn token_path(name: &str) -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/state")))?;
    Some(base.join("rustglide").join(name))
}

pub fn load_token(name: &str) -> Option<String> {
    let t = std::fs::read_to_string(token_path(name)?).ok()?;
    (!t.trim().is_empty()).then(|| t.trim().to_string())
}

/// Keep (or, with `None`, forget) a restore token. Each works once: the
/// answer to every start brings the next.
pub fn save_token(name: &str, t: Option<&str>) {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let Some(p) = token_path(name) else { return };
    let Some(t) = t else {
        let _ = std::fs::remove_file(p);
        return;
    };
    let _ = p.parent().map(std::fs::create_dir_all);
    if let Ok(mut f) = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(p) {
        let _ = f.write_all(t.as_bytes());
    }
}
