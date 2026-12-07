//! Annotation text (user-typed, any script): measured and rasterised by the
//! OS text stack so shaping and font fallback come for free: GDI on Windows
//! (`text_win.rs`), CoreText on macOS (`text_macos.rs`); Linux rasterises a
//! system font with ab_glyph (`text_linux.rs`). `px` is the line's
//! ascent-to-descent height, as before.
//!
//! Lines are split on `\n`, stacked `line_height` apart from `top`, and each
//! line starts at `top.x` (moved right by the alignment, [`Align`]).
//! Coverage is blended with the object color by [`Surf::blend_px`] once
//! per pixel through one [`Mask`] for the whole text; the backend only
//! produces grayscale coverage.
//!
//! A [`TextFmt`] styles a whole text: the family, bold and italic pick
//! the face (GDI weight / italic, CoreText traits; Linux a bold / italic
//! file, synthesized when there is none: emboldened by a second pass at an
//! offset, sheared 12 degrees), underline and strikethrough are GDI's own
//! on Windows and lines drawn here elsewhere.

use crate::objects::Pt;
use crate::raster::{Blend, Mask, Surf};
use crate::uifb::C4;

#[cfg(windows)]
#[path = "text_win.rs"]
mod imp;
#[cfg(target_os = "linux")]
#[path = "text_linux.rs"]
mod imp;
#[cfg(target_os = "macos")]
#[path = "text_macos.rs"]
mod imp;

/// A text's face family: the OS UI font, a serif, a monospace (Windows:
/// Segoe UI / Georgia / Consolas; macOS: Helvetica / Times / Menlo;
/// Linux: DejaVu Sans / Serif / Sans Mono or what fontconfig matches).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Family {
    #[default]
    Sans,
    Serif,
    Mono,
}

impl Family {
    pub const ALL: [Family; 3] = [Family::Sans, Family::Serif, Family::Mono];

    /// The annotations.json / config name.
    pub fn id(self) -> &'static str {
        match self {
            Family::Sans => "sans",
            Family::Serif => "serif",
            Family::Mono => "mono",
        }
    }

    pub fn from_id(s: &str) -> Option<Family> {
        Family::ALL.into_iter().find(|f| f.id() == s)
    }

    /// The font dropdown's name for it (the face this OS draws).
    pub fn label(self) -> &'static str {
        imp::family_label(self)
    }
}

/// How the lines of a multi-line text line up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
}

impl Align {
    pub const ALL: [Align; 3] = [Align::Left, Align::Center, Align::Right];

    pub fn id(self) -> &'static str {
        match self {
            Align::Left => "left",
            Align::Center => "center",
            Align::Right => "right",
        }
    }

    pub fn from_id(s: &str) -> Option<Align> {
        Align::ALL.into_iter().find(|a| a.id() == s)
    }
}

/// One style for a whole text or callout (no rich runs): the family,
/// bold, italic, underline, strikethrough and (text only) the alignment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct TextFmt {
    pub family: Family,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub align: Align,
}

impl TextFmt {
    /// Plain: what every text was before formatting (and what a file
    /// without the fields reads as).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_plain(&self) -> bool {
        *self == TextFmt::default()
    }

    /// The style words (`bold,italic,underline,strike`, those set, in
    /// that order; empty when none): `tool_text_style` in the config.
    pub fn style_id(&self) -> String {
        let mut v = Vec::new();
        for (on, w) in [(self.bold, "bold"), (self.italic, "italic"), (self.underline, "underline"), (self.strike, "strike")] {
            if on {
                v.push(w);
            }
        }
        v.join(",")
    }

    /// `self` with the style words of `s` (commas or spaces between
    /// them; unknown words ignored); the family and alignment kept.
    pub fn with_style(self, s: &str) -> TextFmt {
        let mut f = TextFmt { bold: false, italic: false, underline: false, strike: false, ..self };
        for w in s.split([',', ' ']).map(str::trim) {
            match w {
                "bold" => f.bold = true,
                "italic" => f.italic = true,
                "underline" => f.underline = true,
                "strike" | "strikethrough" => f.strike = true,
                _ => {}
            }
        }
        f
    }

    /// A small number naming the style (raster and wrap caches).
    pub fn key(&self) -> u32 {
        self.family as u32
            | (self.bold as u32) << 2
            | (self.italic as u32) << 3
            | (self.underline as u32) << 4
            | (self.strike as u32) << 5
            | (self.align as u32) << 6
    }
}

