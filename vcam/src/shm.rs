//! The frame mailbox between the Rustglide app (writer) and the camera
//! source in Frame Server (reader): one NV12 frame of `WIDTH`x`HEIGHT` in
//! a named shared memory section, guarded by a sequence number (odd while
//! the writer is mid-frame).
//!
//! The section lives in the Global namespace so a service can see it.
//! Only a process with SeCreateGlobalPrivilege (Frame Server) can create
//! it; the app opens it once it exists.

use crate::{HEIGHT, WIDTH};

pub const NAME: &str = "Global\\RustglideCameraFrame";
pub const MAGIC: u32 = u32::from_le_bytes(*b"RGCM");
pub const HEADER: usize = 64;
pub const FRAME: usize = (WIDTH * HEIGHT * 3 / 2) as usize;
pub const SIZE: usize = HEADER + FRAME;

// Header offsets.
const O_MAGIC: usize = 0;
const O_SEQ: usize = 4;
const O_STAMP: usize = 8;

/// A frame older than this is stale: the camera shows its test pattern.
pub const STALE_MS: u64 = 1500;

/// Write `nv12` (exactly `FRAME` bytes) into the mapped section at `base`.
///
/// # Safety
/// `base` points to `SIZE` writable bytes of the mapped section.
pub unsafe fn write(base: *mut u8, nv12: &[u8], now_ms: u64) {
    use std::sync::atomic::{AtomicU32, Ordering};
    if nv12.len() != FRAME {
        return;
    }
    unsafe {
        let seq = &*(base.add(O_SEQ) as *const AtomicU32);
        let s = seq.load(Ordering::Relaxed);
        let s = if s % 2 == 1 { s + 1 } else { s };
        seq.store(s + 1, Ordering::Release);
        std::sync::atomic::fence(Ordering::Release);
        std::ptr::copy_nonoverlapping(nv12.as_ptr(), base.add(HEADER), FRAME);
        (base.add(O_STAMP) as *mut u64).write_unaligned(now_ms);
        (base.add(O_MAGIC) as *mut u32).write_unaligned(MAGIC);
        std::sync::atomic::fence(Ordering::Release);
        seq.store(s + 2, Ordering::Release);
    }
}

/// Copy the current frame into `out` (`FRAME` bytes); false when there is
/// none, it is stale, or the writer was mid-frame.
///
/// # Safety
/// `base` points to `SIZE` readable bytes of the mapped section.
pub unsafe fn read(base: *const u8, out: &mut [u8], now_ms: u64) -> bool {
    use std::sync::atomic::{AtomicU32, Ordering};
    if out.len() != FRAME {
        return false;
    }
    unsafe {
        if (base.add(O_MAGIC) as *const u32).read_unaligned() != MAGIC {
            return false;
        }
        let seq = &*(base.add(O_SEQ) as *const AtomicU32);
        let a = seq.load(Ordering::Acquire);
        if a % 2 == 1 {
            return false;
        }
        let stamp = (base.add(O_STAMP) as *const u64).read_unaligned();
        if now_ms.saturating_sub(stamp) > STALE_MS {
            return false;
        }
        std::ptr::copy_nonoverlapping(base.add(HEADER), out.as_mut_ptr(), FRAME);
        std::sync::atomic::fence(Ordering::Acquire);
        seq.load(Ordering::Acquire) == a
    }
}

/// A test pattern frame: colour bars with a bar sweeping across, so a
/// moving picture shows the camera is live.
pub fn pattern(out: &mut [u8], t: u64) {
    let (w, h) = (WIDTH as usize, HEIGHT as usize);
    if out.len() != FRAME {
        return;
    }
    // BT.601 (Y, U, V) of white, yellow, cyan, green, magenta, red, blue, black.
    const BARS: [(u8, u8, u8); 8] =
        [(235, 128, 128), (210, 16, 146), (170, 166, 16), (145, 54, 34), (106, 202, 222), (81, 90, 240), (41, 240, 110), (16, 128, 128)];
    let sweep = ((t / 16) as usize * 8) % w;
    let (y_plane, uv) = out.split_at_mut(w * h);
    for y in 0..h {
        for x in 0..w {
            let mut c = BARS[x * 8 / w];
            if y > h * 3 / 4 {
                c = (16, 128, 128);
            }
            if x.abs_diff(sweep) < 12 {
                c = (235, 128, 128);
            }
            y_plane[y * w + x] = c.0;
            if y % 2 == 0 && x % 2 == 0 {
                let i = (y / 2) * w + x;
                uv[i] = c.1;
                uv[i + 1] = c.2;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mailbox_round_trip_and_staleness() {
        let mut mem = vec![0u8; SIZE];
        let mut out = vec![0u8; FRAME];
        assert!(!unsafe { read(mem.as_ptr(), &mut out, 1000) });
        let mut frame = vec![0u8; FRAME];
        pattern(&mut frame, 5);
        unsafe { write(mem.as_mut_ptr(), &frame, 1000) };
        assert!(unsafe { read(mem.as_ptr(), &mut out, 1100) });
        assert_eq!(out, frame);
        assert!(!unsafe { read(mem.as_ptr(), &mut out, 1000 + STALE_MS + 1) });
    }
}
