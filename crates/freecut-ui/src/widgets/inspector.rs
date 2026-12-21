//! Правая панель: инспектор выбранного клипа — громкость, fade, скорость.
//! Изменения клипа применяются к превью и экспорту.

use egui::{Align2, Sense, Ui, Vec2};

use freecut_core::{Fade, Id, animation::Property};

use crate::{
    app::UiState,
    theme::{self, Palette},
    widgets,
};

/// Ширина правой панели.
pub const PANEL_WIDTH: f32 = 260.0;

pub fn show(ui: &mut Ui, st: &mut UiState) {
    egui::Panel::right("inspector_panel")
        .default_size(PANEL_WIDTH)
        .min_size(180.0)
        .max_size(420.0)
        .frame(
            egui::Frame::new()
                .fill(Palette::PANEL)
                .inner_margin(egui::Margin::same(12)),
        )
        .show_separator_line(true)
        .show(ui, |ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 3.;
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Инспектор")
                            .font(theme::semibold(16.))
                            .color(Palette::TEXT),
                    );
                    if st.text.selected.is_none() {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            crate::mix_ui::inspector_toggle(ui, st)
                        });
                    }
                });
                if let Some(id) = st.text.selected {
                    crate::text_ui::inspector(ui, st, id);
                    return;
                }

                let clip = st
                    .selected_clip
                    .and_then(|id| st.doc.timeline.find_clip(id))
                    .cloned();

                if let Some(asset) = clip.as_ref().and_then(|c| st.doc.asset(c.asset_id)) {
                    let (r, response) = ui
                        .allocate_exact_size(Vec2::new(ui.available_width(), 26.), Sense::hover());
                    let p = ui.painter_at(r);
                    p.rect_filled(r, 4, Palette::PANEL_UPPER);
                    p.rect_filled(
                        egui::Rect::from_min_size(r.min + Vec2::new(0., 3.), Vec2::new(3., 20.)),
                        1,
                        Palette::ACCENT,
                    );
                    theme::paint_elided(
                        &p,
                        egui::pos2(r.left() + 9., r.center().y),
                        &asset.display_name,
                        theme::medium(13.),
                        Palette::TEXT,
                        r.width() - 15.,
                        true,
                    );
                    response.on_hover_text(&asset.display_name);
                }
                egui::ScrollArea::vertical().show(ui, |ui| {
                    crate::mix_ui::inspector_body(ui, st);
                    match clip {
                        None if !st.mix.open => no_selection(ui),
                        None => {}
                        Some(clip) => {
                            let enabled = st.doc.timeline.may_edit_clip(clip.id);
                            if !enabled {
                                ui.label("Дорожка или связанный звук заблокированы");
                            }
                            ui.add_enabled_ui(enabled, |ui| clip_sections(ui, st, clip.id, &clip));
                        }
                    }
                });
            });
        });
}

fn no_selection(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 110.0), Sense::hover());
    ui.painter().text(
        egui::pos2(rect.center().x, rect.center().y - 8.0),
        Align2::CENTER_CENTER,
        "Клип не выбран",
        egui::TextStyle::Button.resolve(ui.style()),
        Palette::TEXT_DIM,
    );
    ui.painter().text(
        egui::pos2(rect.center().x, rect.center().y + 12.0),
        Align2::CENTER_CENTER,
        "Выберите клип на таймлайне",
        egui::TextStyle::Small.resolve(ui.style()),
        Palette::TEXT_FAINT,
    );
}

