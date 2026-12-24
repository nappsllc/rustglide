//! Rustglide: one keyboard and mouse across Windows, macOS and Linux machines.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[macro_use]
mod i18n;

// Platform-neutral core (tested everywhere).
mod app;
mod clipdata;
mod config;
mod crypto;
mod engine;
mod hub;
mod keys;
mod layout;
mod net;
mod netif;
mod proto;

#[cfg(windows)]
mod plat_win;
#[cfg(windows)]
mod camera_win;
#[cfg(target_os = "macos")]
mod plat_mac;
#[cfg(target_os = "linux")]
mod clip_linux;
#[cfg(target_os = "linux")]
mod dbus;
#[cfg(target_os = "linux")]
mod plat_linux;
#[cfg(target_os = "linux")]
mod portal;
#[cfg(target_os = "linux")]
mod sni;
#[cfg(target_os = "linux")]
mod wl;
#[cfg(target_os = "linux")]
mod wl_input;
#[cfg(target_os = "linux")]
mod x11;
#[cfg(target_os = "linux")]
mod x11_input;

// The window kit lifted from Rustshot, and the platform layers.
mod anim;
#[cfg(target_os = "macos")]
mod capture;
mod chan;
mod chrome;
mod clip;
mod deflate;
mod fonts;
mod icon_path;
mod keymap;
#[cfg(target_os = "macos")]
mod macos_objc;
mod objects;
mod perf;
mod pixbuf;
mod pngfile;
mod raster;
mod scale;
mod sort;
mod text;
mod theme;
mod ui;
mod uifb;
mod uisize;
mod uitext;
mod wind;
mod gui;
mod tray;
#[cfg(windows)]
mod tray_win;
#[cfg(target_os = "macos")]
mod tray_mac;
#[cfg(target_os = "linux")]
mod tray_linux;

fn main() {
    #[cfg(windows)]
    plat_win::dpi_aware();
    // Camera setup (elevated) and test: no window, no single-instance check.
    #[cfg(windows)]
    {
        let args: Vec<String> = std::env::args().collect();
        if let Some(i) = args.iter().position(|a| a == "--camera-setup") {
            let install = args.get(i + 1).map(|s| s.as_str()) != Some("remove");
            std::process::exit(camera_win::setup_elevated(install));
        }
        if args.iter().any(|a| a == "--camera-test") {
            std::process::exit(camera_win::test());
        }
    }
    // Already running (maybe hidden in the tray): show that one instead.
    if !tray::first_instance() {
        std::process::exit(0);
    }
    let hidden = std::env::args().any(|a| a == "--hidden");
    let cfg = config::Config::load();
    #[cfg(target_os = "macos")]
    if !plat_mac::trusted(false) {
        plat_mac::trusted(true);
    }
    let rt = app::Runtime::start(cfg);
    tray::start();
    if let Err(e) = gui::run(rt.clone(), hidden) {
        eprintln!("rustglide: {e:#}");
    }
    tray::stop();
    // Leaving: never strand the pointer on another computer.
    rt.engine.lock().unwrap().go_home(None);
    std::process::exit(0);
}
