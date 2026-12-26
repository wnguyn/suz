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
    album_rows: Vec<usize>,
    row_count: usize,
    total_height: f32,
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
    // Index only album headers. Track offsets within an album are uniform.
    pub fn layout(&mut self, track_counts: impl Iterator<Item = usize>) {
        self.albums.clear();
        self.album_rows.clear();
        self.row_count = 0;
        self.total_height = 0.;
        for count in track_counts {
            self.albums.push(self.total_height);
            self.album_rows.push(self.row_count);
            self.row_count += 1 + count;
            self.total_height += ALBUM + TRACK * count as f32;
        }
    }

    pub fn row(&self, ix: usize) -> Option<(usize, usize)> {
        if ix >= self.row_count {
            return None;
        }
        let album = self.album_rows.partition_point(|&start| start <= ix) - 1;
        Some((album, ix - self.album_rows[album]))
    }

    // Return the first intersecting row, exclusive end, and first row's screen offset.
    pub fn viewport(&self, height: f32) -> (usize, usize, f32) {
        let locate = |y: f32| {
            if y >= self.total_height {
                return (self.row_count, self.total_height);
            }
            let album = self.albums.partition_point(|&top| top <= y) - 1;
            let top = self.albums[album];
            let header = self.album_rows[album];
            if y < top + ALBUM {
                return (header, top);
            }
            let track = ((y - top - ALBUM) / TRACK) as usize;
            (header + 1 + track, top + ALBUM + TRACK * track as f32)
        };
        let bottom = self.y + height.max(0.);
        let (first, top) = locate(self.y);
        let (last, last_top) = locate(bottom);
        let end = last + usize::from(last < self.row_count && last_top < bottom);
        (first, end, top - self.y)
    }

    pub fn jump_bottom(&mut self) {
        self.reset();
        // The next frame clamps both positions to the current viewport.
        self.y = self.total_height;
        self.target = self.y;
    }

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
        let boundary = |n| self.albums.get(n).copied().unwrap_or(self.total_height);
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

    /// During a long fling, tiles passing through the viewport only need
    /// their preview. Always request full detail as the glide settles.
    pub fn passing_tiles(&self, tile: f32) -> bool {
        self.y != self.target
            && self.grid_max > 0.
            && self.span > 0.
            && (self.album_at(self.target) - self.album_at(self.y)).abs() * self.grid_max
                > tile * self.span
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
        self.max = (self.total_height - (height - HEADER).max(0.)).max(0.);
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
    fn compact_layout_matches_expanded_rows() {
        let mut s = LibraryScroll::default();
        s.layout([2, 0, 1].into_iter());
        let offsets = [0., 52., 74., 96., 148., 200., 222.];
        for (ix, row) in [(0, 0), (0, 1), (0, 2), (1, 0), (2, 0), (2, 1)]
            .into_iter()
            .enumerate()
        {
            assert_eq!(s.row(ix), Some(row));
        }
        assert_eq!(s.row(6), None);
        for half_pixel in 0..444 {
            s.y = half_pixel as f32 / 2.;
            for height in [1., TRACK, ALBUM, 500.] {
                let first = offsets.partition_point(|&p| p <= s.y) - 1;
                let end = offsets.partition_point(|&p| p < s.y + height).min(6);
                assert_eq!(s.viewport(height), (first, end, offsets[first] - s.y));
            }
        }
    }

    #[test]
    fn passing_tiles_end_with_a_full_detail_frame() {
        let mut s = LibraryScroll::default();
        s.layout([10; 100].into_iter());
        let mut now = Instant::now();
        s.frame(now, 400., 3200.);
        assert!(!s.passing_tiles(128.));
        assert!(s.input(600., true, now));
        assert!(s.passing_tiles(128.));
        for _ in 0..100 {
            now += std::time::Duration::from_millis(16);
            if !s.frame(now, 400., 3200.) {
                break;
            }
        }
        assert_eq!(s.direction(), std::cmp::Ordering::Equal);
        assert!(!s.passing_tiles(128.));
    }

    #[test]
    fn jumps_reach_both_edges_without_gliding() {
        let mut s = LibraryScroll::default();
        let now = Instant::now();
        s.layout([2, 0, 100_000].into_iter());
        s.frame(now, 400., 900.);
        s.input(100., true, now);
        s.jump_bottom();
        assert!(!s.frame(now, 400., 900.));
        assert_eq!(s.grid_y(), 500.);
        assert_eq!(s.viewport(400. - HEADER).1, 100_005);
        s.reset();
        assert!(!s.frame(now, 400., 900.));
        assert_eq!(s.grid_y(), 0.);
        s.layout(std::iter::empty());
        s.jump_bottom();
        assert!(!s.frame(now, 400., 0.));
        assert_eq!(s.viewport(400.), (0, 0, 0.));
    }
    #[test]
    fn bursts_accelerate_but_never_carry_across_a_pause_or_reversal() {
        let mut s = LibraryScroll {
            albums: vec![0.],
            // Equal scrollable ranges so a grid pixel maps to one track pixel.
            total_height: 50000. - HEADER,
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
            total_height: 10000.,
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
        s.total_height = 800.;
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
            total_height: 1800.,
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
            total_height: 1300.,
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
                total_height: 1800.,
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
            total_height: 5_000_000.,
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
                total_height: 1800.,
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
            total_height: 700.,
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