/// Vertical metrics of one line at a pixel size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineMetrics {
    /// Baseline below the line top.
    pub ascent: f32,
    /// Below the baseline (positive).
    pub descent: f32,
    /// Distance between consecutive line tops.
    pub line_height: f32,
}

/// The annotation font in one style ([`TextFmt`]). Cheap to clone.
#[derive(Clone)]
pub struct AnnotFont {
    face: imp::Face,
    /// The weight when not bold (400 regular, 600 the callout's semibold).
    base: u16,
    fmt: TextFmt,
}

impl AnnotFont {
    /// The platform font; `None` when none is available (text objects then
    /// draw nothing).
    pub fn load() -> Option<Self> {
        imp::Face::load().map(|face| AnnotFont { face, base: 400, fmt: TextFmt::default() })
    }

    fn with(&self, base: u16, fmt: TextFmt) -> Self {
        let weight = if fmt.bold { base.max(700) } else { base };
        let face = imp::Face::new(fmt.family, weight, fmt.italic, fmt.underline, fmt.strike);
        AnnotFont { face, base, fmt }
    }

    /// The same font at semibold where the OS has it (GDI FW_SEMIBOLD,
    /// Helvetica Neue Medium on macOS; Linux keeps its regular face);
    /// bold stays bold.
    pub fn semibold(&self) -> Self {
        self.with(self.base.max(600), self.fmt)
    }

    /// This font in style `fmt` (its family, bold, italic, underline,
    /// strikethrough and alignment).
    pub fn styled(&self, fmt: TextFmt) -> Self {
        if fmt == self.fmt {
            return self.clone();
        }
        self.with(self.base, fmt)
    }

    /// The style this font draws.
    #[allow(dead_code)]
    pub fn fmt(&self) -> TextFmt {
        self.fmt
    }

    /// A number naming the face and style (raster caches).
    pub fn key(&self) -> u32 {
        self.fmt.key() | (self.base as u32) << 16
    }

    pub fn metrics(&self, px: f32) -> LineMetrics {
        let (ascent, descent, gap) = self.face.metrics(px);
        LineMetrics { ascent, descent, line_height: (ascent + descent + gap).max(px * 1.1) }
    }

    /// Advance width of one line (no `\n`); caret offsets measure prefixes.
    pub fn line_width(&self, line: &str, px: f32) -> f32 {
        if line.is_empty() { 0.0 } else { self.face.width(line, px) }
    }

    /// Where the caret before byte `idx` of `line` goes, from the line's
    /// left. Windows asks Uniscribe (`ScriptStringCPtoX`), so the caret
    /// sits where the character is drawn in right-to-left text (Arabic,
    /// Hebrew) and mixed runs. Linux (ab_glyph lays glyphs out left to
    /// right in logical order) and macOS take the prefix's width: right for
    /// left-to-right text, approximate for right-to-left text on macOS
    /// (CoreText reorders it when drawing).
    pub fn caret_x(&self, line: &str, idx: usize, px: f32) -> f32 {
        let idx = idx.min(line.len());
        #[cfg(windows)]
        if let Some(x) = self.face.caret_x(line, idx, px) {
            return x;
        }
        self.line_width(line.get(..idx).unwrap_or(""), px)
    }

    /// Where a line `line_w` wide starts in a text `w` wide, as aligned
    /// (whole pixels).
    pub fn line_x(&self, w: f32, line_w: f32) -> f32 {
        match self.fmt.align {
            Align::Left => 0.0,
            Align::Center => ((w - line_w) / 2.0).round(),
            Align::Right => (w - line_w).round(),
        }
    }

    /// The caret before byte `idx` of a (multi-line) `text`: its top-left
    /// from the text's top-left, the lines aligned.
    pub fn caret_at(&self, text: &str, idx: usize, px: f32) -> Pt {
        let (w, _, m) = self.measure(text, px);
        let idx = idx.min(text.len());
        let mut start = 0;
        for (row, line) in text.split('\n').enumerate() {
            let end = start + line.len();
            if idx <= end {
                let x = self.line_x(w, self.line_width(line, px)) + self.caret_x(line, idx - start, px);
                return Pt::new(x, row as f32 * m.line_height);
            }
            start = end + 1;
        }
        Pt::new(0.0, 0.0)
    }

