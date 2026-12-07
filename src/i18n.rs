//! English-only stand-in for Rustshot's i18n catalog: the UI kit asks for
//! keys; Rustglide's own screens use plain strings.
#![allow(dead_code)]

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key(&'static str);

const EN: &[(&str, &str)] = &[
    ("ui.key.esc_cancel", "Esc to cancel"),
    ("ui.key.press", "Press shortcut…"),
    ("ui.key.press_a", "Press a shortcut…"),
    ("ui.key.none", "None"),
    ("uisize.auto", "Auto"),
    ("uisize.p75", "75 %"),
    ("uisize.p90", "90 %"),
    ("uisize.p100", "100 %"),
    ("uisize.p125", "125 %"),
    ("uisize.p150", "150 %"),
    ("uisize.p200", "200 %"),
    ("uisize.toast_auto", "UI size: Auto"),
    ("uisize.toast", "UI size: {n} %"),
];

impl Key {
    pub const fn of(k: &'static str) -> Key {
        Key(k)
    }
    pub fn get(&self) -> &'static str {
        t(self.0)
    }
}

impl std::ops::Deref for Key {
    type Target = str;
    fn deref(&self) -> &str {
        self.get()
    }
}

impl std::fmt::Display for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.get())
    }
}

impl From<Key> for String {
    fn from(k: Key) -> String {
        k.get().to_string()
    }
}

/// The English text of `k` (the key itself when it has none).
pub fn t(k: &'static str) -> &'static str {
    EN.iter().find(|e| e.0 == k).map(|e| e.1).unwrap_or(k)
}

/// `{name}` placeholders of `s` filled from `vars`.
pub fn fill(s: &str, vars: &[(&str, String)]) -> String {
    let mut out = s.to_string();
    for (n, v) in vars {
        out = out.replace(&format!("{{{n}}}"), v);
    }
    out
}

pub fn isolate_numbers(s: &str) -> String {
    s.to_string()
}
pub fn upper(s: &str) -> String {
    s.to_uppercase()
}
pub fn tracks(up: &str) -> bool {
    up.is_ascii()
}
pub fn is_rtl() -> bool {
    false
}
pub fn generation() -> u64 {
    0
}
pub fn is_catalog_text(_s: &str) -> bool {
    false
}
pub fn fit_langs() -> Vec<&'static str> {
    Vec::new()
}

#[macro_export]
macro_rules! key {
    ($k:literal) => {{
        const K: $crate::i18n::Key = $crate::i18n::Key::of($k);
        K
    }};
}

#[macro_export]
macro_rules! tr {
    ($k:literal) => {
        $crate::i18n::t($k)
    };
    ($k:literal, $($n:ident $(= $v:expr)?),+ $(,)?) => {
        $crate::i18n::fill($crate::i18n::t($k), &[$((stringify!($n), $crate::tr!(@v $n $(= $v)?))),+])
    };
    (@v $n:ident = $v:expr) => { format!("{}", $v) };
    (@v $n:ident) => { format!("{}", $n) };
}

pub fn current() -> &'static str {
    "en"
}
/// A data file arrived (Rustshot's language packs): nothing to do here.
pub fn bump() {}
