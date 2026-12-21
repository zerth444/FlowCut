//! Compact keyframe controls using the existing clip inspector.
use crate::{app::UiState, icons, theme::Palette};
use egui::{Color32, Pos2, Shape, Stroke, Ui, Vec2};
use freecut_core::{
    Clip,
    animation::{Ease, Keyframe, Property},
};

pub(crate) fn diamond(center: Pos2, radius: f32, fill: Color32, stroke: Stroke) -> Shape {
    let points = vec![
        center + Vec2::new(0.0, -radius),
        center + Vec2::new(radius, 0.0),
        center + Vec2::new(0.0, radius),
        center + Vec2::new(-radius, 0.0),
    ];
    Shape::convex_polygon(points, fill, stroke)
}
fn jump(clip: &Clip, key: Keyframe) -> f64 {
    clip.track_start + (key.source_ms as f64 / 1000.0 - clip.source_in) / clip.speed
}
fn diamond_button(ui: &mut Ui, enabled: bool, active: bool, property: Property) -> egui::Response {
    let label = if active {
        "Удалить ключ"
    } else {
        "Установить ключ"
    };
    let resp = ui.add_enabled(
        enabled,
        egui::Button::new("    ").min_size(Vec2::new(23.0, 19.0)),
    );
    resp.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Button,
            enabled,
            format!("{label}: {}", property.label()),
        )
    });
    let accent = if resp.has_focus() || resp.hovered() || active {
        Palette::ACCENT
    } else {
        Palette::TEXT_DIM
    };
    ui.painter().add(diamond(
        resp.rect.center(),
        4.6,
        if active { accent } else { Color32::TRANSPARENT },
        Stroke::new(1.1, accent),
    ));
    resp.on_hover_text(if enabled {
        label
    } else {
        "Поставьте плейхед внутрь клипа"
    })
}
pub(crate) fn property(ui: &mut Ui, st: &mut UiState, clip: &Clip, p: Property) {
    let curve = clip.animation.curve(p);
    let source = clip.key_time(st.playhead);
    let at = clip.keyable_at(st.playhead);
    let exact = at.and_then(|t| curve.exact(t)).copied();
    let mut values = clip.value_at(p, source);
    let mut eased = None;
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(p.label())
                .small()
                .color(Palette::TEXT_DIM),
        );
        if diamond_button(ui, at.is_some(), exact.is_some(), p).clicked() {
            if exact.is_some() {
                st.remove_key_at_playhead(clip.id, p);
            } else {
                st.edit_key_value(clip.id, p, values, false, true);
            }
        }
        if !curve.is_empty() {
            let inside = |k: &&Keyframe| {
                let time = jump(clip, **k);
                time >= clip.track_start - 1e-9 && time < clip.end() - 1e-9
            };
            // A jump can land on a fractional source offset; ignore the same tick.
            let current = source.round() as u64;
            let prev = curve
                .keys()
                .iter()
                .filter(inside)
                .rfind(|k| k.source_ms < current);
            let next = curve
                .keys()
                .iter()
                .filter(inside)
                .find(|k| k.source_ms > current);
            for (key, icon, hint) in [
                (prev, icons::Icon::StepBack, "Предыдущий ключ"),
                (next, icons::Icon::StepForward, "Следующий ключ"),
            ] {
                if icons::icon_button(ui, icon, Vec2::new(20.0, 19.0), key.is_some())
                    .on_hover_text(hint)
                    .clicked()
                    && let Some(key) = key
                {
                    st.seek(jump(clip, *key).max(clip.track_start));
                }
            }
        }
    });
    let mut moving = false;
    let mut released = false;
    let mut changed = false;
    ui.add_enabled_ui(curve.is_empty() || at.is_some(), |ui| {
        if p == Property::Position {
            let [mut x, mut y] = values;
            ui.horizontal(|ui| {
                ui.spacing_mut().slider_width = (ui.available_width() * 0.24).max(26.0);
                let xr = ui.add(crate::theme::precision_bipolar_slider(
                    egui::Slider::new(&mut x, -100.0..=100.0)
                        .step_by(1.0)
                        .text("X"),
                ));
                let yr = ui.add(crate::theme::precision_bipolar_slider(
                    egui::Slider::new(&mut y, -100.0..=100.0)
                        .step_by(1.0)
                        .text("Y"),
                ));
                changed = xr.changed() || yr.changed();
                moving = xr.is_pointer_button_down_on() || yr.is_pointer_button_down_on();
                released = xr.drag_stopped() || yr.drag_stopped();
            });
            values = [x, y];
        } else {
            let (range, suffix, convert) = match p {
                Property::Scale => (10.0..=200.0, "%", 1.0),
                Property::Opacity => (0.0..=100.0, "%", 1.0),
                Property::Volume => (0.0..=200.0, "%", 100.0),
                Property::Position => (-100.0..=100.0, "", 1.0),
            };
            let mut rescaled = values[0] * convert;
            let r = ui.add(crate::theme::precision_slider(
                egui::Slider::new(&mut rescaled, range)
                    .step_by(1.0)
                    .suffix(suffix),
            ));
            changed = r.changed();
            moving = r.is_pointer_button_down_on();
            released = r.drag_stopped();
            values[0] = rescaled / convert;
        }
    });
    if changed {
        st.edit_key_value(clip.id, p, values, moving || released, false);
    }
    if released || !moving {
        st.end_key_drag(clip.id, p);
    }
    if let Some(frame) = exact
        && curve
            .keys()
            .last()
            .is_some_and(|last| last.source_ms > frame.source_ms)
    {
        egui::ComboBox::from_id_salt(("key_ease", clip.id, p))
            .selected_text(frame.ease.label())
            .width(103.0)
            .show_ui(ui, |ui| {
                for ease in [Ease::Linear, Ease::Hold, Ease::Smooth] {
                    if ui
                        .selectable_label(frame.ease == ease, ease.label())
                        .clicked()
                    {
                        eased = Some((frame.source_ms, ease));
                    }
                }
            })
            .response
            .on_hover_text("Интерполяция от этого ключа к следующему");
    }
    if let Some((ms, ease)) = eased {
        st.change_key_ease(clip.id, p, ms, ease);
    }
}
