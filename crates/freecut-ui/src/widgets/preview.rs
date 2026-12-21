//! Центральная зона: превью плеера с контролами и таймкодом.

use egui::{Align2, Color32, CornerRadius, Rect, Sense, Stroke, Ui, Vec2};

use crate::{
    app::UiState,
    icons,
    theme::{self, Control, Palette},
};

pub fn show(ui: &mut Ui, st: &mut UiState) {
    egui::CentralPanel::default()
        .frame(
            egui::Frame::new()
                .fill(Palette::BG_DEEP)
                .inner_margin(egui::Margin {
                    left: 10,
                    right: 10,
                    top: 8,
                    bottom: 3,
                }),
        )
        .show(ui, |ui| {
            ui.vertical(|ui| {
                // Карточка превью занимает всё место, кроме полосы контролов.
                let clock = if ui.available_width() < 430. {
                    format!(
                        "{}  /  {}",
                        format_time(st.playhead),
                        format_time(st.duration())
                    )
                } else {
                    let [w, h] = st
                        .doc
                        .timeline
                        .canvas
                        .dimensions(st.project.settings.export.height);
                    format!("{w} × {h}")
                };
                super::zone_title(ui, "Монитор", &clock);
                player_card(ui, st);
                controls_bar(ui, st);
            });
        });
}

fn player_card(ui: &mut Ui, st: &UiState) {
    let available = ui.available_size();
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(
            available.x,
            (available.y - if available.x < 282. { 68. } else { 41. }).max(0.0),
        ),
        Sense::hover(),
    );

    let painter = ui.painter_at(rect);
    painter.rect(
        rect,
        CornerRadius::same(4),
        Palette::BG_DEEP,
        Stroke::new(1.0, Palette::STROKE_SOFT),
        egui::StrokeKind::Inside,
    );

    let dims = st
        .doc
        .timeline
        .canvas
        .dimensions(st.project.settings.export.height);
    let ratio = dims[0] as f32 / dims[1].max(1) as f32;
    let ch = (rect.width() / ratio).min(rect.height()) * 0.99;
    let canvas = Rect::from_center_size(rect.center(), Vec2::new(ch * ratio, ch));
    painter.rect_filled(canvas, 0, Color32::BLACK);
    for layer in &st.preview_layers {
        let p = layer.placement;
        let [x, y, w, h] = p.source;
        let [sw, sh] = layer.source;
        let uv = Rect::from_min_max(
            egui::pos2(x as f32 / sw as f32, y as f32 / sh as f32),
            egui::pos2((x + w) as f32 / sw as f32, (y + h) as f32 / sh as f32),
        );
        let [dx, dy] = p.offset;
        let [w, h] = p.size;
        let px = canvas.width() / dims[0] as f32;
        let py = canvas.height() / dims[1] as f32;
        let dest = Rect::from_min_size(
            canvas.min + Vec2::new(dx as f32 * px, dy as f32 * py),
            Vec2::new(w as f32 * px, h as f32 * py),
        );
        let alpha = (layer.opacity * 2.55).round() as u8;
        let shade = (f64::from(alpha) * layer.gain).round() as u8;
        painter.with_clip_rect(canvas).image(
            layer.texture.id(),
            dest,
            uv,
            Color32::from_rgba_premultiplied(shade, shade, shade, alpha),
        );
    }
    if let Some(texture) = &st.text.texture {
        painter.with_clip_rect(canvas).image(
            texture.id(),
            canvas,
            Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
            Color32::WHITE,
        );
    }
    if let Some(problem) = &st.text.preview_problem {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "Титры не отображаются",
            egui::TextStyle::Small.resolve(ui.style()),
            Palette::ACCENT,
        );
        ui.interact(
            canvas,
            ui.scope_id().with("text_preview_error"),
            Sense::hover(),
        )
        .on_hover_text(problem);
    }
    if let Some((shown, total)) = st.preview_budget {
        let badge = Rect::from_min_size(rect.left_top() + Vec2::splat(8.0), Vec2::new(204.0, 23.0));
        painter.rect_filled(badge, 5, Palette::PANEL_UPPER);
        painter.text(
            badge.center(),
            Align2::CENTER_CENTER,
            format!("Упрощённое превью · {shown}/{total}"),
            egui::TextStyle::Small.resolve(ui.style()),
            Palette::ACCENT,
        );
        ui.interact(badge, ui.scope_id().with("preview_budget"), Sense::hover())
            .on_hover_text("В предпросмотре до четырёх источников; экспорт не ограничен.");
    }
    if st.color.comparing() {
        let badge = Rect::from_min_size(
            rect.right_top() + Vec2::new(-123., 8.),
            Vec2::new(115., 23.),
        );
        painter.rect_filled(badge, 5, Palette::PANEL_UPPER);
        painter.text(
            badge.center(),
            Align2::CENTER_CENTER,
            "A/B · Исходник",
            egui::TextStyle::Small.resolve(ui.style()),
            Palette::ACCENT,
        );
        ui.interact(
            badge,
            ui.scope_id().with("flowcut_color_compare"),
            Sense::hover(),
        )
        .on_hover_text("Только превью выбранного клипа. Экспорт использует коррекцию.");
    }
    if st.preview_layers.is_empty() && st.duration() == 0.0 {
        // Пустое состояние: иконка и подсказка.
        let icon_rect = Rect::from_center_size(
            egui::pos2(rect.center().x, rect.center().y - 30.0),
            Vec2::splat(44.0),
        );
        icons::Icon::Film.paint(
            &painter,
            icon_rect,
            Color32::from_rgba_unmultiplied(90, 90, 100, 90),
        );
        painter.text(
            egui::pos2(rect.center().x, rect.center().y + 18.0),
            Align2::CENTER_CENTER,
            "Перетащите медиа в медиатеку, чтобы начать",
            egui::TextStyle::Small.resolve(ui.style()),
            Palette::TEXT_FAINT,
        );
        painter.text(
            egui::pos2(rect.center().x, rect.center().y + 36.0),
            Align2::CENTER_CENTER,
            "Превью появится сразу после первого клипа на таймлайне",
            egui::TextStyle::Small.resolve(ui.style()),
            Palette::TEXT_FAINT,
        );
    }
}

