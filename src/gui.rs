//! The Rustglide window, drawn with Rustshot's Settings kit: a section
//! rail on the left, a header, rows of label + controls, and a footer.
//!
//! Sections: **Connection** (this computer's name, hub or dial-out, the
//! hub's address, the pairing key), **Computers** (who is connected, which
//! one is main), **Layout** (drag every display into place, side by side
//! or stacked), **Mouse & keyboard** (speed per computer, Ctrl/Cmd, the
//! clipboard, corners) and **About**.

use crate::app::Runtime;
use crate::config::Config;
use crate::layout::{self, Rect};
use crate::objects::FRect;
use crate::pixbuf::PixBuf;
use crate::proto::{MachineId, Os, Shared};
use crate::theme::Theme;
use crate::ui::compact::{RailStyle, Tok, CSS};
use crate::ui::{FocusState, Input, TextState, Ui};
use crate::uifb::C4;
use crate::wind::{self, Controls, Cursor, Driver, Ev, Hwnd, WindowSpec};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

pub const W: u32 = 760;
pub const H: u32 = 540;
const RAIL_W: f32 = 188.0;
const HDR_H: f32 = 48.0;
const FOOT_H: f32 = 48.0;
const PAD_X: f32 = 22.0;
const ROW_H: f32 = 44.0;
const CTL: f32 = 28.0;

// Layout first: it is what the window opens on.
const LAYOUT: usize = 0;
const CONNECTION: usize = 1;
const COMPUTERS: usize = 2;
const INPUT: usize = 3;
const ABOUT: usize = 4;
const SECTIONS: [(&str, &str); 5] = [("grid", "Layout"), ("link", "Connection"), ("monitor", "Computers"), ("set-keyboard", "Mouse & keyboard"), ("info", "General")];
const RAIL: RailStyle<'static> = RailStyle { item: 30.0, pitch: 32.0, groups: &[] };

/// Machine colours on the layout canvas.
const PALETTE: [u32; 6] = [0x7C83FD, 0x5CC8C2, 0xF2A65A, 0xE56B9F, 0x8FD16A, 0xB07CF2];

/// The connection form (applied with Apply).
#[derive(Clone)]
struct Form {
    name: TextState,
    role: usize,
    hub_addrs: TextState,
    pairing: TextState,
    port: TextState,
}

impl Form {
    fn of(c: &Config) -> Form {
        Form {
            name: TextState::new(&c.name),
            role: if c.hub { 0 } else { 1 },
            hub_addrs: TextState::new(&c.hub_addrs),
            pairing: TextState::new(&c.pairing),
            port: TextState::new(&c.port.to_string()),
        }
    }

    fn apply_to(&self, c: &Config) -> Config {
        Config {
            name: if self.name.text.trim().is_empty() { c.name.clone() } else { self.name.text.trim().to_string() },
            hub: self.role == 0,
            hub_addrs: self.hub_addrs.text.trim().to_string(),
            pairing: self.pairing.text.trim().to_string(),
            port: self.port.text.trim().parse().unwrap_or(c.port),
            ..c.clone()
        }
    }
}

struct Drag {
    /// The display grabbed (highlighted).
    key: (MachineId, u8),
    /// What moves: every display of that computer, or (Alt/Option held)
    /// that display alone.
    keys: Vec<(MachineId, u8)>,
    /// Pointer offset from the moving group's top-left, layout units.
    grab: (f32, f32),
    place: std::collections::BTreeMap<(MachineId, u8), (i32, i32)>,
}

struct Window {
    rt: Arc<Runtime>,
    hwnd: Hwnd,
    canvas: PixBuf,
    out: PixBuf,
    input: Input,
    focus: FocusState,
    th: Theme,
    top: usize,
    sized_for: f32,
    section: usize,
    form: Form,
    seen_cfg: Config,
    seen_gen: u64,
    drag: Option<Drag>,
    toast: Option<(String, Instant)>,
    autostart: bool,
    quit: bool,
    /// Started hidden (at login): only the tray icon shows.
    start_hidden: bool,
    /// The canvas transform of the last frame: (scale, origin x, origin y)
    /// mapping layout units to logical px.
    canvas_map: Option<(f32, f32, f32, Rect)>,
}

pub fn run(rt: Arc<Runtime>, hidden: bool) -> anyhow::Result<()> {
    let cfg = rt.cfg.lock().unwrap().clone();
    let mut w = Window {
        th: crate::theme::resolve(&cfg.theme),
        form: Form::of(&cfg),
        seen_cfg: cfg,
        rt,
        hwnd: Hwnd::default(),
        canvas: PixBuf::new(1, 1),
        out: PixBuf::new(1, 1),
        input: Input::default(),
        focus: FocusState::default(),
        top: 0,
        sized_for: 0.0,
        section: LAYOUT,
        seen_gen: 0,
        drag: None,
        toast: None,
        autostart: autostart_enabled(),
        quit: false,
        start_hidden: hidden,
        canvas_map: None,
    };
    let spec = WindowSpec { title: "Rustglide".into(), w: W, h: H, resizable: false, min: (W, H), controls: Controls::MinClose, hidden };
    wind::run_window(spec, &mut w)
}

fn autostart_enabled() -> bool {
    #[cfg(windows)]
    return crate::plat_win::autostart_enabled();
    #[cfg(target_os = "macos")]
    return crate::plat_mac::autostart_enabled();
    #[cfg(target_os = "linux")]
    return crate::plat_linux::autostart_enabled();
}

fn set_autostart(_on: bool) -> bool {
    #[cfg(windows)]
    return crate::plat_win::set_autostart(_on);
    #[cfg(target_os = "macos")]
    return crate::plat_mac::set_autostart(_on);
    #[cfg(target_os = "linux")]
    return crate::plat_linux::set_autostart(_on);
}

