//! FlowCut Graphite + Mint: native type roles, accessible surfaces and compact controls.

#[cfg(test)]
#[path = "precision_tests.rs"]
mod precision_tests;

#[cfg(windows)]
use std::sync::Arc;

#[cfg(windows)]
use egui::FontData;

use egui::{
    Color32, Context, CornerRadius, FontDefinitions, FontFamily, FontId, Shadow, Stroke, TextStyle,
    style::WidgetVisuals,
};

/// Палитра приложения.
#[derive(Debug, Clone, Copy)]
pub struct Palette;

impl Palette {
    pub const BG: Color32 = rgb(0x111316);
    pub const BG_DEEP: Color32 = rgb(0x101318);
    pub const PANEL: Color32 = rgb(0x171A1F);
    pub const PANEL_UPPER: Color32 = rgb(0x1B2027);
    pub const SURFACE: Color32 = rgb(0x1E242B);
    pub const SURFACE_HOVER: Color32 = rgb(0x29333D);
    pub const SURFACE_PRESSED: Color32 = rgb(0x343F49);
    pub const STROKE: Color32 = rgb(0x414D59);
    pub const STROKE_SOFT: Color32 = rgb(0x262E37);
    pub const TEXT: Color32 = rgb(0xF1F4F8);
    pub const TEXT_DIM: Color32 = rgb(0xA9B2BE);
    pub const TEXT_FAINT: Color32 = rgb(0x8D99A8);
    pub const ACCENT: Color32 = rgb(0x6DDDC2);
    pub const ACCENT_HOVER: Color32 = rgb(0x97E9D5);
    pub const ACCENT_PRESSED: Color32 = rgb(0x52BDAB);
    pub const ACCENT_TEXT: Color32 = rgb(0x0B1B20);
    pub const FOCUS: Color32 = rgb(0xB9F1E4);
    pub const SELECTED: Color32 = rgb(0x263A3B);
    pub const WARNING: Color32 = rgb(0xEDC780);
    pub const INACTIVE: Color32 = rgb(0x74818F);
    pub const DANGER: Color32 = rgb(0xFC7E7D);
    pub const VIDEO_CLIP: Color32 = rgb(0x304866);
    pub const VIDEO_CLIP_SOFT: Color32 = rgb(0x3A5A7B);
    pub const AUDIO_WAVE: Color32 = rgb(0x6DDDC2);
    pub const AUDIO_CLIP: Color32 = rgb(0x265449);
    pub const PLAYHEAD: Color32 = rgb(0xF87F93);
    const SLIDER_RAIL: Color32 = rgb(0x6B7785);
    const SLIDER_EDGE: Color32 = rgb(0xDDE7F1);
    const SLIDER_DISABLED_RAIL: Color32 = rgb(0x48525E);
    const SLIDER_DISABLED_EDGE: Color32 = rgb(0x8290A0);
}

const FONT_SIZE_BODY: f32 = 14.0;
const FONT_SIZE_LABEL: f32 = 13.0;

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

/// Скругление со всех сторон.
#[must_use]
pub fn radius(value: u8) -> CornerRadius {
    CornerRadius::same(value)
}

/// Полупрозрачный вариант цвета для слоёв и ховеров.
#[must_use]
pub fn alpha(base: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(base.r(), base.g(), base.b(), a)
}

