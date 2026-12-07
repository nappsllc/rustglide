//! This machine's own settings (`settings.txt`, `key = value` lines) and
//! the hub's saved layout (`layout.bin`), in the per-user app data folder.

use crate::proto::{self, Env, MachineId, Msg, Shared};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub id: MachineId,
    pub name: String,
    /// This machine accepts connections (exactly one machine should).
    pub hub: bool,
    pub port: u16,
    /// Where the hub is (comma separated; empty = find it on the LAN).
    pub hub_addrs: String,
    pub pairing: String,
    pub last_good: String,
    /// "system", "dark" or "light".
    pub theme: String,
    pub start_hidden: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            id: 0,
            name: hostname(),
            hub: false,
            port: proto::PORT,
            hub_addrs: String::new(),
            pairing: String::new(),
            last_good: String::new(),
            theme: "system".into(),
            start_hidden: false,
        }
    }
}

pub fn dir() -> PathBuf {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library").join("Application Support"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
    };
    base.unwrap_or_else(std::env::temp_dir).join(if cfg!(any(windows, target_os = "macos")) { "Rustglide" } else { "rustglide" })
}

pub fn hostname() -> String {
    if let Some(n) = std::env::var_os("COMPUTERNAME") {
        return n.to_string_lossy().into_owned();
    }
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn gethostname(name: *mut core::ffi::c_char, len: usize) -> core::ffi::c_int;
        }
        let mut b = [0u8; 256];
        if unsafe { gethostname(b.as_mut_ptr().cast(), b.len()) } == 0 {
            let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
            let s = String::from_utf8_lossy(&b[..n]).into_owned();
            let s = s.trim_end_matches(".local").to_string();
            if !s.is_empty() {
                return s;
            }
        }
    }
    "This computer".into()
}

impl Config {
    pub fn parse(text: &str) -> Config {
        let mut c = Config::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim());
            match k {
                "id" => c.id = u64::from_str_radix(v, 16).unwrap_or(0),
                "name" if !v.is_empty() => c.name = v.into(),
                "hub" => c.hub = v == "true",
                "port" => c.port = v.parse().unwrap_or(proto::PORT),
                "hub_addrs" => c.hub_addrs = v.into(),
                "pairing" => c.pairing = v.into(),
                "last_good" => c.last_good = v.into(),
                "theme" => c.theme = v.into(),
                "start_hidden" => c.start_hidden = v == "true",
                _ => {}
            }
        }
        c
    }

    pub fn to_text(&self) -> String {
        format!(
            "# Rustglide settings\nid = {:016x}\nname = {}\nhub = {}\nport = {}\nhub_addrs = {}\npairing = {}\nlast_good = {}\ntheme = {}\nstart_hidden = {}\n",
            self.id, self.name, self.hub, self.port, self.hub_addrs, self.pairing, self.last_good, self.theme, self.start_hidden
        )
    }

    /// Load (creating the id and a pairing key on first run).
    pub fn load() -> Config {
        let mut c = std::fs::read_to_string(dir().join("settings.txt")).map(|t| Config::parse(&t)).unwrap_or_default();
        let mut dirty = false;
        if c.id == 0 || c.id == u64::MAX {
            c.id = u64::from_le_bytes(crate::crypto::random::<8>()) | 1;
            dirty = true;
        }
        if c.pairing.is_empty() {
            c.pairing = crate::crypto::new_pairing_key();
            dirty = true;
        }
        if dirty {
            let _ = c.save();
        }
        c
    }

    pub fn save(&self) -> std::io::Result<()> {
        let d = dir();
        std::fs::create_dir_all(&d)?;
        let tmp = d.join("settings.txt.tmp");
        std::fs::write(&tmp, self.to_text())?;
        std::fs::rename(tmp, d.join("settings.txt"))
    }

    pub fn hub_list(&self) -> Vec<String> {
        self.hub_addrs.split([',', ' ', ';']).map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()
    }
}

pub fn load_layout() -> Option<Shared> {
    let b = std::fs::read(dir().join("layout.bin")).ok()?;
    match proto::decode(&b).ok()? {
        (_, Msg::State(s)) => Some(s),
        _ => None,
    }
}

pub fn save_layout(s: &Shared) {
    let d = dir();
    let _ = std::fs::create_dir_all(&d);
    let b = proto::encode(Env { from: 0, to: 0 }, &Msg::State(s.clone()));
    let tmp = d.join("layout.bin.tmp");
    if std::fs::write(&tmp, b).is_ok() {
        let _ = std::fs::rename(tmp, d.join("layout.bin"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_round_trip() {
        let c = Config { id: 0xABCDEF, name: "Surface".into(), hub: true, hub_addrs: "192.168.50.1, 10.0.0.2:9".into(), pairing: "AAAAA-BBBBB".into(), ..Config::default() };
        assert_eq!(Config::parse(&c.to_text()), c);
        assert_eq!(c.hub_list(), vec!["192.168.50.1", "10.0.0.2:9"]);
    }
}
