//! The UI size setting (`ui_scale` in the config): `"auto"` draws
//! everything at each monitor's own OS scale; a percentage multiplies it
//! (90 on a 100 % laptop is 0.9×, 150 on a 300 % display 4.5×), so mixed-DPI
//! setups keep their per-monitor scaling.
//!
//! The overlay works from its own config ([`UiSize::apply`]); the windows
//! that have none (Settings, the update dialog, the post-capture notice,
//! macOS' recording bar and camera bubble) read the process-wide value
//! ([`apply`]), which the daemon sets from the config on start and on
//! every reload.

#[cfg(not(test))]
use std::sync::atomic::{AtomicU16, Ordering};

/// The sizes the setting, the Settings dropdown and Ctrl+= / Ctrl+-
/// offer, in percent.
pub const STEPS: [u16; 6] = [75, 90, 100, 125, 150, 200];

/// The Settings dropdown's choices: Auto, then every step.
pub const LABELS: [crate::i18n::Key; STEPS.len() + 1] = [
    key!("uisize.auto"),
    key!("uisize.p75"),
    key!("uisize.p90"),
    key!("uisize.p100"),
    key!("uisize.p125"),
    key!("uisize.p150"),
    key!("uisize.p200"),
];

/// The UI size: the monitor's own scale, or a percentage of it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum UiSize {
    #[default]
    Auto,
    /// One of [`STEPS`].
    Pct(u16),
}

impl UiSize {
    /// The config value: `"auto"` (any case) or one of [`STEPS`], as a
    /// number or a string (`125`, `"125"`, `"125%"`).
    pub fn parse(v: &str) -> Option<UiSize> {
        let v = v.trim();
        if v.eq_ignore_ascii_case("auto") {
            return Some(UiSize::Auto);
        }
        let n: u16 = v.strip_suffix('%').unwrap_or(v).trim().parse().ok()?;
        STEPS.contains(&n).then_some(UiSize::Pct(n))
    }

    /// The raw TOML value (`"auto"` or `125`).
    pub fn to_toml(self) -> String {
        match self {
            UiSize::Auto => "\"auto\"".into(),
            UiSize::Pct(n) => n.to_string(),
        }
    }

    /// Percent of the OS scale (Auto: 100).
    pub fn pct(self) -> u16 {
        match self {
            UiSize::Auto => 100,
            UiSize::Pct(n) => n,
        }
    }

    /// The multiplier on the monitor's OS scale.
    pub fn mult(self) -> f32 {
        f32::from(self.pct()) / 100.0
    }

    /// The UI scale on a monitor whose OS scale is `os` (clamped to 1-4,
    /// as the overlay always did, then multiplied).
    pub fn apply(self, os: f32) -> f32 {
        os.clamp(1.0, 4.0) * self.mult()
    }

    /// One step bigger (Ctrl+=), from Auto's 100 %; the largest stays.
    pub fn bigger(self) -> UiSize {
        let p = self.pct();
        UiSize::Pct(STEPS.iter().copied().find(|s| *s > p).unwrap_or(STEPS[STEPS.len() - 1]))
    }

    /// One step smaller (Ctrl+-), from Auto's 100 %; the smallest stays.
    pub fn smaller(self) -> UiSize {
        let p = self.pct();
        UiSize::Pct(STEPS.iter().rev().copied().find(|s| *s < p).unwrap_or(STEPS[0]))
    }

    /// Index in [`LABELS`].
    pub fn index(self) -> usize {
        match self {
            UiSize::Auto => 0,
            UiSize::Pct(n) => STEPS.iter().position(|s| *s == n).map_or(0, |i| i + 1),
        }
    }

    pub fn from_index(i: usize) -> UiSize {
        match i {
            0 => UiSize::Auto,
            i => STEPS.get(i - 1).map_or(UiSize::Auto, |n| UiSize::Pct(*n)),
        }
    }

    /// For a toast: "UI size 125 %", "UI size Auto".
    pub fn describe(self) -> String {
        match self {
            UiSize::Auto => tr!("uisize.toast_auto").into(),
            UiSize::Pct(n) => tr!("uisize.toast", n),
        }
    }
}

/// The UI scales anything is drawn at: 75 % of 100 % up to 200 % of 400 %.
pub const MIN_SCALE: f32 = 0.75;
pub const MAX_SCALE: f32 = 8.0;

/// `s` within [`MIN_SCALE`]..=[`MAX_SCALE`] (a bad value never makes a
/// zero-sized or huge drawing).
pub fn clamp(s: f32) -> f32 {
    if s.is_finite() { s.clamp(MIN_SCALE, MAX_SCALE) } else { 1.0 }
}

/// "Never set in this process" (otherwise 0 = Auto, else the percent).
const UNSET: u16 = u16::MAX;

// The process-wide setting. Tests run in parallel and must not see each
// other's values, so under `cfg(test)` it is per thread (a window test
// sets it on the thread that runs the window).
#[cfg(not(test))]
static CURRENT: AtomicU16 = AtomicU16::new(UNSET);
#[cfg(test)]
thread_local! {
    static CURRENT: std::cell::Cell<u16> = const { std::cell::Cell::new(UNSET) };
}

fn load() -> u16 {
    #[cfg(not(test))]
    return CURRENT.load(Ordering::Relaxed);
    #[cfg(test)]
    return CURRENT.with(std::cell::Cell::get);
}

fn store(v: u16) {
    #[cfg(not(test))]
    CURRENT.store(v, Ordering::Relaxed);
    #[cfg(test)]
    CURRENT.with(|c| c.set(v));
}

/// Make `s` the process-wide UI size (the overlay changed it, or Settings
/// applied it).
pub fn set(s: UiSize) {
    store(if s == UiSize::Auto { 0 } else { s.pct() });
}

/// Start-up value from the config file: only when nothing in this process
/// has set the size yet (an overlay's change may still wait for its
/// debounced write, and the file is then older than the process).
pub fn init(s: UiSize) {
    if load() == UNSET {
        set(s);
    }
}

pub fn current() -> UiSize {
    match load() {
        UNSET | 0 => UiSize::Auto,
        n => UiSize::Pct(n),
    }
}

/// The process-wide multiplier.
pub fn mult() -> f32 {
    current().mult()
}

/// The UI scale on a monitor whose OS scale is `os`, for windows without a
/// config of their own: the same formula as the overlay's ([`UiSize::apply`]).
pub fn apply(os: f32) -> f32 {
    current().apply(os)
}

