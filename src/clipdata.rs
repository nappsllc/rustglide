//! What a clipboard holds (text, an image, files), packed into one blob
//! that travels in chunks, and reassembled on the other side.
//!
//! Blob: kind (u8) then
//! - 1 text: UTF-8 bytes;
//! - 2 image: a PNG file;
//! - 3 files: count (u32), then per entry: relative path (u32 len + UTF-8,
//!   '/' separated), dir flag (u8), size (u64), bytes. The top-level
//!   entries are what was copied; folders bring their whole tree.

use crate::proto::MachineId;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

/// Bytes per `Msg::Clip` frame.
pub const CHUNK: usize = 16 << 10;
/// The largest clipboard sent (files and images); bigger ones are skipped.
pub const MAX_BLOB: usize = 512 << 20;

/// A clipboard as read from the system.
#[derive(Debug, Clone, PartialEq)]
pub enum Clip {
    Text(String),
    /// A PNG file.
    Image(Vec<u8>),
    /// Copied files and folders (absolute paths).
    Files(Vec<PathBuf>),
}

/// A clipboard as received.
#[derive(Debug, PartialEq)]
pub enum Got {
    Text(String),
    Image(Vec<u8>),
    /// (relative path, None for a folder or Some(bytes)).
    Files(Vec<(String, Option<Vec<u8>>)>),
}

/// A cheap identity of the clipboard, to send each one once: files by
/// path, size and modification time (never read just to compare).
pub fn key(c: &Clip) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    match c {
        Clip::Text(t) => (1u8, t).hash(&mut h),
        Clip::Image(p) => (2u8, p).hash(&mut h),
        Clip::Files(fs) => {
            3u8.hash(&mut h);
            for f in fs {
                f.hash(&mut h);
                if let Ok(m) = std::fs::metadata(f) {
                    m.len().hash(&mut h);
                    m.modified().ok().hash(&mut h);
                }
            }
        }
    }
    h.finish()
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u32).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
}

/// The blob for `c`; `None` when it is empty, unreadable or over `MAX_BLOB`.
pub fn pack(c: &Clip) -> Option<Vec<u8>> {
    let out = match c {
        Clip::Text(t) if !t.is_empty() => [&[1u8][..], t.as_bytes()].concat(),
        Clip::Image(p) if !p.is_empty() => [&[2u8][..], p].concat(),
        Clip::Files(fs) if !fs.is_empty() => {
            let mut entries: Vec<(String, PathBuf, bool)> = Vec::new();
            for f in fs {
                let Some(name) = f.file_name().and_then(|n| n.to_str()) else { continue };
                walk(f, name.to_string(), &mut entries);
            }
            let total: u64 = entries.iter().filter(|e| !e.2).filter_map(|e| std::fs::metadata(&e.1).ok()).map(|m| m.len()).sum();
            if entries.is_empty() || total as usize > MAX_BLOB {
                return None;
            }
            let mut out = Vec::with_capacity(total as usize + 64 * entries.len() + 5);
            out.push(3u8);
            out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
            for (rel, path, dir) in &entries {
                put_str(&mut out, rel);
                out.push(*dir as u8);
                if *dir {
                    out.extend_from_slice(&0u64.to_le_bytes());
                } else {
                    let bytes = std::fs::read(path).ok()?;
                    out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
                    out.extend_from_slice(&bytes);
                }
                if out.len() > MAX_BLOB {
                    return None;
                }
            }
            out
        }
        _ => return None,
    };
    (out.len() <= MAX_BLOB).then_some(out)
}

/// `path` (named `rel` in the blob) and, for a folder, everything under it.
/// Links are not followed.
fn walk(path: &Path, rel: String, out: &mut Vec<(String, PathBuf, bool)>) {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return };
    if meta.is_dir() {
        out.push((rel.clone(), path.to_path_buf(), true));
        let Ok(rd) = std::fs::read_dir(path) else { return };
        let mut kids: Vec<_> = rd.flatten().collect();
        kids.sort_by_key(|e| e.file_name());
        for e in kids {
            if let Some(n) = e.file_name().to_str() {
                walk(&e.path(), format!("{rel}/{n}"), out);
            }
        }
    } else if meta.is_file() {
        out.push((rel, path.to_path_buf(), false));
    }
}

