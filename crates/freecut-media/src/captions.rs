//! The same transparent raster is used in the editor and export, without libass.
use fontdue::{Font, FontSettings, Metrics};
use freecut_core::{
    Canvas,
    captions::{Cue, TextAnchor},
};
use std::collections::HashMap;
use std::sync::OnceLock;
pub const MAX_SIMULTANEOUS: usize = 32;

#[derive(Debug, thiserror::Error)]
pub enum LayoutError {
    #[error("Не удалось открыть встроенный шрифт Ubuntu Light")]
    Font,
    #[error("Шрифт не содержит знак U+{0:04X}; текст сохраняется в SRT")]
    MissingGlyph(u32),
    #[error(
        "Вместе активные титры не помещаются в безопасную зону. Уменьшите размер или поменяйте время/позицию"
    )]
    Overflow,
}

#[derive(Default)]
pub struct Renderer {
    glyphs: HashMap<(u8, char), (Metrics, Vec<u8>)>,
}
pub struct Raster {
    pub size: [u32; 2],
    /// Straight RGBA, suitable for PNG and egui's unmultiplied image loader.
    pub rgba: Vec<u8>,
}
struct Block<'a> {
    cue: &'a Cue,
    px: u8,
    lines: Vec<(String, i32)>,
    line_h: i32,
    ascent: i32,
    pad: i32,
    w: i32,
    h: i32,
    y: i32,
}
fn font() -> Result<&'static Font, LayoutError> {
    static FONT: OnceLock<Option<Font>> = OnceLock::new();
    FONT.get_or_init(|| {
        Font::from_bytes(epaint_default_fonts::UBUNTU_LIGHT, FontSettings::default()).ok()
    })
    .as_ref()
    .ok_or(LayoutError::Font)
}

