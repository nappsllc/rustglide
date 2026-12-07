//! Wiring: the engine, the network, the hub's bookkeeping (on the hub),
//! the display watcher and the clipboard worker, all behind one handle
//! the window reads and edits.

use crate::config::Config;
use crate::engine::{ClipJob, Engine, Outlet, Platform};
use crate::hub::Hub;
use crate::net::{self, Event, Net, NetCfg};
use crate::proto::{self, Display, MachineId, Msg, Os, Shared, BROADCAST, HUB};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub struct Runtime {
    pub cfg: Mutex<Config>,
    pub engine: Arc<Mutex<Engine>>,
    net: Arc<Mutex<Option<Net>>>,
    hub: Mutex<Option<Hub>>,
    events: Sender<Event>,
    displays: Mutex<Vec<Display>>,
    /// Bumped on every change the window shows.
    pub generation: AtomicU64,
    #[cfg(test)]
    pub fake_status: Mutex<Option<net::Status>>,
}

fn platform() -> Box<dyn Platform> {
    #[cfg(windows)]
    return Box::new(crate::plat_win::Win::new());
    #[cfg(target_os = "macos")]
    return Box::new(crate::plat_mac::Mac::new());
    #[cfg(not(any(windows, target_os = "macos")))]
    return Box::new(NoPlatform);
}

pub fn displays() -> Vec<Display> {
    #[cfg(windows)]
    return crate::plat_win::displays();
    #[cfg(target_os = "macos")]
    return crate::plat_mac::displays();
    #[cfg(not(any(windows, target_os = "macos")))]
    return vec![Display { x: 0, y: 0, w: 1920, h: 1080, primary: true, name: "Display".into() }];
}

#[cfg(not(any(windows, target_os = "macos")))]
struct NoPlatform;

#[cfg(not(any(windows, target_os = "macos")))]
impl Platform for NoPlatform {
    fn cursor(&mut self) -> (i32, i32) {
        (0, 0)
    }
    fn warp(&mut self, _: i32, _: i32) {}
    fn hide(&mut self) {}
    fn show(&mut self) {}
    fn inject_move(&mut self, _: i32, _: i32) {}
    fn inject_button(&mut self, _: proto::Button, _: bool) {}
    fn inject_wheel(&mut self, _: i32, _: i32) {}
    fn inject_key(&mut self, _: u16, _: bool) {}
}

impl Runtime {
    pub fn start(cfg: Config) -> Arc<Runtime> {
        let me = cfg.id;
        let net: Arc<Mutex<Option<Net>>> = Arc::default();
        let n2 = net.clone();
        let out: Outlet = Arc::new(move |to, m: &Msg, fast| {
            if let Some(n) = n2.lock().unwrap().as_ref() {
                n.send(to, m, fast);
            }
        });
        let (clip_tx, clip_rx) = mpsc::channel::<ClipJob>();
        let engine = Arc::new(Mutex::new(Engine::new(
            me,
            out.clone(),
            platform(),
            Box::new(move |j| {
                let _ = clip_tx.send(j);
            }),
        )));
        let (tx, rx) = mpsc::channel::<Event>();
        let rt = Arc::new(Runtime {
            cfg: Mutex::new(cfg),
            engine: engine.clone(),
            net,
            hub: Mutex::new(None),
            events: tx,
            displays: Mutex::new(displays()),
            generation: AtomicU64::new(1),
            #[cfg(test)]
            fake_status: Mutex::new(None),
        });
        // Input capture.
        #[cfg(windows)]
        crate::plat_win::start_capture(engine.clone());
        #[cfg(target_os = "macos")]
        crate::plat_mac::start_capture(engine.clone());
        // Clipboard worker.
        {
            let out = out.clone();
            std::thread::Builder::new().name("rglide-clip".into()).spawn(move || clip_worker(clip_rx, out, me)).ok();
        }
        // Events.
        {
            let rt = rt.clone();
            std::thread::Builder::new()
                .name("rglide-events".into())
                .spawn(move || {
                    boost_thread();
                    while let Ok(e) = rx.recv() {
                        rt.on_event(e);
                    }
                })
                .ok();
        }
        // Display changes (plugged in, resolution, arrangement).
        {
            let rt = rt.clone();
            std::thread::Builder::new()
                .name("rglide-displays".into())
                .spawn(move || {
                    loop {
                        std::thread::sleep(Duration::from_secs(2));
                        let d = displays();
                        let changed = {
                            let mut g = rt.displays.lock().unwrap();
                            let c = *g != d;
                            *g = d.clone();
                            c
                        };
                        if changed {
                            rt.send(HUB, &Msg::Displays(d), false);
                        }
                    }
                })
                .ok();
        }
        // Wi-Fi: keep the link warm while another computer is driven.
        {
            let rt = rt.clone();
            std::thread::Builder::new()
                .name("rglide-warm".into())
                .spawn(move || {
                    loop {
                        std::thread::sleep(Duration::from_millis(40));
                        let target = {
                            let e = rt.engine.lock().unwrap();
                            e.remote().then(|| e.active())
                        };
                        if let Some(t) = target {
                            rt.send(t, &Msg::Nop, true);
                        }
                    }
                })
                .ok();
        }
        rt.restart_net();
        rt
    }