/// Alt (Option on a Mac) held right now.
fn alt_down() -> bool {
    #[cfg(windows)]
    return unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x12) } < 0;
    #[cfg(not(windows))]
    return wind::current_mods().alt;
}

/// Close hides the window: Rustglide keeps running from the tray. On
/// macOS the Dock icon goes with it (accessory policy while hidden).
fn hide_window(h: Hwnd) {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, ShowWindow};
        let _ = ShowWindow(h, SW_HIDE);
    }
    #[cfg(target_os = "macos")]
    unsafe {
        use core::ffi::c_void;
        let _: () = wind::msg1(h.0 as *mut c_void, wind::objc_sel(c"orderOut:"), core::ptr::null_mut::<c_void>());
        set_dock(false);
    }
    #[cfg(target_os = "linux")]
    wind::hide(h);
}

fn show_window(h: Hwnd) {
    #[cfg(any(windows, target_os = "linux"))]
    wind::raise(h);
    #[cfg(target_os = "macos")]
    unsafe {
        use core::ffi::c_void;
        set_dock(true);
        let win = h.0 as *mut c_void;
        let _: () = wind::msg1(win, wind::objc_sel(c"deminiaturize:"), core::ptr::null_mut::<c_void>());
        let app: *mut c_void = wind::msg0(wind::objc_cls(c"NSApplication"), wind::objc_sel(c"sharedApplication"));
        let _: () = wind::msg1(app, wind::objc_sel(c"activateIgnoringOtherApps:"), 1i8);
        let _: () = wind::msg1(win, wind::objc_sel(c"makeKeyAndOrderFront:"), core::ptr::null_mut::<c_void>());
    }
}

/// Regular (Dock icon) while the window shows, accessory (menu bar only) while hidden.
#[cfg(target_os = "macos")]
unsafe fn set_dock(on: bool) {
    use core::ffi::c_void;
    unsafe {
        let app: *mut c_void = wind::msg0(wind::objc_cls(c"NSApplication"), wind::objc_sel(c"sharedApplication"));
        let _: bool = wind::msg1(app, wind::objc_sel(c"setActivationPolicy:"), if on { 0i64 } else { 1i64 });
    }
}

// --- drawing helpers ---------------------------------------------------------------

fn phys(ui: &Ui, r: FRect) -> FRect {
    let k = ui.k;
    FRect { x: (r.x * k).round(), y: (r.y * k).round(), w: (r.w * k).round(), h: (r.h * k).round() }
}

fn fill_rect(ui: &mut Ui, r: FRect, c: C4) {
    let p = phys(ui, r);
    ui.fb.fill_rect(p.x as i32, p.y as i32, p.w as i32, p.h as i32, c);
}

fn fill_round(ui: &mut Ui, r: FRect, rad: f32, c: C4) {
    let p = phys(ui, r);
    let k = ui.k;
    ui.fb.fill_rounded(p.x as i32, p.y as i32, p.w as i32, p.h as i32, rad * k, c);
}

fn stroke_round(ui: &mut Ui, r: FRect, rad: f32, w: f32, c: C4) {
    let p = phys(ui, r);
    let k = ui.k;
    ui.fb.stroke_rounded(p, rad * k, (w * k).max(1.0), c);
}

fn line(ui: &mut Ui, x: f32, y: f32, w: f32, h: f32, c: C4) {
    let k = ui.k;
    let lw = k.round().max(1.0) as i32;
    let (px, py) = ((x * k).round() as i32, (y * k).round() as i32);
    let (pw, ph) = if h <= 1.0 { ((w * k).round() as i32, lw) } else { (lw, (h * k).round() as i32) };
    ui.fb.fill_rect(px, py, pw, ph, c);
}

/// Text at logical (x, cy).
fn label(ui: &mut Ui, size: f32, s: &str, x: f32, cy: f32, c: C4, bold: bool) -> f32 {
    let (px, py) = (ui.px(x), ui.px(cy));
    ui.text_at(size, s, px, py, c, bold) / ui.k
}

/// A board row: label (+ help line) on the left, controls laid out right
/// to left on the right.
fn row(ui: &mut Ui, tok: &Tok, title: &str, help: Option<&str>, h: f32, f: impl FnOnce(&mut Ui)) {
    let b = ui.bounds();
    let y = ui.cursor_y();
    let cy = y + h / 2.0;
    let ctl = FRect { x: b.x, y: cy - CTL / 2.0, w: b.w, h: CTL };
    let on = ui.enabled;
    let free = ui.area(ctl, |ui| {
        ui.lay.gap = 10.0;
        ui.row_rtl(|ui| {
            f(ui);
            ui.row_free()
        })
    });
    ui.enabled = on;
    let lw = (free - 14.0).max(60.0);
    let k = if on { 1.0 } else { 0.4 };
    let lines: Vec<String> = match help {
        Some(t) => {
            let mut l = crate::ui::controls::wrap(t, lw, |s| ui.text_w(11.0, s));
            let max = (((h - 16.0) / 13.0).floor() as usize).max(1);
            l.truncate(max);
            l
        }
        None => Vec::new(),
    };
    let block = 15.0 + if lines.is_empty() { 0.0 } else { 1.0 + 13.0 * lines.len() as f32 };
    let top = cy - block / 2.0;
    let t = ui.fit_text(12.5, title, lw);
    label(ui, 12.5, &t, b.x + 2.0, top + 7.5, tok.tx.fade(k), false);
    for (i, l) in lines.iter().enumerate() {
        label(ui, 11.0, l, b.x + 2.0, top + 22.5 + 13.0 * i as f32, tok.tx2.fade(k), false);
    }
    ui.space(h + 2.0);
}

