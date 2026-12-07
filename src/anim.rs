//! Tiny ease-out tweens sampled at frame time (spec "Motion", all ≤ 150 ms).

use std::time::{Duration, Instant};

/// Cubic ease-out on 0..=1.
pub fn ease_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

#[derive(Clone, Copy, Debug)]
pub struct Tween {
    from: f32,
    to: f32,
    start: Instant,
    dur: Duration,
}

impl Tween {
    pub fn new(v: f32, now: Instant) -> Self {
        Tween { from: v, to: v, start: now, dur: Duration::ZERO }
    }

    pub fn value(&self, now: Instant) -> f32 {
        if self.dur.is_zero() {
            return self.to;
        }
        let t = now.saturating_duration_since(self.start).as_secs_f32() / self.dur.as_secs_f32();
        self.from + (self.to - self.from) * ease_out(t)
    }

    #[cfg(test)] // only the preview test settles tweens this way
    pub fn target(&self) -> f32 {
        self.to
    }

    /// Animate toward `to` over `ms`, starting from the current value. A
    /// repeated call with the same target keeps the running animation.
    pub fn set(&mut self, to: f32, ms: u64, now: Instant) {
        if (to - self.to).abs() < f32::EPSILON {
            return;
        }
        self.from = self.value(now);
        self.to = to;
        self.start = now;
        self.dur = Duration::from_millis(ms);
    }

    pub fn snap(&mut self, v: f32) {
        self.from = v;
        self.to = v;
        self.dur = Duration::ZERO;
    }

    pub fn active(&self, now: Instant) -> bool {
        !self.dur.is_zero() && now < self.start + self.dur
    }
}