impl Renderer {
    pub fn render(&mut self, canvas: Canvas, cues: &[&Cue]) -> Result<Raster, LayoutError> {
        if cues.len() > MAX_SIMULTANEOUS {
            return Err(LayoutError::Overflow);
        }
        let size = canvas.dimensions(720);
        let [w, h] = size.map(|n| n as i32);
        let font = font()?;
        let pad_x = (w / 12).max(12);
        let pad_y = (h / 10).max(12);
        let gap = (h / 72).max(6);
        let mut top = pad_y;
        let mut bottom = h - pad_y;
        let mut blocks = Vec::new();
        for cue in cues {
            let px = (f32::from(cue.style.size) * 7.2).round() as u8;
            let p = f32::from(px);
            let line = font.horizontal_line_metrics(p).ok_or(LayoutError::Font)?;
            let line_h = line.new_line_size.ceil() as i32;
            let ascent = line.ascent.ceil() as i32;
            let pad = (i32::from(px) / 4).max(5);
            let usable = w - 2 * pad_x - 2 * pad;
            let mut lines = Vec::new();
            for paragraph in cue.text.lines() {
                lines.extend(wrap(font, paragraph, p, usable)?);
            }
            let bw = lines.iter().map(|(_, n)| *n).max().unwrap_or(1) + 2 * pad;
            let bh = i32::try_from(lines.len())
                .unwrap_or(i32::MAX)
                .saturating_mul(line_h)
                + 2 * pad;
            if bw > w - 2 * pad_x || bh > bottom - top {
                return Err(LayoutError::Overflow);
            }
            let y = match cue.style.anchor {
                TextAnchor::Top => {
                    let y = top;
                    top += bh + gap;
                    y
                }
                TextAnchor::Bottom => {
                    bottom -= bh + gap;
                    bottom + gap
                }
            };
            blocks.push(Block {
                cue,
                px,
                lines,
                line_h,
                ascent,
                pad,
                w: bw,
                h: bh,
                y,
            });
        }

        let mut rgba = vec![0; (w * h * 4) as usize];
        if self.glyphs.len() > 1024 {
            self.glyphs.clear();
        }
        for block in blocks {
            let x = (w - block.w) / 2;
            if block.cue.style.background {
                rect(
                    &mut rgba,
                    [w, h],
                    [x, block.y, block.w, block.h],
                    [7, 10, 14, 205],
                );
            }
            let [r, g, b] = block.cue.style.color;
            for (i, (line, width)) in block.lines.into_iter().enumerate() {
                let baseline = block.y + block.pad + block.ascent + i as i32 * block.line_h;
                let mut cursor = ((w - width) / 2) as f32;
                for ch in line.chars() {
                    let (metrics, mask) = self
                        .glyphs
                        .entry((block.px, ch))
                        .or_insert_with(|| font.rasterize(ch, f32::from(block.px)));
                    let x0 = cursor.round() as i32 + metrics.xmin;
                    let y0 = baseline - metrics.ymin - metrics.height as i32;
                    for (n, &a) in mask.iter().enumerate() {
                        if a != 0 {
                            point(
                                &mut rgba,
                                [w, h],
                                x0 + (n % metrics.width) as i32,
                                y0 + (n / metrics.width) as i32,
                                [r, g, b, a],
                            );
                        }
                    }
                    cursor += metrics.advance_width;
                }
            }
        }
        Ok(Raster { size, rgba })
    }
}
fn wrap(font: &Font, text: &str, px: f32, limit: i32) -> Result<Vec<(String, i32)>, LayoutError> {
    // Break at word boundaries; exceptionally long tokens still wrap at character boundaries.
    let mut result = Vec::new();
    let mut line = String::new();
    let mut width = 0.0;
    let space = font.metrics(' ', px).advance_width;
    let limit = (limit - 8).max(1) as f32; // Account for font bearings at the safe margin.
    for word in text.split_whitespace() {
        let chars: Vec<_> = word
            .chars()
            .map(|ch| {
                if font.lookup_glyph_index(ch) == 0 {
                    return Err(LayoutError::MissingGlyph(ch as u32));
                }
                Ok((ch, font.metrics(ch, px).advance_width))
            })
            .collect::<Result<_, _>>()?;
        let word_width: f32 = chars.iter().map(|(_, w)| *w).sum();
        if !line.is_empty() {
            if width + space + word_width <= limit {
                line.push(' ');
                width += space;
            } else {
                result.push((std::mem::take(&mut line), width.ceil() as i32));
                width = 0.0;
            }
        }
        for (c, aw) in chars {
            if aw > limit {
                return Err(LayoutError::Overflow);
            }
            if !line.is_empty() && width + aw > limit {
                result.push((std::mem::take(&mut line), width.ceil() as i32));
                width = 0.0;
            }
            line.push(c);
            width += aw;
        }
    }
    if !line.is_empty() {
        result.push((line, width.ceil() as i32));
    }
    Ok(result)
}
fn point(dst: &mut [u8], [w, h]: [i32; 2], x: i32, y: i32, src: [u8; 4]) {
    if x < 0 || y < 0 || x >= w || y >= h {
        return;
    }
    let i = ((y * w + x) * 4) as usize;
    let sa = u32::from(src[3]);
    let da = u32::from(dst[i + 3]);
    let sum = sa * 255 + da * (255 - sa);
    if sum == 0 {
        return;
    }
    for j in 0..3 {
        let px = u32::from(src[j]) * sa * 255 + u32::from(dst[i + j]) * da * (255 - sa);
        dst[i + j] = ((px + sum / 2) / sum) as u8;
    }
    dst[i + 3] = ((sum + 127) / 255) as u8;
}
fn rect(dst: &mut [u8], size: [i32; 2], [x, y, w, h]: [i32; 4], color: [u8; 4]) {
    let radius = 5;
    for py in 0..h {
        let dy = (radius - py.min(h - 1 - py)).max(0);
        for px in 0..w {
            let dx = (radius - px.min(w - 1 - px)).max(0);
            if dx * dx + dy * dy <= radius * radius {
                point(dst, size, x + px, y + py, color);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn raster_has_white_text_dark_background_and_alpha_for_three_aspects()
    -> Result<(), Box<dyn std::error::Error>> {
        let cue = Cue::new(1, 2, "Привет\nВторая строка")?;
        for canvas in [Canvas::Wide, Canvas::Portrait, Canvas::Square] {
            let raster = Renderer::default().render(canvas, &[&cue])?;
            let [w, h] = raster.size;
            assert_eq!(raster.rgba.len(), (4 * w * h) as usize);
            assert!(
                raster
                    .rgba
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|p| p[0] > 210 && p[3] > 230)
            );
            assert!(
                raster
                    .rgba
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|p| p == &[7, 10, 14, 205])
            );
            for (i, p) in raster.rgba.as_chunks::<4>().0.iter().enumerate() {
                if p[3] != 0 {
                    let (x, y) = (i as u32 % w, i as u32 / w);
                    assert!(x >= w / 12 && x < w - w / 12 && y >= h / 10 && y < h - h / 10);
                }
            }
        }
        Ok(())
    }
}