fn dot(ui: &mut Ui, cx: f32, cy: f32, r: f32, c: C4) {
    let (x, y, rr) = (ui.px(cx), ui.px(cy), ui.px(r));
    ui.fb.fill_circle(x, y, rr, c);
}

fn hex(v: u32) -> C4 {
    C4::rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

fn rtt_text(us: u32) -> String {
    if us == 0 {
        String::new()
    } else if us < 1000 {
        format!("{:.1} ms", us as f32 / 1000.0)
    } else {
        format!("{} ms", (us + 500) / 1000)
    }
}

// --- the window ----------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Click {
    Apply,
    Revert,
    NewKey,
    CopyKey,
    MakeMain(MachineId),
    Forget(MachineId),
    StackH,
    StackV,
    Quit,
    Accessibility,
}

impl Window {
    fn render(&mut self) {
        let (w, h) = self.canvas.dimensions();
        if w < 2 || h < 2 {
            return;
        }
        let k = wind::scale(self.hwnd).max(0.5);
        let bg = self.th.surface.with_alpha(255);
        for p in self.canvas.as_raw_mut().as_chunks_mut::<4>().0 {
            *p = [bg.r, bg.g, bg.b, 255];
        }
        let top = self.top.min(h.saturating_sub(1) as usize);
        let area = FRect { x: 0.0, y: 0.0, w: w as f32 / k, h: (h as usize - top) as f32 / k };
        let mut clip = crate::ui::SystemClipboard;
        let th = self.th;
        let raw = self.canvas.as_raw_mut();
        let fb = crate::uifb::Fb::new(&mut raw[top * w as usize * 4..], w as usize);
        let mut ui = Ui::new(fb, &th, &self.input, &mut self.focus, &mut clip, k, area);
        let mut st = Paint {
            rt: &self.rt,
            section: &mut self.section,
            form: &mut self.form,
            seen_cfg: &self.seen_cfg,
            drag: &mut self.drag,
            toast: &self.toast,
            autostart: &mut self.autostart,
            canvas_map: &mut self.canvas_map,
        };
        let click = paint(&mut ui, &mut st);
        let _ = ui.finish();
        crate::ui::extend_up(self.canvas.as_raw_mut(), w as usize, top);
        self.input.end_frame();
        if let Some(c) = click {
            self.on_click(c);
        }
    }

    fn on_click(&mut self, c: Click) {
        match c {
            Click::Apply => {
                let cfg = self.rt.cfg.lock().unwrap().clone();
                let new = self.form.apply_to(&cfg);
                self.rt.set_config(new.clone());
                self.seen_cfg = new;
                self.toast("Saved");
            }
            Click::Revert => self.form = Form::of(&self.seen_cfg),
            Click::NewKey => {
                self.form.pairing.set(&crate::crypto::new_pairing_key());
            }
            Click::CopyKey => {
                let _ = crate::clip::copy_text_to_clipboard(&self.form.pairing.text);
                self.toast("Pairing key copied");
            }
            Click::MakeMain(id) => {
                let mut s = self.rt.shared();
                s.main = id;
                self.rt.edit(s);
            }
            Click::Forget(id) => {
                let mut s = self.rt.shared();
                s.machines.retain(|m| m.id != id);
                s.place.retain(|k, _| k.0 != id);
                self.rt.edit(s);
            }
            Click::StackH | Click::StackV => {
                let mut s = self.rt.shared();
                layout::stack(&mut s, c == Click::StackH);
                self.rt.edit(s);
            }
            Click::Quit => {
                self.quit = true;
                wind::close(self.hwnd);
            }
            Click::Accessibility => {
                #[cfg(target_os = "macos")]
                {
                    crate::plat_mac::trusted(true);
                    crate::plat_mac::open_accessibility_settings();
                }
                #[cfg(target_os = "linux")]
                crate::wl_input::ask_again();
            }
        }
    }

    fn toast(&mut self, s: &str) {
        self.toast = Some((s.to_string(), Instant::now()));
        wind::set_fast_timer(self.hwnd, true);
    }
}

struct Paint<'a> {
    rt: &'a Arc<Runtime>,
    section: &'a mut usize,
    form: &'a mut Form,
    seen_cfg: &'a Config,
    drag: &'a mut Option<Drag>,
    toast: &'a Option<(String, Instant)>,
    autostart: &'a mut bool,
    canvas_map: &'a mut Option<(f32, f32, f32, Rect)>,
}

