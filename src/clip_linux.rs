//! The Linux clipboard: what programs offer there and how we read and
//! offer it. The carrying is done by the X selection (X11 sessions, and
//! GNOME on Wayland, which keeps it equal to its own clipboard) or by the
//! data-control protocol ([`crate::wl`], KDE Plasma and others).
//!
//! A clipboard here belongs to a living program: each offer has a thread
//! and a connection of its own, which answer until someone else copies.

use crate::clipdata::{Clip, MAX_BLOB};
use anyhow::{Result, anyhow};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// What we offer: (type names, data).
pub type Offer = Vec<(&'static [&'static str], Arc<Vec<u8>>)>;

const TEXT: &[&str] = &["UTF8_STRING", "text/plain;charset=utf-8", "text/plain", "STRING", "TEXT"];
const PNG: &str = "image/png";
const URIS: &str = "text/uri-list";
/// Files as GNOME's, Cinnamon's, Xfce's and MATE's file managers paste them.
const GNOME_FILES: &str = "x-special/gnome-copied-files";

/// How long another program may take to answer, and between two pieces of
/// a long answer.
pub const ANSWER: Duration = Duration::from_secs(2);

/// Whether the compositor has the data-control protocol.
fn wayland() -> bool {
    static W: OnceLock<bool> = OnceLock::new();
    *W.get_or_init(|| crate::plat_linux::wayland() && crate::wl::has_clipboard())
}

/// The clipboard as open for reading.
trait Source {
    fn types(&self) -> &[String];
    fn read(&mut self, ty: &str) -> Option<Vec<u8>>;
}

fn open() -> Option<Box<dyn Source>> {
    if wayland() { Some(Box::new(crate::wl::Paste::open()?)) } else { Some(Box::new(x11::Paste::open()?)) }
}

impl Source for crate::wl::Paste {
    fn types(&self) -> &[String] {
        crate::wl::Paste::types(self)
    }
    fn read(&mut self, ty: &str) -> Option<Vec<u8>> {
        crate::wl::Paste::read(self, ty)
    }
}

fn offer(o: Offer) -> Result<()> {
    if wayland() { crate::wl::offer(o) } else { x11::offer(o) }
}

// --- the clip API ------------------------------------------------------------------

pub fn clipboard_text() -> Option<String> {
    text(open()?.as_mut())
}

pub fn copy_text_to_clipboard(t: &str) -> Result<()> {
    offer(vec![(TEXT, Arc::new(t.as_bytes().to_vec()))])
}

/// What the clipboard holds: files first, then text, then an image.
pub fn get() -> Option<Clip> {
    let mut s = open()?;
    let has = |s: &dyn Source, t: &str| s.types().iter().any(|x| x == t);
    if has(s.as_ref(), URIS) {
        let files = files_of(&s.read(URIS).unwrap_or_default());
        if !files.is_empty() {
            return Some(Clip::Files(files));
        }
    }
    if let Some(t) = text(s.as_mut()).filter(|t| !t.is_empty()) {
        return Some(Clip::Text(t));
    }
    if has(s.as_ref(), PNG) {
        return s.read(PNG).filter(|b| b.starts_with(&[0x89, b'P', b'N', b'G'])).map(Clip::Image);
    }
    None
}

pub fn set_png(png: &[u8]) -> Result<()> {
    offer(vec![(&[PNG], Arc::new(png.to_vec()))])
}

pub fn set_files(paths: &[PathBuf]) -> Result<()> {
    let uris: Vec<String> = paths.iter().map(|p| uri(p)).collect();
    let list: String = uris.iter().map(|u| format!("{u}\r\n")).collect();
    let gnome = format!("copy\n{}", uris.join("\n"));
    offer(vec![(&[URIS], Arc::new(list.into_bytes())), (&[GNOME_FILES], Arc::new(gnome.into_bytes()))])
}