/// Keep the native Slider as the sole owner of values, input, ID, accessibility,
/// keyboard handling and number editing. The skin only changes paint.
pub(crate) fn precision_slider(slider: egui::Slider<'_>) -> impl egui::Widget + '_ {
    PrecisionSlider {
        slider,
        bipolar: false,
    }
}

pub(crate) fn precision_bipolar_slider(slider: egui::Slider<'_>) -> impl egui::Widget + '_ {
    PrecisionSlider {
        slider,
        bipolar: true,
    }
}

struct PrecisionSlider<'a> {
    slider: egui::Slider<'a>,
    bipolar: bool,
}

impl egui::Widget for PrecisionSlider<'_> {
    fn ui(self, ui: &mut egui::Ui) -> egui::Response {
        let original_height = ui.spacing().slider_rail_height;
        let original_widgets = ui.visuals().widgets.clone();
        let enabled = ui.is_enabled();
        let layer = ui.layer_id();
        let start = ui.ctx().graphics_mut(|g| g.entry(layer).next_idx());
        style_slider(ui.style_mut(), enabled);
        // Keep the original native handle shape: its aspect ratio determines
        // the clamped position range. We decorate its already calculated center.
        let response = egui::Widget::ui(self.slider.trailing_fill(false), ui);
        let style = ui.style_mut();
        style.spacing.slider_rail_height = original_height;
        style.visuals.widgets = original_widgets;
        let focus = response.has_focus();
        let down = response.is_pointer_button_down_on();
        let hovered = ui.input(|i| i.pointer.hover_pos());
        ui.ctx().graphics_mut(|g| {
            let paint = g.entry(layer);
            let (rail, center) = {
                let mut entries = paint.all_entries().skip(start.0);
                let Some(egui::Shape::Rect(rail)) = entries.next().map(|s| &s.shape) else {
                    return;
                };
                let Some(handle) = entries.next().map(|s| &s.shape) else {
                    return;
                };
                let center = match handle {
                    egui::Shape::Rect(r) => r.rect.center(),
                    egui::Shape::Circle(c) => c.center,
                    _ => return,
                };
                (rail.rect, center)
            };
            // Guard against unexpected upstream paint ordering. Never replace
            // a DragValue surface, text, disabled placeholder or unrelated shape.
            if (rail.height() - 4.).abs() > 0.05
                || rail.width() < 12.
                || (center.y - rail.center().y).abs() > 0.05
                || !rail.contains(center)
            {
                return;
            }
            let over = hovered.is_some_and(|p| rail.expand2(egui::vec2(0., 8.)).contains(p));
            let (remaining, fill, ink, outline, radius) = if !enabled {
                (
                    Palette::SLIDER_DISABLED_RAIL,
                    Color32::TRANSPARENT,
                    Color32::from_rgb(99, 110, 122),
                    Palette::SLIDER_DISABLED_EDGE,
                    4.0,
                )
            } else if down {
                (
                    Palette::SLIDER_RAIL,
                    Palette::ACCENT_PRESSED,
                    Palette::ACCENT_PRESSED,
                    Palette::FOCUS,
                    4.6,
                )
            } else if over {
                (
                    Palette::SLIDER_RAIL,
                    Palette::ACCENT,
                    Palette::ACCENT_HOVER,
                    Palette::SLIDER_EDGE,
                    4.5,
                )
            } else {
                (
                    Palette::SLIDER_RAIL,
                    Color32::from_rgb(85, 174, 155),
                    Color32::from_rgb(119, 205, 185),
                    Color32::from_rgb(195, 230, 222),
                    4.2,
                )
            };
            let mut rail_shapes = vec![egui::Shape::rect_filled(rail, 2, remaining)];
            if !self.bipolar && enabled {
                let active =
                    egui::Rect::from_min_max(rail.min, egui::pos2(center.x, rail.bottom()));
                if active.is_positive() {
                    rail_shapes.push(egui::Shape::rect_filled(active, 2, fill));
                }
            }
            let mut marker = vec![
                egui::Shape::circle_filled(center, radius, ink),
                egui::Shape::circle_stroke(center, radius, Stroke::new(0.9, outline)),
            ];
            if enabled && focus {
                marker.push(egui::Shape::circle_stroke(
                    center,
                    7.0,
                    Stroke::new(1.05, Palette::FOCUS),
                ));
            }
            paint.mutate_shape(start, |s| s.shape = egui::Shape::Vec(rail_shapes));
            paint.mutate_shape(egui::layers::ShapeIdx(start.0 + 1), |s| {
                s.shape = egui::Shape::Vec(marker)
            });
        });
        response
    }
}

fn style_slider(style: &mut egui::Style, enabled: bool) {
    // Applies only to this native widget, without changing expansion, editable
    // value field metrics, handle geometry or its hit-test.
    style.spacing.slider_rail_height = 4.0;
    let w = &mut style.visuals.widgets;
    w.inactive.bg_fill = if enabled {
        Palette::SLIDER_RAIL
    } else {
        Palette::SLIDER_DISABLED_RAIL
    };
    w.inactive.fg_stroke = Stroke::new(1.25, Palette::SLIDER_EDGE);
    w.hovered.bg_fill = Palette::SURFACE_HOVER;
    w.hovered.fg_stroke = Stroke::new(1.5, Palette::TEXT);
    w.active.bg_fill = Palette::SELECTED;
    w.active.fg_stroke = Stroke::new(2.0, Palette::FOCUS);
    w.noninteractive.bg_fill = Palette::SLIDER_DISABLED_RAIL;
    w.noninteractive.fg_stroke = Stroke::new(1.0, Palette::SLIDER_DISABLED_EDGE);
    if !enabled {
        for v in [&mut w.inactive, &mut w.hovered, &mut w.active] {
            v.bg_fill = w.noninteractive.bg_fill;
            v.fg_stroke = w.noninteractive.fg_stroke;
        }
    }
}

