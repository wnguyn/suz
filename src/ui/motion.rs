//! Tailwind-style motion primitives.
//!
//! Tailwind's default transition curve is `cubic-bezier(0.4, 0, 0.2, 1)`
//! over roughly 150–200ms. `CubicTimeline` reproduces that curve and is driven
//! from GPUI's frame callbacks so animations advance on vsync-aligned frames
//! instead of a polling timer.

use std::time::{Duration, Instant};

/// Solve `cubic-bezier(x1, y1, x2, y2)` at progress `x` (0..1).
pub fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    // Find t such that bezier_x(t) == x using Newton-Raphson with fallback to
    // bisection. All Tailwind curves are monotonic in x for 0..1 enough here.
    let sample = |t: f32, a: f32, b: f32| -> f32 {
        let mt = 1.0 - t;
        3.0 * mt * mt * t * a + 3.0 * mt * t * t * b + t * t * t
    };
    let sample_dx = |t: f32, a: f32, b: f32| -> f32 {
        let mt = 1.0 - t;
        3.0 * mt * mt * a + 6.0 * mt * t * (b - a) + 3.0 * t * t * (1.0 - b)
    };
    let mut t = x;
    for _ in 0..8 {
        let xt = sample(t, x1, x2) - x;
        if xt.abs() < 1e-5 {
            return sample(t, y1, y2).clamp(0.0, 1.0);
        }
        let dx = sample_dx(t, x1, x2);
        if dx.abs() < 1e-5 {
            break;
        }
        t = (t - xt / dx).clamp(0.0, 1.0);
    }
    // Bisection fallback.
    let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
    for _ in 0..20 {
        t = (lo + hi) * 0.5;
        let xt = sample(t, x1, x2);
        if xt < x {
            lo = t;
        } else {
            hi = t;
        }
    }
    sample((lo + hi) * 0.5, y1, y2).clamp(0.0, 1.0)
}

/// Tailwind default: `cubic-bezier(0.4, 0, 0.2, 1)`.
pub fn tailwind_ease(t: f32) -> f32 {
    cubic_bezier(0.4, 0.0, 0.2, 1.0, t)
}

#[derive(Clone, Debug)]
pub struct CubicTimeline {
    from: f32,
    to: f32,
    value: f32,
    start: Instant,
    duration: Duration,
}

impl CubicTimeline {
    pub fn new(value: f32) -> Self {
        Self {
            from: value,
            to: value,
            value,
            start: Instant::now(),
            duration: Duration::ZERO,
        }
    }

    pub fn value(&self) -> f32 {
        self.value
    }

    pub fn target(&self) -> f32 {
        self.to
    }

    pub fn animate_to(&mut self, target: f32, duration: Duration, now: Instant) {
        self.from = self.value;
        self.to = target;
        self.start = now;
        self.duration = duration;
        if duration.is_zero() {
            self.value = target;
        }
    }

    /// Advance the timeline to `now`. Returns true while the animation is
    /// still running (so the caller can request another frame).
    pub fn update(&mut self, now: Instant) -> bool {
        if self.duration.is_zero() {
            self.value = self.to;
            return false;
        }
        let elapsed = now.saturating_duration_since(self.start).as_secs_f32();
        let total = self.duration.as_secs_f32().max(f32::EPSILON);
        let t = (elapsed / total).clamp(0.0, 1.0);
        let eased = tailwind_ease(t);
        self.value = self.from + (self.to - self.from) * eased;
        t < 1.0
    }

    pub fn is_animating(&self, now: Instant) -> bool {
        if self.duration.is_zero() {
            return false;
        }
        now.saturating_duration_since(self.start) < self.duration
    }
}