fn controls_bar(ui: &mut Ui, st: &mut UiState) {
    let stacked = ui.available_width() < 282.;
    let height = if stacked { 64. } else { 36. };
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
    let painter = ui.painter_at(rect);
    let with_clock = rect.width() >= 430.;
    let play_group = 108.;
    let quality_w = if stacked { 74. } else { 80. };
    let format_w = 68.;
    let clock_w = if with_clock { 127. } else { 0. };
    let control_w = play_group + 8. + quality_w + 5. + format_w;
    let group_width = if stacked {
        quality_w + 5. + format_w
    } else {
        control_w + clock_w
    };
    let origin = rect.center().x - group_width * 0.5;
    let cy = if stacked {
        rect.top() + 16.
    } else {
        rect.center().y
    };
    let settings_y = if stacked { rect.bottom() - 13. } else { cy };
    let left = if stacked {
        rect.center().x - play_group * 0.5
    } else {
        origin + clock_w
    };
    let quality_x = if stacked {
        origin
    } else {
        left + play_group + 8.
    };
    if with_clock {
        let text = format!(
            "{} / {}",
            format_time(st.playhead),
            format_time(st.duration())
        );
        painter.text(
            egui::pos2(origin, cy),
            Align2::LEFT_CENTER,
            text,
            theme::numbers(11.),
            Palette::TEXT,
        );
    }
    let btn_h = 30.;
    let small = Vec2::new(30., btn_h);
    let big = Vec2::splat(32.);
    let gap = 8.;
    let step_back_rect = Rect::from_min_size(egui::pos2(left, cy - btn_h * 0.5), small);
    let play_rect = Rect::from_min_size(egui::pos2(left + small.x + gap, cy - big.y * 0.5), big);
    let step_fwd_rect = Rect::from_min_size(
        egui::pos2(left + small.x + gap + big.x + gap, cy - btn_h * 0.5),
        small,
    );

    let tb_step_back = ui.interact(
        step_back_rect,
        ui.scope_id().with("preview_step_back"),
        Sense::click(),
    );
    tiny_button(ui, step_back_rect, icons::Icon::StepBack, &tb_step_back);
    let tb_step_back = tb_step_back.on_hover_text("Кадр назад");
    if tb_step_back.clicked() {
        st.seek(st.playhead - st.frame_step());
    }

    let enabled = st.duration() > 0.0;
    let tb_play = ui
        .add_enabled_ui(enabled, |ui| {
            ui.interact(
                play_rect,
                ui.scope_id().with("preview_play"),
                Sense::click(),
            )
        })
        .inner;
    play_pause_button(ui, play_rect, st.playing, enabled, &tb_play);
    if tb_play.clicked() {
        st.toggle_playback();
    }

    let tb_step_fwd = ui.interact(
        step_fwd_rect,
        ui.scope_id().with("preview_step_fwd"),
        Sense::click(),
    );
    tiny_button(ui, step_fwd_rect, icons::Icon::StepForward, &tb_step_fwd);
    let tb_step_fwd = tb_step_fwd.on_hover_text("Кадр вперёд");
    if tb_step_fwd.clicked() {
        st.seek(st.playhead + st.frame_step());
    }

    {
        let area = Rect::from_min_size(
            egui::pos2(quality_x, settings_y - 12.),
            Vec2::new(quality_w, 24.),
        );
        let label = if st.preview_media.0 == "Оригинал" {
            if st.proxy_enabled {
                "Быстро"
            } else {
                "Оригинал"
            }
        } else {
            st.preview_media.0
        };
        let b = ui
            .put(area, egui::Button::new(label))
            .on_hover_text(&st.preview_media.1);
        egui::Popup::menu(&b).show(|ui| {
            ui.label(crate::theme::section_title("Декодер превью"));
            ui.label(&st.preview_media.1);
            if ui.selectable_label(!st.proxy_enabled, "Оригинал").clicked() {
                st.proxy_enabled = false;
                ui.close();
            }
            if ui
                .selectable_label(st.proxy_enabled, "Быстро · локальный прокси")
                .clicked()
            {
                st.proxy_enabled = true;
                ui.close();
            }
            if st.proxy_enabled && ui.button("Отменить подготовку").clicked() {
                st.proxy_enabled = false;
                ui.close();
            }
        });
    }
    let format = st.doc.timeline.canvas;
    let bounds = Rect::from_min_size(
        egui::pos2(quality_x + quality_w + 5., settings_y - 12.),
        Vec2::new(format_w, 24.),
    );
    let button = ui
        .interact(
            bounds,
            ui.scope_id().with("preview_canvas_format"),
            Sense::click(),
        )
        .on_hover_text("Формат холста и экспорта");
    button.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Button,
            true,
            format!("Формат холста {}", format.label()),
        )
    });
    let c = theme::paint_control(ui, bounds, &button, Control::Secondary, true);
    painter.text(
        egui::pos2(bounds.left() + 12., bounds.center().y),
        Align2::LEFT_CENTER,
        format.label(),
        theme::numbers(13.),
        c,
    );
    icons::Icon::ChevronDown.paint(
        &painter,
        Rect::from_center_size(
            egui::pos2(bounds.right() - 13., bounds.center().y),
            Vec2::splat(12.),
        ),
        c,
    );
    egui::Popup::menu(&button).show(|ui| {
        ui.label(crate::theme::section_title("Формат холста"));
        for (v, title) in [
            (freecut_core::Canvas::Wide, "16:9   Горизонтальный"),
            (freecut_core::Canvas::Portrait, "9:16   Вертикальный"),
            (freecut_core::Canvas::Square, "1:1     Квадратный"),
        ] {
            if ui.selectable_label(format == v, title).clicked() {
                st.set_canvas(v);
                ui.close();
            }
        }
    });
}

fn tiny_button(ui: &mut Ui, rect: Rect, icon: icons::Icon, resp: &egui::Response) {
    icons::paint_button(ui, rect, resp, icon, Control::Quiet, true);
}

fn play_pause_button(ui: &mut Ui, rect: Rect, playing: bool, enabled: bool, resp: &egui::Response) {
    let icon = if playing {
        icons::Icon::Pause
    } else {
        icons::Icon::Play
    };
    // The playback control is deliberately secondary to export.
    icons::paint_button(
        ui,
        rect,
        resp,
        icon,
        if playing {
            Control::Selected
        } else {
            Control::Secondary
        },
        enabled,
    );
}

fn format_time(t: f64) -> String {
    let t = t.max(0.0);
    let min = (t / 60.0).floor() as u32;
    let sec = (t % 60.0).floor() as u32;
    let cs = ((t - t.floor()) * 100.0) as u32;
    format!("{min:02}:{sec:02}.{cs:02}")
}
