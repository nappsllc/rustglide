//! UI strings the baked Inter subset has no glyphs for (anything outside
//! ASCII and a few UI symbols: accented Latin, Greek, Cyrillic, CJK,
//! Arabic, Hebrew, Thai, Devanagari...) go through the OS text stack
//! ([`crate::text::UiFace`]: GDI + Uniscribe on Windows, with its font
//! linking, shaping and bidi; CoreText on macOS; on Linux the
//! fontconfig-chosen font for each character, through ab_glyph, with a
//! simplified bidi and no shaping: Arabic letters draw in their isolated
//! forms and Indic / Thai marks unordered). A whole string goes one way,
//! so it is shaped and ordered as a unit.
//!
//! The OS face is sized to the baked font's em and its baseline put on
//! the baked font's, so a fallback label lines up with its neighbours.
//! Widths and rasterised coverage are cached per (string, size,
//! direction): the UI redraws the same labels every frame, and a hit
//! costs a hash lookup and the blend.

use crate::fonts::UiFont;
use crate::objects::Pt;
use crate::text::{UiFace, UI_EM_RATIO};
use std::sync::{Mutex, OnceLock};

/// Whether `s` needs the OS text stack (a character the baked font lacks).
/// Bidi format characters do not count: they draw nothing (the baked
/// font skips them; the OS stacks order by them).
pub fn needed(font: &UiFont, s: &str) -> bool {
    !s.is_ascii() && s.chars().any(|c| !c.is_control() && !crate::text::is_bidi_control(c) && !font.has_glyph(c))
}

/// One cached raster: coverage `a` (`w` wide, 0..=255) with its top-left
/// at (`x0`, `y0`) from the string's rounded top-left.
struct Run {
    x0: i32,
    y0: i32,
    w: usize,
    a: Vec<u8>,
}

/// One cached string at one size and direction: its width, and its
/// raster once drawn.
struct Entry {
    s: String,
    px: u32,
    rtl: bool,
    w: f32,
    run: Option<Run>,
    /// Last use (measured or drawn): eviction keeps the recent ones.
    used: u64,
}

impl Entry {
    /// What it holds, roughly (the byte bound).
    fn bytes(&self) -> usize {
        64 + self.s.len() + self.run.as_ref().map_or(0, |r| r.a.len())
    }
}

/// Least recently used out: a hash of (string, size, direction) → its
/// entry; a hash shared by two keys keeps the latest.
#[derive(Default)]
struct Cache {
    entries: Vec<Entry>,
    index: std::collections::HashMap<u64, usize>,
    bytes: usize,
    tick: u64,
    /// [`crate::text::font_generation`] of what is kept: when it moves (a
    /// font text lacked has been found), all of it is drawn again.
    fonts: u64,
}

fn key_hash(s: &str, px: f32, rtl: bool) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (s, px.to_bits(), rtl).hash(&mut h);
    h.finish()
}

impl Cache {
    /// The entry for the key, marked used now.
    fn find(&mut self, s: &str, px: f32, rtl: bool) -> Option<&mut Entry> {
        self.tick += 1;
        let tick = self.tick;
        let &i = self.index.get(&key_hash(s, px, rtl))?;
        let e = &mut self.entries[i];
        if e.s != s || e.px != px.to_bits() || e.rtl != rtl {
            return None;
        }
        e.used = tick;
        Some(e)
    }

    fn insert(&mut self, mut e: Entry) {
        self.tick += 1;
        e.used = self.tick;
        let h = key_hash(&e.s, f32::from_bits(e.px), e.rtl);
        self.bytes += e.bytes();
        match self.index.get(&h) {
            Some(&i) => {
                self.bytes -= self.entries[i].bytes();
                self.entries[i] = e;
            }
            None => {
                self.index.insert(h, self.entries.len());
                self.entries.push(e);
            }
        }
        if self.entries.len() > MAX_ENTRIES || self.bytes > MAX_BYTES {
            self.evict();
        }
    }

    /// Keep the more recently used half.
    fn evict(&mut self) {
        let mut v = std::mem::take(&mut self.entries);
        v.sort_unstable_by_key(|e| std::cmp::Reverse(e.used));
        let mut bytes = 0;
        let keep = v.iter().take(v.len() / 2).take_while(|e| {
            bytes += e.bytes();
            bytes <= MAX_BYTES / 2
        }).count();
        v.truncate(keep);
        self.index = v.iter().enumerate().map(|(i, e)| (key_hash(&e.s, f32::from_bits(e.px), e.rtl), i)).collect();
        self.bytes = v.iter().map(Entry::bytes).sum();
        self.entries = v;
    }

    /// The raster to set for an entry that has its width.
    fn set_run(&mut self, s: &str, px: f32, rtl: bool, r: Run) {
        let n = r.a.len();
        if let Some(e) = self.find(s, px, rtl) {
            e.run = Some(r);
            self.bytes += n;
            if self.bytes > MAX_BYTES {
                self.evict();
            }
        }
    }
}

