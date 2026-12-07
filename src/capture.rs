//! Display enumeration helpers the macOS window backend shares (from
//! Rustshot's capture module).
#![allow(dead_code)]

#[derive(Debug, Clone)]
pub struct MonInfo {
    /// Physical position in virtual-screen coordinates.
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub scale: f32,
    pub primary: bool,
}

impl MonInfo {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.x + self.w as i32 && y >= self.y && y < self.y + self.h as i32
    }
}

/// A rectangle in pixels: x, y, w, h.
pub type IRect = (i32, i32, u32, u32);

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub mod pts {
    use super::IRect;

    /// The backing factor for displays of these pixels-per-point scales:
    /// the largest (finite, positive) one, at least 1.
    pub fn factor(scales: &[f64]) -> f64 {
        scales.iter().copied().filter(|s| s.is_finite() && *s > 0.0).fold(1.0, f64::max)
    }

    /// Pixels per point of a display mode `px_w` pixels wide that is
    /// `pt_w` points wide (1 when unknown).
    pub fn mode_scale(px_w: usize, pt_w: usize) -> f64 {
        if px_w > 0 && pt_w > 0 { px_w as f64 / pt_w as f64 } else { 1.0 }
    }

    fn k_of(k: f64) -> f64 {
        if k.is_finite() && k > 0.0 { k } else { 1.0 }
    }

    /// A coordinate in points → pixels.
    pub fn px(v: f64, k: f64) -> i32 {
        (v * k_of(k)).round() as i32
    }

    /// A coordinate in pixels → points.
    pub fn pt(v: i32, k: f64) -> f64 {
        f64::from(v) / k_of(k)
    }

    /// A rect in points (x, y, w, h) → pixels; the edges are rounded (so
    /// rects that touch in points touch in pixels).
    pub fn rect_px((x, y, w, h): (f64, f64, f64, f64), k: f64) -> IRect {
        let (x0, y0, x1, y1) = (px(x, k), px(y, k), px(x + w.max(0.0), k), px(y + h.max(0.0), k));
        (x0, y0, (x1 - x0).max(0) as u32, (y1 - y0).max(0) as u32)
    }

    /// A rect in pixels → points (exact).
    pub fn rect_pt(r: IRect, k: f64) -> (f64, f64, f64, f64) {
        (pt(r.0, k), pt(r.1, k), f64::from(r.2) / k_of(k), f64::from(r.3) / k_of(k))
    }

    /// A rect in pixels → whole points (edges rounded).
    pub fn rect_pt_i(r: IRect, k: f64) -> IRect {
        let k = k_of(k);
        let e = |v: i64| (v as f64 / k).round() as i32;
        let (x0, y0) = (e(i64::from(r.0)), e(i64::from(r.1)));
        let (x1, y1) = (e(i64::from(r.0) + i64::from(r.2)), e(i64::from(r.1) + i64::from(r.3)));
        (x0, y0, (x1 - x0).max(0) as u32, (y1 - y0).max(0) as u32)
    }
}

#[cfg(target_os = "macos")]
#[path = "capture_macos.rs"]
mod imp;
#[cfg(target_os = "macos")]
pub use imp::*;
