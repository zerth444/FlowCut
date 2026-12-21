//! Multitrack preview geometry and a bounded premultiplied dissolve.
use egui::{Color32, ColorImage, TextureHandle};
use freecut_core::CompositePlacement;

pub(crate) struct Layer {
    pub texture: TextureHandle,
    pub source: [u32; 2],
    pub placement: CompositePlacement,
    pub gain: f64,
    pub opacity: f64,
}

pub(crate) struct Raster<'a> {
    pub image: &'a ColorImage,
    pub source: [u32; 2],
    pub placement: CompositePlacement,
    pub gain: f64,
    pub opacity: f64,
}

impl Raster<'_> {
    fn at(&self, x: i32, y: i32) -> [u8; 4] {
        let p = self.placement;
        let [dx, dy] = p.offset;
        let [w, h] = p.size;
        let rx = x - dx;
        let ry = y - dy;
        if rx < 0 || ry < 0 || rx as u32 >= w || ry as u32 >= h {
            return [0; 4];
        }
        let [l, t, cw, ch] = p.source;
        let [iw, ih] = self.image.size;
        let sample = |d: i32, axis: u32, start: u32, range: u32, src: u32, decoded: usize| {
            let frac = (f64::from(start)
                + (f64::from(d) + 0.5) * f64::from(range) / f64::from(axis))
                / f64::from(src.max(1));
            ((frac * decoded as f64) as usize).min(decoded - 1)
        };
        let sx = sample(rx, w, l, cw, self.source[0], iw);
        let sy = sample(ry, h, t, ch, self.source[1], ih);
        self.image.pixels[sy * iw + sx].to_array()
    }

    fn amount(&self) -> f64 {
        self.opacity / 100.0
    }
}

pub(crate) fn dissolve(
    canvas: [u32; 2],
    a: Option<Raster<'_>>,
    b: Option<Raster<'_>>,
    p: f64,
) -> ColorImage {
    let edge = canvas[0].max(canvas[1]).max(1);
    let [w, h] = canvas
        .map(|v| ((u64::from(v) * u64::from(edge.min(480)) / u64::from(edge)).max(1)) as usize);
    let p = p.clamp(0.0, 1.0);
    let wa = a.as_ref().map_or(0.0, |a| a.amount() * (1.0 - p));
    let wb = b.as_ref().map_or(0.0, |b| b.amount() * p);
    let ra = wa * a.as_ref().map_or(1.0, |r| r.gain);
    let rb = wb * b.as_ref().map_or(1.0, |r| r.gain);
    let mut image = ColorImage::filled([w, h], Color32::TRANSPARENT);
    let xs: Vec<_> = (0..w)
        .map(|x| (x as f64 * f64::from(canvas[0]) / w as f64) as i32)
        .collect();
    for y in 0..h {
        let sy = (y as f64 * f64::from(canvas[1]) / h as f64) as i32;
        for (x, sx) in xs.iter().copied().enumerate() {
            let pa = a.as_ref().map_or([0; 4], |r| r.at(sx, sy));
            let pb = b.as_ref().map_or([0; 4], |r| r.at(sx, sy));
            let f = |i: usize| (ra * f64::from(pa[i]) + rb * f64::from(pb[i])).round() as u8;
            let alpha = (wa * f64::from(pa[3]) + wb * f64::from(pb[3])).round() as u8;
            image.pixels[y * w + x] = Color32::from_rgba_premultiplied(f(0), f(1), f(2), alpha);
        }
    }
    image
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn video_fade_darkens_without_revealing_the_backdrop() {
        let image = ColorImage::filled([2, 2], Color32::RED);
        let outgoing = Raster {
            image: &image,
            source: [2, 2],
            gain: 0.0,
            opacity: 100.0,
            placement: CompositePlacement {
                source: [0, 0, 2, 2],
                offset: [0, 0],
                size: [2, 2],
                opacity: 100,
            },
        };
        let result = dissolve([2, 2], Some(outgoing), None, 0.0);
        // Alpha = 255 hides a green lower layer; with alpha 0 the blend would be green.
        assert_eq!(result.pixels[0], Color32::BLACK);
    }

    #[test]
    fn dissolve_is_a_single_premultiplied_layer() {
        let red = ColorImage::filled([2, 2], Color32::RED);
        let blue = ColorImage::filled([2, 2], Color32::BLUE);
        let spec = |image, opacity, dx| Raster {
            image,
            source: [2, 2],
            gain: 1.0,
            opacity: f64::from(opacity),
            placement: CompositePlacement {
                source: [0, 0, 2, 2],
                offset: [dx, 0],
                size: [2, 2],
                opacity,
            },
        };
        let rgba = dissolve(
            [3, 2],
            Some(spec(&red, 50, 0)),
            Some(spec(&blue, 25, 1)),
            0.5,
        );
        assert_eq!(rgba.pixels[0].to_array(), [64, 0, 0, 64]);
        assert_eq!(rgba.pixels[1].to_array(), [64, 0, 32, 96]);
        assert_eq!(rgba.pixels[2].to_array(), [0, 0, 32, 32]);
        let end = dissolve(
            [3, 2],
            Some(spec(&red, 50, 0)),
            Some(spec(&blue, 25, 1)),
            1.0,
        );
        assert_eq!(end.pixels[0], Color32::TRANSPARENT);
        assert_eq!(end.pixels[1].to_array(), [0, 0, 64, 64]);
    }
}