    /// Widest line and total height of `text`, with the line metrics.
    pub fn measure(&self, text: &str, px: f32) -> (f32, f32, LineMetrics) {
        let m = self.metrics(px);
        let (mut w, mut n) = (0.0f32, 0);
        for line in text.split('\n') {
            w = w.max(self.line_width(line, px));
            n += 1;
        }
        (w, m.line_height * n as f32, m)
    }

    /// Each line's glyphs and its underline / strikethrough (where the
    /// backend does not draw them) as `f(x, y, coverage)`, the text's
    /// top-left at `top`, clipped to `clip`.
    fn draw_lines(&self, text: &str, px: f32, top: Pt, clip: (i32, i32, i32, i32), f: &mut dyn FnMut(i32, i32, f32)) {
        let (w, _, m) = self.measure(text, px);
        let deco = !imp::NATIVE_DECO && (self.fmt.underline || self.fmt.strike);
        let t = (px / 14.0).round().max(1.0) as i32;
        let mut y = top.y;
        for line in text.split('\n') {
            if !line.trim().is_empty() {
                let lw = self.line_width(line, px);
                let x = top.x + self.line_x(w, lw);
                self.face.draw(line, px, Pt::new(x, y), m.ascent, clip, f);
                if deco {
                    let base = y + m.ascent;
                    let mut bar = |y0: f32| {
                        let (x0, x1) = (x.round() as i32, (x + lw).round() as i32);
                        let y0 = y0.round() as i32;
                        for yy in y0.max(clip.1)..(y0 + t).min(clip.3) {
                            for xx in x0.max(clip.0)..x1.min(clip.2) {
                                f(xx, yy, 1.0);
                            }
                        }
                    };
                    if self.fmt.underline {
                        bar(base + (m.descent * 0.35).max(1.0));
                    }
                    if self.fmt.strike {
                        bar(base - m.ascent * 0.32 - t as f32 / 2.0);
                    }
                }
            }
            y += m.line_height;
        }
    }

    /// `text`'s coverage drawn with its top-left at the origin (its own
    /// box, unclipped): what [`TextCov::blend`] draws anywhere at a whole
    /// pixel offset, so a text drawn again and again is rasterised once.
    pub fn coverage(&self, text: &str, px: f32) -> TextCov {
        let (w, h, _) = self.measure(text, px);
        let pad = (px / 3.0).ceil() + 3.0;
        let (x0, y0) = (-pad as i32, -pad as i32);
        let (x1, y1) = ((w + pad).ceil() as i32, (h + pad).ceil() as i32);
        let (cw, ch) = ((x1 - x0).max(0) as usize, (y1 - y0).max(0) as usize);
        let mut a = vec![0u8; cw * ch];
        self.draw_lines(text, px, Pt::new(0.0, 0.0), (x0, y0, x1, y1), &mut |x, y, cov| {
            if x >= x0 && y >= y0 && x < x1 && y < y1 && cov > 0.0 {
                let i = (y - y0) as usize * cw + (x - x0) as usize;
                let v = (cov.min(1.0) * 255.0).round() as u8;
                if v > a[i] {
                    a[i] = v;
                }
            }
        });
        TextCov { x0, y0, w: cw, h: ch, a }
    }

    /// Draw `text` with its top-left at `top`, clipped to the surface.
    pub fn render(&self, sf: &mut Surf, text: &str, px: f32, top: Pt, color: C4) {
        let (w, h, _) = self.measure(text, px);
        // One mask for every glyph of every line (max coverage), blended
        // once: touching or overlapping glyphs of a translucent color do
        // not darken where they meet. The pad covers overhang past the
        // advance box (as the backends' own pad does).
        let pad = (px / 3.0).ceil() + 3.0;
        let mut mask = Mask::new(
            sf,
            (top.x - pad).floor() as i32,
            (top.y - pad).floor() as i32,
            (top.x + w + pad).ceil() as i32,
            (top.y + h + pad).ceil() as i32,
        );
        let clip = sf.bounds();
        self.draw_lines(text, px, top, clip, &mut |x, y, cov| mask.put(x, y, cov));
        mask.blend(sf, color, Blend::Normal);
    }
}

/// A text's coverage at the origin ([`AnnotFont::coverage`]).
#[derive(Clone, Debug, PartialEq)]
pub struct TextCov {
    pub x0: i32,
    pub y0: i32,
    pub w: usize,
    pub h: usize,
    pub a: Vec<u8>,
}