fn paint(ui: &mut Ui, s: &mut Paint) -> Option<Click> {
    let th = *ui.theme;
    let tok = Tok::of(&th);
    let mut click = None;
    ui.text_px = 12.0 * CSS;
    ui.radius = 7.0;
    ui.ctl_h = CTL;
    ui.field_fill = Some(if th.dark { tok.sf2 } else { C4::rgb(255, 255, 255) });
    let (w, h) = (W as f32, H as f32);
    fill_rect(ui, FRect { x: 0.0, y: 0.0, w, h }, tok.win);

    // Rail: the product name, then the sections; About at the bottom.
    fill_rect(ui, FRect { x: 0.0, y: 0.0, w: RAIL_W, h }, tok.side);
    line(ui, RAIL_W - 1.0, 0.0, 1.0, h, tok.sep);
    let brand_y = 26.0;
    let r = 9.0;
    dot(ui, 24.0, brand_y, r, tok.ac);
    dot(ui, 24.0, brand_y, r - 4.0, tok.side);
    label(ui, 14.0, "Rustglide", 40.0, brand_y, tok.tx, true);
    let items: Vec<(&str, &str)> = SECTIONS.to_vec();
    let area = FRect { x: 10.0, y: 52.0, w: RAIL_W - 20.0, h: h - 52.0 - 12.0 };
    ui.rail("rail", &items, ABOUT, area, s.section, &RAIL, &tok);

    // Body.
    let sec = *s.section;
    let body = FRect { x: RAIL_W + PAD_X, y: HDR_H + 8.0, w: w - RAIL_W - 2.0 * PAD_X, h: h - HDR_H - FOOT_H - 8.0 };
    ui.input_clip = Some(phys(ui, FRect { x: RAIL_W, y: HDR_H, w: w - RAIL_W, h: h - HDR_H - FOOT_H }));
    ui.area(body, |ui| {
        ui.lay.gap = 2.0;
        match sec {
            CONNECTION => connection(ui, s, &tok, &mut click),
            COMPUTERS => computers(ui, s, &tok, &mut click),
            LAYOUT => layout_section(ui, s, &tok, &mut click, body),
            INPUT => input_section(ui, s, &tok),
            _ => about(ui, s, &tok, &mut click),
        }
    });
    ui.input_clip = None;

    // Header: title, and the link state on the right.
    fill_rect(ui, FRect { x: RAIL_W, y: 0.0, w: w - RAIL_W, h: HDR_H }, tok.win);
    line(ui, RAIL_W, HDR_H - 1.0, w - RAIL_W, 1.0, tok.sep);
    // Windows draws its title bar in our colour: a hairline under it keeps
    // the caption apart from the page, rail included (macOS runs the page
    // up under a transparent title bar instead).
    if !cfg!(target_os = "macos") {
        line(ui, 0.0, 0.0, w, 1.0, tok.sep);
    }
    label(ui, 14.0, SECTIONS[sec].1, RAIL_W + PAD_X, HDR_H / 2.0, tok.tx, true);
    let (state, good) = link_state(s.rt);
    let tw = ui.text_w(11.5, &state);
    let x = w - PAD_X - tw;
    dot(ui, x - 10.0, HDR_H / 2.0, 4.0, if good { th.success } else { tok.er });
    label(ui, 11.5, &state, x, HDR_H / 2.0, tok.tx2, false);

    // Footer: Apply / Revert for the connection form.
    let fy = h - FOOT_H;
    fill_rect(ui, FRect { x: RAIL_W, y: fy, w: w - RAIL_W, h: FOOT_H }, tok.win);
    line(ui, RAIL_W, fy, w - RAIL_W, 1.0, tok.sep);
    let cfg = s.rt.cfg.lock().unwrap().clone();
    let dirty = s.form.apply_to(&cfg) != cfg;
    let foot = FRect { x: RAIL_W + PAD_X, y: fy + (FOOT_H - CTL) / 2.0, w: w - RAIL_W - 2.0 * PAD_X, h: CTL };
    if sec == CONNECTION {
    ui.area(foot, |ui| {
        ui.lay.gap = 8.0;
        ui.row_rtl(|ui| {
            let was = ui.enabled;
            ui.enabled = was && dirty;
            if ui.cbutton("apply", "Apply", None, true, &tok) {
                click = Some(Click::Apply);
            }
            if ui.cbutton("revert", "Revert", None, false, &tok) {
                click = Some(Click::Revert);
            }
            ui.enabled = was;
        });
    });
    }
    let note = if dirty { "Connection changes take effect when you apply them." } else { hint_for(sec) };
    label(ui, 11.0, note, RAIL_W + PAD_X, fy + FOOT_H / 2.0, tok.tx3, false);

    if let Some((msg, at)) = s.toast {
        let age = at.elapsed().as_secs_f32() * 1000.0;
        let k = crate::anim::ease_out(age / 120.0).min((1.0 - (age - 1650.0) / 150.0).clamp(0.0, 1.0));
        if k > 0.0 {
            let cu = crate::chrome::Ui { th: ui.theme, s: ui.k, font: Some(&crate::fonts::UI) };
            let a = phys(ui, FRect { x: RAIL_W, y: 0.0, w: w - RAIL_W, h: h - FOOT_H + 16.0 });
            crate::chrome::toast(&mut ui.fb, &cu, msg, crate::chrome::ToastKind::Success, a, k);
        }
    }
    click
}

fn hint_for(sec: usize) -> &'static str {
    match sec {
        COMPUTERS => "The main computer's mouse and keyboard drive all the others.",
        LAYOUT => "Drag a computer to any side of another. Hold Alt (Option) to move one display alone.",
        INPUT => "Ctrl+Alt+Home brings the pointer home · Ctrl+Alt+End jumps to the next computer",
        _ => "",
    }
}

fn link_state(rt: &Runtime) -> (String, bool) {
    let st = rt.status();
    let sh = rt.shared();
    let me = rt.me();
    if st.hub {
        if st.listening.is_none() {
            return (st.error.unwrap_or_else(|| "Not listening".into()), false);
        }
        let n = sh.machines.iter().filter(|m| m.online && m.id != me).count();
        return (format!("Hub · {} connected", n), true);
    }
    match st.linked {
        Some(a) => {
            let rtt = sh.machine(me).map(|m| m.rtt_us).unwrap_or(0);
            let udp = sh.machine(me).is_some_and(|m| m.udp);
            let mut s = format!("Connected to {}", a.split(':').next().unwrap_or(&a));
            if rtt > 0 {
                s += &format!(" · {}", rtt_text(rtt));
            }
            if !udp {
                s += " · TCP only";
            }
            (s, true)
        }
        None => (st.error.unwrap_or_else(|| "Connecting…".into()), false),
    }
}

