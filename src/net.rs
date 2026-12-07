//! Transport: one machine (the hub) accepts connections, every other
//! machine dials out to it, so only the hub needs an inbound firewall
//! rule. The hub relays between machines that only dial out.
//!
//! Each link is a TCP connection (handshake, state, keys, clicks: reliable
//! and ordered, Nagle off) plus a UDP fast path for pointer moves: a lost
//! or late move is simply superseded by the next one instead of stalling
//! everything behind it, which is what keeps Wi-Fi smooth. When UDP is
//! blocked the moves ride the TCP link instead (coalesced: only the newest
//! queued move is sent).
//!
//! Clients reconnect on their own, forever: they race every address they
//! know (typed, last good, found by LAN broadcast) and keep the first that
//! answers, so a cable plugged back in or a new DHCP lease is picked up
//! within a second or two.

use crate::crypto::{self, HandshakeError, Opener, Sealer, Session, UdpOpener};
use crate::proto::{self, Env, MachineId, Msg, BROADCAST, HUB};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const MAX_FRAME: usize = 4 << 20;
const UDP_DATA: u8 = 1;
const UDP_HELLO: u8 = 2;
const UDP_ACK: u8 = 3;
/// A link with no traffic for this long is dead (pings come every second).
const DEAD_AFTER: Duration = Duration::from_millis(3500);

#[derive(Clone, Debug)]
pub struct NetCfg {
    pub me: MachineId,
    pub pairing: String,
    pub hub: bool,
    pub port: u16,
    /// Client: addresses of the hub as typed ("192.168.50.1", "host:24850").
    pub hub_addrs: Vec<String>,
    /// Client: the address that worked last time (tried first).
    pub last_good: Option<String>,
}

#[derive(Debug)]
pub enum Event {
    Msg(Env, Msg),
    /// Hub: a machine finished its hello and is reachable.
    PeerUp(MachineId),
    PeerDown(MachineId),
    /// Hub: a machine's round trip in µs, and whether its UDP path works.
    Rtt(MachineId, u32, bool),
    /// Client: the link to the hub is up (address used) or down.
    Linked(String),
    Unlinked,
}

/// What the window shows about the network.
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub hub: bool,
    pub listening: Option<String>,
    pub linked: Option<String>,
    pub udp: bool,
    pub rtt_us: u32,
    pub peers: usize,
    pub error: Option<String>,
    pub trying: Vec<String>,
}

pub fn now_us() -> u64 {
    static T0: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    T0.get_or_init(Instant::now).elapsed().as_micros() as u64
}

// --- one link ----------------------------------------------------------------

struct UdpOut {
    sock: UdpSocket,
    addr: SocketAddr,
    seal: Sealer,
    sid: [u8; 8],
}

/// The sending half of one TCP(+UDP) link.
struct Link {
    tcp: Sender<(bool, Vec<u8>)>,
    udp: Mutex<Option<UdpOut>>,
    udp_ok: AtomicBool,
    stream: TcpStream,
}

