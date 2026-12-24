//! Small X11 queries over x11rb (pure Rust, no Xlib): the monitors and the
//! pointer, each caller with a connection of its own.

use x11rb::connection::Connection;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xproto::{ConnectionExt as _, Window};
use x11rb::rust_connection::RustConnection;

#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub primary: bool,
    pub name: String,
}

impl Monitor {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

/// A connection to `$DISPLAY` and its root window.
pub fn connect() -> Option<(RustConnection, Window)> {
    let (c, n) = RustConnection::connect(None).ok()?;
    let root = c.setup().roots.get(n)?.root;
    Some((c, root))
}

/// The monitors (XRandR 1.5), left to right; the whole X screen as one
/// where the server has no XRandR. Empty without an X server.
pub fn monitors_on(c: &RustConnection, root: Window) -> Vec<Monitor> {
    let mut out = Vec::new();
    if let Some(r) = c.randr_get_monitors(root, true).ok().and_then(|k| k.reply().ok()) {
        for m in r.monitors.iter().filter(|m| m.width > 0 && m.height > 0) {
            let name = c.get_atom_name(m.name).ok().and_then(|k| k.reply().ok()).map(|n| String::from_utf8_lossy(&n.name).into_owned());
            out.push(Monitor {
                x: m.x.into(),
                y: m.y.into(),
                w: m.width.into(),
                h: m.height.into(),
                primary: m.primary,
                name: name.unwrap_or_default(),
            });
        }
    }
    if out.is_empty()
        && let Some(g) = c.get_geometry(root).ok().and_then(|k| k.reply().ok())
    {
        out.push(Monitor { x: 0, y: 0, w: g.width.into(), h: g.height.into(), primary: true, name: "Display".into() });
    }
    out.sort_by_key(|m| (m.x, m.y));
    out
}

pub fn monitors() -> Vec<Monitor> {
    connect().map(|(c, root)| monitors_on(&c, root)).unwrap_or_default()
}

pub fn pointer(c: &RustConnection, root: Window) -> Option<(i32, i32)> {
    let p = c.query_pointer(root).ok()?.reply().ok()?;
    Some((p.root_x.into(), p.root_y.into()))
}

pub fn cursor_pos() -> (i32, i32) {
    connect().and_then(|(c, root)| pointer(&c, root)).unwrap_or((0, 0))
}

/// Wait until `fd` can be read (or is closed), `limit` at most.
pub fn wait_readable(fd: std::os::fd::BorrowedFd, limit: std::time::Duration) -> bool {
    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }
    unsafe extern "C" {
        fn poll(fds: *mut PollFd, n: core::ffi::c_ulong, timeout: i32) -> i32;
    }
    let mut p = PollFd { fd: std::os::fd::AsRawFd::as_raw_fd(&fd), events: 1, revents: 0 }; // POLLIN
    unsafe { poll(&mut p, 1, limit.as_millis().clamp(1, 1 << 30) as i32) > 0 }
}

/// Wait for something from the X server, `limit` at most.
pub fn readable(c: &RustConnection, limit: std::time::Duration) -> bool {
    wait_readable(std::os::fd::AsFd::as_fd(c.stream()), limit)
}
