use std::time::Instant;

pub const HEADER: f32 = 34.;
pub const ALBUM: f32 = 52.;
pub const TRACK: f32 = 22.;

// Monotone cubic mapping from a cover's fractional index to track pixels.
// Adjacent albums share a tangent so the other pane doesn't jerk when a
// short EP is followed by a long album (or vice versa).
struct AlbumCurve {
    top: f32,
    height: f32,
    start: f32,
    end: f32,
}

impl AlbumCurve {
    fn offset(&self, t: f32) -> f32 {
        t * (self.height
            + (1. - t) * ((self.start - self.height) * (1. - t) + (self.height - self.end) * t))
    }

    fn fraction(&self, offset: f32) -> f32 {
        if offset <= 0. {
            return 0.;
        }
        if offset >= self.height {
            return 1.;
        }
        if self.start == self.height && self.end == self.height {
            return offset / self.height;
        }
        let (mut lo, mut hi) = (0., 1.);
        for _ in 0..20 {
            let mid = (lo + hi) * 0.5;
            if self.offset(mid) < offset {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        (lo + hi) * 0.5
    }
}

/// Analytic three-pole easing: a new wheel tick can change jerk, but not
/// position, velocity or acceleration. No per-frame integration or overshoot.
#[derive(Default)]
struct Glide {
    velocity: f64,
    acceleration: f64,
    residual: f32,
}

impl Glide {
    fn advance(&mut self, gap: f32, dt: f64) -> f32 {
        // The remaining error follows (a + b*t + c*t²/2) * exp(-rate*t).
        // Keep the small difference terms in double precision for trackpads.
        const RATE: f64 = 43.;
        let gap = f64::from(gap);
        let decay = (-RATE * dt).exp();
        let b = RATE * gap - self.velocity;
        let c = RATE * (b - self.velocity) - self.acceleration;
        let drift = (b + 0.5 * c * dt) * dt;
        let step = gap * (1. - decay) - drift * decay;
        self.acceleration = (self.acceleration + RATE * (2. * c * dt - RATE * drift)) * decay;
        self.velocity = (self.velocity + RATE * drift - c * dt) * decay;
        step as f32
    }
}

#[derive(Default)]
pub struct LibraryScroll {
    pub rows: Vec<f32>,
    pub albums: Vec<f32>,
    pub y: f32,
    target: f32,
    // In the driving pane's units: track pixels or fractional albums.
    glide: Glide,
    last: Option<Instant>,
    max: f32,
    grid_max: f32,
    span: f32,
    grid_driven: bool,
    burst: Option<(Instant, bool, f32)>,
}

impl LibraryScroll {
    pub fn reveal(&mut self, index: usize) {
        if let Some(&y) = self.albums.get(index) {
            self.grid_driven = false;
            self.glide = Glide::default();
            self.last = None;
            self.burst = None;
            self.target = y;
        }
    }

    pub fn reset(&mut self) {
        self.y = 0.;
        self.target = 0.;
        self.glide = Glide::default();
        self.burst = None;
        self.last = None;
    }

    fn curve(&self, i: usize) -> AlbumCurve {
        let boundary = |n| {
            self.albums
                .get(n)
                .copied()
                .unwrap_or(*self.rows.last().unwrap())
        };
        let top = boundary(i);
        let bottom = boundary(i + 1);
        let height = bottom - top;
        let tangent = |h: f32| 2. * height * h / (height + h);
        let start = if i > 0 {
            tangent(top - boundary(i - 1))
        } else {
            height
        };
        let end = if i + 1 < self.albums.len() {
            tangent(boundary(i + 2) - bottom)
        } else {
            height
        };
        AlbumCurve {
            top,
            height,
            start,
            end,
        }
    }

    fn album_at(&self, y: f32) -> f32 {
        let i = self
            .albums
            .partition_point(|&top| top <= y)
            .saturating_sub(1);
        let curve = self.curve(i);
        i as f32 + curve.fraction(y - curve.top)
    }

    pub fn direction(&self) -> std::cmp::Ordering {
        self.target.total_cmp(&self.y)
    }

    pub fn grid_y(&self) -> f32 {
        if self.span == 0. {
            return 0.;
        }
        self.grid_max * (self.album_at(self.y) / self.span)
    }

    fn y_at(&self, pos: f32) -> f32 {
        let i = (pos as usize).min(self.albums.len() - 1);
        let curve = self.curve(i);
        curve.top + curve.offset((pos - i as f32).clamp(0., 1.))
    }

    /// Accumulate raw travel rather than event counts so high-resolution wheels
    /// and trackpads can build speed without amplifying tiny movements.
    pub fn input(&mut self, delta: f32, grid: bool, now: Instant) -> bool {
        if !delta.is_finite() || delta == 0. {
            return false;
        }
        let momentum = match self.burst {
            Some((last, pane, prior)) if grid == pane && prior * delta > 0. => {
                let elapsed = now.saturating_duration_since(last).as_secs_f32();
                if elapsed < 0.12 {
                    prior.abs() * (-elapsed / 0.065).exp()
                } else {
                    0.
                }
            }
            _ => 0.,
        };
        // Linux can report three lines per detent. Limit its contribution to
        // the speed estimate only; keep the original distance for movement.
        let travel = (momentum + delta.abs().min(96.)).min(650.);
        self.burst = Some((now, grid, travel.copysign(delta)));
        // Preserve single ticks but ease fast bursts down to 1.55x.
        let t = ((travel - 155.) / 330.).clamp(0., 1.);
        let gain = 1. + 0.55 * t * t * (3. - 2. * t);
        self.wheel(delta * gain, grid)
    }

    fn wheel(&mut self, delta: f32, grid: bool) -> bool {
        // Ignore momentum events pushing past either edge.
        if (delta <= 0. && self.target == 0.) || (delta >= 0. && self.target >= self.max) {
            return false;
        }
        // Reverse immediately instead of working through pending momentum.
        if (self.target - self.y) * delta < 0. {
            self.target = self.y;
            self.glide = Glide::default();
            self.last = None;
        }
        let grid_driven = grid && self.grid_max > 0. && self.span > 0. && !self.albums.is_empty();
        let target = if grid_driven {
            let pos = (self.album_at(self.target) + delta * self.span / self.grid_max)
                .clamp(0., self.span);
            self.y_at(pos)
        } else {
            self.target + delta
        }
        .clamp(0., self.max);
        if target == self.target {
            return false;
        }
        if self.grid_driven != grid_driven {
            self.glide = Glide::default();
        }
        self.grid_driven = grid_driven;
        self.target = target;
        true
    }

    pub fn frame(&mut self, now: Instant, height: f32, grid_height: f32) -> bool {
        self.max = (self.rows.last().copied().unwrap_or_default() - height + HEADER).max(0.);
        self.grid_max = (grid_height - height).max(0.);
        self.span = if self.max > 0. {
            self.album_at(self.max)
        } else {
            0.
        };
        self.target = self.target.min(self.max);
        self.y = self.y.min(self.max);
        if self.y == self.target {
            self.glide = Glide::default();
            self.last = None;
            return false;
        }
        let dt = self
            .last
            .map_or(1. / 90., |last| now.duration_since(last).as_secs_f64());
        let grid = self.grid_driven && self.span > 0.;
        let (from, to) = if grid {
            (self.album_at(self.y), self.album_at(self.target))
        } else {
            (self.y, self.target)
        };
        let gap = to - from;
        // Limit catch-up after a missed refresh, but settle after a long pause.
        let dt = if dt < 0.25 { dt.min(0.025) } else { dt };
        let step = self.glide.advance(gap - self.glide.residual, dt) + self.glide.residual;
        let previous = self.y;
        let next = from + step.clamp(gap.min(0.), gap.max(0.));
        let y = if grid { self.y_at(next) } else { next };
        self.y = y.clamp(previous.min(self.target), previous.max(self.target));
        // Carry subpixel motion across frames. A rounded-away step near the
        // bottom of a large library must not snap the entire remaining gap.
        let applied = if grid { self.album_at(self.y) } else { self.y };
        self.glide.residual = step - (applied - from);
        if (self.target - self.y).abs() < 0.15 || next == to {
            self.y = self.target;
            self.glide = Glide::default();
            self.last = None;
            false
        } else {
            self.last = Some(now);
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bursts_accelerate_but_never_carry_across_a_pause_or_reversal() {
        let mut s = LibraryScroll {
            albums: vec![0.],
            // Equal scrollable ranges so a grid pixel maps to one track pixel.
            rows: vec![0., 50000. - HEADER],
            ..Default::default()
        };
        let now = Instant::now();
        let ms = |n| now + std::time::Duration::from_millis(n);
        s.frame(now, 800., 50000.);
        for i in 0..12 {
            let prev = s.target;
            s.input(96., true, ms(i * 10));
            let step = s.target - prev;
            if i == 0 {
                assert!((step - 96.).abs() < 0.01);
            }
            if i == 11 {
                assert!((step - 148.8).abs() < 0.01);
            }
            s.frame(ms(i * 10), 800., 50000.);
        }
        let y = s.y;
        s.input(-96., true, ms(120));
        assert!((s.target - y + 96.).abs() < 0.01);
        let prev = s.target;
        s.input(-96., true, ms(350));
        assert!((s.target - prev + 96.).abs() < 0.01);
        s.input(90000., true, ms(360));
        assert_eq!(s.target, s.max);
    }

    #[test]
    fn a_single_three_line_wheel_event_keeps_its_original_distance() {
        let mut s = LibraryScroll {
            albums: vec![0.],
            rows: vec![0., 10000.],
            ..Default::default()
        };
        let now = Instant::now();
        s.frame(now, 800., 160.);
        s.input(288., false, now);
        assert_eq!(s.target, 288.);
        s.input(288., false, now + std::time::Duration::from_millis(100));
        assert_eq!(s.target, 576.);
    }

    #[test]
    fn empty_and_short_grids() {
        let mut s = LibraryScroll::default();
        let now = Instant::now();
        assert!(!s.frame(now, 400., 0.));
        s.wheel(120., true);
        assert_eq!(s.grid_y(), 0.);
        s.albums = vec![0.];
        s.rows = vec![0., 800.];
        s.frame(now, 400., 160.);
        s.wheel(120., true);
        assert!(s.frame(now, 400., 160.));
        assert_eq!(s.target, 120.);
        assert_eq!(s.grid_y(), 0.);
        assert!(!s.frame(now, 900., 160.));
        assert_eq!(s.y, 0.);
    }

    #[test]
    fn reversing_does_not_wait_for_pending_motion() {
        let mut s = LibraryScroll {
            albums: vec![0.],
            rows: vec![0., 1800.],
            ..Default::default()
        };
        let now = Instant::now();
        s.frame(now, 400., 160.);
        s.wheel(800., false);
        s.frame(now, 400., 160.);
        let previous = s.y;
        // A gentle first frame, then immediate reversal without coasting forward.
        assert!((10.0..40.0).contains(&previous));
        s.wheel(-40., false);
        s.frame(now, 400., 160.);
        assert!(s.y < previous);
    }

    #[test]
    fn linked_mapping_is_reversible_and_smooth_across_album_boundaries() {
        let s = LibraryScroll {
            albums: vec![0., 100., 1200.],
            rows: vec![0., 100., 1200., 1300.],
            ..Default::default()
        };
        let mut last = -1.;
        for i in 0..=300 {
            let pos = i as f32 / 100.;
            let y = s.y_at(pos);
            assert!(y > last);
            assert!((s.album_at(y) - pos).abs() < 0.00001);
            last = y;
        }
        for i in 1..s.albums.len() {
            assert_eq!(s.curve(i - 1).end, s.curve(i).start);
        }
    }

    #[test]
    fn repeated_ticks_keep_velocity_and_settle_without_overshoot() {
        let now = Instant::now();
        for grid in [false, true] {
            let mut s = LibraryScroll {
                albums: vec![0., 100., 800., 950.],
                rows: vec![0., 100., 800., 950., 1800.],
                ..Default::default()
            };
            s.frame(now, 400., 1000.);
            s.wheel(120., grid);
            for i in 1..=90 {
                let before = s.y;
                if i == 4 {
                    let v = s.glide.velocity;
                    let a = s.glide.acceleration;
                    assert!(v > 0.);
                    s.wheel(120., grid);
                    assert_eq!(s.glide.velocity, v);
                    assert_eq!(s.glide.acceleration, a);
                }
                s.frame(now + std::time::Duration::from_millis(i * 8), 400., 1000.);
                assert!(s.y >= before && s.y <= s.target);
            }
            assert_eq!(s.y, s.target);
            assert_eq!(s.glide.velocity, 0.);
            assert_eq!(s.glide.acceleration, 0.);
            assert!(s.last.is_none());
        }
    }

    #[test]
    fn small_steps_at_large_offsets_do_not_snap() {
        let now = Instant::now();
        let mut s = LibraryScroll {
            albums: vec![0.],
            rows: vec![0., 5_000_000.],
            y: 4_000_000.,
            target: 4_000_004.,
            ..Default::default()
        };
        assert!(s.frame(now, 400., 0.));
        for i in 1..=100 {
            s.frame(now + std::time::Duration::from_millis(i * 5), 400., 0.);
        }
        assert_eq!(s.y, s.target);
    }

    #[test]
    fn fractional_motion_is_consistent_across_refresh_rates() {
        let now = Instant::now();
        let sample = |frames: u32| {
            let mut s = LibraryScroll {
                albums: vec![0.],
                rows: vec![0., 1800.],
                ..Default::default()
            };
            s.frame(now, 400., 160.);
            for _ in 0..120 {
                s.input(0.5, false, now);
            }
            assert_eq!(s.target, 60.);
            s.frame(now, 400., 160.);
            for i in 1..=frames {
                let t = std::time::Duration::from_secs_f64(0.05 * i as f64 / frames as f64);
                s.frame(now + t, 400., 160.);
            }
            s.y
        };
        assert!((sample(3) - sample(6)).abs() < 0.01);
    }

    #[test]
    fn linked_scroll_round_trip() {
        let mut s = LibraryScroll {
            albums: vec![0., 100., 500.],
            rows: vec![0., 100., 500., 700.],
            ..Default::default()
        };
        let now = Instant::now();
        let frame = |s: &mut LibraryScroll, t| s.frame(t, 234., 634.);
        frame(&mut s, now);
        assert!(!s.wheel(-80., true));
        assert!(s.wheel(200., true));
        assert_eq!(s.target, 100.);
        assert!(frame(&mut s, now));
        assert!(s.y > 0. && s.y < 100.);
        assert!(s.wheel(400., false));
        assert!(!s.wheel(10., true));
        assert!(!frame(&mut s, now + std::time::Duration::from_secs(1)));
        assert_eq!(s.grid_y(), 400.);
        s.wheel(-400., true);
        assert_eq!(s.target, 0.);
    }
}