fn connection(ui: &mut Ui, s: &mut Paint, tok: &Tok, click: &mut Option<Click>) {
    ui.sec("This computer", tok);
    row(ui, tok, "Name", Some("How this computer appears on the others."), ROW_H, |ui| {
        ui.width(240.0);
        ui.text_field("name", &mut s.form.name);
    });
    row(ui, tok, "Role", Some("Exactly one computer is the hub. Only it needs incoming connections allowed: make a locked-down work laptop a computer that connects out."), 58.0, |ui| {
        ui.seg("role", &["Hub", "Connects to hub"], &mut s.form.role, tok);
    });
    if s.form.role == 1 {
        row(ui, tok, "Hub address", Some("Empty: found on the network by itself. Give several (cable first) and the fastest wins."), 50.0, |ui| {
            ui.width(240.0);
            ui.text_field("hub_addrs", &mut s.form.hub_addrs);
        });
    } else {
        let ips: Vec<String> = crate::net::local_addresses().iter().map(|a| a.to_string()).collect();
        let help = if ips.is_empty() { "No network yet.".to_string() } else { format!("Other computers reach this one at {}.", ips.join(", ")) };
        row(ui, tok, "Port", Some(&help), 50.0, |ui| {
            ui.width(90.0);
            ui.text_field("port", &mut s.form.port);
        });
    }
    ui.sec("Security", tok);
    row(ui, tok, "Pairing key", Some("Same key on every computer; it encrypts everything."), ROW_H, |ui| {
        if ui.cbutton("copykey", "Copy", Some("copy"), false, tok) {
            *click = Some(Click::CopyKey);
        }
        if ui.cbutton("newkey", "New", None, false, tok) {
            *click = Some(Click::NewKey);
        }
        ui.width(220.0);
        ui.text_field("pairing", &mut s.form.pairing);
    });
    let st = s.rt.status();
    if let Some(e) = st.error.as_ref().filter(|_| st.linked.is_none() || st.hub) {
        ui.space(6.0);
        let y = ui.cursor_y();
        let b = ui.bounds();
        let t = ui.fit_text(11.0, e, b.w);
        label(ui, 11.0, &t, b.x + 2.0, y + 7.0, tok.er, false);
        ui.space(16.0);
    }
    let _ = s.seen_cfg;
}

fn computers(ui: &mut Ui, s: &mut Paint, tok: &Tok, click: &mut Option<Click>) {
    let sh = s.rt.shared();
    let me = s.rt.me();
    ui.sec("Computers", tok);
    if sh.machines.is_empty() {
        row(ui, tok, "Nobody here yet", Some("Start Rustglide on your other computers with the same pairing key."), ROW_H, |_| {});
        return;
    }
    let mut ms = sh.machines.clone();
    ms.sort_by_key(|m| (!m.online, m.id != me, m.name.to_lowercase()));
    for (i, m) in ms.iter().enumerate() {
        let mut bits: Vec<String> = vec![m.os.label().to_string(), format!("{} display{}", m.displays.len(), if m.displays.len() == 1 { "" } else { "s" })];
        if m.id == me {
            bits.push("this computer".into());
        } else if m.online {
            let r = rtt_text(m.rtt_us);
            if !r.is_empty() {
                bits.push(r);
            }
            if !m.udp {
                bits.push("TCP only".into());
            }
        } else {
            bits.push("offline".into());
        }
        let help = bits.join(" · ");
        let is_main = sh.main == m.id;
        let title = if is_main { format!("{}  —  main", m.name) } else { m.name.clone() };
        let y0 = ui.cursor_y();
        row(ui, tok, &title, Some(&help), ROW_H, |ui| {
            if !m.online && m.id != me {
                if ui.cbutton(&format!("forget{i}"), "Forget", None, false, tok) {
                    *click = Some(Click::Forget(m.id));
                }
            } else if !is_main {
                if ui.cbutton(&format!("main{i}"), "Make main", None, false, tok) {
                    *click = Some(Click::MakeMain(m.id));
                }
            }
        });
        let c = hex(PALETTE[machine_color(&sh, m.id)]);
        let b = ui.bounds();
        dot(ui, b.x - 10.0, y0 + ROW_H / 2.0 - 6.0, 4.0, if m.online { c } else { c.fade(0.35) });
    }
    ui.space(8.0);
    let main_name = sh.machine(sh.main).map(|m| m.name.clone()).unwrap_or_default();
    let note = format!("Main: {main_name}. Plug the mouse and keyboard you want to share into it and set their drivers up there.");
    let b = ui.bounds();
    let lines = crate::ui::controls::wrap(&note, b.w, |t| ui.text_w(11.0, t));
    for l in lines {
        let y = ui.cursor_y();
        label(ui, 11.0, &l, b.x + 2.0, y + 7.0, tok.tx2, false);
        ui.space(14.0);
    }
}

fn machine_color(sh: &Shared, id: MachineId) -> usize {
    let mut ids: Vec<MachineId> = sh.machines.iter().map(|m| m.id).collect();
    ids.sort();
    ids.iter().position(|&i| i == id).unwrap_or(0) % PALETTE.len()
}