    /// A runtime with no network or input, showing `shared` (window previews).
    #[cfg(test)]
    pub fn fake(cfg: Config, shared: Shared, status: net::Status) -> Arc<Runtime> {
        let me = cfg.id;
        let out: Outlet = Arc::new(|_, _, _| {});
        let mut e = Engine::new(me, out, platform(), Box::new(|_| {}));
        e.set_shared(shared);
        let (tx, _rx) = mpsc::channel();
        Arc::new(Runtime {
            cfg: Mutex::new(cfg),
            engine: Arc::new(Mutex::new(e)),
            net: Arc::default(),
            hub: Mutex::new(None),
            events: tx,
            displays: Mutex::new(Vec::new()),
            generation: AtomicU64::new(1),
            fake_status: Mutex::new(Some(status)),
        })
    }

    pub fn me(&self) -> MachineId {
        self.cfg.lock().unwrap().id
    }

    fn send(&self, to: MachineId, m: &Msg, fast: bool) {
        if let Some(n) = self.net.lock().unwrap().as_ref() {
            n.send(to, m, fast);
        }
    }

    fn hello(&self) -> Msg {
        let c = self.cfg.lock().unwrap();
        Msg::Hello { version: proto::VERSION, id: c.id, name: c.name.clone(), os: Os::this(), displays: self.displays.lock().unwrap().clone() }
    }

    /// (Re)start networking with the current settings.
    pub fn restart_net(&self) {
        if let Some(old) = self.net.lock().unwrap().take() {
            old.stop();
        }
        self.engine.lock().unwrap().offline();
        let c = self.cfg.lock().unwrap().clone();
        if c.hub {
            let hub = Hub::new(c.id, &c.name, self.displays.lock().unwrap().clone());
            *self.hub.lock().unwrap() = Some(hub);
        } else {
            *self.hub.lock().unwrap() = None;
        }
        // Give the old listener a moment to let go of the port.
        std::thread::sleep(Duration::from_millis(50));
        let n = Net::start(
            NetCfg { me: c.id, pairing: c.pairing.clone(), hub: c.hub, port: c.port, hub_addrs: c.hub_list(), last_good: (!c.last_good.is_empty()).then(|| c.last_good.clone()) },
            self.events.clone(),
        );
        *self.net.lock().unwrap() = Some(n);
        if c.hub {
            self.publish();
        }
        self.bump();
    }