pub fn unpack(b: &[u8]) -> Option<Got> {
    let (&kind, rest) = b.split_first()?;
    match kind {
        1 => Some(Got::Text(String::from_utf8_lossy(rest).into_owned())),
        2 => (rest.len() >= 8 && rest[..8] == [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]).then(|| Got::Image(rest.to_vec())),
        3 => {
            let mut at = 0usize;
            let mut take = |n: usize| -> Option<&[u8]> {
                let s = rest.get(at..at.checked_add(n)?)?;
                at += n;
                Some(s)
            };
            let n = u32::from_le_bytes(take(4)?.try_into().ok()?) as usize;
            let mut files = Vec::with_capacity(n.min(4096));
            for _ in 0..n {
                let len = u32::from_le_bytes(take(4)?.try_into().ok()?) as usize;
                let rel = String::from_utf8(take(len)?.to_vec()).ok()?;
                let dir = take(1)?[0] != 0;
                let size = u64::from_le_bytes(take(8)?.try_into().ok()?) as usize;
                let bytes = take(size)?;
                if safe_rel(&rel).is_none() {
                    return None;
                }
                files.push((rel, (!dir).then(|| bytes.to_vec())));
            }
            Some(Got::Files(files))
        }
        _ => None,
    }
}

/// `rel` as a relative path that stays inside the folder it is written to.
fn safe_rel(rel: &str) -> Option<PathBuf> {
    let mut p = PathBuf::new();
    for part in rel.split('/') {
        // Names Windows cannot hold, or that climb out, end the transfer.
        if part.is_empty() || part == "." || part == ".." || part.contains(['\\', ':', '\0']) {
            return None;
        }
        p.push(part);
    }
    p.components().all(|c| matches!(c, Component::Normal(_))).then_some(p)
}

/// Write received files under a fresh folder of `root` (older ones are
/// cleared, keeping the last few); returns the top-level paths to put on
/// the clipboard.
pub fn materialize(files: &[(String, Option<Vec<u8>>)], root: &Path) -> std::io::Result<Vec<PathBuf>> {
    std::fs::create_dir_all(root)?;
    prune(root, 4);
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis();
    let dir = root.join(format!("{stamp}"));
    std::fs::create_dir_all(&dir)?;
    let mut top = Vec::new();
    for (rel, bytes) in files {
        let Some(p) = safe_rel(rel) else { continue };
        let path = dir.join(&p);
        match bytes {
            None => std::fs::create_dir_all(&path)?,
            Some(b) => {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&path, b)?;
            }
        }
        if !rel.contains('/') {
            top.push(path);
        }
    }
    Ok(top)
}