fn layout_section(ui: &mut Ui, s: &mut Paint, tok: &Tok, click: &mut Option<Click>, body: FRect) {
    let mut sh = s.rt.shared();
    if let Some(d) = s.drag.as_ref() {
        sh.place = d.place.clone();
    }
    row(ui, tok, "Arrange displays", Some("Every computer's displays, in any rows or columns."), ROW_H, |ui| {
        if ui.cbutton("stackv", "Stack", None, false, tok) {
            *click = Some(Click::StackV);
        }
        if ui.cbutton("stackh", "Side by side", None, false, tok) {
            *click = Some(Click::StackH);
        }
    });
    let y = ui.cursor_y() + 6.0;
    let cv = FRect { x: body.x, y, w: body.w, h: body.y + body.h - y - 10.0 };
    fill_round(ui, cv, 10.0, if ui.theme.dark { tok.sf2 } else { C4::rgb(244, 245, 248) });
    stroke_round(ui, cv, 10.0, 1.0, tok.bd);
    let screens = layout::screens(&sh);
    let Some(bb) = layout::bounds(&screens) else {
        label(ui, 12.0, "Displays appear here as computers connect.", cv.x + 16.0, cv.y + 20.0, tok.tx2, false);
        return;
    };
    let pad = 24.0;
    let scale = ((cv.w - 2.0 * pad) / bb.w as f32).min((cv.h - 2.0 * pad) / bb.h as f32);
    let ox = cv.x + (cv.w - bb.w as f32 * scale) / 2.0;
    let oy = cv.y + (cv.h - bb.h as f32 * scale) / 2.0;
    // While dragging, keep the frame the drag started with.
    let (scale, ox, oy, bb) = match (s.drag.is_some(), *s.canvas_map) {
        (true, Some(m)) => m,
        _ => (scale, ox, oy, bb),
    };
    *s.canvas_map = Some((scale, ox, oy, bb));
    let to_px = |gx: f32, gy: f32| (ox + (gx - bb.x as f32) * scale, oy + (gy - bb.y as f32) * scale);
    let k = ui.k;
    let mouse = (ui.input.mouse.x / k, ui.input.mouse.y / k);
    let to_layout = |x: f32, y: f32| ((x - ox) / scale + bb.x as f32, (y - oy) / scale + bb.y as f32);

    // Input: press picks a display, drag moves it, release drops it.
    if s.drag.is_none()
        && let Some(p) = ui.input.pressed
        && ui.enabled
    {
        let (lx, ly) = to_layout(p.x / k, p.y / k);
        if let Some(sc) = screens.iter().rev().find(|sc| sc.g.contains(lx as i32, ly as i32)) {
            let key = (sc.machine, sc.index);
            let keys: Vec<(MachineId, u8)> = if alt_down() {
                vec![key]
            } else {
                screens.iter().filter(|o| o.machine == sc.machine).map(|o| (o.machine, o.index)).collect()
            };
            let gx = screens.iter().filter(|o| keys.contains(&(o.machine, o.index))).map(|o| o.g.x).min().unwrap_or(sc.g.x);
            let gy = screens.iter().filter(|o| keys.contains(&(o.machine, o.index))).map(|o| o.g.y).min().unwrap_or(sc.g.y);
            *s.drag = Some(Drag { key, keys, grab: (lx - gx as f32, ly - gy as f32), place: sh.place.clone() });
        }
    }
    if let Some(d) = s.drag.as_mut() {
        let (lx, ly) = to_layout(mouse.0, mouse.1);
        let (nx, ny) = ((lx - d.grab.0).round() as i32, (ly - d.grab.1).round() as i32);
        let tol = (12.0 / scale).round() as i32;
        let mut tmp = sh.clone();
        tmp.place = d.place.clone();
        let (gx, gy) = layout::snap_group(&tmp, &d.keys, nx, ny, tol);
        // Move the group so its top-left lands on the snapped corner.
        let cx = d.keys.iter().filter_map(|k| d.place.get(k)).map(|p| p.0).min().unwrap_or(gx);
        let cy = d.keys.iter().filter_map(|k| d.place.get(k)).map(|p| p.1).min().unwrap_or(gy);
        for k in &d.keys {
            if let Some(p) = d.place.get_mut(k) {
                p.0 += gx - cx;
                p.1 += gy - cy;
            }
        }
        sh.place = d.place.clone();
        if ui.input.released.is_some() || !ui.input.held {
            let mut out = s.rt.shared();
            out.place = d.place.clone();
            // Keep the layout's top-left at 0,0.
            let mx = out.place.values().map(|p| p.0).min().unwrap_or(0);
            let my = out.place.values().map(|p| p.1).min().unwrap_or(0);
            for p in out.place.values_mut() {
                p.0 -= mx;
                p.1 -= my;
            }
            s.rt.edit(out);
            *s.drag = None;
        }
    }

    let screens = layout::screens(&sh);
    let me = s.rt.me();
    let dragging = s.drag.as_ref().map(|d| d.keys.clone());
    for sc in &screens {
        let (x, y) = to_px(sc.g.x as f32, sc.g.y as f32);
        let r = FRect { x: x + 1.0, y: y + 1.0, w: sc.g.w as f32 * scale - 2.0, h: sc.g.h as f32 * scale - 2.0 };
        let c = hex(PALETTE[machine_color(&sh, sc.machine)]);
        let hot = dragging.as_ref().is_some_and(|k| k.contains(&(sc.machine, sc.index))) || (dragging.is_none() && r.x <= mouse.0 && mouse.0 < r.x + r.w && r.y <= mouse.1 && mouse.1 < r.y + r.h);
        let fillc = if sc.online { c.fade(if hot { 0.42 } else { 0.28 }) } else { c.fade(0.10) };
        fill_round(ui, r, 6.0, fillc);
        stroke_round(ui, r, 6.0, if hot { 2.0 } else { 1.0 }, if sc.online { c } else { c.fade(0.4) });
        let m = sh.machine(sc.machine);
        let name = m.map(|m| m.name.as_str()).unwrap_or("?");
        let n = m.map(|m| m.displays.len()).unwrap_or(1);
        let t1 = if n > 1 { format!("{name} · {}", sc.index + 1) } else { name.to_string() };
        let t1 = ui.fit_text(12.0, &t1, (r.w - 16.0).max(10.0));
        let cy = r.y + r.h / 2.0;
        let tw = ui.text_w(12.0, &t1);
        label(ui, 12.0, &t1, r.x + (r.w - tw) / 2.0, cy - 7.0, tok.tx, true);
        let mut t2 = format!("{} × {}", sc.g.w, sc.g.h);
        if sh.main == sc.machine && sc.index == 0 {
            t2 += " · main";
        }
        if sc.machine == me && sc.index == 0 && sh.main != me {
            t2 += " · you";
        }
        if !sc.online {
            t2 = "offline".into();
        }
        let t2 = ui.fit_text(10.5, &t2, (r.w - 16.0).max(10.0));
        let tw2 = ui.text_w(10.5, &t2);
        label(ui, 10.5, &t2, r.x + (r.w - tw2) / 2.0, cy + 9.0, tok.tx2, false);
    }
}