/// Установить шрифты и общий стиль приложения.
pub fn install(ctx: &Context) {
    load_fonts(ctx);
    ctx.all_styles_mut(apply_style);
}

fn apply_style(style: &mut egui::Style) {
    style.animation_time = 0.06;
    kill_dev_overlays(style);

    let spacing = &mut style.spacing;
    spacing.item_spacing = egui::vec2(8.0, 6.0);
    spacing.button_padding = egui::vec2(10.0, 5.0);
    spacing.icon_width = 15.0;
    spacing.icon_width_inner = 9.0;
    spacing.icon_spacing = 4.0;
    spacing.slider_width = 110.0;
    spacing.indent = 12.0;
    spacing.menu_margin = egui::Margin::same(6);
    spacing.menu_width = 240.0;

    let v = &mut style.visuals;
    apply_visuals(v);

    let set_widget = |w: WidgetVisuals, bg: Color32| {
        let mut w = w;
        w.bg_fill = bg;
        w.weak_bg_fill = bg;
        w.fg_stroke = Stroke::new(1.0, Palette::TEXT);
        w.bg_stroke = Stroke::NONE;
        w.corner_radius = radius(6);
        w
    };
    v.widgets.inactive = set_widget(v.widgets.inactive, Palette::SURFACE);
    v.widgets.hovered = set_widget(v.widgets.hovered, Palette::SURFACE_HOVER);
    v.widgets.active = set_widget(v.widgets.active, Palette::SURFACE_PRESSED);

    apply_text_sizes(style);
}

/// egui в debug-сборках по умолчанию рисует отладочные строки
/// («hovered := Id::...», списки виджетов на hover) — вырубаем их целиком.
#[cfg(debug_assertions)]
fn kill_dev_overlays(style: &mut egui::Style) {
    style.debug = egui::style::DebugOptions {
        debug_on_hover: false,
        debug_on_hover_with_all_modifiers: false,
        hover_shows_next: false,
        show_expand_width: false,
        show_expand_height: false,
        show_resize: false,
        show_interactive_widgets: false,
        show_widget_hits: false,
        ..egui::style::DebugOptions::default()
    };
}

#[cfg(not(debug_assertions))]
fn kill_dev_overlays(style: &mut egui::Style) {
    let _ = style;
}

fn apply_visuals(v: &mut egui::Visuals) {
    v.override_text_color = Some(Palette::TEXT);
    v.panel_fill = Palette::PANEL;
    v.warn_fg_color = Palette::WARNING;
    v.error_fg_color = Palette::DANGER;
    v.weak_text_color = Some(Palette::TEXT_FAINT);
    v.window_fill = Palette::SURFACE;
    v.extreme_bg_color = Palette::BG_DEEP;
    v.faint_bg_color = alpha(Color32::WHITE, 5);
    v.hyperlink_color = Palette::ACCENT;

    v.selection.bg_fill = Palette::SELECTED;
    v.selection.stroke = Stroke::new(1.0, Palette::ACCENT);

    v.window_corner_radius = radius(8);
    v.menu_corner_radius = radius(6);
    v.window_stroke = Stroke::new(1.0, Palette::STROKE);
    v.window_shadow = Shadow {
        offset: [0, 8],
        blur: 28,
        spread: 0,
        color: Color32::from_black_alpha(120),
    };

    for state in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        state.corner_radius = radius(6);
    }

    v.widgets.hovered.fg_stroke = Stroke::new(1.0, Palette::TEXT);
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, alpha(Color32::WHITE, 26));
    v.widgets.active.fg_stroke = Stroke::new(1.0, Palette::ACCENT);

    v.text_cursor.stroke = Stroke::new(1.5, Palette::TEXT);
}

