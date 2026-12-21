//! Clip-local, deterministic SDR RGB correction. No pixel alpha or clocks.
use serde::{Deserialize, Serialize};
use std::fmt;

pub const LEVEL_MAX: u16 = 1000;
pub const MIN_NODE_GAP: u16 = 64;
pub const EXPOSURE_MAX: i16 = 250;
pub const COLOR_MAX: i16 = 100;
pub const HUE_MAX: i16 = 60;
pub const NODES: usize = 6;
pub const BANDS: usize = 6;
pub const CHANNELS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Band {
    pub hue: i16,
    pub saturation: i16,
    pub lightness: i16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct Point {
    pub x: u16,
    pub y: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Curve {
    count: u8,
    points: [Point; NODES],
}
impl Default for Curve {
    fn default() -> Self {
        let mut points = [Point::default(); NODES];
        points[1] = Point {
            x: LEVEL_MAX,
            y: LEVEL_MAX,
        };
        Self { count: 2, points }
    }
}
impl Curve {
    pub fn points(&self) -> &[Point] {
        &self.points[..usize::from(self.count).clamp(2, NODES)]
    }
    pub fn is_identity(&self) -> bool {
        self.points().iter().all(|p| p.x == p.y)
    }
    pub fn validate(&self) -> Result<(), ColorIssue> {
        if !(2..=NODES as u8).contains(&self.count) {
            return Err(ColorIssue::Curve);
        }
        let pts = self.points();
        if pts.first().is_none_or(|n| n.x != 0)
            || pts.last().is_none_or(|n| n.x != LEVEL_MAX)
            || pts.iter().any(|p| p.y > LEVEL_MAX)
            || pts
                .windows(2)
                .any(|w| w[1].x.saturating_sub(w[0].x) < MIN_NODE_GAP)
            || self.points[pts.len()..]
                .iter()
                .any(|p| *p != Point::default())
        {
            return Err(ColorIssue::Curve);
        }
        Ok(())
    }
    /// Fixed end abscissas, unique increasing knots. Reject invalid changes
    /// without modifying the curve. Ordinate may change on either endpoint.
    pub fn set(&mut self, index: usize, point: Point) -> bool {
        let pts = self.points();
        if index >= pts.len()
            || point.y > LEVEL_MAX
            || point.x > LEVEL_MAX
            || (index == 0 && point.x != 0)
            || (index + 1 == pts.len() && point.x != LEVEL_MAX)
            || (index > 0 && point.x.saturating_sub(pts[index - 1].x) < MIN_NODE_GAP)
            || (index + 1 < pts.len() && pts[index + 1].x.saturating_sub(point.x) < MIN_NODE_GAP)
        {
            return false;
        }
        self.points[index] = point;
        true
    }
    pub fn insert(&mut self, point: Point) -> Option<usize> {
        let pts = self.points();
        let n = pts.len();
        if n == NODES || point.y > LEVEL_MAX || point.x == 0 || point.x >= LEVEL_MAX {
            return None;
        }
        let i = pts.partition_point(|p| p.x < point.x);
        if i == 0
            || i >= n
            || point.x.saturating_sub(pts[i - 1].x) < MIN_NODE_GAP
            || pts[i].x.saturating_sub(point.x) < MIN_NODE_GAP
        {
            return None;
        }
        self.points.copy_within(i..n, i + 1);
        self.points[i] = point;
        self.count += 1;
        Some(i)
    }
    pub fn add_in_largest_gap(&mut self) -> Option<usize> {
        let pair = self.points().windows(2).max_by_key(|w| w[1].x - w[0].x)?;
        if pair[1].x.saturating_sub(pair[0].x) < 2 * MIN_NODE_GAP {
            return None;
        }
        let x = u16::midpoint(pair[0].x, pair[1].x);
        let y = (self.sample(f64::from(x) / f64::from(LEVEL_MAX)) * f64::from(LEVEL_MAX)).round()
            as u16;
        self.insert(Point { x, y })
    }
    pub fn remove(&mut self, index: usize) -> bool {
        let n = self.points().len();
        if index == 0 || index >= n - 1 {
            return false;
        }
        self.points.copy_within(index + 1..n, index);
        self.points[n - 1] = Point::default();
        self.count -= 1;
        true
    }
    /// Monotone piecewise cubic, with harmonic tangents and no overshoot
    /// between successive knots. Extrema (including reversals) get flat slopes.
    pub fn sample(&self, input: f64) -> f64 {
        let x = unit(input);
        let pts = self.points();
        if self.is_identity() {
            return x;
        }
        let scale = f64::from(LEVEL_MAX);
        let x = x * scale;
        let i = pts
            .partition_point(|p| f64::from(p.x) < x)
            .clamp(1, pts.len() - 1)
            - 1;
        let a = pts[i];
        let b = pts[i + 1];
        let (ay, by) = (f64::from(a.y), f64::from(b.y));
        let dx = f64::from(b.x.saturating_sub(a.x)).max(1.0);
        let q = ((x - f64::from(a.x)) / dx).clamp(0.0, 1.0);
        let slope = |i: usize| {
            let d = |j: usize| {
                (f64::from(pts[j + 1].y) - f64::from(pts[j].y))
                    / f64::from(pts[j + 1].x.saturating_sub(pts[j].x)).max(1.0)
            };
            if i == 0 {
                d(0)
            } else if i + 1 == pts.len() {
                d(i - 1)
            } else {
                let (a, b) = (d(i - 1), d(i));
                if a * b <= 0.0 {
                    0.0
                } else {
                    2.0 * a * b / (a + b)
                }
            }
        };
        let q2 = q * q;
        let q3 = q * q2;
        let y = (2. * q3 - 3. * q2 + 1.) * ay
            + (q3 - 2. * q2 + q) * dx * slope(i)
            + (-2. * q3 + 3. * q2) * by
            + (q3 - q2) * dx * slope(i + 1);
        y.clamp(ay.min(by), ay.max(by)).clamp(0.0, scale) / scale
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Grade {
    /// Hundredths of a stop, linear-light SDR exposure.
    pub exposure: i16,
    pub temperature: i16,
    pub tint: i16,
    pub bands: [Band; BANDS],
    /// Master, R, G and B in this order.
    pub curves: [Curve; CHANNELS],
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorIssue {
    Range,
    Curve,
}
impl fmt::Display for ColorIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Range => "значение коррекции цвета вне допустимого диапазона",
            Self::Curve => "некорректные узлы цветовой кривой",
        })
    }
}
impl std::error::Error for ColorIssue {}

impl Grade {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
    pub fn is_neutral(&self) -> bool {
        self.exposure == 0
            && self.temperature == 0
            && self.tint == 0
            && self.bands.iter().all(|b| *b == Band::default())
            && self.curves.iter().all(Curve::is_identity)
    }
    pub fn validate(&self) -> Result<(), ColorIssue> {
        if !(-EXPOSURE_MAX..=EXPOSURE_MAX).contains(&self.exposure)
            || !(-COLOR_MAX..=COLOR_MAX).contains(&self.temperature)
            || !(-COLOR_MAX..=COLOR_MAX).contains(&self.tint)
            || self.bands.iter().any(|b| {
                !(-HUE_MAX..=HUE_MAX).contains(&b.hue)
                    || !(-COLOR_MAX..=COLOR_MAX).contains(&b.saturation)
                    || !(-COLOR_MAX..=COLOR_MAX).contains(&b.lightness)
            })
        {
            return Err(ColorIssue::Range);
        }
        self.curves.iter().try_for_each(Curve::validate)
    }
    pub fn compile(self) -> Result<GradeTransform, ColorIssue> {
        self.validate()?;
        let exposure = (f64::from(self.exposure) / 100.).exp2();
        let (temp, tint) = (
            f64::from(self.temperature) / 100.,
            f64::from(self.tint) / 100.,
        );
        let balance = [
            (0.55 * temp + 0.16 * tint).exp2(),
            (-0.35 * tint).exp2(),
            (-0.55 * temp + 0.16 * tint).exp2(),
        ];
        let luma = 0.2126 * balance[0] + 0.7152 * balance[1] + 0.0722 * balance[2];
        let gain = balance.map(|b| b * exposure / luma);
        Ok(GradeTransform {
            grade: self,
            gain,
            linear: self.exposure != 0 || self.temperature != 0 || self.tint != 0,
            bands: self.bands.iter().any(|b| *b != Band::default()),
        })
    }
}

fn unit(x: f64) -> f64 {
    if x.is_finite() {
        x.clamp(0.0, 1.0)
    } else {
        0.0
    }
}
fn to_linear(s: f64) -> f64 {
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}
fn to_encoded(x: f64) -> f64 {
    let x = unit(x);
    if x <= 0.0031308 {
        x * 12.92
    } else {
        1.055 * x.powf(1. / 2.4) - 0.055
    }
}
fn smooth(x: f64) -> f64 {
    let t = unit(x);
    t * t * (3. - 2. * t)
}

pub struct GradeTransform {
    grade: Grade,
    gain: [f64; 3],
    linear: bool,
    bands: bool,
}
impl GradeTransform {
    /// 1) sRGB transfer → linear exposure and white-balance → sRGB.
    /// 2) In encoded SDR, sample all HSL bands at the *same* original hue.
    ///    Blend neighboring edits smoothly; fade their effect to zero near grey.
    /// 3) Per-channel master curve then the corresponding R, G, or B curve.
    ///
    /// Alpha never enters this function.
    pub fn apply(&self, rgb: [f64; 3]) -> [f64; 3] {
        let mut rgb = rgb.map(unit);
        if self.linear {
            for (i, v) in rgb.iter_mut().enumerate() {
                *v = to_encoded(to_linear(*v) * self.gain[i]);
            }
        }
        if self.bands {
            let [h, s, l] = to_hsl(rgb);
            if s > 1e-10 {
                let mut delta = [0.; 3];
                let mut sum = 0.;
                for (i, b) in self.grade.bands.iter().enumerate() {
                    let distance = (h - 60. * i as f64 + 180.).rem_euclid(360.) - 180.;
                    let w = 1. - smooth((distance.abs() - 12.) / 36.);
                    sum += w;
                    let d = [
                        f64::from(b.hue),
                        f64::from(b.saturation) / 100.,
                        f64::from(b.lightness) / 100.,
                    ];
                    for (dst, src) in delta.iter_mut().zip(d) {
                        *dst += w * src;
                    }
                }
                // Relative HSL saturation can be maximal one code above
                // black (or below white). Gate on absolute chroma as well.
                let chroma = rgb[0].max(rgb[1]).max(rgb[2]) - rgb[0].min(rgb[1]).min(rgb[2]);
                let k = smooth(s / 0.16) * smooth(chroma / 0.08) / sum.max(1.);
                if delta != [0.; 3] {
                    let d = delta.map(|v| v * k);
                    let adjust = |value: f64, delta: f64| {
                        value + delta * (if delta > 0. { 1. - value } else { value })
                    };
                    rgb = from_hsl([
                        (h + d[0]).rem_euclid(360.),
                        adjust(s, d[1]),
                        adjust(l, d[2]),
                    ]);
                }
            }
        }
        for (i, v) in rgb.iter_mut().enumerate() {
            *v = self.grade.curves[i + 1].sample(self.grade.curves[0].sample(*v));
        }
        rgb
    }
}
fn to_hsl([r, g, b]: [f64; 3]) -> [f64; 3] {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let l = (max + min) / 2.;
    if d <= 1e-10 {
        return [0., 0., l];
    }
    let hue = if max == r {
        (g - b) / d
    } else if max == g {
        (b - r) / d + 2.
    } else {
        (r - g) / d + 4.
    };
    [
        (60. * hue).rem_euclid(360.),
        unit(d / (1. - (2. * l - 1.).abs())),
        l,
    ]
}
fn from_hsl([h, s, l]: [f64; 3]) -> [f64; 3] {
    let c = (1. - (2. * l - 1.).abs()) * s;
    let n = h / 60.;
    let x = c * (1. - ((n % 2.) - 1.).abs());
    let m = l - c / 2.;
    let rgb = match n as u8 {
        0 => [c, x, 0.],
        1 => [x, c, 0.],
        2 => [0., c, x],
        3 => [0., x, c],
        4 => [x, 0., c],
        _ => [c, 0., x],
    };
    rgb.map(|x| unit(x + m))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn render(g: Grade, rgb: [f64; 3]) -> [f64; 3] {
        g.compile().map_or([f64::NAN; 3], |p| p.apply(rgb))
    }
    #[test]
    fn exposure_temperature_tint_neutral_and_finite() {
        let grey = [0.45; 3];
        assert_eq!(render(Grade::default(), grey), grey);
        let exp = render(
            Grade {
                exposure: 100,
                ..Default::default()
            },
            grey,
        );
        assert!(exp[0] > 0.60 && exp[0] == exp[1] && exp[1] == exp[2]);
        let warm = render(
            Grade {
                temperature: 65,
                ..Default::default()
            },
            grey,
        );
        assert!(warm[0] > grey[0] && warm[2] < grey[2] && warm[0] > warm[1] && warm[1] > warm[2]);
        let tint = render(
            Grade {
                tint: 60,
                ..Default::default()
            },
            grey,
        );
        assert!(tint[0] > tint[1] && tint[0] == tint[2]);
        assert!(
            Grade {
                exposure: i16::MAX,
                ..Default::default()
            }
            .compile()
            .is_err()
        );
        assert!(
            render(Grade::default(), [f64::NAN, -0.4, 4.])
                .iter()
                .all(|v| (0.0..=1.0).contains(v))
        );
    }
    #[test]
    fn hue_membership_uses_same_input_and_wraps_smoothly() {
        let mut g = Grade::default();
        g.bands[0] = Band {
            hue: 60,
            saturation: 0,
            lightness: 0,
        };
        let red = [0.90, 0.13, 0.13];
        let changed = render(g, red);
        let [h, _, _] = to_hsl(changed);
        assert!((h - 60.).abs() < 1e-6);
        let green = [0.12, 0.82, 0.17];
        let blue = [0.08, 0.32, 0.92];
        for rgb in [green, blue, [0.53; 3]] {
            assert_eq!(render(g, rgb), rgb);
        }
        g.bands[1].lightness = -70;
        assert_eq!(render(g, red), changed);
        let a = render(g, from_hsl([359.99, 0.8, 0.48]));
        let b = render(g, from_hsl([0.01, 0.8, 0.48]));
        assert!(a.into_iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-3));
        let a = render(g, from_hsl([47.99, 0.8, 0.48]));
        let b = render(g, from_hsl([48.01, 0.8, 0.48]));
        assert!(a.into_iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-3));
    }
    #[test]
    fn hsl_does_not_blow_up_one_bit_chroma_in_the_shadows_or_highlights() {
        let mut grade = Grade::default();
        grade.bands[0].lightness = 100;
        for in_color in [
            [0.0; 3],
            [1. / 255., 0., 0.],
            [2. / 255., 1. / 255., 1. / 255.],
        ] {
            let out = render(grade, in_color);
            assert!(out.iter().all(|c| *c < 0.026), "shadow {out:?}");
        }
        assert!(render(grade, [0.85, 0.13, 0.13])[1] > 0.95);
        grade.bands[0].lightness = -100;
        let out = render(grade, [1., 254. / 255., 254. / 255.]);
        assert!(out.iter().all(|c| *c > 0.98), "highlight {out:?}");
    }
    #[test]
    fn curves_keep_ends_allow_precise_nodes_and_isolate_channels() {
        let mut g = Grade::default();
        let c = &mut g.curves[1];
        assert_eq!(c.insert(Point { x: 500, y: 650 }), Some(1));
        assert!(c.insert(Point { x: 500, y: 195 }).is_none());
        assert!(c.insert(Point { x: 501, y: 321 }).is_none());
        assert!(!c.set(1, Point { x: 1000, y: 800 }));
        assert!(!c.remove(0));
        assert_eq!(c.sample(0.), 0.);
        assert_eq!(c.sample(1.), 1.);
        assert!((c.sample(0.5) - 0.65).abs() < 1e-12);
        assert!(
            (1..=100).all(|n| c.sample(f64::from(n - 1) / 100.) <= c.sample(f64::from(n) / 100.))
        );
        assert_eq!(render(g, [0.5; 3]), [0.65, 0.5, 0.5]);
        let json = serde_json::to_string(&g);
        assert!(
            json.ok()
                .and_then(|j| serde_json::from_str::<Grade>(&j).ok())
                == Some(g)
        );
    }
}
