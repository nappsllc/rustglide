//! The tray icon (Windows notification area, macOS menu bar), shared part:
//! the menu model, the state the icon shows, and the queue of picked
//! actions that the settings window's timer drains (`take`).
//!
//! Menu: a greyed status line, Open Rustglide, Bring pointer home, Quit.
//! A left click on the Windows icon opens the window.

use std::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Open,
    Home,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Item {
    /// The connection status (greyed, not clickable).
    Status,
    Separator,
    Do(Action),
}

pub const MENU: [Item; 6] = [
    Item::Status,
    Item::Separator,
    Item::Do(Action::Open),
    Item::Do(Action::Home),
    Item::Separator,
    Item::Do(Action::Quit),
];

impl Item {
    pub fn label(self) -> String {
        match self {
            Item::Status => state().0,
            Item::Separator => String::new(),
            Item::Do(Action::Open) => "Open Rustglide".into(),
            Item::Do(Action::Home) => "Bring pointer home".into(),
            Item::Do(Action::Quit) => "Quit Rustglide".into(),
        }
    }
}

static QUEUE: Mutex<Vec<Action>> = Mutex::new(Vec::new());
/// (status text, connected).
static STATE: Mutex<Option<(String, bool)>> = Mutex::new(None);

/// A menu item or the icon was clicked (any thread).
pub fn push(a: Action) {
    let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if !q.contains(&a) {
        q.push(a);
    }
}

/// The actions picked since the last call.
pub fn take() -> Vec<Action> {
    std::mem::take(&mut *QUEUE.lock().unwrap_or_else(|e| e.into_inner()))
}

pub fn state() -> (String, bool) {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_else(|| ("Starting…".into(), false))
}

/// The tooltip: "Rustglide · <status>".
pub fn tip() -> String {
    format!("Rustglide · {}", state().0)
}

/// The connection changed: the icon and tooltip follow (only on a change).
pub fn set_state(text: &str, connected: bool) {
    {
        let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
        if s.as_ref().is_some_and(|(t, c)| t == text && *c == connected) {
            return;
        }
        let icon_changed = s.as_ref().is_none_or(|(_, c)| *c != connected);
        *s = Some((text.to_string(), connected));
        drop(s);
        imp::refresh(icon_changed);
    }
}

/// Port of the single-instance socket (localhost only).
const INSTANCE_PORT: u16 = 24852;

/// Claim the single-instance socket. `false`: another Rustglide runs here;
/// it was asked to show its window (or, with `--quit`, to quit: the
/// installer does that before replacing the exe).
pub fn first_instance() -> bool {
    let quit = std::env::args().any(|a| a == "--quit");
    use std::net::{Ipv4Addr, UdpSocket};
    match UdpSocket::bind((Ipv4Addr::LOCALHOST, INSTANCE_PORT)) {
        Ok(_) if quit => false, // nothing to quit
        Ok(sock) => {
            std::thread::Builder::new()
                .name("instance".into())
                .spawn(move || {
                    let mut b = [0u8; 16];
                    while let Ok((n, _)) = sock.recv_from(&mut b) {
                        match &b[..n] {
                            b"rustglide:open" => push(Action::Open),
                            b"rustglide:quit" => push(Action::Quit),
                            _ => {}
                        }
                    }
                })
                .ok();
            true
        }
        Err(_) => {
            let Ok(s) = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)) else { return true };
            let msg: &[u8] = if quit { b"rustglide:quit" } else { b"rustglide:open" };
            let _ = s.send_to(msg, (Ipv4Addr::LOCALHOST, INSTANCE_PORT));
            false
        }
    }
}

/// Put the icon up (call once, before the settings window runs).
pub fn start() {
    imp::start();
}

/// Take the icon down (on quit).
pub fn stop() {
    imp::stop();
}

/// The icon, `n`x`n` RGBA: two screens side by side. `template`: black
/// on transparent (macOS menu bar tints it), faded while disconnected;
/// otherwise white screens on a tile, blue when connected, grey when not.
pub fn icon_rgba(n: u32, connected: bool, template: bool) -> Vec<u8> {
    const SS: u32 = 4; // supersampling per axis
    let f = n as f32;
    let mut out = vec![0u8; (n * n * 4) as usize];
    let tile = if connected { [37u8, 99, 235] } else { [120u8, 126, 136] };
    // Geometry in units of the icon size.
    let r = 0.22 * f;
    let screens = [(0.14, 0.27, 0.34, 0.33), (0.52, 0.27, 0.34, 0.33)];
    let stands = [(0.27, 0.62, 0.08, 0.09), (0.65, 0.62, 0.08, 0.09)];
    let bases = [(0.20, 0.70, 0.22, 0.05), (0.58, 0.70, 0.22, 0.05)];
    let inside = |x: f32, y: f32, (rx, ry, rw, rh): (f32, f32, f32, f32)| {
        x >= rx * f && x < (rx + rw) * f && y >= ry * f && y < (ry + rh) * f
    };
    let in_tile = |x: f32, y: f32| {
        let cx = x.clamp(r, f - r);
        let cy = y.clamp(r, f - r);
        (x - cx).powi(2) + (y - cy).powi(2) <= r * r
    };
    for py in 0..n {
        for px in 0..n {
            let (mut tile_cov, mut glyph_cov) = (0u32, 0u32);
            for sy in 0..SS {
                for sx in 0..SS {
                    let x = px as f32 + (sx as f32 + 0.5) / SS as f32;
                    let y = py as f32 + (sy as f32 + 0.5) / SS as f32;
                    let glyph = screens.iter().chain(&stands).chain(&bases).any(|&g| inside(x, y, g));
                    if template {
                        // The glyph alone, scaled up to fill the tile's place.
                        let (gx, gy) = (0.5 * f + (x - 0.5 * f) * 1.18, 0.5 * f + (y - 0.48 * f) * 1.18);
                        if screens.iter().chain(&stands).chain(&bases).any(|&g| inside(gx, gy, g)) {
                            glyph_cov += 1;
                        }
                        continue;
                    }
                    if in_tile(x, y) {
                        tile_cov += 1;
                        if glyph {
                            glyph_cov += 1;
                        }
                    }
                }
            }
            let total = (SS * SS) as f32;
            let i = ((py * n + px) * 4) as usize;
            if template {
                let a = glyph_cov as f32 / total * if connected { 1.0 } else { 0.45 };
                out[i..i + 4].copy_from_slice(&[0, 0, 0, (a * 255.0).round() as u8]);
            } else {
                let a = tile_cov as f32 / total;
                if a == 0.0 {
                    continue;
                }
                let g = glyph_cov as f32 / tile_cov.max(1) as f32;
                let mix = |c: u8| (c as f32 * (1.0 - g) + 255.0 * g).round() as u8;
                out[i..i + 4].copy_from_slice(&[mix(tile[0]), mix(tile[1]), mix(tile[2]), (a * 255.0).round() as u8]);
            }
        }
    }
    out
}