fn text(s: &mut dyn Source) -> Option<String> {
    let ty = TEXT.iter().find(|t| s.types().iter().any(|x| x == *t))?;
    let b = s.read(ty)?;
    Some(match String::from_utf8(b) {
        Ok(t) => t,
        // STRING is Latin-1.
        Err(e) if *ty == "STRING" => e.into_bytes().iter().map(|&c| c as char).collect(),
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    })
}

/// `file://` address of a path, everything but plain characters escaped.
fn uri(p: &std::path::Path) -> String {
    let mut s = String::from("file://");
    for &b in p.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) { s.push(b as char) } else { s.push_str(&format!("%{b:02X}")) }
    }
    s
}

/// The local files of a `text/uri-list` (web addresses are no files).
fn files_of(list: &[u8]) -> Vec<PathBuf> {
    let list = String::from_utf8_lossy(list);
    let mut out = Vec::new();
    for line in list.split(['\r', '\n', '\0']).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let Some(rest) = line.strip_prefix("file://") else { continue };
        // An authority (this machine's name) may stand before the path.
        let Some(at) = rest.find('/') else { continue };
        let mut path = Vec::new();
        let b = &rest.as_bytes()[at..];
        let mut i = 0;
        while i < b.len() {
            let hex = (b[i] == b'%').then(|| std::str::from_utf8(b.get(i + 1..i + 3)?).ok().and_then(|h| u8::from_str_radix(h, 16).ok())).flatten();
            path.push(hex.unwrap_or(b[i]));
            i += if hex.is_some() { 3 } else { 1 };
        }
        let p = PathBuf::from(std::ffi::OsString::from_vec(path));
        if p.exists() {
            out.push(p);
        }
    }
    out
}

// --- the X selection -----------------------------------------------------------------

mod x11 {
    use super::*;
    use x11rb::connection::{Connection, RequestConnection};
    use x11rb::protocol::Event;
    use std::sync::Arc;
    use x11rb::protocol::xproto::*;
    use x11rb::rust_connection::RustConnection;
    use x11rb::wrapper::ConnectionExt as _;
    use x11rb::{COPY_DEPTH_FROM_PARENT, CURRENT_TIME, NONE};

    x11rb::atom_manager! {
        Atoms: AtomsCookie {
            CLIPBOARD, TARGETS, TIMESTAMP, INCR, RUSTGLIDE_PASTE,
        }
    }

    struct X {
        c: RustConnection,
        win: Window,
        a: Atoms,
    }

    impl X {
        fn open() -> Result<X> {
            let (c, root) = crate::x11::connect().ok_or_else(|| anyhow!("no X display"))?;
            let a = Atoms::new(&c)?.reply()?;
            let win = c.generate_id()?;
            c.create_window(COPY_DEPTH_FROM_PARENT, win, root, -10, -10, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE))?;
            Ok(X { c, win, a })
        }