/// Remove all but the newest `keep` transfer folders under `root`.
fn prune(root: &Path, keep: usize) {
    let Ok(rd) = std::fs::read_dir(root) else { return };
    let mut dirs: Vec<(u128, PathBuf)> = rd
        .flatten()
        .filter_map(|e| Some((e.file_name().to_str()?.parse::<u128>().ok()?, e.path())))
        .collect();
    dirs.sort();
    let n = dirs.len().saturating_sub(keep);
    for (_, d) in dirs.into_iter().take(n) {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// The blob cut into `Msg::Clip` payloads: (seq, total, bytes).
pub fn chunks(blob: &[u8]) -> impl Iterator<Item = (u32, u32, &[u8])> {
    let total = blob.len().div_ceil(CHUNK).max(1) as u32;
    let mut parts: Vec<&[u8]> = blob.chunks(CHUNK).collect();
    if parts.is_empty() {
        parts.push(&[]);
    }
    parts.into_iter().enumerate().map(move |(i, c)| (i as u32, total, c))
}

/// Delay-based pacing of a transfer (in the spirit of LEDBAT): the
/// receiver acks every chunk; while acks come back no slower than the
/// fastest seen plus `TARGET`, the window grows (doubling per round trip),
/// and once queues build up it shrinks. So a cable runs at full speed and
/// a busy Wi-Fi link never queues more than a few ms ahead of the pointer
/// and keys that share it.
pub struct Pacer {
    /// Chunks allowed in flight.
    cwnd: f64,
    base: Option<Duration>,
    sent: HashMap<u32, Instant>,
    /// No second cut within one round trip.
    cut_at: Option<Instant>,
    /// Past the first cut: grow by one chunk per round trip, not per ack.
    steady: bool,
}

/// Queueing delay the pacer allows on top of the bare round trip.
pub const TARGET: Duration = Duration::from_millis(5);
const MAX_WINDOW: f64 = 2048.0; // 32 MB in flight

impl Default for Pacer {
    fn default() -> Self {
        Pacer { cwnd: 4.0, base: None, sent: HashMap::new(), cut_at: None, steady: false }
    }
}

impl Pacer {
    pub fn may_send(&self) -> bool {
        (self.sent.len() as f64) < self.cwnd.floor().max(1.0)
    }

    pub fn sent(&mut self, seq: u32, now: Instant) {
        self.sent.insert(seq, now);
    }

    pub fn in_flight(&self) -> usize {
        self.sent.len()
    }

    pub fn window(&self) -> usize {
        self.cwnd as usize
    }

    /// An ack for `seq` (acks for earlier chunks are implied: one ordered link).
    pub fn acked(&mut self, seq: u32, now: Instant) {
        let Some(at) = self.sent.get(&seq).copied() else { return };
        self.sent.retain(|&s, _| s > seq);
        let rtt = now.saturating_duration_since(at);
        let base = *self.base.get_or_insert(rtt);
        let base = base.min(rtt);
        self.base = Some(base);
        if rtt <= base + TARGET {
            let step = if self.steady { 1.0 / self.cwnd } else { 1.0 };
            self.cwnd = (self.cwnd + step).min(MAX_WINDOW);
        } else if self.cut_at.is_none_or(|t| now.saturating_duration_since(t) > rtt) {
            // Shrink in proportion to how far past the target the queue is.
            let over = (rtt - base).as_secs_f64() / TARGET.as_secs_f64();
            self.cwnd = (self.cwnd / over.max(1.25)).max(1.0);
            self.cut_at = Some(now);
            self.steady = true;
        }
    }
}

/// Reassembles blobs from their chunks, per sender and transfer id. A new
/// transfer from a sender drops that sender's unfinished one; stale ones
/// expire.
#[derive(Default)]
pub struct Assembler {
    parts: HashMap<MachineId, Partial>,
}

struct Partial {
    id: u32,
    total: u32,
    next: u32,
    buf: Vec<u8>,
    at: Instant,
}

impl Assembler {
    /// Add a chunk; the whole blob once its last chunk is in. Chunks of a
    /// transfer arrive in order (one TCP link); a gap drops the transfer.
    pub fn add(&mut self, from: MachineId, id: u32, seq: u32, total: u32, data: &[u8]) -> Option<Vec<u8>> {
        self.parts.retain(|_, p| p.at.elapsed() < Duration::from_secs(120));
        if total == 0 || total as usize > MAX_BLOB / CHUNK + 1 {
            return None;
        }
        if seq == 0 {
            self.parts.insert(from, Partial { id, total, next: 0, buf: Vec::with_capacity(data.len() * total.min(64) as usize), at: Instant::now() });
        }
        let p = self.parts.get_mut(&from)?;
        if p.id != id || p.total != total || p.next != seq {
            self.parts.remove(&from);
            return None;
        }
        p.buf.extend_from_slice(data);
        p.next += 1;
        p.at = Instant::now();
        if p.next == p.total {
            return self.parts.remove(&from).map(|p| p.buf);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rglide-clip-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn text_and_image_round_trip_through_chunks() {
        let text = "héllo ".repeat(30000);
        for c in [Clip::Text(text.clone()), Clip::Image([&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A][..], &[7u8; 200000]].concat())] {
            let blob = pack(&c).unwrap();
            let mut a = Assembler::default();
            let mut got = None;
            for (seq, total, part) in chunks(&blob) {
                assert!(got.is_none());
                got = a.add(9, 1, seq, total, part);
            }
            let got = unpack(&got.unwrap()).unwrap();
            match (c, got) {
                (Clip::Text(t), Got::Text(g)) => assert_eq!(t, g),
                (Clip::Image(p), Got::Image(g)) => assert_eq!(p, g),
                _ => panic!("kind changed"),
            }
        }
    }

    #[test]
    fn files_and_folders_round_trip() {
        let src = tmp("src");
        std::fs::write(src.join("a.txt"), b"alpha").unwrap();
        std::fs::create_dir_all(src.join("dir/sub")).unwrap();
        std::fs::write(src.join("dir/sub/b.bin"), vec![3u8; 100_000]).unwrap();
        std::fs::create_dir_all(src.join("dir/empty")).unwrap();
        let c = Clip::Files(vec![src.join("a.txt"), src.join("dir")]);
        let k = key(&c);
        let Some(Got::Files(files)) = unpack(&pack(&c).unwrap()) else { panic!() };
        let dst = tmp("dst");
        let top = materialize(&files, &dst).unwrap();
        assert_eq!(top.len(), 2);
        assert_eq!(std::fs::read(&top[0]).unwrap(), b"alpha");
        assert_eq!(std::fs::read(top[1].join("sub").join("b.bin")).unwrap().len(), 100_000);
        assert!(top[1].join("empty").is_dir());
        // Same files, same key; a change, a new one.
        assert_eq!(key(&c), k);
        std::fs::write(src.join("a.txt"), b"alpha2").unwrap();
        assert_ne!(key(&c), k);
        let _ = std::fs::remove_dir_all(src);
        let _ = std::fs::remove_dir_all(dst);
    }

    #[test]
    fn hostile_paths_are_refused() {
        for bad in ["../x", "a/../../x", "/etc/passwd", "C:/x", "a\\..\\b", "", "a//b"] {
            assert!(safe_rel(bad).is_none(), "{bad}");
        }
        assert!(safe_rel("dir/file.txt").is_some());
        // A blob naming one is dropped whole.
        let mut b = vec![3u8];
        b.extend_from_slice(&1u32.to_le_bytes());
        put_str(&mut b, "../evil");
        b.push(0);
        b.extend_from_slice(&1u64.to_le_bytes());
        b.push(b'x');
        assert!(unpack(&b).is_none());
    }

    /// A simulated link: `rate` bytes/s through one FIFO queue, `prop`
    /// one-way propagation. Returns (seconds to send `bytes`, worst
    /// queueing delay a key pressed meanwhile would see).
    fn simulate(rate: f64, prop: f64, bytes: usize) -> (f64, f64) {
        let mut p = Pacer::default();
        let t0 = Instant::now();
        let at = |s: f64| t0 + Duration::from_secs_f64(s);
        let total = bytes.div_ceil(CHUNK) as u32;
        let tx = CHUNK as f64 / rate;
        let (mut now, mut link_free, mut next, mut worst) = (0.0f64, 0.0f64, 0u32, 0.0f64);
        // Pending acks: (arrival time, seq).
        let mut acks: std::collections::VecDeque<(f64, u32)> = Default::default();
        while next < total || !acks.is_empty() {
            while next < total && p.may_send() {
                let start = link_free.max(now);
                worst = worst.max(start - now);
                link_free = start + tx;
                acks.push_back((link_free + 2.0 * prop, next));
                p.sent(next, at(now));
                next += 1;
            }
            let (t, seq) = acks.pop_front().unwrap();
            now = now.max(t);
            p.acked(seq, at(now));
        }
        (now, worst)
    }

    #[test]
    fn pacer_fills_a_cable_and_spares_wifi() {
        let mb100 = 100 << 20;
        // Gigabit cable: ~110 MB/s of payload, 0.2 ms each way.
        let (secs, q) = simulate(110e6, 0.0002, mb100);
        eprintln!("cable: {secs:.2}s, queue {:.1} ms", q * 1e3);
        assert!(secs < 1.2, "gigabit took {secs:.2}s");
        // Busy Wi-Fi: 40 Mbit/s, 3 ms each way. Near line rate, and the
        // queue in front of a key stays short.
        let (secs, q2) = simulate(5e6, 0.003, 20 << 20);
        eprintln!("wifi: {secs:.2}s, queue {:.1} ms", q2 * 1e3);
        assert!(secs < (20 << 20) as f64 / 5e6 * 1.25, "wifi took {secs:.2}s");
        assert!(q2 < 0.02, "wifi queue {:.1} ms", q2 * 1e3);
        assert!(q < 0.02, "cable queue {:.1} ms", q * 1e3);
    }

    #[test]
    fn assembler_drops_gaps_and_superseded_transfers() {
        let mut a = Assembler::default();
        assert!(a.add(1, 5, 0, 3, b"a").is_none());
        assert!(a.add(1, 5, 2, 3, b"c").is_none()); // gap
        assert!(a.add(1, 5, 1, 3, b"b").is_none()); // dropped already
        assert!(a.add(1, 6, 0, 2, b"x").is_none());
        assert!(a.add(2, 1, 0, 1, b"other").is_some());
        assert_eq!(a.add(1, 6, 1, 2, b"y").unwrap(), b"xy");
    }
}