    fn bump(&self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    /// Hub: broadcast the state (it comes back to our own engine too).
    fn publish(&self) {
        let m = match self.hub.lock().unwrap().as_mut() {
            Some(h) => h.publish(),
            None => return,
        };
        self.send(BROADCAST, &m, false);
    }

    fn on_event(&self, e: Event) {
        match e {
            Event::Msg(env, m) => {
                let is_hub = self.hub.lock().unwrap().is_some();
                let for_hub = matches!(m, Msg::Hello { .. } | Msg::Displays(_) | Msg::Edit(_));
                if is_hub && for_hub {
                    let my_hello = self.hello();
                    let (changed, reply) = match self.hub.lock().unwrap().as_mut() {
                        Some(h) => h.on_msg(env.from, &m, &my_hello),
                        None => (false, None),
                    };
                    if let Some(r) = reply {
                        self.send(env.from, &r, false);
                    }
                    if changed {
                        self.publish();
                    }
                } else if !for_hub {
                    let was_main = self.engine.lock().unwrap().is_main();
                    self.engine.lock().unwrap().on_msg(env.from, m);
                    let mut e = self.engine.lock().unwrap();
                    if was_main != e.is_main() {
                        e.check_main();
                    }
                }
                self.bump();
            }
            Event::PeerUp(_) => self.bump(),
            Event::PeerDown(id) => {
                let changed = self.hub.lock().unwrap().as_mut().is_some_and(|h| h.peer_down(id));
                {
                    let mut e = self.engine.lock().unwrap();
                    if e.controlled_by() == Some(id) {
                        e.release_controlled();
                    }
                }
                if changed {
                    self.publish();
                }
                self.bump();
            }
            Event::Rtt(id, rtt, udp) => {
                let changed = self.hub.lock().unwrap().as_mut().is_some_and(|h| h.rtt(id, rtt, udp));
                if changed {
                    self.publish();
                }
            }
            Event::Linked(addr) => {
                let h = self.hello();
                self.send(HUB, &h, false);
                let mut c = self.cfg.lock().unwrap();
                if c.last_good != addr {
                    c.last_good = addr;
                    let _ = c.save();
                }
                drop(c);
                self.bump();
            }
            Event::Unlinked => {
                self.engine.lock().unwrap().offline();
                self.bump();
            }
        }
    }

    pub fn status(&self) -> net::Status {
        #[cfg(test)]
        if let Some(s) = self.fake_status.lock().unwrap().clone() {
            return s;
        }
        self.net.lock().unwrap().as_ref().map(|n| n.status()).unwrap_or_default()
    }

    pub fn shared(&self) -> Shared {
        self.engine.lock().unwrap().shared().clone()
    }

    /// Send edited shared settings / layout to the hub.
    pub fn edit(&self, s: Shared) {
        self.send(HUB, &Msg::Edit(s), false);
    }

    /// Save this machine's settings; restart the network when they touch it.
    pub fn set_config(&self, c: Config) {
        let old = self.cfg.lock().unwrap().clone();
        let _ = c.save();
        let net_changed = old.hub != c.hub || old.port != c.port || old.hub_addrs != c.hub_addrs || crate::crypto::normalize_key(&old.pairing) != crate::crypto::normalize_key(&c.pairing);
        let name_changed = old.name != c.name;
        *self.cfg.lock().unwrap() = c;
        if net_changed {
            self.restart_net();
        } else if name_changed {
            let h = self.hello();
            self.send(HUB, &h, false);
        }
        self.bump();
    }
}

fn clip_worker(rx: mpsc::Receiver<ClipJob>, out: Outlet, _me: MachineId) {
    use crate::clipdata::{self, Assembler, Got};
    use std::sync::atomic::AtomicBool;
    // The clipboard (by key) each machine is known to have: each one is
    // sent once, not on every crossing.
    let mut given: HashMap<MachineId, u64> = HashMap::new();
    // The transfer running to each machine (a newer one cancels it).
    let mut sending: HashMap<MachineId, Arc<AtomicBool>> = HashMap::new();
    let mut asm = Assembler::default();
    let mut next_id: u32 = crate::crypto::random::<4>().iter().fold(0u32, |a, &b| a << 8 | b as u32);
    // Acks of the transfer running to each machine go to its thread.
    let mut acks: HashMap<MachineId, (u32, mpsc::Sender<u32>)> = HashMap::new();
    let mut send = |to: MachineId, blob: Blob, sending: &mut HashMap<MachineId, Arc<AtomicBool>>, acks: &mut HashMap<MachineId, (u32, mpsc::Sender<u32>)>| {
        let cancel = Arc::new(AtomicBool::new(false));
        if let Some(old) = sending.insert(to, cancel.clone()) {
            old.store(true, Ordering::SeqCst);
        }
        next_id = next_id.wrapping_add(1);
        let id = next_id;
        let (atx, arx) = mpsc::channel::<u32>();
        acks.insert(to, (id, atx));
        let out = out.clone();
        std::thread::Builder::new()
            .name("rglide-clip-tx".into())
            .spawn(move || {
                let blob = match blob {
                    Blob::Ready(b) => b,
                    Blob::Pack(c) => match clipdata::pack(&c) {
                        Some(b) => b,
                        None => return,
                    },
                };
                // Paced by the receiver's acks (see `clipdata::Pacer`).
                let mut pacer = clipdata::Pacer::default();
                let mut parts = clipdata::chunks(&blob).peekable();
                while parts.peek().is_some() || pacer.in_flight() > 0 {
                    if cancel.load(Ordering::SeqCst) {
                        return;
                    }
                    while pacer.may_send()
                        && let Some((seq, total, data)) = parts.next()
                    {
                        pacer.sent(seq, std::time::Instant::now());
                        out(to, &Msg::Clip { id, seq, total, data: data.to_vec() }, false);
                    }
                    match arx.recv_timeout(Duration::from_secs(10)) {
                        Ok(seq) => pacer.acked(seq, std::time::Instant::now()),
                        // The other side went away (or never acks): give up.
                        Err(_) => return,
                    }
                }
            })
            .ok();
    };
    while let Ok(j) = rx.recv() {
        match j {
            // Crossing to `to`, or `to` asking: our clipboard, unless it has it.
            ClipJob::PushTo(to) | ClipJob::Answer(to) => {
                if let Some(c) = clip_get() {
                    let k = clipdata::key(&c);
                    if given.get(&to) != Some(&k) {
                        given.insert(to, k);
                        send(to, Blob::Pack(c), &mut sending, &mut acks);
                    }
                }
            }
            ClipJob::Pull(from) => out(from, &Msg::ClipboardReq, false),
            ClipJob::Ack { from, id, seq } => {
                if let Some((tid, tx)) = acks.get(&from)
                    && *tid == id
                {
                    let _ = tx.send(seq);
                }
            }
            ClipJob::Part { from, id, seq, total, data, then } => {
                out(from, &Msg::ClipAck { id, seq }, false);
                let Some(blob) = asm.add(from, id, seq, total, &data) else { continue };
                let Some(got) = clipdata::unpack(&blob) else { continue };
                let set = match got {
                    Got::Text(t) => clip_get() == Some(clipdata::Clip::Text(t.clone())) || clip_set_text(&t),
                    Got::Image(png) => clip_set_png(&png),
                    Got::Files(files) => match clipdata::materialize(&files, &clip_dir()) {
                        Ok(top) => clip_set_files(&top),
                        Err(_) => false,
                    },
                };
                if !set {
                    continue;
                }
                // What we hold now came from `from`: never echo it back.
                let k = clip_get().map(|c| clipdata::key(&c));
                if let Some(k) = k {
                    given.insert(from, k);
                }
                if let Some(to) = then {
                    if let Some(k) = k {
                        given.insert(to, k);
                    }
                    send(to, Blob::Ready(blob), &mut sending, &mut acks);
                }
            }
        }
    }
}

enum Blob {
    Ready(Vec<u8>),
    /// Packed on the sending thread (reading files can take a while).
    Pack(crate::clipdata::Clip),
}

/// Where received files are put (pasting copies them from there).
fn clip_dir() -> std::path::PathBuf {
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from);
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join("Library").join("Caches"));
    #[cfg(not(any(windows, target_os = "macos")))]
    let base: Option<std::path::PathBuf> = None;
    base.unwrap_or_else(std::env::temp_dir).join("Rustglide").join("Clipboard")
}