impl Link {
    fn send(&self, frame: Vec<u8>, fast: bool) {
        if fast && self.udp_ok.load(Ordering::Relaxed) {
            let mut g = self.udp.lock().unwrap();
            if let Some(u) = g.as_mut() {
                let mut aad = [0u8; 9];
                aad[0] = UDP_DATA;
                aad[1..].copy_from_slice(&u.sid);
                let (n, ct) = u.seal.seal(&frame, &aad);
                let mut p = Vec::with_capacity(17 + ct.len());
                p.extend_from_slice(&aad);
                p.extend_from_slice(&n.to_le_bytes());
                p.extend_from_slice(&ct);
                if u.sock.send_to(&p, u.addr).is_ok() {
                    return;
                }
            }
        }
        let _ = self.tcp.send((fast, frame));
    }
    fn close(&self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

/// Writer thread: frames from the queue, sealed, written in order. Queued
/// pointer moves collapse into the newest one.
fn writer(mut s: TcpStream, mut seal: Sealer, rx: Receiver<(bool, Vec<u8>)>) {
    let mut batch: Vec<(bool, Vec<u8>)> = Vec::new();
    let mut out = Vec::new();
    while let Ok(first) = rx.recv() {
        batch.push(first);
        while let Ok(m) = rx.try_recv() {
            batch.push(m);
        }
        let last_move = batch.iter().rposition(|(mv, _)| *mv);
        out.clear();
        for (i, (mv, f)) in batch.drain(..).enumerate() {
            if mv && Some(i) != last_move {
                continue;
            }
            let (_, ct) = seal.seal(&f, b"");
            out.extend_from_slice(&(ct.len() as u32).to_le_bytes());
            out.extend_from_slice(&ct);
        }
        if s.write_all(&out).is_err() {
            let _ = s.shutdown(Shutdown::Both);
            return;
        }
    }
}

fn read_frame(s: &mut TcpStream, open: &mut Opener) -> std::io::Result<Vec<u8>> {
    let mut len = [0u8; 4];
    s.read_exact(&mut len)?;
    let n = u32::from_le_bytes(len) as usize;
    if n > MAX_FRAME {
        return Err(std::io::Error::other("frame too large"));
    }
    let mut ct = vec![0u8; n];
    s.read_exact(&mut ct)?;
    open.open(&ct, b"").ok_or_else(|| std::io::Error::other("bad frame"))
}

fn tune(s: &TcpStream) {
    let _ = s.set_nodelay(true);
    let _ = s.set_read_timeout(Some(DEAD_AFTER));
    let _ = s.set_write_timeout(Some(Duration::from_secs(3)));
}

fn new_link(stream: &TcpStream, sess_tx: Sealer) -> std::io::Result<Arc<Link>> {
    let (tx, rx) = mpsc::channel();
    let w = stream.try_clone()?;
    thread::Builder::new().name("rglide-tx".into()).spawn(move || writer(w, sess_tx, rx))?;
    Ok(Arc::new(Link { tcp: tx, udp: Mutex::new(None), udp_ok: AtomicBool::new(false), stream: stream.try_clone()? }))
}

fn udp_packet(kind: u8, sid: &[u8; 8], seal: &mut Sealer, plain: &[u8]) -> Vec<u8> {
    let mut aad = [0u8; 9];
    aad[0] = kind;
    aad[1..].copy_from_slice(sid);
    let (n, ct) = seal.seal(plain, &aad);
    let mut p = Vec::with_capacity(17 + ct.len());
    p.extend_from_slice(&aad);
    p.extend_from_slice(&n.to_le_bytes());
    p.extend_from_slice(&ct);
    p
}

/// (kind, sid, counter, ciphertext, aad) of a UDP packet.
fn udp_parse(p: &[u8]) -> Option<(u8, [u8; 8], u64, &[u8], &[u8])> {
    if p.len() < 17 + 16 {
        return None;
    }
    Some((p[0], p[1..9].try_into().ok()?, u64::from_le_bytes(p[9..17].try_into().ok()?), &p[17..], &p[..9]))
}

// --- the handle --------------------------------------------------------------

struct Inner {
    cfg: NetCfg,
    events: Sender<Event>,
    status: Mutex<Status>,
    /// Hub: one link per machine. Client: the hub's link under `HUB`.
    links: Mutex<HashMap<MachineId, Arc<Link>>>,
    hub_id: AtomicU64,
    stop: AtomicBool,
}

#[derive(Clone)]
pub struct Net(Arc<Inner>);

impl Net {
    pub fn start(cfg: NetCfg, events: Sender<Event>) -> Net {
        let hub = cfg.hub;
        let inner = Arc::new(Inner {
            status: Mutex::new(Status { hub, ..Status::default() }),
            cfg,
            events,
            links: Mutex::new(HashMap::new()),
            hub_id: AtomicU64::new(0),
            stop: AtomicBool::new(false),
        });
        let net = Net(inner);
        if hub {
            net.start_hub();
        } else {
            let n = net.clone();
            thread::Builder::new().name("rglide-client".into()).spawn(move || n.client_loop()).ok();
        }
        net
    }

    pub fn me(&self) -> MachineId {
        self.0.cfg.me
    }

    pub fn is_hub(&self) -> bool {
        self.0.cfg.hub
    }

    pub fn status(&self) -> Status {
        self.0.status.lock().unwrap().clone()
    }

    /// Stop everything (settings changed: a new `Net` takes over).
    pub fn stop(&self) {
        self.0.stop.store(true, Ordering::SeqCst);
        for l in self.0.links.lock().unwrap().values() {
            l.close();
        }
        // Unblock accept().
        if self.0.cfg.hub {
            let _ = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, self.0.cfg.port)), Duration::from_millis(200));
            if let Ok(s) = UdpSocket::bind("0.0.0.0:0") {
                let _ = s.send_to(b"x", (Ipv4Addr::LOCALHOST, self.0.cfg.port));
                let _ = s.send_to(b"x", (Ipv4Addr::LOCALHOST, proto::DISCOVERY_PORT));
            }
        }
    }

    /// Send `m` to machine `to` (or `BROADCAST`, or `HUB`). `fast`: a
    /// pointer move (UDP when it works; superseded, never queued).
    pub fn send(&self, to: MachineId, m: &Msg, fast: bool) {
        let me = self.me();
        let env = Env { from: me, to };
        let frame = proto::encode(env, m);
        if to == me || (to == HUB && self.is_hub()) {
            let _ = self.0.events.send(Event::Msg(env, m.clone()));
            return;
        }
        if self.is_hub() {
            if to == BROADCAST {
                let _ = self.0.events.send(Event::Msg(env, m.clone()));
                for l in self.0.links.lock().unwrap().values() {
                    l.send(frame.clone(), fast);
                }
            } else if let Some(l) = self.0.links.lock().unwrap().get(&to) {
                l.send(frame, fast);
            }
        } else {
            if to == BROADCAST {
                let _ = self.0.events.send(Event::Msg(env, m.clone()));
            }
            if let Some(l) = self.0.links.lock().unwrap().get(&HUB).cloned() {
                l.send(frame, fast);
            }
        }
    }

    fn set_status(&self, f: impl FnOnce(&mut Status)) {
        f(&mut self.0.status.lock().unwrap());
    }

    // --- hub ------------------------------------------------------------------

    fn start_hub(&self) {
        let port = self.0.cfg.port;
        let listener = match TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)) {
            Ok(l) => l,
            Err(e) => {
                self.set_status(|s| s.error = Some(format!("Cannot listen on port {port}: {e}")));
                return;
            }
        };
        let udp = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)).ok();
        self.set_status(|s| {
            s.listening = Some(format!("port {port}"));
            s.error = if udp.is_none() { Some(format!("UDP port {port} is busy; pointer moves use TCP")) } else { None };
        });
        let sids: Arc<Mutex<HashMap<[u8; 8], (MachineId, UdpOpener)>>> = Arc::default();
        // Accept loop.
        {
            let n = self.clone();
            let udp2 = udp.as_ref().and_then(|u| u.try_clone().ok());
            let sids = sids.clone();
            thread::Builder::new()
                .name("rglide-accept".into())
                .spawn(move || {
                    for s in listener.incoming() {
                        if n.0.stop.load(Ordering::SeqCst) {
                            return;
                        }
                        let Ok(s) = s else { continue };
                        let n = n.clone();
                        let udp = udp2.as_ref().and_then(|u| u.try_clone().ok());
                        let sids = sids.clone();
                        thread::spawn(move || n.serve_peer(s, udp, sids));
                    }
                })
                .ok();
        }
        // UDP receive loop.
        if let Some(u) = udp {
            let n = self.clone();
            thread::Builder::new().name("rglide-udp".into()).spawn(move || n.hub_udp(u, sids)).ok();
        }
        // LAN discovery responder.
        {
            let n = self.clone();
            thread::Builder::new().name("rglide-disco".into()).spawn(move || n.discovery_responder()).ok();
        }
        // Pings.
        {
            let n = self.clone();
            thread::Builder::new()
                .name("rglide-ping".into())
                .spawn(move || {
                    while !n.0.stop.load(Ordering::SeqCst) {
                        thread::sleep(Duration::from_millis(1000));
                        let ids: Vec<MachineId> = n.0.links.lock().unwrap().keys().copied().collect();
                        for id in ids {
                            n.send(id, &Msg::Ping { t_us: now_us() }, false);
                        }
                    }
                })
                .ok();
        }
    }

    fn serve_peer(&self, mut s: TcpStream, udp: Option<UdpSocket>, sids: Arc<Mutex<HashMap<[u8; 8], (MachineId, UdpOpener)>>>) {
        tune(&s);
        let peer_addr = s.peer_addr().ok();
        let sess = match crypto::handshake(&mut s, &self.0.cfg.pairing, false) {
            Ok(x) => x,
            Err(HandshakeError::WrongKey) => {
                self.set_status(|st| st.error = Some(format!("{} tried to connect with a different pairing key", peer_addr.map(|a| a.ip().to_string()).unwrap_or_default())));
                return;
            }
            Err(_) => return,
        };
        let Session { tx, mut rx, udp_tx, udp_rx, sid } = sess;
        // The first frame must be the hello.
        let Ok(first) = read_frame(&mut s, &mut rx) else { return };
        let Ok((env, hello @ Msg::Hello { .. })) = proto::decode(&first) else { return };
        let id = env.from;
        if id == HUB || id == BROADCAST || id == self.me() {
            return;
        }
        let Ok(link) = new_link(&s, tx) else { return };
        if let Some(u) = udp {
            *link.udp.lock().unwrap() = Some(UdpOut { sock: u, addr: SocketAddr::from(([0, 0, 0, 0], 0)), seal: udp_tx, sid });
        }
        sids.lock().unwrap().insert(sid, (id, udp_rx));
        if let Some(old) = self.0.links.lock().unwrap().insert(id, link.clone()) {
            old.close();
        }
        self.set_status(|st| st.peers = self.0.links.lock().unwrap().len());
        // Our hello back.
        let _ = self.0.events.send(Event::Msg(env, hello));
        let _ = self.0.events.send(Event::PeerUp(id));
        let mut last_rtt = 0u32;
        loop {
            let f = match read_frame(&mut s, &mut rx) {
                Ok(f) => f,
                Err(_) => break,
            };
            let Ok((env, m)) = proto::decode(&f) else { continue };
            if env.from != id {
                continue; // a machine speaks only for itself
            }
            match m {
                Msg::Ping { t_us } => self.send(id, &Msg::Pong { t_us }, false),
                Msg::Pong { t_us } => {
                    let rtt = now_us().saturating_sub(t_us) as u32;
                    let udp_ok = link.udp_ok.load(Ordering::Relaxed);
                    if rtt.abs_diff(last_rtt) > 200 || last_rtt == 0 {
                        last_rtt = rtt;
                    }
                    let _ = self.0.events.send(Event::Rtt(id, rtt, udp_ok));
                }
                m => self.route(env, m, f),
            }
        }
        sids.lock().unwrap().remove(&sid);
        let mut links = self.0.links.lock().unwrap();
        if links.get(&id).is_some_and(|l| Arc::ptr_eq(l, &link)) {
            links.remove(&id);
            drop(links);
            let _ = self.0.events.send(Event::PeerDown(id));
        }
        self.set_status(|st| st.peers = self.0.links.lock().unwrap().len());
        link.close();
    }

    /// Hub: deliver a frame from a peer to wherever it goes.
    fn route(&self, env: Env, m: Msg, frame: Vec<u8>) {
        let fast = matches!(m, Msg::Move { .. } | Msg::Nop);
        let me = self.me();
        if env.to == me || env.to == HUB {
            let _ = self.0.events.send(Event::Msg(env, m));
        } else if env.to == BROADCAST {
            let _ = self.0.events.send(Event::Msg(env, m));
            for (&id, l) in self.0.links.lock().unwrap().iter() {
                if id != env.from {
                    l.send(frame.clone(), fast);
                }
            }
        } else if let Some(l) = self.0.links.lock().unwrap().get(&env.to).cloned() {
            l.send(frame, fast);
        }
    }

    fn hub_udp(&self, u: UdpSocket, sids: Arc<Mutex<HashMap<[u8; 8], (MachineId, UdpOpener)>>>) {
        let mut buf = vec![0u8; 2048];
        while !self.0.stop.load(Ordering::SeqCst) {
            let Ok((n, from)) = u.recv_from(&mut buf) else { continue };
            let Some((kind, sid, ctr, ct, aad)) = udp_parse(&buf[..n]) else { continue };
            let opened = {
                let mut g = sids.lock().unwrap();
                let Some((id, op)) = g.get_mut(&sid) else { continue };
                op.open(ctr, ct, aad).map(|p| (*id, p))
            };
            let Some((id, plain)) = opened else { continue };
            let Some(link) = self.0.links.lock().unwrap().get(&id).cloned() else { continue };
            match kind {
                UDP_HELLO => {
                    let mut g = link.udp.lock().unwrap();
                    if let Some(o) = g.as_mut() {
                        o.addr = from;
                        let ack = udp_packet(UDP_ACK, &o.sid, &mut o.seal, b"ack");
                        let _ = o.sock.send_to(&ack, from);
                        link.udp_ok.store(true, Ordering::Relaxed);
                    }
                }
                UDP_DATA => {
                    if let Ok((env, m)) = proto::decode(&plain)
                        && env.from == id
                    {
                        self.route(env, m, plain);
                    }
                }
                _ => {}
            }
        }
    }

    fn discovery_responder(&self) {
        let Ok(s) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, proto::DISCOVERY_PORT)) else { return };
        let tag = crypto::discovery_tag(&self.0.cfg.pairing);
        let mut buf = [0u8; 64];
        while !self.0.stop.load(Ordering::SeqCst) {
            let Ok((n, from)) = s.recv_from(&mut buf) else { continue };
            if n == 13 && &buf[..5] == b"RGLD?" && buf[5..13] == tag {
                let mut r = Vec::with_capacity(15);
                r.extend_from_slice(b"RGLD!");
                r.extend_from_slice(&tag);
                r.extend_from_slice(&self.0.cfg.port.to_le_bytes());
                let _ = s.send_to(&r, from);
            }
        }
    }

    // --- client ---------------------------------------------------------------

    fn candidates(&self) -> Vec<SocketAddr> {
        let port = self.0.cfg.port;
        let mut out: Vec<SocketAddr> = Vec::new();
        let mut add = |a: &str| {
            let a = a.trim();
            if a.is_empty() {
                return;
            }
            let with_port = if a.parse::<SocketAddr>().is_ok() || (a.contains(':') && !a.contains("::")) && a.rsplit(':').next().is_some_and(|p| p.parse::<u16>().is_ok()) {
                a.to_string()
            } else {
                format!("{a}:{port}")
            };
            if let Ok(it) = with_port.to_socket_addrs() {
                for sa in it.filter(|s| s.is_ipv4()) {
                    if !out.contains(&sa) {
                        out.push(sa);
                    }
                }
            }
        };
        if let Some(l) = &self.0.cfg.last_good {
            add(l);
        }
        for a in &self.0.cfg.hub_addrs {
            add(a);
        }
        out
    }

    /// Broadcast a discovery probe on every interface; hubs with our
    /// pairing key answer.
    fn discover(&self, wait: Duration) -> Vec<SocketAddr> {
        let Ok(s) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) else { return Vec::new() };
        let _ = s.set_broadcast(true);
        let tag = crypto::discovery_tag(&self.0.cfg.pairing);
        let mut probe = Vec::with_capacity(13);
        probe.extend_from_slice(b"RGLD?");
        probe.extend_from_slice(&tag);
        let mut targets: Vec<Ipv4Addr> = vec![Ipv4Addr::BROADCAST];
        for (ip, mask) in crate::netif::ipv4s() {
            let b = Ipv4Addr::from(u32::from(ip) | !u32::from(mask));
            if !targets.contains(&b) {
                targets.push(b);
            }
        }
        for t in &targets {
            let _ = s.send_to(&probe, (*t, proto::DISCOVERY_PORT));
        }
        let end = Instant::now() + wait;
        let mut found = Vec::new();
        let mut buf = [0u8; 64];
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            let _ = s.set_read_timeout(Some(left.max(Duration::from_millis(1))));
            match s.recv_from(&mut buf) {
                Ok((15, from)) if &buf[..5] == b"RGLD!" && buf[5..13] == tag => {
                    let port = u16::from_le_bytes([buf[13], buf[14]]);
                    let a = SocketAddr::new(from.ip(), port);
                    if !found.contains(&a) {
                        found.push(a);
                    }
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        found
    }

    fn client_loop(&self) {
        let mut backoff = Duration::from_millis(150);
        let mut last_good = self.0.cfg.last_good.clone();
        while !self.0.stop.load(Ordering::SeqCst) {
            let mut cands = self.candidates();
            if let Some(l) = &last_good
                && let Ok(sa) = l.parse::<SocketAddr>()
                && !cands.contains(&sa)
            {
                cands.insert(0, sa);
            }
            // Discovery runs alongside the direct attempts.
            let disc = {
                let n = self.clone();
                thread::spawn(move || n.discover(Duration::from_millis(600)))
            };
            self.set_status(|s| s.trying = cands.iter().map(|a| a.to_string()).collect());
            let mut won = self.race(&cands);
            let found = disc.join().unwrap_or_default();
            if won.is_none() {
                let fresh: Vec<SocketAddr> = found.into_iter().filter(|a| !cands.contains(a)).collect();
                if !fresh.is_empty() {
                    self.set_status(|s| s.trying = fresh.iter().map(|a| a.to_string()).collect());
                    won = self.race(&fresh);
                }
            }
            match won {
                Some(Ok((stream, sess, addr))) => {
                    backoff = Duration::from_millis(150);
                    last_good = Some(addr.to_string());
                    self.run_client_link(stream, sess, addr);
                }
                Some(Err(e)) => {
                    let wrong = matches!(e, HandshakeError::WrongKey);
                    self.set_status(|s| s.error = Some(e.to_string()));
                    if wrong {
                        backoff = Duration::from_secs(5);
                    }
                }
                None => {
                    self.set_status(|s| {
                        s.error = Some(if cands.is_empty() { "Looking for the hub on the network…".into() } else { "Hub not reachable; retrying…".into() })
                    });
                }
            }
            if self.0.stop.load(Ordering::SeqCst) {
                break;
            }
            thread::sleep(backoff);
            backoff = (backoff * 2).min(Duration::from_millis(1500));
        }
    }

    /// Dial every address at once; the first handshake to finish wins.
    #[allow(clippy::type_complexity)]
    fn race(&self, cands: &[SocketAddr]) -> Option<Result<(TcpStream, Session, SocketAddr), HandshakeError>> {
        if cands.is_empty() {
            return None;
        }
        let (tx, rx) = mpsc::channel();
        for &a in cands {
            let tx = tx.clone();
            let key = self.0.cfg.pairing.clone();
            thread::spawn(move || {
                let r = (|| {
                    let mut s = TcpStream::connect_timeout(&a, Duration::from_millis(1500))?;
                    tune(&s);
                    let sess = crypto::handshake(&mut s, &key, true)?;
                    Ok((s, sess, a))
                })();
                let _ = tx.send(r);
            });
        }
        drop(tx);
        let mut err = None;
        for r in rx.iter() {
            match r {
                Ok(x) => return Some(Ok(x)),
                Err(HandshakeError::Io(_)) => {}
                Err(e) => err = Some(e),
            }
        }
        err.map(Err)
    }

    fn run_client_link(&self, mut s: TcpStream, sess: Session, addr: SocketAddr) {
        let Session { tx, mut rx, mut udp_tx, mut udp_rx, sid } = sess;
        let Ok(link) = new_link(&s, tx) else { return };
        // UDP fast path towards the hub's port.
        let udp = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok();
        let stop_udp = Arc::new(AtomicBool::new(false));
        if let Some(u) = &udp {
            let _ = u.set_read_timeout(Some(Duration::from_millis(500)));
            let hello = udp_packet(UDP_HELLO, &sid, &mut udp_tx, b"hello");
            let _ = u.send_to(&hello, addr);
            if let Ok(out) = u.try_clone() {
                *link.udp.lock().unwrap() = Some(UdpOut { sock: out, addr, seal: udp_tx, sid });
            }
        }
        // Hello first, then the link is live.
        let me = self.me();
        self.0.links.lock().unwrap().insert(HUB, link.clone());
        let _ = self.0.events.send(Event::Linked(addr.to_string()));
        self.set_status(|st| {
            st.linked = Some(addr.to_string());
            st.error = None;
            st.trying.clear();
        });
        // UDP receive + keepalive.
        let udp_thread = udp.map(|u| {
            let n = self.clone();
            let link = link.clone();
            let stop = stop_udp.clone();
            thread::spawn(move || {
                let mut buf = vec![0u8; 2048];
                let mut last_ack = Instant::now() - Duration::from_secs(60);
                let mut last_hello = Instant::now();
                while !stop.load(Ordering::SeqCst) {
                    if last_hello.elapsed() > Duration::from_millis(if link.udp_ok.load(Ordering::Relaxed) { 2000 } else { 700 }) {
                        last_hello = Instant::now();
                        let mut g = link.udp.lock().unwrap();
                        if let Some(o) = g.as_mut() {
                            let p = udp_packet(UDP_HELLO, &o.sid, &mut o.seal, b"hello");
                            let _ = o.sock.send_to(&p, o.addr);
                        }
                    }
                    if last_ack.elapsed() > Duration::from_secs(6) && link.udp_ok.swap(false, Ordering::Relaxed) {
                        n.set_status(|s| s.udp = false);
                    }
                    let Ok((len, from)) = u.recv_from(&mut buf) else { continue };
                    if from.ip() != addr.ip() {
                        continue;
                    }
                    let Some((kind, psid, ctr, ct, aad)) = udp_parse(&buf[..len]) else { continue };
                    if psid != sid {
                        continue;
                    }
                    let Some(plain) = udp_rx.open(ctr, ct, aad) else { continue };
                    match kind {
                        UDP_ACK => {
                            last_ack = Instant::now();
                            if !link.udp_ok.swap(true, Ordering::Relaxed) {
                                n.set_status(|s| s.udp = true);
                            }
                        }
                        UDP_DATA => {
                            if let Ok((env, m)) = proto::decode(&plain) {
                                let _ = n.0.events.send(Event::Msg(env, m));
                            }
                        }
                        _ => {}
                    }
                }
            })
        });
        let _ = me;
        loop {
            let f = match read_frame(&mut s, &mut rx) {
                Ok(f) => f,
                Err(_) => break,
            };
            let Ok((env, m)) = proto::decode(&f) else { continue };
            match m {
                Msg::Ping { t_us } => {
                    link.send(proto::encode(Env { from: self.me(), to: HUB }, &Msg::Pong { t_us }), false);
                }
                Msg::Hello { id, .. } => {
                    self.0.hub_id.store(id, Ordering::Relaxed);
                    let _ = self.0.events.send(Event::Msg(env, m));
                }
                m => {
                    let _ = self.0.events.send(Event::Msg(env, m));
                }
            }
        }
        stop_udp.store(true, Ordering::SeqCst);
        self.0.links.lock().unwrap().remove(&HUB);
        link.close();
        if let Some(t) = udp_thread {
            let _ = t.join();
        }
        self.set_status(|st| {
            st.linked = None;
            st.udp = false;
        });
        let _ = self.0.events.send(Event::Unlinked);
    }

    /// The hub's id once linked (client).
    pub fn hub_id(&self) -> MachineId {
        if self.is_hub() { self.me() } else { self.0.hub_id.load(Ordering::Relaxed) }
    }

    pub fn set_rtt(&self, rtt_us: u32, udp: bool) {
        self.set_status(|s| {
            s.rtt_us = rtt_us;
            s.udp = udp || s.udp;
        });
    }
}