fn input_section(ui: &mut Ui, s: &mut Paint, tok: &Tok) {
    let mut sh = s.rt.shared();
    let before = sh.clone();
    let me = s.rt.me();
    let main_os = sh.machine(sh.main).map(|m| m.os).unwrap_or(Os::this());
    ui.sec("Pointer speed", tok);
    let others: Vec<(MachineId, String)> = sh.machines.iter().filter(|m| m.id != sh.main).map(|m| (m.id, m.name.clone())).collect();
    if others.is_empty() {
        row(ui, tok, "No other computers yet", None, ROW_H, |_| {});
    }
    for (i, (id, name)) in others.iter().enumerate() {
        let mut v = (*sh.speed.get(id).unwrap_or(&100)).clamp(25, 250) as u8;
        row(ui, tok, name, Some("Percent of the main computer's own speed."), ROW_H, |ui| {
            ui.width(220.0);
            if ui.slider(&format!("speed{i}"), &mut v, 25, 250) {}
        });
        if v as u16 != *sh.speed.get(id).unwrap_or(&100) && !(v == 100 && !sh.speed.contains_key(id)) {
            sh.speed.insert(*id, v as u16);
        }
    }
    ui.sec("Keyboard and clipboard", tok);
    let mac_help = if main_os == Os::Mac { "Cmd on this Mac acts as Ctrl on Windows computers." } else { "Ctrl acts as Cmd on Macs, so Ctrl+C copies everywhere." };
    row(ui, tok, "Swap Ctrl and Cmd", Some(mac_help), ROW_H, |ui| {
        ui.switch("swap", &mut sh.swap_ctrl_cmd, tok);
    });
    row(ui, tok, "Share clipboard", Some("Copied text, images and files follow the pointer."), ROW_H, |ui| {
        ui.switch("clipboard", &mut sh.share_clipboard, tok);
    });
    let mut corner = match sh.corner_px {
        0 => 0,
        1..=20 => 1,
        _ => 2,
    };
    row(ui, tok, "Keep corners", Some("Screen corners don't switch computers (for Start, hot corners)."), ROW_H, |ui| {
        if ui.seg("corner", &["Off", "Small", "Large"], &mut corner, tok) {}
    });
    sh.corner_px = [0, 12, 48][corner.min(2)];
    if sh != before {
        s.rt.edit(sh);
    }
    let _ = me;
}

fn about(ui: &mut Ui, s: &mut Paint, tok: &Tok, click: &mut Option<Click>) {
    ui.sec("This computer", tok);
    let mut auto = *s.autostart;
    row(ui, tok, "Start at login", None, ROW_H, |ui| {
        if ui.switch("autostart", &mut auto, tok) && set_autostart(auto) {
            *s.autostart = auto;
        }
    });
    let mut cfg = s.rt.cfg.lock().unwrap().clone();
    let mut t = match cfg.theme.as_str() {
        "dark" => 1,
        "light" => 2,
        _ => 0,
    };
    row(ui, tok, "Theme", None, ROW_H, |ui| {
        if ui.seg("theme", &["System", "Dark", "Light"], &mut t, tok) {}
    });
    let want = ["system", "dark", "light"][t];
    if cfg.theme != want {
        cfg.theme = want.into();
        s.rt.set_config(cfg);
    }
    ui.sec("Rustglide", tok);
    row(ui, tok, &format!("Version {}", env!("CARGO_PKG_VERSION")), Some("One keyboard and mouse for every Windows, Mac and Linux computer on your desk. Open source, Apache License 2.0."), 62.0, |_| {});
    #[cfg(target_os = "macos")]
    {
        let ok = crate::plat_mac::trusted(false);
        row(ui, tok, "Accessibility", Some(if ok { "Allowed: Rustglide can share this Mac's mouse and keyboard." } else { "Needed to send and receive input on this Mac." }), ROW_H, |ui| {
            if !ok && ui.cbutton("ax", "Open Settings", None, true, tok) {
                *click = Some(Click::Accessibility);
            }
        });
    }
    #[cfg(target_os = "linux")]
    {
        let st = crate::plat_linux::status();
        let title = if crate::plat_linux::wayland() { "Input sharing (Wayland)" } else { "Input sharing (X11)" };
        row(ui, tok, title, Some(&st.text), if st.ok { ROW_H } else { 62.0 }, |ui| {
            if st.ask && ui.cbutton("allow", "Allow", None, true, tok) {
                *click = Some(Click::Accessibility);
            }
        });
    }
    #[cfg(not(target_os = "linux"))]
    let tray = true;
    #[cfg(target_os = "linux")]
    let tray = crate::tray_linux::shown();
    let close_help = if tray { "Closing the window keeps Rustglide connected. Quit stops sharing on this computer." } else { "Closing the window keeps Rustglide connected. This desktop shows no tray icon: start Rustglide again to come back here." };
    row(ui, tok, "Running in the background", Some(close_help), if tray { 50.0 } else { 62.0 }, |ui| {
        if ui.cbutton("quit", "Quit Rustglide", None, false, tok) {
            *click = Some(Click::Quit);
        }
    });
}

impl Driver for Window {
    fn title(&self) -> Option<String> {
        Some("Rustglide".into())
    }

    fn on_create(&mut self, hwnd: Hwnd) {
        self.hwnd = hwnd;
        #[cfg(target_os = "macos")]
        if self.start_hidden {
            unsafe { set_dock(false) };
        }
    }