fn clip_sections(ui: &mut Ui, st: &mut UiState, clip_id: Id, clip: &freecut_core::Clip) {
    let Some(asset) = st.doc.asset(clip.asset_id) else {
        return;
    };
    let has_audio = asset.has_audio;
    let video = st
        .doc
        .timeline
        .video_tracks()
        .any(|track| track.clips.iter().any(|item| item.id == clip_id));
    let audio = has_audio && (!clip.separate_audio || (video && !clip.audio_detached));
    // Lead with the selected clip's compact color panel. At 125% it must
    // not sit below the speed/source an editor may not currently be using.
    if video {
        widgets::card(ui, |ui| crate::color_ui::inspector(ui, st, clip));
        ui.add_space(1.0);
    }
    let audio_clip_id = clip.audio_parent.unwrap_or(clip_id);
    let audio_clip = st
        .doc
        .timeline
        .find_clip(audio_clip_id)
        .cloned()
        .unwrap_or_else(|| clip.clone());
    if clip.audio_parent.is_some() {
        ui.label("Звук следует за видео при перемещении и обрезке.");
        if ui.button("Отвязать звук от видео").clicked() {
            st.detach_audio(clip_id);
        }
    }
    if clip.detached_parent.is_some()
        && ui
            .small_button("Снова связать с видео")
            .on_hover_text("Звук будет следовать за временем и громкостью видео")
            .clicked()
    {
        st.reattach_audio(clip_id);
    }
    widgets::card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            section(ui, "Источник");
            ui.label(
                egui::RichText::new(format!(
                    "{:.2} – {:.2} с",
                    clip.source_in,
                    clip.source_in + clip.source_duration
                ))
                .font(theme::numbers(12.)),
            )
            .on_hover_text("Диапазон источника");
        });
        if clip.audio_parent.is_none() {
            ui.horizontal_wrapped(|ui| {
                section(ui, "Скорость");
                speed_row(ui, st, clip_id, clip.speed);
            });
        }
        if audio {
            ui.add_space(8.0);
            let mute = if audio_clip.muted {
                "Включить звук клипа"
            } else {
                "Заглушить клип"
            };
            if ui.small_button(mute).clicked() {
                st.update_clip(audio_clip_id, |c| c.muted = !c.muted);
            }
            crate::key_ui::property(ui, st, &audio_clip, Property::Volume);
            section(ui, "Затухание звука");
            fade_row(
                ui,
                st,
                audio_clip_id,
                "Вход",
                audio_clip.audio_fade,
                |clip| &mut clip.audio_fade,
            );
            fade_row(
                ui,
                st,
                audio_clip_id,
                "Выход",
                audio_clip.audio_fade_out,
                |clip| &mut clip.audio_fade_out,
            );
        }
    });
    if video {
        ui.add_space(1.0);
        widgets::card(ui, |ui| {
            let mut f = clip.framing;
            let mut dragging = false;
            let mut released = false;
            ui.horizontal_wrapped(|ui| {
                section(ui, "Кадр");
                ui.selectable_value(&mut f.fill, false, "Вписать")
                    .on_hover_text("Показать весь кадр, при необходимости с полями");
                ui.selectable_value(&mut f.fill, true, "Заполнить")
                    .on_hover_text("Заполнить холст, обрезав лишнее");
            });
            if f.fill {
                let dims = st.doc.timeline.canvas.dimensions(1080);
                let a = st.doc.asset(clip.asset_id);
                let (wide, tall) = a.map_or((true, true), |a| {
                    let l = u64::from(a.width) * u64::from(dims[1]);
                    let r = u64::from(a.height) * u64::from(dims[0]);
                    (l > r, l < r)
                });
                let xs = ui
                    .add_enabled(
                        wide,
                        crate::theme::precision_bipolar_slider(
                            egui::Slider::new(&mut f.x, -100..=100).text("X"),
                        ),
                    )
                    .on_hover_text("Положение по горизонтали");
                let ys = ui
                    .add_enabled(
                        tall,
                        crate::theme::precision_bipolar_slider(
                            egui::Slider::new(&mut f.y, -100..=100).text("Y"),
                        ),
                    )
                    .on_hover_text("Положение по вертикали");
                dragging = xs.is_pointer_button_down_on() || ys.is_pointer_button_down_on();
                released = xs.drag_stopped() || ys.drag_stopped();
                if ui
                    .add_enabled(f.x != 0 || f.y != 0, egui::Button::new("По центру"))
                    .clicked()
                {
                    f.x = 0;
                    f.y = 0;
                }
            }
            st.edit_framing(clip_id, f, dragging || released);
            if released {
                st.end_framing_drag();
            }
            ui.separator();
            egui::CollapsingHeader::new("Положение и размер")
                .id_salt(("clip-motion", clip_id))
                .default_open(clip.animation.video_animated())
                .show(ui, |ui| {
                    for p in [Property::Position, Property::Scale, Property::Opacity] {
                        crate::key_ui::property(ui, st, clip, p);
                    }
                    if ui
                        .add_enabled(
                            !clip.animation.video_animated()
                                && clip.transform != freecut_core::Transform::default(),
                            egui::Button::new("Сбросить положение"),
                        )
                        .clicked()
                    {
                        st.edit_transform(clip_id, freecut_core::Transform::default(), false);
                    }
                });
            ui.separator();
            section(ui, "Затемнение видео");
            fade_row(ui, st, clip_id, "Вход", clip.video_fade, |clip| {
                &mut clip.video_fade
            });
            fade_row(ui, st, clip_id, "Выход", clip.video_fade_out, |clip| {
                &mut clip.video_fade_out
            });

            if st.doc.timeline.magnetic && st.has_next_clip(clip_id) {
                ui.add_space(8.0);
                let mut transition = clip.transition_out.unwrap_or_default();
                let mut enabled = clip.transition_out.is_some();
                if ui
                    .checkbox(&mut enabled, "Кросс-диссолв со следующим")
                    .changed()
                {
                    st.set_transition(clip_id, enabled.then_some(transition));
                }
                if enabled
                    && ui
                        .add(
                            egui::DragValue::new(&mut transition.duration)
                                .range(0.05..=3.0)
                                .speed(0.05)
                                .suffix(" с"),
                        )
                        .changed()
                {
                    st.set_transition(clip_id, Some(transition));
                }
            }
        });
    }
    let destinations: Vec<_> = st
        .doc
        .timeline
        .tracks
        .iter()
        .filter(|t| {
            !t.locked
                && !t.video_sound
                && (t.kind == freecut_core::TrackKind::Video) == video
                && t.clips.iter().all(|c| c.id != clip_id)
        })
        .map(|t| (t.id, t.name.clone()))
        .collect();
    if clip.audio_parent.is_none() && !destinations.is_empty() {
        ui.menu_button("На дорожку…", |ui| {
            for (id, name) in destinations {
                if ui.button(name).clicked() {
                    st.move_clip_to(clip_id, id);
                    ui.close();
                }
            }
        })
        .response
        .on_hover_text("Перенести клип на совместимую дорожку");
    }
}
fn section(ui: &mut Ui, title: &str) {
    ui.label(
        egui::RichText::new(title)
            .font(theme::medium(12.))
            .color(Palette::TEXT_DIM),
    );
}

fn fade_row(
    ui: &mut Ui,
    st: &mut UiState,
    id: Id,
    label: &str,
    mut fade: Fade,
    field: impl FnOnce(&mut freecut_core::Clip) -> &mut Fade,
) {
    ui.horizontal(|ui| {
        let toggled = ui.checkbox(&mut fade.enabled, label).changed();
        let adjusted = ui
            .add_enabled(
                fade.enabled,
                egui::DragValue::new(&mut fade.duration)
                    .range(0.0..=60.0)
                    .speed(0.05)
                    .fixed_decimals(2)
                    .suffix(" с"),
            )
            .changed();
        if toggled || adjusted {
            st.update_clip(id, |clip| *field(clip) = fade);
        }
    });
}
/// Живая скорость 0.25×..4×; видеопоток и аудио перезапускаются сами.
fn speed_row(ui: &mut Ui, st: &mut UiState, clip_id: Id, speed: f64) {
    let mut value = speed;
    if ui
        .add(crate::theme::precision_slider(
            egui::Slider::new(&mut value, 0.25..=4.0).suffix("×"),
        ))
        .changed()
    {
        st.update_clip(clip_id, |clip| clip.speed = value);
        st.repack_track(clip_id);
    }
}
