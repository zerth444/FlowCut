//! Shared integer canvas geometry used by preview and export.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Canvas {
    #[default]
    Wide,
    Portrait,
    Square,
}
impl Canvas {
    pub fn dimensions(self, short: u32) -> [u32; 2] {
        let long = short.saturating_mul(16) / 9 / 2 * 2;
        match self {
            Self::Wide => [long, short],
            Self::Portrait => [short, long],
            Self::Square => [short, short],
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Wide => "16:9",
            Self::Portrait => "9:16",
            Self::Square => "1:1",
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Framing {
    pub fill: bool,
    /// Position in the movable axis, from -100 (start) through 0 (centre) to +100 (end).
    pub x: i8,
    pub y: i8,
}
/// Integer coordinates in pixels: source crop xywh and destination rectangle xywh.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Placement {
    pub source: [u32; 4],
    pub dest: [u32; 4],
}
impl Framing {
    /// Canvas sizes are even for H.264. Align crops to chroma sample boundaries.
    pub fn geometry(self, [sw, sh]: [u32; 2], [w, h]: [u32; 2]) -> Placement {
        let sw = sw.max(1);
        let sh = sh.max(1);
        let w = w.max(2);
        let h = h.max(2);
        let even = |v: f64, limit: u32| ((v.round().max(2.) as u32) / 2 * 2).min(limit);
        let at = |room: u32, slider: i8| {
            ((u64::from(room) * (i64::from(slider.clamp(-100, 100)) + 100) as u64 / 200) as u32) / 2
                * 2
        };
        let wide = u64::from(sw) * u64::from(h) > u64::from(sh) * u64::from(w);
        if self.fill {
            let (cw, ch) = if wide {
                (even(f64::from(sh) * f64::from(w) / f64::from(h), sw), sh)
            } else {
                (sw, even(f64::from(sw) * f64::from(h) / f64::from(w), sh))
            };
            Placement {
                source: [at(sw - cw, self.x), at(sh - ch, self.y), cw, ch],
                dest: [0, 0, w, h],
            }
        } else {
            let (dw, dh) = if wide {
                (w, even(f64::from(w) * f64::from(sh) / f64::from(sw), h))
            } else {
                (even(f64::from(h) * f64::from(sw) / f64::from(sh), w), h)
            };
            Placement {
                source: [0, 0, sw, sh],
                dest: [at(w - dw, 0), at(h - dh, 0), dw, dh],
            }
        }
    }
}
/// Placement of a clip's virtual canvas; integer percentages stay portable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Transform {
    pub scale: u8,
    /// Offset in 1/200th of the full canvas. Negative values go left or up.
    pub x: i8,
    pub y: i8,
    pub opacity: u8,
}
impl Default for Transform {
    fn default() -> Self {
        Self {
            scale: 100,
            x: 0,
            y: 0,
            opacity: 100,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompositePlacement {
    pub source: [u32; 4],
    pub offset: [i32; 2],
    pub size: [u32; 2],
    pub opacity: u8,
}
impl Transform {
    pub fn opacity(self) -> u8 {
        self.opacity.min(100)
    }

    pub fn place(self, framing: Framing, source: [u32; 2], canvas: [u32; 2]) -> CompositePlacement {
        let [w, h] = canvas.map(|v| v.clamp(2, 1_000_000));
        let scale = u64::from(self.scale.clamp(10, 200));
        let scaled = |v| ((u64::from(v) * scale + 100) / 200 * 2).max(2) as u32;
        let [tw, th] = [scaled(w), scaled(h)];
        let f = framing.geometry(source, [tw, th]);
        let origin = |base: u32, virtual_size: u32, value: i8| {
            (((base as i32 - virtual_size as i32) / 2)
                + (base as i32 * i32::from(value.clamp(-100, 100)) / 200))
                / 2
                * 2
        };
        let [x, y, dw, dh] = f.dest;
        CompositePlacement {
            source: f.source,
            offset: [
                origin(w, tw, self.x) + x as i32,
                origin(h, th, self.y) + y as i32,
            ],
            size: [dw, dh],
            opacity: self.opacity(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn transform_makes_same_source_crop_and_offsets_inside_pip() {
        let fit = Transform {
            scale: 50,
            x: 38,
            y: 0,
            opacity: 50,
        };
        let wide = fit.place(Framing::default(), [640, 360], [1920, 1080]);
        assert_eq!(wide.source, [0, 0, 640, 360]);
        assert_eq!(wide.size, [960, 540]);
        assert_eq!(wide.offset, [844, 270]);
        let fill = Framing {
            fill: true,
            x: 100,
            y: 0,
        };
        let portrait = fit.place(fill, [640, 360], [1080, 1920]);
        assert_eq!(portrait.size, [540, 960]);
        assert_eq!(portrait.source, [438, 0, 202, 360]);
        assert_eq!(portrait.opacity, 50);
    }

    #[test]
    fn canvas_sizes() {
        assert_eq!(Canvas::Wide.dimensions(1080), [1920, 1080]);
        assert_eq!(Canvas::Portrait.dimensions(1080), [1080, 1920]);
        assert_eq!(Canvas::Square.dimensions(1080), [1080, 1080]);
    }
    #[test]
    fn crop_tracks_anchor() {
        let f = Framing {
            fill: true,
            x: 100,
            y: 0,
        };
        assert_eq!(
            f.geometry([640, 360], [720, 720]).source,
            [280, 0, 360, 360]
        );
        assert_eq!(
            Framing { x: -100, ..f }
                .geometry([640, 360], [720, 720])
                .source,
            [0, 0, 360, 360]
        );
        assert_eq!(
            Framing { y: 100, ..f }
                .geometry([360, 640], [720, 720])
                .source,
            [0, 280, 360, 360]
        );
    }
    #[test]
    fn fit_preserves_all_and_pads() {
        let p = Framing::default().geometry([640, 360], [720, 720]);
        assert_eq!(p.source, [0, 0, 640, 360]);
        assert_eq!(p.dest, [0, 158, 720, 404]);
    }
    #[allow(clippy::unwrap_used)]
    #[test]
    fn legacy_timeline() {
        let t: crate::Timeline = serde_json::from_str("{}").unwrap();
        assert_eq!(t.canvas, Canvas::Wide);
        let c = crate::Clip::new(crate::new_id());
        let mut val = serde_json::to_value(c).unwrap();
        val.as_object_mut().unwrap().remove("framing");
        let restored: crate::Clip = serde_json::from_value(val).unwrap();
        assert_eq!(restored.framing, Framing::default());
    }
}
