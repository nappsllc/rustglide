//! What a Wayland compositor tells any client: the displays in desktop
//! coordinates (wl_output with xdg-output), and the clipboard where it has
//! a data-control protocol (KDE Plasma, wlroots; GNOME has none, but keeps
//! the X selection equal to its clipboard).
//!
//! Every call makes a connection of its own, as the X11 code does.

use crate::clip_linux::{ANSWER, Offer};
use crate::clipdata::MAX_BLOB;
use crate::proto::Display;
use anyhow::{Result, anyhow};
use std::io::{Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::sync::Arc;
use wayland_client::protocol::{wl_output, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop, event_created_child};
use wayland_protocols::ext::data_control::v1::client as ext;
use wayland_protocols::xdg::xdg_output::zv1::client::{zxdg_output_manager_v1, zxdg_output_v1};
use wayland_protocols_wlr::data_control::v1::client as wlr;

#[derive(Default)]
struct Out {
    output: Option<wl_output::WlOutput>,
    /// Physical, for compositors without xdg-output.
    pos: (i32, i32),
    mode: (i32, i32),
    turned: bool,
    scale: i32,
    /// Desktop coordinates.
    at: Option<(i32, i32)>,
    size: Option<(i32, i32)>,
    name: String,
}

#[derive(Default)]
struct State {
    outs: Vec<Out>,
    xdg: Option<zxdg_output_manager_v1::ZxdgOutputManagerV1>,
    seat: Option<wl_seat::WlSeat>,
    ext: Option<ext::ext_data_control_manager_v1::ExtDataControlManagerV1>,
    wlr: Option<wlr::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1>,
    // Reading: the offers announced, and the one that is the clipboard.
    offers: Vec<(Remote, Vec<String>)>,
    selection: Option<Remote>,
    // Offering.
    data: Vec<(&'static str, Arc<Vec<u8>>)>,
    over: bool,
}

/// Another program's offer, by either protocol.
#[derive(Clone, PartialEq)]
enum Remote {
    Ext(ext::ext_data_control_offer_v1::ExtDataControlOfferV1),
    Wlr(wlr::zwlr_data_control_offer_v1::ZwlrDataControlOfferV1),
}

fn open() -> Option<(Connection, EventQueue<State>, State)> {
    let con = Connection::connect_to_env().ok()?;
    let mut q = con.new_event_queue();
    con.display().get_registry(&q.handle(), ());
    let mut s = State::default();
    q.roundtrip(&mut s).ok()?;
    Some((con, q, s))
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(s: &mut State, r: &wl_registry::WlRegistry, ev: wl_registry::Event, _: &(), _: &Connection, h: &QueueHandle<State>) {
        let wl_registry::Event::Global { name, interface, version } = ev else { return };
        match interface.as_str() {
            "wl_output" => {
                let n = s.outs.len();
                s.outs.push(Out { scale: 1, output: Some(r.bind(name, version.min(4), h, n)), ..Out::default() });
            }
            "zxdg_output_manager_v1" => s.xdg = Some(r.bind(name, version.min(3), h, ())),
            "wl_seat" if s.seat.is_none() => s.seat = Some(r.bind(name, 1, h, ())),
            "ext_data_control_manager_v1" => s.ext = Some(r.bind(name, 1, h, ())),
            "zwlr_data_control_manager_v1" => s.wlr = Some(r.bind(name, 1, h, ())),
            _ => {}
        }
    }
}

delegate_noop!(State: ignore wl_seat::WlSeat);
delegate_noop!(State: ignore zxdg_output_manager_v1::ZxdgOutputManagerV1);
delegate_noop!(State: ignore ext::ext_data_control_manager_v1::ExtDataControlManagerV1);
delegate_noop!(State: ignore wlr::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1);

// --- displays ----------------------------------------------------------------------

impl Dispatch<wl_output::WlOutput, usize> for State {
    fn event(s: &mut State, _: &wl_output::WlOutput, ev: wl_output::Event, &n: &usize, _: &Connection, _: &QueueHandle<State>) {
        let o = &mut s.outs[n];
        match ev {
            wl_output::Event::Geometry { x, y, transform, .. } => {
                o.pos = (x, y);
                use wl_output::Transform as T;
                o.turned = matches!(transform, WEnum::Value(T::_90 | T::_270 | T::Flipped90 | T::Flipped270));
            }
            wl_output::Event::Mode { flags: WEnum::Value(f), width, height, .. } if f.contains(wl_output::Mode::Current) => o.mode = (width, height),
            wl_output::Event::Scale { factor } => o.scale = factor.max(1),
            wl_output::Event::Name { name } => o.name = name,
            _ => {}
        }
    }
}

impl Dispatch<zxdg_output_v1::ZxdgOutputV1, usize> for State {
    fn event(s: &mut State, _: &zxdg_output_v1::ZxdgOutputV1, ev: zxdg_output_v1::Event, &n: &usize, _: &Connection, _: &QueueHandle<State>) {
        let o = &mut s.outs[n];
        match ev {
            zxdg_output_v1::Event::LogicalPosition { x, y } => o.at = Some((x, y)),
            zxdg_output_v1::Event::LogicalSize { width, height } => o.size = Some((width, height)),
            zxdg_output_v1::Event::Name { name } if o.name.is_empty() => o.name = name,
            _ => {}
        }
    }
}

/// The displays, left to right, in the coordinates the portals use.
pub fn displays() -> Vec<Display> {
    let Some((_con, mut q, mut s)) = open() else { return Vec::new() };
    if let Some(m) = &s.xdg {
        for (n, o) in s.outs.iter().enumerate() {
            if let Some(out) = &o.output {
                m.get_xdg_output(out, &q.handle(), n);
            }
        }
    }
    if q.roundtrip(&mut s).is_err() {
        return Vec::new();
    }
    let mut v: Vec<Display> = s
        .outs
        .iter()
        .filter_map(|o| {
            let (x, y) = o.at.unwrap_or(o.pos);
            let (mw, mh) = if o.turned { (o.mode.1, o.mode.0) } else { o.mode };
            let (w, h) = o.size.unwrap_or((mw / o.scale, mh / o.scale));
            (w > 0 && h > 0).then(|| Display { x, y, w: w as u32, h: h as u32, primary: false, name: o.name.clone() })
        })
        .collect();
    v.sort_by_key(|d| (d.x, d.y));
    // Only XWayland knows the primary one.
    if v.len() > 1
        && let Some(p) = crate::x11::monitors().into_iter().find(|m| m.primary)
        && let Some(d) = v.iter_mut().find(|d| d.name == p.name)
    {
        d.primary = true;
    }
    v
}

// --- clipboard ----------------------------------------------------------------------

pub fn has_clipboard() -> bool {
    open().is_some_and(|(_, _, s)| s.seat.is_some() && (s.ext.is_some() || s.wlr.is_some()))
}

/// The two protocols are the same but for their names.
macro_rules! data_control {
    ($kind:ident, $p:ident, $dev:ident :: $Dev:ident, $offer:ident :: $Offer:ident, $src:ident :: $Src:ident) => {
        impl Dispatch<$p::$dev::$Dev, ()> for State {
            fn event(s: &mut State, _: &$p::$dev::$Dev, ev: $p::$dev::Event, _: &(), _: &Connection, _: &QueueHandle<State>) {
                match ev {
                    $p::$dev::Event::DataOffer { id } => s.offers.push((Remote::$kind(id), Vec::new())),
                    $p::$dev::Event::Selection { id } => s.selection = id.map(Remote::$kind),
                    _ => {}
                }
            }
            event_created_child!(State, $p::$dev::$Dev, [
                $p::$dev::EVT_DATA_OFFER_OPCODE => ($p::$offer::$Offer, ()),
            ]);
        }

        impl Dispatch<$p::$offer::$Offer, ()> for State {
            fn event(s: &mut State, o: &$p::$offer::$Offer, ev: $p::$offer::Event, _: &(), _: &Connection, _: &QueueHandle<State>) {
                if let $p::$offer::Event::Offer { mime_type } = ev
                    && let Some((_, t)) = s.offers.iter_mut().find(|(r, _)| *r == Remote::$kind(o.clone()))
                {
                    t.push(mime_type);
                }
            }
        }

        impl Dispatch<$p::$src::$Src, ()> for State {
            fn event(s: &mut State, _: &$p::$src::$Src, ev: $p::$src::Event, _: &(), _: &Connection, _: &QueueHandle<State>) {
                match ev {
                    $p::$src::Event::Send { mime_type, fd } => s.send(&mime_type, fd),
                    $p::$src::Event::Cancelled => s.over = true,
                    _ => {}
                }
            }
        }
    };
}

data_control!(
    Ext,
    ext,
    ext_data_control_device_v1::ExtDataControlDeviceV1,
    ext_data_control_offer_v1::ExtDataControlOfferV1,
    ext_data_control_source_v1::ExtDataControlSourceV1
);
data_control!(
    Wlr,
    wlr,
    zwlr_data_control_device_v1::ZwlrDataControlDeviceV1,
    zwlr_data_control_offer_v1::ZwlrDataControlOfferV1,
    zwlr_data_control_source_v1::ZwlrDataControlSourceV1
);

impl State {
    /// Another program pastes ours. It may read slowly: on a thread.
    fn send(&self, ty: &str, fd: OwnedFd) {
        if let Some((_, d)) = self.data.iter().find(|(t, _)| *t == ty) {
            let d = d.clone();
            std::thread::spawn(move || {
                let _ = std::fs::File::from(fd).write_all(&d);
            });
        }
    }
}

/// The clipboard, open for reading.
pub struct Paste {
    con: Connection,
    _q: EventQueue<State>,
    from: Remote,
    types: Vec<String>,
}

impl Paste {
    pub fn open() -> Option<Paste> {
        let (con, mut q, mut s) = open()?;
        let h = q.handle();
        let seat = s.seat.as_ref()?;
        if let Some(m) = &s.ext {
            m.get_data_device(seat, &h, ());
        } else {
            s.wlr.as_ref()?.get_data_device(seat, &h, ());
        }
        q.roundtrip(&mut s).ok()?;
        let from = s.selection.take()?;
        let types = s.offers.iter().find(|(o, _)| *o == from).map(|(_, t)| t.clone())?;
        Some(Paste { con, _q: q, from, types })
    }

    pub fn types(&self) -> &[String] {
        &self.types
    }

    pub fn read(&mut self, ty: &str) -> Option<Vec<u8>> {
        let (mut rx, tx) = std::io::pipe().ok()?;
        match &self.from {
            Remote::Ext(o) => o.receive(ty.into(), tx.as_fd()),
            Remote::Wlr(o) => o.receive(ty.into(), tx.as_fd()),
        }
        self.con.flush().ok()?;
        drop(tx);
        let mut all = Vec::new();
        let mut buf = vec![0u8; 64 << 10];
        loop {
            if !crate::x11::wait_readable(rx.as_fd(), ANSWER) {
                return None;
            }
            match rx.read(&mut buf).ok()? {
                0 => return Some(all),
                n => all.extend_from_slice(&buf[..n]),
            }
            if all.len() > MAX_BLOB {
                return None;
            }
        }
    }
}

/// Offer `o` as the clipboard until another program copies.
pub fn offer(o: Offer) -> Result<()> {
    let gone = || anyhow!("the compositor does not answer");
    let (_con, mut q, mut s) = open().ok_or_else(gone)?;
    s.data = o.iter().flat_map(|(names, d)| names.iter().map(|n| (*n, d.clone()))).collect();
    let h = q.handle();
    let seat = s.seat.as_ref().ok_or_else(gone)?;
    if let Some(m) = &s.ext {
        let src = m.create_data_source(&h, ());
        s.data.iter().for_each(|(t, _)| src.offer(t.to_string()));
        m.get_data_device(seat, &h, ()).set_selection(Some(&src));
    } else if let Some(m) = &s.wlr {
        let src = m.create_data_source(&h, ());
        s.data.iter().for_each(|(t, _)| src.offer(t.to_string()));
        m.get_data_device(seat, &h, ()).set_selection(Some(&src));
    }
    q.roundtrip(&mut s)?;
    std::thread::Builder::new().name("rglide-clip-own".into()).spawn(move || {
        while !s.over && q.blocking_dispatch(&mut s).is_ok() {}
        // Pastes under way are on threads with descriptors of their own.
    })?;
    Ok(())
}