fn clip_get() -> Option<crate::clipdata::Clip> {
    #[cfg(any(windows, target_os = "macos"))]
    return crate::clip::get();
    #[cfg(not(any(windows, target_os = "macos")))]
    return None;
}

fn clip_set_text(_t: &str) -> bool {
    #[cfg(any(windows, target_os = "macos"))]
    return crate::clip::copy_text_to_clipboard(_t).is_ok();
    #[cfg(not(any(windows, target_os = "macos")))]
    return false;
}

fn clip_set_png(_png: &[u8]) -> bool {
    #[cfg(any(windows, target_os = "macos"))]
    return crate::clip::set_png(_png).is_ok();
    #[cfg(not(any(windows, target_os = "macos")))]
    return false;
}

fn clip_set_files(_paths: &[std::path::PathBuf]) -> bool {
    #[cfg(any(windows, target_os = "macos"))]
    return crate::clip::set_files(_paths).is_ok();
    #[cfg(not(any(windows, target_os = "macos")))]
    return false;
}

/// Input replay is latency-bound: run its thread ahead of ordinary work.
fn boost_thread() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
    #[cfg(target_os = "macos")]
    unsafe {
        unsafe extern "C" {
            fn pthread_set_qos_class_self_np(qos: u32, rel: i32) -> i32;
        }
        let _ = pthread_set_qos_class_self_np(0x21, 0); // QOS_CLASS_USER_INTERACTIVE
    }
}
