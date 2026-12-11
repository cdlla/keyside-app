//! Pointer mapping from viewer pixels to the kvmd absolute range (spec §4.5).

/// A rectangle in viewer pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// Fits a video of `video_w` x `video_h` inside an area, preserving aspect ratio and centring it.
/// Returns `None` if any input is zero.
pub fn fit_rect(area_w: f64, area_h: f64, video_w: u32, video_h: u32) -> Option<Rect> {
    if area_w == 0.0 || area_h == 0.0 || video_w == 0 || video_h == 0 {
        return None;
    }
    let (vw, vh) = (f64::from(video_w), f64::from(video_h));
    let scale = (area_w / vw).min(area_h / vh);
    let (w, h) = (vw * scale, vh * scale);
    Some(Rect { x: (area_w - w) / 2.0, y: (area_h - h) / 2.0, w, h })
}

/// Maps a viewer point onto the kvmd absolute range (-32768..=32767), clamped to the video rect.
pub fn to_absolute(px: f64, py: f64, video: Rect) -> (i16, i16) {
    (axis(px, video.x, video.w), axis(py, video.y, video.h))
}

/// The viewer point that [`to_absolute`] maps onto (`x`, `y`).
pub fn from_absolute(x: i16, y: i16, video: Rect) -> (f64, f64) {
    let back = |v: i16, origin: f64, size: f64| origin + (f64::from(v) + 32768.0) * (size - 1.0) / 65535.0;
    (back(x, video.x, video.w), back(y, video.y, video.h))
}

fn axis(p: f64, origin: f64, size: f64) -> i16 {
    // JavaScript-style rounding: floor(v + 0.5), so exact halves round towards +infinity.
    let v = ((p - origin) * 65535.0 / (size - 1.0) - 32768.0 + 0.5).floor();
    v.clamp(-32768.0, 32767.0) as i16
}

/// Turns smooth scroll deltas into discrete wheel steps of `rate`.
pub struct ScrollAccumulator {
    rate: i8,
    acc_x: f64,
    acc_y: f64,
}

impl ScrollAccumulator {
    pub fn new(rate: i8) -> Self {
        Self { rate, acc_x: 0.0, acc_y: 0.0 }
    }

    /// Adds deltas and returns a wheel step when an axis crosses a whole step.
    /// A zero delta leaves that axis untouched; a sign flip resets it.
    pub fn push(&mut self, dx: f64, dy: f64) -> Option<(i8, i8)> {
        let sx = Self::step(&mut self.acc_x, dx, self.rate);
        let sy = Self::step(&mut self.acc_y, dy, self.rate);
        if sx == 0 && sy == 0 { None } else { Some((sx, sy)) }
    }

    fn step(acc: &mut f64, delta: f64, rate: i8) -> i8 {
        if delta == 0.0 {
            return 0;
        }
        if *acc != 0.0 && acc.signum() != delta.signum() {
            *acc = 0.0;
        }
        *acc += delta;
        if acc.abs() >= 1.0 {
            let out = -(acc.signum() as i8) * rate;
            *acc = 0.0;
            out
        } else {
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_rect_letterboxes() {
        assert_eq!(fit_rect(1600.0, 1000.0, 1920, 1080), Some(Rect { x: 0.0, y: 50.0, w: 1600.0, h: 900.0 }));
        assert_eq!(fit_rect(1000.0, 1000.0, 500, 1000), Some(Rect { x: 250.0, y: 0.0, w: 500.0, h: 1000.0 }));
        assert_eq!(fit_rect(1000.0, 1000.0, 0, 1000), None);
    }
    const R: Rect = Rect { x: 0.0, y: 50.0, w: 1600.0, h: 900.0 };
    #[test]
    fn to_absolute_maps_corners_and_centre() {
        assert_eq!(to_absolute(0.0, 50.0, R), (-32768, -32768));
        assert_eq!(to_absolute(1599.0, 949.0, R), (32767, 32767));
        assert_eq!(to_absolute(799.5, 499.5, R), (0, 0)); // JS Math.round(-0.5) == 0; f64::round would give -1
    }
    #[test]
    fn to_absolute_clamps_outside_points() {
        assert_eq!(to_absolute(-10.0, 0.0, R), (-32768, -32768));
        assert_eq!(to_absolute(5000.0, 5000.0, R), (32767, 32767));
    }
    #[test]
    fn from_absolute_is_the_way_back() {
        assert_eq!(from_absolute(-32768, -32768, R), (0.0, 50.0));
        assert_eq!(from_absolute(32767, 32767, R), (1599.0, 949.0));
        for v in (i16::MIN..=i16::MAX).step_by(7) {
            let (x, y) = from_absolute(v, v, R);
            assert_eq!(to_absolute(x, y, R), (v, v));
        }
    }
    #[test]
    fn scroll_steps() {
        let mut s = ScrollAccumulator::new(5);
        assert_eq!(s.push(0.0, 1.0), Some((0, -5)));
        assert_eq!(s.push(0.0, -1.0), Some((0, 5)));
        assert_eq!(s.push(1.0, 0.0), Some((-5, 0)));
        assert_eq!(s.push(0.0, 0.4), None);
        assert_eq!(s.push(0.0, 0.4), None);
        assert_eq!(s.push(0.0, 0.4), Some((0, -5)));
        assert_eq!(s.push(0.0, 0.6), None);
        assert_eq!(s.push(0.0, -0.3), None); // direction change resets the accumulator
        assert_eq!(s.push(0.0, -0.8), Some((0, 5)));
    }
}