/// System fonts are read locally, not installed, redistributed, or fetched.
/// The actual Windows static Semibold file is seguisb.ttf. "Medium" uses
/// that genuine weight with the button role's smaller optical size; no faux bold.
fn load_fonts(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    let mut regular = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let mut numbers = fonts
        .families
        .get(&FontFamily::Monospace)
        .cloned()
        .unwrap_or_default();
    let mut medium = regular.clone();
    let mut semibold = regular.clone();
    #[cfg(windows)]
    {
        let base = std::env::var_os("SystemRoot")
            .map_or_else(
                || std::path::PathBuf::from("C:\\Windows"),
                std::path::PathBuf::from,
            )
            .join("Fonts");
        let mut read = |name: &str, file: &str| {
            if let Ok(bytes) = std::fs::read(base.join(file)) {
                fonts
                    .font_data
                    .insert(name.to_owned(), Arc::new(FontData::from_owned(bytes)));
                Some(name.to_owned())
            } else {
                None
            }
        };
        let base_face = read("flow-segoe-regular", "segoeui.ttf");
        let strong = read("flow-segoe-semibold", "seguisb.ttf");
        let fixed = read("flow-cascadia-mono", "CascadiaMono.ttf");
        if let Some(face) = base_face {
            regular.insert(0, face);
            medium.clone_from(&regular);
            semibold.clone_from(&regular);
        }
        if let Some(face) = strong {
            medium.insert(0, face.clone());
            semibold.insert(0, face);
        }
        if let Some(face) = fixed {
            numbers.insert(0, face);
        }
    }
    fonts
        .families
        .insert(FontFamily::Proportional, regular.clone());
    fonts
        .families
        .insert(FontFamily::Name("Flow Regular".into()), regular);
    fonts
        .families
        .insert(FontFamily::Name("Flow Medium".into()), medium);
    fonts
        .families
        .insert(FontFamily::Name("Flow Semibold".into()), semibold);
    fonts
        .families
        .insert(FontFamily::Name("Flow Numbers".into()), numbers);
    ctx.set_fonts(fonts);
}

pub fn regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("Flow Regular".into()))
}
pub fn medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("Flow Medium".into()))
}
pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("Flow Semibold".into()))
}
pub fn numbers(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("Flow Numbers".into()))
}

/// Типоразмеры текста.
fn apply_text_sizes(style: &mut egui::Style) {
    style.text_styles = [
        (TextStyle::Body, regular(FONT_SIZE_BODY)),
        (TextStyle::Button, medium(FONT_SIZE_LABEL)),
        (TextStyle::Small, regular(FONT_SIZE_LABEL - 1.0)),
        (TextStyle::Heading, semibold(FONT_SIZE_BODY + 6.0)),
        (
            TextStyle::Name("SectionTitle".into()),
            semibold(FONT_SIZE_BODY + 1.0),
        ),
        (
            TextStyle::Name("Title".into()),
            semibold(FONT_SIZE_BODY + 4.0),
        ),
    ]
    .into_iter()
    .collect();
}

/// Стиль заголовка секции панели («Медиатека», «Инспектор»).
#[must_use]
pub fn section_title(text: &str) -> egui::RichText {
    egui::RichText::new(text)
        .text_style(TextStyle::Name("SectionTitle".into()))
        .color(Palette::TEXT)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Primary,
    Secondary,
    Quiet,
    Selected,
    Danger,
}

#[derive(Clone, Copy)]
struct Paint {
    fill: Color32,
    fg: Color32,
    border: Stroke,
    mark: bool,
}
fn control_style(
    kind: Control,
    enabled: bool,
    hovered: bool,
    pressed: bool,
    focused: bool,
) -> Paint {
    let border = if focused && enabled {
        Stroke::new(
            1.5,
            if kind == Control::Primary {
                Palette::ACCENT_TEXT
            } else {
                Palette::FOCUS
            },
        )
    } else if matches!(kind, Control::Secondary | Control::Danger) && enabled {
        Stroke::new(1.0, Palette::STROKE)
    } else {
        Stroke::NONE
    };
    if !enabled {
        return Paint {
            fill: if kind == Control::Primary {
                Palette::SURFACE
            } else {
                Color32::TRANSPARENT
            },
            fg: Palette::INACTIVE,
            border,
            mark: false,
        };
    }
    let (fill, fg) = if kind == Control::Primary {
        (
            if pressed {
                Palette::ACCENT_PRESSED
            } else if hovered {
                Palette::ACCENT_HOVER
            } else {
                Palette::ACCENT
            },
            Palette::ACCENT_TEXT,
        )
    } else {
        (
            if pressed {
                Palette::SURFACE_PRESSED
            } else if hovered {
                Palette::SURFACE_HOVER
            } else if kind == Control::Selected {
                Palette::SELECTED
            } else if matches!(kind, Control::Secondary | Control::Danger) {
                Palette::SURFACE
            } else {
                Color32::TRANSPARENT
            },
            if kind == Control::Danger {
                Palette::DANGER
            } else if hovered || pressed || kind == Control::Selected {
                Palette::TEXT
            } else {
                Palette::TEXT_DIM
            },
        )
    };
    Paint {
        fill,
        fg,
        border,
        mark: kind == Control::Selected,
    }
}