        /// The next event `want` picks something from, until `until`.
        fn wait<T>(&self, until: Instant, mut want: impl FnMut(Event) -> Option<T>) -> Option<T> {
            loop {
                while let Some(ev) = self.c.poll_for_event().ok()? {
                    if let Some(t) = want(ev) {
                        return Some(t);
                    }
                }
                let left = until.checked_duration_since(Instant::now())?;
                crate::x11::readable(&self.c, left);
            }
        }
    }

    pub struct Paste {
        x: X,
        types: Vec<String>,
    }

    impl Paste {
        pub fn open() -> Option<Paste> {
            let x = X::open().ok()?;
            let mut p = Paste { x, types: Vec::new() };
            let atoms = p.convert(p.x.a.TARGETS)?;
            let names: Vec<_> = atoms.chunks_exact(4).map(|b| u32::from_ne_bytes(b.try_into().unwrap())).filter_map(|a| p.x.c.get_atom_name(a).ok()).collect();
            p.types = names.into_iter().filter_map(|k| k.reply().ok()).map(|r| String::from_utf8_lossy(&r.name).into_owned()).collect();
            Some(p)
        }

        /// Ask the owner for the selection as `target`.
        fn convert(&self, target: Atom) -> Option<Vec<u8>> {
            let X { c, win, a } = &self.x;
            let prop = a.RUSTGLIDE_PASTE;
            c.delete_property(*win, prop).ok()?;
            c.convert_selection(*win, a.CLIPBOARD, target, prop, CURRENT_TIME).ok()?;
            c.flush().ok()?;
            let got = self.x.wait(Instant::now() + ANSWER, |ev| match ev {
                Event::SelectionNotify(n) if n.requestor == *win && n.target == target => Some(n.property),
                _ => None,
            })?;
            if got == NONE {
                return None;
            }
            let (ty, data) = self.take()?;
            if ty != a.INCR {
                return Some(data);
            }
            // A long one, in pieces: each deletion asks for the next, an
            // empty one ends it.
            let mut all = Vec::new();
            loop {
                self.x.wait(Instant::now() + ANSWER, |ev| match ev {
                    Event::PropertyNotify(n) if n.atom == prop && n.state == Property::NEW_VALUE => Some(()),
                    _ => None,
                })?;
                let (_, piece) = self.take()?;
                if piece.is_empty() {
                    return Some(all);
                }
                all.extend_from_slice(&piece);
                if all.len() > MAX_BLOB {
                    return None;
                }
            }
        }

        /// The property's type and bytes; deletes it.
        fn take(&self) -> Option<(Atom, Vec<u8>)> {
            let r = self.x.c.get_property(true, self.x.win, self.x.a.RUSTGLIDE_PASTE, AtomEnum::ANY, 0, u32::MAX / 4).ok()?.reply().ok()?;
            Some((r.type_, r.value))
        }
    }

    impl Source for Paste {
        fn types(&self) -> &[String] {
            &self.types
        }

        fn read(&mut self, ty: &str) -> Option<Vec<u8>> {
            let a = self.x.c.intern_atom(false, ty.as_bytes()).ok()?.reply().ok()?.atom;
            self.convert(a)
        }
    }

    pub fn offer(o: Offer) -> Result<()> {
        let x = X::open()?;
        let mut data: Vec<(Atom, Arc<Vec<u8>>)> = Vec::new();
        for (names, d) in &o {
            for n in *names {
                data.push((x.c.intern_atom(false, n.as_bytes())?.reply()?.atom, d.clone()));
            }
        }
        // A real server time, as ICCCM asks: that of a property change.
        x.c.change_property8(PropMode::APPEND, x.win, x.a.TIMESTAMP, AtomEnum::STRING, &[])?;
        x.c.flush()?;
        let time = x
            .wait(Instant::now() + ANSWER, |ev| match ev {
                Event::PropertyNotify(n) => Some(n.time),
                _ => None,
            })
            .ok_or_else(|| anyhow!("the X server does not answer"))?;
        x.c.set_selection_owner(x.win, x.a.CLIPBOARD, time)?;
        if x.c.get_selection_owner(x.a.CLIPBOARD)?.reply()?.owner != x.win {
            return Err(anyhow!("another program took the clipboard"));
        }
        std::thread::Builder::new().name("rglide-clip-own".into()).spawn(move || {
            let _ = serve(&x, &data, time);
        })?;
        Ok(())
    }

    /// A long answer on its way: the pieces go out as the reader deletes
    /// the property.
    struct Sending {
        to: Window,
        prop: Atom,
        ty: Atom,
        data: Arc<Vec<u8>>,
        at: usize,
        last: Instant,
    }

    /// Answer for the clipboard until another program owns it.
    fn serve(x: &X, data: &[(Atom, Arc<Vec<u8>>)], time: Timestamp) -> Result<()> {
        let piece = (x.c.maximum_request_bytes() - 256).min(512 << 10);
        let mut sending: Vec<Sending> = Vec::new();
        let mut ours = true;
        while ours || !sending.is_empty() {
            let wait = if sending.is_empty() { Duration::from_secs(3600) } else { ANSWER };
            let ev = x.wait(Instant::now() + wait, Some);
            sending.retain(|s| s.last.elapsed() < ANSWER * 5);
            match ev {
                Some(Event::SelectionClear(e)) if e.selection == x.a.CLIPBOARD => ours = false,
                Some(Event::SelectionRequest(r)) => {
                    // Old clients name no property: the target's name then.
                    let prop = if r.property == NONE { r.target } else { r.property };
                    let ok = ours && r.selection == x.a.CLIPBOARD && answer(x, data, time, &r, prop, piece, &mut sending).unwrap_or(false);
                    let n = SelectionNotifyEvent {
                        response_type: SELECTION_NOTIFY_EVENT,
                        sequence: 0,
                        time: r.time,
                        requestor: r.requestor,
                        selection: r.selection,
                        target: r.target,
                        property: if ok { prop } else { NONE },
                    };
                    x.c.send_event(false, r.requestor, EventMask::NO_EVENT, n)?;
                    x.c.flush()?;
                }
                Some(Event::PropertyNotify(e)) if e.state == Property::DELETE => {
                    if let Some(i) = sending.iter().position(|s| s.to == e.window && s.prop == e.atom) {
                        let s = &mut sending[i];
                        let end = (s.at + piece).min(s.data.len());
                        x.c.change_property8(PropMode::REPLACE, s.to, s.prop, s.ty, &s.data[s.at..end])?;
                        x.c.flush()?;
                        s.last = Instant::now();
                        if s.at == end {
                            sending.remove(i); // the empty piece: done
                        } else {
                            s.at = end;
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn answer(x: &X, data: &[(Atom, Arc<Vec<u8>>)], time: Timestamp, r: &SelectionRequestEvent, prop: Atom, piece: usize, sending: &mut Vec<Sending>) -> Result<bool> {
        if r.target == x.a.TARGETS {
            let mut all = vec![x.a.TARGETS, x.a.TIMESTAMP];
            all.extend(data.iter().map(|d| d.0));
            x.c.change_property32(PropMode::REPLACE, r.requestor, prop, AtomEnum::ATOM, &all)?.check()?;
            return Ok(true);
        }
        if r.target == x.a.TIMESTAMP {
            x.c.change_property32(PropMode::REPLACE, r.requestor, prop, AtomEnum::INTEGER, &[time])?.check()?;
            return Ok(true);
        }
        let Some((ty, d)) = data.iter().find(|d| d.0 == r.target) else { return Ok(false) };
        if d.len() <= piece {
            x.c.change_property8(PropMode::REPLACE, r.requestor, prop, *ty, d)?.check()?;
            return Ok(true);
        }
        x.c.change_window_attributes(r.requestor, &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE))?.check()?;
        x.c.change_property32(PropMode::REPLACE, r.requestor, prop, x.a.INCR, &[d.len() as u32])?.check()?;
        sending.push(Sending { to: r.requestor, prop, ty: *ty, data: d.clone(), at: 0, last: Instant::now() });
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris_there_and_back() {
        let dir = std::env::temp_dir().join(format!("rglide-uri-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let odd = dir.join("50% of 'Ünï' #1.txt");
        std::fs::write(&odd, "x").unwrap();
        let u = uri(&odd);
        assert!(u.is_ascii() && !u.contains([' ', '#', '\'']), "{u}");
        let host = u.replacen("file://", "file://localhost", 1);
        let list = format!("# copied\r\n{u}\r\nhttps://example.org/a\r\n{host}\r\nfile:///no/such/file\r\n");
        assert_eq!(files_of(list.as_bytes()), vec![odd.clone(), odd]);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(files_of(b"https://example.org/\r\n%zz").is_empty());
    }
}