    fn on_event(&mut self, ev: Ev) -> bool {
        let ev = crate::ui::lift_ev(ev, self.top as i32);
        match ev {
            Ev::Resize(w, h) => {
                self.canvas = PixBuf::new(w.max(1), h.max(1));
                #[cfg(target_os = "macos")]
                {
                    self.top = (wind::Overlap::MACOS.top * wind::scale(self.hwnd)).round() as usize;
                }
                self.render();
            }
            Ev::Close => {
                if self.quit {
                    return false;
                }
                hide_window(self.hwnd);
            }
            Ev::Timer => {
                wind::follow_scale(self.hwnd, &mut self.sized_for, W, H);
                let mut changed = false;
                for a in crate::tray::take() {
                    match a {
                        crate::tray::Action::Open => show_window(self.hwnd),
                        crate::tray::Action::Home => self.rt.engine.lock().unwrap().go_home(None),
                        crate::tray::Action::Quit => {
                            self.quit = true;
                            wind::close(self.hwnd);
                            return false;
                        }
                    }
                }
                let (text, ok) = link_state(&self.rt);
                let me = self.rt.me();
                let peers = self.rt.shared().machines.iter().any(|m| m.online && m.id != me);
                crate::tray::set_state(&text, ok && peers);
                let g = self.rt.generation.load(Ordering::Relaxed);
                if g != self.seen_gen {
                    self.seen_gen = g;
                    changed = true;
                    let cfg = self.rt.cfg.lock().unwrap().clone();
                    if cfg.theme != self.seen_cfg.theme {
                        self.th = crate::theme::resolve(&cfg.theme);
                    }
                    // Settings changed elsewhere: the untouched form follows.
                    if self.form.apply_to(&self.seen_cfg) == self.seen_cfg && cfg != self.seen_cfg {
                        self.form = Form::of(&cfg);
                    }
                    self.seen_cfg = cfg;
                }
                if let Some((_, at)) = &self.toast {
                    changed = true;
                    if at.elapsed().as_millis() > 1900 {
                        self.toast = None;
                        wind::set_fast_timer(self.hwnd, false);
                    }
                }
                if changed {
                    self.render();
                }
                return changed;
            }
            _ => {
                self.input.feed(&ev);
                self.render();
                if matches!(ev, Ev::Move { .. }) {
                    wind::invalidate(self.hwnd);
                }
            }
        }
        true
    }

    fn frame(&mut self) -> Option<&mut PixBuf> {
        if self.canvas.width() < 2 {
            return None;
        }
        if self.out.dimensions() != self.canvas.dimensions() {
            self.out = PixBuf::new(self.canvas.width(), self.canvas.height());
        }
        self.out.as_raw_mut().copy_from_slice(self.canvas.as_raw());
        Some(&mut self.out)
    }

    fn cursor(&self) -> Cursor {
        if self.drag.is_some() { Cursor::Move } else { Cursor::Arrow }
    }

    fn frame_colors(&self) -> Option<wind::FrameColors> {
        Some(crate::ui::paint::WTok::of(&self.th).frame())
    }

    fn under_titlebar(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod preview {
    use super::*;
    use crate::proto::{Display, Machine};

    fn d(x: i32, y: i32, w: u32, h: u32, primary: bool) -> Display {
        Display { x, y, w, h, primary, name: String::new() }
    }

    fn sample() -> (Config, Shared) {
        let cfg = Config { id: 1, name: "Krot".into(), hub: true, pairing: "7KQ2M-XW9PD-HT4RZ-N3VBC".into(), theme: "dark".into(), ..Config::default() };
        let mut s = Shared::default();
        s.machines.push(Machine { id: 1, name: "Krot".into(), os: Os::Windows, displays: vec![d(0, 0, 2560, 1440, true)], online: true, rtt_us: 0, udp: true });
        s.machines.push(Machine { id: 2, name: "Surface".into(), os: Os::Windows, displays: vec![d(0, 0, 2560, 1440, true)], online: true, rtt_us: 410, udp: true });
        s.machines.push(Machine { id: 3, name: "MacBook Air".into(), os: Os::Mac, displays: vec![d(0, 0, 1470, 956, true)], online: true, rtt_us: 2300, udp: true });
        s.machines.push(Machine { id: 4, name: "Corp laptop".into(), os: Os::Windows, displays: vec![d(0, 0, 1920, 1200, true), d(1920, 0, 1920, 1080, false)], online: false, rtt_us: 0, udp: false });
        s.main = 1;
        s.speed.insert(3, 140);
        layout::place_missing(&mut s);
        s.place.insert((3, 0), (1000, 1440));
        (cfg, s)
    }

    fn shot(theme: &str, section: usize, name: &str) {
        let (mut cfg, s) = sample();
        cfg.theme = theme.into();
        let st = crate::net::Status { hub: true, listening: Some("port 24850".into()), peers: 2, ..Default::default() };
        let rt = Runtime::fake(cfg.clone(), s, st);
        let mut w = Window {
            th: crate::theme::resolve(&cfg.theme),
            form: Form::of(&cfg),
            seen_cfg: cfg,
            rt,
            hwnd: Hwnd::default(),
            canvas: PixBuf::new(W, H),
            out: PixBuf::new(1, 1),
            input: Input::default(),
            focus: FocusState::default(),
            top: 0,
            sized_for: 0.0,
            section,
            seen_gen: 0,
            drag: None,
            toast: None,
            autostart: true,
            quit: false,
            start_hidden: false,
            canvas_map: None,
        };
        w.render();
        w.render();
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("preview");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{name}.png")), w.canvas.to_png().unwrap()).unwrap();
    }

    #[test]
    fn render_sections() {
        for (i, n) in ["layout", "connection", "computers", "input", "about"].iter().enumerate() {
            shot("dark", i, n);
        }
        shot("light", LAYOUT, "layout-light");
        shot("light", CONNECTION, "connection-light");
    }
}