#[cfg(windows)]
use crate::tray_win as imp;
#[cfg(target_os = "macos")]
use crate::tray_mac as imp;
#[cfg(target_os = "linux")]
use crate::tray_linux as imp;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_dedups_and_drains() {
        push(Action::Open);
        push(Action::Open);
        push(Action::Home);
        assert_eq!(take(), vec![Action::Open, Action::Home]);
        assert!(take().is_empty());
    }

    #[test]
    fn icon_has_tile_and_glyph() {
        let n = 32;
        let px = |v: &[u8], x: u32, y: u32| v[((y * n + x) * 4) as usize..][..4].to_vec();
        let on = icon_rgba(n, true, false);
        assert_eq!(px(&on, 0, 0)[3], 0, "corner is transparent");
        assert_eq!(px(&on, 16, 2), vec![37, 99, 235, 255], "tile is blue");
        assert_eq!(px(&on, 8, 12), vec![255, 255, 255, 255], "left screen is white");
        let off = icon_rgba(n, false, false);
        assert_eq!(px(&off, 16, 2)[..3], [120, 126, 136]);
        let t = icon_rgba(n, true, true);
        assert!(t.chunks(4).any(|p| p[3] == 255) && t.chunks(4).all(|p| p[..3] == [0, 0, 0]));
        let tf = icon_rgba(n, false, true);
        assert!(tf.chunks(4).all(|p| p[3] <= 115));
    }

    /// Writes packaging/icons/rustglide.ico and rustglide.icns from
    /// `icon_rgba` (run after changing the drawing:
    /// `cargo test -- --ignored write_app_icons`).
    #[test]
    #[ignore = "regenerates the committed app icons"]
    fn write_app_icons() {
        let png = |n: u32| crate::pngfile::encode(n, n, crate::pngfile::Color::Rgba, &icon_rgba(n, true, false)).unwrap();
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("packaging").join("icons");
        std::fs::create_dir_all(&dir).unwrap();
        // ICO with PNG entries (Vista+).
        let sizes = [16u32, 20, 24, 32, 40, 48, 64, 256];
        let pngs: Vec<Vec<u8>> = sizes.iter().map(|&n| png(n)).collect();
        let mut ico = vec![0, 0, 1, 0, sizes.len() as u8, 0];
        let mut off = 6 + 16 * sizes.len() as u32;
        for (n, p) in sizes.iter().zip(&pngs) {
            let b = if *n >= 256 { 0 } else { *n as u8 };
            ico.extend_from_slice(&[b, b, 0, 0, 1, 0, 32, 0]);
            ico.extend_from_slice(&(p.len() as u32).to_le_bytes());
            ico.extend_from_slice(&off.to_le_bytes());
            off += p.len() as u32;
        }
        for p in &pngs {
            ico.extend_from_slice(p);
        }
        std::fs::write(dir.join("rustglide.ico"), ico).unwrap();
        // ICNS with PNG entries.
        let mut body = Vec::new();
        for (tag, n) in [(b"icp4", 16u32), (b"icp5", 32), (b"ic07", 128), (b"ic08", 256), (b"ic09", 512), (b"ic10", 1024)] {
            let p = png(n);
            body.extend_from_slice(tag);
            body.extend_from_slice(&(p.len() as u32 + 8).to_be_bytes());
            body.extend_from_slice(&p);
        }
        let mut icns = b"icns".to_vec();
        icns.extend_from_slice(&(body.len() as u32 + 8).to_be_bytes());
        icns.extend_from_slice(&body);
        std::fs::write(dir.join("rustglide.icns"), icns).unwrap();
    }

    /// Writes the Linux icons, packaging/icons/rustglide-<n>.png
    /// (`cargo test -- --ignored write_linux_icons`).
    #[test]
    #[ignore = "regenerates the committed app icons"]
    fn write_linux_icons() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("packaging").join("icons");
        for n in [48u32, 128, 256, 512] {
            let png = crate::pngfile::encode(n, n, crate::pngfile::Color::Rgba, &icon_rgba(n, true, false)).unwrap();
            std::fs::write(dir.join(format!("rustglide-{n}.png")), png).unwrap();
        }
    }

    #[test]
    fn status_line_is_first_and_follows_state() {
        set_state("Connected to 192.168.50.1", true);
        assert_eq!(MENU[0].label(), "Connected to 192.168.50.1");
        assert_eq!(tip(), "Rustglide · Connected to 192.168.50.1");
    }
}