/// The addresses other machines can reach this one at (for the window).
pub fn local_addresses() -> Vec<IpAddr> {
    crate::netif::ipv4s().into_iter().map(|(ip, _)| IpAddr::V4(ip)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{Display, Os};

    fn hello(id: MachineId) -> Msg {
        Msg::Hello { version: proto::VERSION, id, name: format!("m{id}"), os: Os::this(), displays: vec![Display::default()] }
    }

    #[track_caller]
    fn wait_for(rx: &Receiver<Event>, f: impl Fn(&Event) -> bool) -> Event {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let left = end.checked_duration_since(Instant::now()).expect("timed out");
            let e = rx.recv_timeout(left).expect("timed out");
            if f(&e) {
                return e;
            }
        }
    }

    #[test]
    fn hub_relays_between_dial_out_clients_and_reconnects() {
        let port = 30000 + (std::process::id() % 20000) as u16;
        let key = "TEST-KEY";
        let cfg = |me, hub| NetCfg { me, pairing: key.into(), hub, port, hub_addrs: vec!["127.0.0.1".into()], last_good: None };
        let (htx, hrx) = mpsc::channel();
        let hub = Net::start(cfg(1, true), htx);
        thread::sleep(Duration::from_millis(100));
        let (atx, arx) = mpsc::channel();
        let a = Net::start(cfg(2, false), atx);
        let (btx, brx) = mpsc::channel();
        let b = Net::start(cfg(3, false), btx);
        wait_for(&arx, |e| matches!(e, Event::Linked(_)));
        wait_for(&brx, |e| matches!(e, Event::Linked(_)));
        a.send(HUB, &hello(2), false);
        b.send(HUB, &hello(3), false);
        let mut up = std::collections::HashSet::new();
        while up.len() < 2 {
            if let Event::PeerUp(id) = wait_for(&hrx, |e| matches!(e, Event::PeerUp(_))) {
                up.insert(id);
            }
        }
        // The UDP fast path comes up on its own.
        let t0 = Instant::now();
        while !(a.status().udp && b.status().udp) {
            assert!(t0.elapsed() < Duration::from_secs(5), "UDP never came up");
            thread::sleep(Duration::from_millis(20));
        }
        // a → b through the hub, reliable and fast paths.
        a.send(3, &Msg::Key { usage: 4, down: true }, false);
        let e = wait_for(&brx, |e| matches!(e, Event::Msg(_, Msg::Key { .. })));
        assert!(matches!(e, Event::Msg(Env { from: 2, to: 3 }, Msg::Key { usage: 4, down: true })));
        for i in 0..50 {
            a.send(3, &Msg::Move { seq: i, display: 0, x: i as i32, y: 0 }, true);
        }
        wait_for(&brx, |e| matches!(e, Event::Msg(_, Msg::Move { seq: 49, .. })));
        // Hub → broadcast reaches both.
        hub.send(BROADCAST, &Msg::Leave, false);
        wait_for(&arx, |e| matches!(e, Event::Msg(_, Msg::Leave)));
        wait_for(&brx, |e| matches!(e, Event::Msg(_, Msg::Leave)));
        // Pings measured.
        wait_for(&hrx, |e| matches!(e, Event::Rtt(2, _, _)));
        // Kill the hub's side of a's link: a comes back by itself.
        hub.0.links.lock().unwrap().get(&2).unwrap().close();
        wait_for(&arx, |e| matches!(e, Event::Unlinked));
        wait_for(&arx, |e| matches!(e, Event::Linked(_)));
        // A wrong pairing key never links.
        let (ctx, crx) = mpsc::channel();
        let c = Net::start(NetCfg { pairing: "OTHER".into(), ..cfg(4, false) }, ctx);
        assert!(crx.recv_timeout(Duration::from_millis(1500)).is_err());
        assert!(c.status().error.is_some());
        for n in [&a, &b, &c, &hub] {
            n.stop();
        }
    }
}
