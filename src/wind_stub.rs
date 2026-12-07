//! Linux: no windows (Rustglide runs on Windows and macOS); just enough
//! for the window kit to build, so the UI can be rendered in tests.
#![allow(dead_code)]
use super::*;

pub fn current_mods() -> Mods {
    Mods::default()
}
pub fn meta_down() -> bool {
    false
}
pub fn invalidate(_: Hwnd) {}
pub fn close(_: Hwnd) {}
pub fn scale(_: Hwnd) -> f32 {
    1.0
}
pub fn retime(_: Hwnd, _: u64) {}
pub fn run_window(_: WindowSpec, _: &mut dyn Driver) -> anyhow::Result<()> {
    anyhow::bail!("no windows on this platform")
}
pub fn resize(_: Hwnd, _: u32, _: u32) {}