/// Kept entries: at most this many, holding at most this many bytes
/// (strings and rasters).
const MAX_ENTRIES: usize = 4096;
const MAX_BYTES: usize = 8 << 20;

fn cache() -> std::sync::MutexGuard<'static, Cache> {
    static C: OnceLock<Mutex<Cache>> = OnceLock::new();
    let mut c = C.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    let g = crate::text::font_generation();
    if c.fonts != g {
        c.entries.clear();
        c.index.clear();
        c.bytes = 0;
        c.fonts = g;
    }
    c
}

/// The OS font size whose em is the baked font's at `px`.
fn os_px(font: &UiFont, px: f32) -> f32 {
    font.em(px) * UI_EM_RATIO
}

fn face(rtl: bool) -> &'static UiFace {
    static F: [OnceLock<UiFace>; 2] = [OnceLock::new(), OnceLock::new()];
    F[rtl as usize].get_or_init(|| UiFace::new(rtl))
}

/// Advance width of `s` at the baked font's `px`.
pub fn width(font: &UiFont, s: &str, px: f32) -> f32 {
    let rtl = crate::i18n::is_rtl();
    if let Some(e) = cache().find(s, px, rtl) {
        return e.w;
    }
    let w = face(rtl).width(s, os_px(font, px));
    cache().insert(Entry { s: s.to_string(), px: px.to_bits(), rtl, w, run: None, used: 0 });
    w
}

/// Draw `s` with its top-left at (x, y) as the baked font would place it:
/// `f(x, y, coverage)` per pixel. Returns the advance width.
pub fn draw(font: &UiFont, s: &str, px: f32, x: f32, y: f32, f: &mut dyn FnMut(i32, i32, f32)) -> f32 {
    let rtl = crate::i18n::is_rtl();
    let w = width(font, s, px);
    let (ox, oy) = (x.round() as i32, y.round() as i32);
    {
        let mut c = cache();
        if let Some(r) = c.find(s, px, rtl).and_then(|e| e.run.as_ref()) {
            blit(r, ox, oy, f);
            return w;
        }
    }
    let r = raster(font, s, px, rtl, w);
    blit(&r, ox, oy, f);
    cache().set_run(s, px, rtl, r);
    w
}

fn blit(r: &Run, ox: i32, oy: i32, f: &mut dyn FnMut(i32, i32, f32)) {
    for (i, &v) in r.a.iter().enumerate() {
        if v > 0 {
            f(ox + r.x0 + (i % r.w) as i32, oy + r.y0 + (i / r.w) as i32, v as f32 / 255.0);
        }
    }
}

/// `s` rasterised by the OS face, its top-left at the origin, its
/// baseline on the baked font's.
fn raster(font: &UiFont, s: &str, px: f32, rtl: bool, w: f32) -> Run {
    let face = face(rtl);
    let opx = os_px(font, px);
    let (asc, desc) = face.metrics(opx);
    let top = (font.ascent(px) - asc).round();
    let pad = (opx / 3.0).ceil() as i32 + 3;
    let (x0, y0) = (-pad, top as i32 - pad);
    let (x1, y1) = (w.ceil() as i32 + pad, (top + asc + desc).ceil() as i32 + pad);
    let (cw, ch) = ((x1 - x0).max(1) as usize, (y1 - y0).max(1) as usize);
    let mut a = vec![0u8; cw * ch];
    face.draw(s, opx, Pt::new(0.0, top), (x0, y0, x1, y1), &mut |x, y, cov| {
        if x >= x0 && y >= y0 && x < x1 && y < y1 && cov > 0.0 {
            let i = (y - y0) as usize * cw + (x - x0) as usize;
            a[i] = a[i].max((cov.min(1.0) * 255.0).round() as u8);
        }
    });
    // Trim the empty margins.
    let rows: Vec<usize> = (0..ch).filter(|&r| a[r * cw..(r + 1) * cw].iter().any(|&v| v > 0)).collect();
    let cols: Vec<usize> = (0..cw).filter(|&c| (0..ch).any(|r| a[r * cw + c] > 0)).collect();
    let (Some(&r0), Some(&r1), Some(&c0), Some(&c1)) = (rows.first(), rows.last(), cols.first(), cols.last()) else {
        return Run { x0: 0, y0: 0, w: 1, a: Vec::new() };
    };
    let (tw, th) = (c1 - c0 + 1, r1 - r0 + 1);
    let mut t = Vec::with_capacity(tw * th);
    for r in r0..=r1 {
        t.extend_from_slice(&a[r * cw + c0..r * cw + c1 + 1]);
    }
    Run { x0: x0 + c0 as i32, y0: y0 + r0 as i32, w: tw, a: t }
}