pub fn paint_control(
    ui: &egui::Ui,
    rect: egui::Rect,
    response: &egui::Response,
    kind: Control,
    enabled: bool,
) -> Color32 {
    let focused = response.has_focus();
    let key_down =
        focused && ui.input(|i| i.key_down(egui::Key::Enter) || i.key_down(egui::Key::Space));
    let p = control_style(
        kind,
        enabled,
        response.hovered(),
        response.is_pointer_button_down_on() || key_down,
        focused,
    );
    if p.fill != Color32::TRANSPARENT || p.border.width > 0.0 {
        ui.painter()
            .rect(rect, radius(5), p.fill, p.border, egui::StrokeKind::Inside);
    }
    if p.mark {
        let x = rect.center().x;
        let y = rect.bottom() - 3.;
        ui.painter().line_segment(
            [egui::pos2(x - 6., y), egui::pos2(x + 6., y)],
            Stroke::new(1.6, Palette::ACCENT),
        );
    }
    p.fg
}

pub fn trimmed_label(
    painter: &egui::Painter,
    text: &str,
    font: FontId,
    color: Color32,
    max: f32,
    file: bool,
) -> std::sync::Arc<egui::Galley> {
    let draw = |s: String| painter.layout_no_wrap(s, font.clone(), color);
    let full = draw(text.to_owned());
    if full.size().x <= max {
        return full;
    }
    let (base, ext) = if file {
        text.rsplit_once('.')
            .filter(|(base, ext)| {
                !base.is_empty()
                    && !ext.is_empty()
                    && ext.len() <= 8
                    && ext.chars().all(char::is_alphanumeric)
            })
            .map_or((text, String::new()), |(base, ext)| {
                (base, format!(".{ext}"))
            })
    } else {
        (text, String::new())
    };
    let suffix = format!("…{ext}");
    let suffix = if draw(suffix.clone()).size().x <= max {
        suffix
    } else {
        "…".to_owned()
    };
    let mut g = draw(suffix.clone());
    if g.size().x > max {
        return draw(String::new());
    }
    // Fit by pixel advance, retaining the intact filename suffix and UTF-8 boundaries.
    let cuts: Vec<_> = base
        .char_indices()
        .map(|(i, _)| i)
        .chain(std::iter::once(base.len()))
        .collect();
    let (mut low, mut high) = (0, cuts.len());
    while high - low > 1 {
        let mid = (low + high) / 2;
        let candidate = draw(format!("{}{suffix}", base[..cuts[mid]].trim_end()));
        if candidate.size().x <= max {
            low = mid;
            g = candidate;
        } else {
            high = mid;
        }
    }
    g
}

pub fn paint_elided(
    painter: &egui::Painter,
    left_center: egui::Pos2,
    text: &str,
    style: FontId,
    color: Color32,
    width: f32,
    is_file: bool,
) {
    let g = trimmed_label(painter, text, style, color, width, is_file);
    let at = left_center - egui::vec2(0.0, g.size().y * 0.5);
    painter.galley(at, g, color);
}

