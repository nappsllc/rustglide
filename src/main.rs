//! SmoothKVM: one keyboard and mouse across Windows and macOS machines.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[macro_use]
mod i18n;

// Platform-neutral core (tested everywhere).
mod app;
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
#[cfg(target_os = "macos")]
mod plat_mac;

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

#[cfg(any(windows, target_os = "macos"))]
fn main() {
    #[cfg(windows)]
    plat_win::dpi_aware();
    let cfg = config::Config::load();
    #[cfg(target_os = "macos")]
    if !plat_mac::trusted(false) {
        plat_mac::trusted(true);
    }
    let rt = app::Runtime::start(cfg);
    if let Err(e) = gui::run(rt.clone()) {
        eprintln!("smoothkvm: {e:#}");
    }
    // Leaving: never strand the pointer on another computer.
    rt.engine.lock().unwrap().go_home(None);
    std::process::exit(0);
}

#[cfg(not(any(windows, target_os = "macos")))]
fn main() {
    eprintln!("SmoothKVM runs on Windows and macOS.");
}