impl TextCov {
    /// Blend `color` through the coverage with the text's top-left at
    /// `at`, once per pixel, clipped to the surface.
    pub fn blend(&self, sf: &mut Surf, at: (i32, i32), color: C4) {
        let (ox, oy) = (self.x0 + at.0, self.y0 + at.1);
        let mut mask = Mask::new(sf, ox, oy, ox + self.w as i32, oy + self.h as i32);
        for (r, row) in self.a.chunks_exact(self.w.max(1)).enumerate() {
            for (i, &v) in row.iter().enumerate() {
                if v > 0 {
                    mask.put(ox + i as i32, oy + r as i32, v as f32 / 255.0);
                }
            }
        }
        mask.blend(sf, color, Blend::Normal);
    }
}

/// The OS face for UI strings the baked font cannot draw (`uitext.rs`):
/// the Sans family at medium weight, laying lines out right to left when
/// the UI language is.
/// Bumped when a font UI text lacked has been found (Linux looks them up
/// in the background): text cached before it is drawn again.
pub fn font_generation() -> u64 {
    #[cfg(target_os = "linux")]
    return imp::font_generation();
    #[cfg(not(target_os = "linux"))]
    0
}

/// Start looking up the fonts `s`'s characters need (Linux: in the
/// background; elsewhere the OS links fonts itself).
pub fn prefetch_fonts(_s: &str) {
    #[cfg(target_os = "linux")]
    imp::prefetch(_s);
}

/// Wait for the lookups [`prefetch_fonts`] started (tests).
#[cfg(test)]
pub fn wait_fonts() {
    #[cfg(target_os = "linux")]
    imp::wait_fallbacks();
}

pub struct UiFace(imp::Face);

/// The OS font's line height per em (UI text asks for the baked font's em).
pub const UI_EM_RATIO: f32 = imp::EM_RATIO;

impl UiFace {
    pub fn new(rtl: bool) -> UiFace {
        UiFace(imp::Face::new(Family::Sans, 500, false, false, false).with_rtl(rtl))
    }

    /// (ascent, descent) at `px` (the OS face's line height).
    pub fn metrics(&self, px: f32) -> (f32, f32) {
        let (a, d, _) = self.0.metrics(px);
        (a, d)
    }

    pub fn width(&self, line: &str, px: f32) -> f32 {
        if line.is_empty() { 0.0 } else { self.0.width(line, px) }
    }

    /// `line`'s coverage, its top-left at `top`, clipped to `clip`.
    pub fn draw(&self, line: &str, px: f32, top: Pt, clip: (i32, i32, i32, i32), f: &mut dyn FnMut(i32, i32, f32)) {
        let ascent = self.metrics(px).0;
        self.0.draw(line, px, top, ascent, clip, f);
    }
}

/// A strong right-to-left character (Hebrew, Arabic, Syriac, Thaana,
/// N'Ko and their presentation forms).
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub fn is_rtl_char(c: char) -> bool {
    matches!(c as u32, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF | 0x10800..=0x10FFF | 0x1E800..=0x1EFFF)
}

/// A Unicode bidi format character (marks, embeddings, overrides,
/// isolates: LRM, RLM, LRE..RLO, LRI..PDI): it has no glyph and no width,
/// it only steers the order (the UI wraps number pairs in isolates in a
/// right-to-left language, [`crate::i18n::isolate_numbers`]).
pub fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// `s` with its bidi isolates as embeddings (LRI → LRE, RLI → RLE, FSI →
/// either as its first strong character says, PDI → PDF), for the OS
/// stacks that order by embeddings but draw isolates as boxes with a
/// width (GDI/Uniscribe; CoreText takes both). Each is one UTF-16 unit
/// and one char either way, so offsets into `s` still hold.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub fn as_embeddings(s: &str) -> std::borrow::Cow<'_, str> {
    if !s.contains(['\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}']) {
        return s.into();
    }
    let chars: Vec<char> = s.chars().collect();
    let out: String = (chars.iter().enumerate())
        .map(|(i, &c)| match c {
            '\u{2066}' => '\u{202A}',
            '\u{2067}' => '\u{202B}',
            '\u{2068}' => {
                let rtl = chars[i + 1..].iter().take_while(|&&c| c != '\u{2069}').find(|c| c.is_alphanumeric()).is_some_and(|&c| is_rtl_char(c));
                if rtl { '\u{202B}' } else { '\u{202A}' }
            }
            '\u{2069}' => '\u{202C}',
            c => c,
        })
        .collect();
    out.into()
}

