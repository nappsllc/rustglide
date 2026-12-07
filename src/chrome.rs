//! Chrome styling shared with the window control kit (from Rustshot's editor/chrome.rs).
#![allow(dead_code)]
use crate::icon_path::draw_icon;
use crate::objects::FRect;
use crate::theme::{Theme, SHADOW};
use crate::uifb::{text_height, text_width, Fb, C4};
use crate::fonts::UiFont;

/// Tokens, DPI scale and UI font: what every chrome call needs.
pub struct Ui<'a> {
    pub th: &'a Theme,
    pub s: f32,
    pub font: Option<&'a UiFont>,
}

impl Ui<'_> {
    pub(crate) fn px(&self, v: f32) -> f32 {
        v * self.s
    }

    /// A crisp "1 px" line at this scale.
    fn line(&self) -> f32 {
        self.s.round().max(1.0)
    }

    /// A crisp 1 px line (for sibling chrome modules).
    pub(crate) fn line_px(&self) -> f32 {
        self.line()
    }
}

pub const ALL_LAYERS: [usize; 4] = [0, 1, 2, 3];
pub const SMALL_LAYERS: [usize; 2] = [0, 2];

pub(crate) fn round(r: FRect) -> FRect {
    FRect { x: r.x.round(), y: r.y.round(), w: r.w.round(), h: r.h.round() }
}

pub(crate) fn fill(f: &mut Fb, r: FRect, radius: f32, c: C4) {
    f.fill_rounded(r.x as i32, r.y as i32, r.w as i32, r.h as i32, radius, c);
}

/// Inner 1 px ring along the edge of `r`.
pub(crate) fn ring(f: &mut Fb, ui: &Ui, r: FRect, radius: f32, c: C4) {
    let lw = ui.line();
    let inset = FRect { x: r.x + lw / 2.0, y: r.y + lw / 2.0, w: r.w - lw, h: r.h - lw };
    f.stroke_rounded(inset, radius - lw / 2.0, lw, c);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn panel(f: &mut Fb, ui: &Ui, r: FRect, radius: f32, layers: &[usize], bg: C4, border: C4, k: f32) {
    let r = round(r);
    let rad = ui.px(radius);
    for &i in layers.iter().rev() {
        let (dy, sp) = (ui.px(SHADOW[i].0), ui.px(SHADOW[i].1));
        let sr = FRect { x: r.x - sp, y: r.y + dy - sp, w: r.w + 2.0 * sp, h: r.h + 2.0 * sp };
        fill(f, round(sr), rad + sp, ui.th.shadow[i].fade(k));
    }
    fill(f, r, rad, bg.fade(k));
    ring(f, ui, r, rad, border.fade(k));
}

/// Shadow layers (SHADOW indices) + surface fill + 1 px inner border.
pub fn surface(f: &mut Fb, ui: &Ui, r: FRect, radius: f32, layers: &[usize], k: f32) {
    #[cfg(test)]
    crate::ui::preview::note_cover(Some(r));
    panel(f, ui, r, radius, layers, ui.th.surface, ui.th.border, k);
}

/// Draw `s` vertically centred on `cy`; returns the advance width.
pub(crate) fn text(f: &mut Fb, ui: &Ui, size: f32, s: &str, x: f32, cy: f32, c: C4) -> f32 {
    let Some(font) = ui.font else { return 0.0 };
    let _p = crate::perf::span(crate::perf::K::Text);
    let px = ui.px(size);
    f.draw_text(font, px, s, x, cy - text_height(font, px) / 2.0, c)
}

pub(crate) fn tw(ui: &Ui, size: f32, s: &str) -> f32 {
    ui.font.map(|f| text_width(f, ui.px(size), s)).unwrap_or(0.0)
}


#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToastKind {
    Info,
    Success,
    Error,
}

/// The toast panel at opacity `k` (it rises 4 px while fading in).
fn toast_rect(ui: &Ui, msg: &str, area: FRect, k: f32) -> FRect {
    let (h, isz, gap, lpad) = (ui.px(36.0), ui.px(16.0), ui.px(8.0), ui.px(10.0));
    let w = (lpad + isz + gap + tw(ui, 12.0, msg) + ui.px(14.0)).min(area.w - ui.px(24.0));
    let rise = ui.px(4.0) * (1.0 - k);
    FRect { x: area.x + (area.w - w) / 2.0, y: area.y1() - ui.px(28.0) - h + rise, w, h }
}

/// Where the toast's panel is for `msg` in `area` at opacity `k`.
pub fn toast_panel(ui: &Ui, msg: &str, area: FRect, k: f32) -> FRect {
    toast_rect(ui, msg, area, k)
}

/// The toast panel's (w, h) for `msg`, uncapped (the post-capture notice
/// window is sized to it).
pub fn toast_size(ui: &Ui, msg: &str) -> (f32, f32) {
    let r = toast_rect(ui, msg, FRect { x: 0.0, y: 0.0, w: f32::MAX, h: 0.0 }, 1.0);
    (r.w, r.h)
}

/// Bottom-centre notice; `k` drives both fade and the 4 px rise.
pub fn toast(f: &mut Fb, ui: &Ui, msg: &str, kind: ToastKind, area: FRect, k: f32) {
    let th = ui.th;
    let (icon, color) = match kind {
        ToastKind::Info => ("info", th.accent),
        ToastKind::Success => ("okc", th.success),
        ToastKind::Error => ("alert", th.error),
    };
    let (h, isz, gap, lpad) = (ui.px(36.0), ui.px(16.0), ui.px(8.0), ui.px(10.0));
    let r = toast_rect(ui, msg, area, k);
    surface(f, ui, r, 12.0, &ALL_LAYERS, k);
    let cy = r.y + h / 2.0;
    draw_icon(f, icon, r.x + lpad, cy - isz / 2.0, isz, color.fade(k));
    text(f, ui, 12.0, msg, r.x + lpad + isz + gap, cy, th.text.fade(k));
}

pub const BTN: f32 = 32.0;