#[cfg(test)]
mod tests {
    use super::*;
    fn luminance(c: Color32) -> f64 {
        let linear = |x: u8| {
            let f = f64::from(x) / 255.;
            if f <= 0.04045 {
                f / 12.92
            } else {
                ((f + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(c.r()) + 0.7152 * linear(c.g()) + 0.0722 * linear(c.b())
    }
    pub(super) fn ratio(a: Color32, b: Color32) -> f64 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }
    #[test]
    fn required_labels_and_focus_tokens_have_measured_contrast() {
        for (name, fg, bg, min) in [
            ("panel label", Palette::TEXT_FAINT, Palette::PANEL, 4.5),
            ("clip label", Palette::TEXT, Palette::AUDIO_CLIP, 4.5),
            ("over-wave label", Palette::TEXT, Palette::BG_DEEP, 4.5),
            ("clip video", Palette::TEXT, Palette::VIDEO_CLIP, 4.5),
            ("primary label", Palette::ACCENT_TEXT, Palette::ACCENT, 4.5),
            (
                "pressed primary",
                Palette::ACCENT_TEXT,
                Palette::ACCENT_PRESSED,
                4.5,
            ),
            ("overload text", Palette::DANGER, Palette::PANEL, 4.5),
            ("quiet icon", Palette::TEXT_DIM, Palette::PANEL, 3.0),
            ("focus", Palette::FOCUS, Palette::SURFACE_HOVER, 3.0),
            ("selected mark", Palette::ACCENT, Palette::SELECTED, 3.0),
        ] {
            assert!(ratio(fg, bg) >= min, "{name}: {}", ratio(fg, bg));
        }
        let idle = control_style(Control::Quiet, true, false, false, false);
        let over = control_style(Control::Quiet, true, true, false, false);
        let press = control_style(Control::Quiet, true, true, true, false);
        let focused = control_style(Control::Quiet, true, false, false, true);
        let disabled = control_style(Control::Quiet, false, true, true, true);
        assert_ne!(idle.fill, over.fill);
        assert_ne!(over.fill, press.fill);
        assert_eq!(focused.border.color, Palette::FOCUS);
        for hovered in [false, true] {
            let f = control_style(Control::Primary, true, hovered, false, true);
            assert!(
                ratio(f.border.color, f.fill) >= 3.,
                "focused primary vs actual fill"
            );
        }
        assert_eq!(disabled.border, Stroke::NONE);
        assert_ne!(disabled.fg, idle.fg);
        assert!(control_style(Control::Selected, true, false, false, false).mark);
    }
    #[test]
    fn real_font_glyphs_tabular_digits_and_elided_cyrillic_extension() {
        let ctx = Context::default();
        install(&ctx);
        let mut out = ctx.run_ui(Default::default(), |ui| {
            ui.ctx().fonts_mut(|f| {
                assert!(f.has_glyphs(&regular(13.), "Дорожка, монтаж и звук"));
                assert!(f.has_glyphs(&semibold(15.), "Медиатека Яё"));
                let w = f.glyph_width(&numbers(13.), '0');
                assert!(w > 0.);
                for c in '1'..='9' {
                    assert!((w - f.glyph_width(&numbers(13.), c)).abs() < 0.01);
                }
            });
            let file = "Последний-очень-длинный-пример-имени-видеоклипа-2026.mp4";
            for width in [72., 104., 145.] {
                let g = trimmed_label(ui.painter(), file, medium(13.), Palette::TEXT, width, true);
                assert!(g.size().x <= width);
                assert!(g.job.text.contains('…'));
                assert!(g.job.text.ends_with(".mp4"));
            }
        });
        out.textures_delta.clear(); // Font checks are layout-only; no GPU in this unit test.
    }
    #[test]
    fn actual_icon_response_has_keyboard_focus_click_and_fixed_disabled_bounds() {
        let ctx = Context::default();
        install(&ctx);
        let frame = |enabled: bool, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(240., 160.),
                )),
                ..Default::default()
            };
            let mut res = None;
            let mut out = ctx.run_ui(input, |ui| {
                let r = crate::icons::icon_button(
                    ui,
                    crate::icons::Icon::Undo,
                    egui::vec2(30., 28.),
                    enabled,
                );
                res = Some((r.rect, r.id, r.clicked(), r.has_focus(), r.enabled()));
            });
            out.textures_delta.clear();
            res.unwrap_or((egui::Rect::NOTHING, egui::Id::NULL, false, false, false))
        };
        let base = frame(true, vec![]);
        assert_eq!(base.0.size(), egui::vec2(30., 28.));
        ctx.memory_mut(|m| m.request_focus(base.1));
        let focused = frame(true, vec![]);
        assert!(focused.3);
        let key = egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        assert!(frame(true, vec![key.clone()]).2);
        let off = frame(false, vec![key]);
        assert_eq!(off.0, base.0);
        assert!(!off.2 && !off.4);
    }
}