/// `s` in visual (left-to-right display) order, for a renderer without a
/// bidi engine (Linux's ab_glyph): a simplified Unicode bidi algorithm
/// for one line. Runs of right-to-left letters are reversed (brackets
/// mirrored), digits and Latin keep their order; neutrals (spaces,
/// punctuation) between runs of one direction take it, others the
/// paragraph's (right to left when `rtl`, else the first strong
/// character's); a right-to-left paragraph lays its runs out from the right.
/// An isolate (LRI, RLI or FSI up to its PDI) is ordered on its own (left
/// to right, right to left, or as its first strong character says) and
/// moves as one neutral; the bidi format characters themselves are left
/// out (they draw nothing).
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub fn visual_order(s: &str, rtl: bool) -> Vec<char> {
    let chars: Vec<char> = s.chars().collect();
    order_items(&chars, rtl)
}

/// A character, or an isolate already in visual order.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
enum Item {
    C(char),
    Iso(Vec<char>),
}

#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
fn order_items(chars: &[char], rtl: bool) -> Vec<char> {
    // Isolates out first (nested ones by their own PDI).
    let mut items = Vec::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        i += 1;
        if matches!(c, '\u{2066}'..='\u{2068}') {
            let (start, mut depth) = (i, 1);
            while i < chars.len() {
                match chars[i] {
                    '\u{2066}'..='\u{2068}' => depth += 1,
                    '\u{2069}' => depth -= 1,
                    _ => {}
                }
                i += 1;
                if depth == 0 {
                    break;
                }
            }
            let inner = &chars[start..if depth == 0 { i - 1 } else { i }];
            let dir = match c {
                '\u{2066}' => false,
                '\u{2067}' => true,
                _ => inner.iter().find(|c| c.is_alphanumeric()).is_some_and(|&c| is_rtl_char(c)),
            };
            items.push(Item::Iso(order_items(inner, dir)));
        } else if !is_bidi_control(c) {
            items.push(Item::C(c));
        }
    }
    // Some(true): strong right to left; Some(false): left to right (letters, digits).
    let strong = |it: &Item| match *it {
        Item::C(c) if is_rtl_char(c) => Some(true),
        Item::C(c) if c.is_alphanumeric() => Some(false),
        _ => None,
    };
    let flat = |items: Vec<Item>| -> Vec<char> {
        items
            .into_iter()
            .flat_map(|it| match it {
                Item::C(c) => vec![c],
                Item::Iso(v) => v,
            })
            .collect()
    };
    if !items.iter().any(|it| strong(it) == Some(true)) && !rtl {
        return flat(items);
    }
    let para = rtl || items.iter().find_map(strong).unwrap_or(false);
    let mut dir: Vec<bool> = items.iter().map(|it| strong(it).unwrap_or(para)).collect();
    // Neutrals: the direction on both sides when they agree, else the paragraph's.
    let mut i = 0;
    while i < items.len() {
        if strong(&items[i]).is_some() {
            i += 1;
            continue;
        }
        let j = (i..items.len()).find(|&j| strong(&items[j]).is_some()).unwrap_or(items.len());
        let before = (0..i).rev().find_map(|k| strong(&items[k])).unwrap_or(para);
        let after = items[j..].iter().find_map(strong).unwrap_or(para);
        let d = if before == after { before } else { para };
        dir[i..j].iter_mut().for_each(|x| *x = d);
        i = j;
    }
    let mirror = |c: char| match c {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        '«' => '»',
        '»' => '«',
        c => c,
    };
    // Runs of one direction, in logical order.
    let mut runs: Vec<(bool, Vec<Item>)> = Vec::new();
    for (it, &d) in items.into_iter().zip(&dir) {
        match runs.last_mut() {
            Some((rd, v)) if *rd == d => v.push(it),
            _ => runs.push((d, vec![it])),
        }
    }
    for (d, v) in runs.iter_mut() {
        if *d {
            v.reverse();
            for it in v.iter_mut() {
                if let Item::C(c) = it {
                    *c = mirror(*c);
                }
            }
        }
    }
    if para {
        runs.reverse();
    }
    flat(runs.into_iter().flat_map(|(_, v)| v).collect())
}

