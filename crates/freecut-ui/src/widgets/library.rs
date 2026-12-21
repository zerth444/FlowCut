//! Левая панель: медиатека (вкладки Медиа/Аудио/Эффекты), импорт, drag&drop.

use egui::{Align2, Color32, CornerRadius, DragAndDrop, Sense, Stroke, Ui, Vec2};

use freecut_core::{Asset, AssetKind};

use crate::{
    app::{AssetDragPayload, LibraryTab as Tab, UiState},
    icons,
    theme::{self, Palette},
};

/// Ширина левой панели.
pub const PANEL_WIDTH: f32 = 246.0;

pub fn show(ui: &mut Ui, st: &mut UiState) {
    egui::Panel::left("library_panel")
        .default_size(PANEL_WIDTH)
        .min_size(160.0)
        .max_size(480.0)
        .frame(
            egui::Frame::new()
                .fill(Palette::PANEL)
                .inner_margin(egui::Margin::same(12)),
        )
        .show_separator_line(false)
        .show(ui, |ui| {
            ui.vertical(|ui| {
                let title = match st.library_tab {
                    Tab::Media => "Исходники",
                    Tab::Audio => "Аудиотека",
                    Tab::Effects => "Эффекты",
                };
                let detail = match st.library_tab {
                    Tab::Media => format!("{:02}", st.doc.assets.len()),
                    Tab::Audio => format!(
                        "{:02}",
                        st.doc
                            .assets
                            .iter()
                            .filter(|a| a.kind == AssetKind::Audio)
                            .count()
                    ),
                    Tab::Effects => String::new(),
                };
                super::zone_title(ui, title, &detail);
                ui.add_space(6.0);
                if st.importing {
                    ui.label("Импорт файлов…");
                }

                match st.library_tab {
                    Tab::Media => media_tab(ui, st, false),
                    Tab::Audio => media_tab(ui, st, true),
                    Tab::Effects => {
                        ui.label(crate::theme::section_title("Затемнение проекта"));
                        let has_video = st
                            .doc
                            .timeline
                            .video_tracks()
                            .any(|track| !track.clips.is_empty());
                        if ui
                            .add_enabled(has_video, egui::Button::new("Затемнение в начале"))
                            .clicked()
                        {
                            st.project_fade(false);
                        }
                        if ui
                            .add_enabled(has_video, egui::Button::new("Затемнение в конце"))
                            .clicked()
                        {
                            st.project_fade(true);
                        }
                        ui.add_space(6.0);
                        ui.label("Цвет, затухание и переходы клипа доступны в инспекторе.");
                    }
                }
            });
        });
}

/// Native vertical workspace switcher. Every item is a real existing tab, focusable and independently named.
pub fn navigation(ui: &mut Ui, st: &mut UiState) {
    let width = if ui.ctx().content_rect().width() < 1120. {
        52.
    } else {
        60.
    };
    egui::Panel::left("workspace_navigation")
        .exact_size(width)
        .resizable(false)
        .show_separator_line(true)
        .frame(
            egui::Frame::new()
                .fill(Palette::BG_DEEP)
                .inner_margin(egui::Margin::symmetric(3, 8)),
        )
        .show(ui, |ui| {
            for (index, label) in ["Медиа", "Аудио", "Эффекты"].iter().enumerate()
            {
                let active = matches!(
                    (index, &st.library_tab),
                    (0, Tab::Media) | (1, Tab::Audio) | (2, Tab::Effects)
                );
                let (r, resp) =
                    ui.allocate_exact_size(Vec2::new(ui.available_width(), 49.), Sense::click());
                resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, *label));
                let p = ui.painter_at(r);
                if active || resp.hovered() || resp.has_focus() {
                    p.rect_filled(
                        r,
                        5,
                        if active {
                            Palette::SURFACE
                        } else {
                            Palette::PANEL_UPPER
                        },
                    );
                }
                if active {
                    p.rect_filled(
                        egui::Rect::from_center_size(
                            egui::pos2(r.left() + 1., r.center().y),
                            Vec2::new(2., 24.),
                        ),
                        1,
                        Palette::ACCENT,
                    );
                }
                if resp.has_focus() {
                    p.rect_stroke(
                        r,
                        5,
                        Stroke::new(1., Palette::ACCENT),
                        egui::StrokeKind::Inside,
                    );
                }
                let col = if active {
                    Palette::ACCENT
                } else {
                    Palette::TEXT_DIM
                };
                let icon = egui::Rect::from_center_size(
                    egui::pos2(r.center().x, r.top() + 16.),
                    Vec2::splat(18.),
                );
                match index {
                    0 => icons::Icon::Film.paint(&p, icon, col),
                    1 => icons::Icon::MusicNote.paint(&p, icon, col),
                    _ => {
                        for (row, knob) in [(0., 0.3), (1., 0.71), (2., 0.42)] {
                            let y = icon.top() + 3. + 6. * row;
                            p.line_segment(
                                [
                                    egui::pos2(icon.left() + 1., y),
                                    egui::pos2(icon.right() - 1., y),
                                ],
                                Stroke::new(1.3, col),
                            );
                            p.circle_filled(
                                egui::pos2(icon.left() + icon.width() * knob, y),
                                2.6,
                                col,
                            );
                        }
                    }
                }
                p.text(
                    egui::pos2(r.center().x, r.bottom() - 11.),
                    Align2::CENTER_CENTER,
                    *label,
                    theme::medium(if width < 55. { 9.5 } else { 10.5 }),
                    if active {
                        Palette::TEXT
                    } else {
                        Palette::TEXT_DIM
                    },
                );
                if resp.clicked() {
                    st.library_tab = match index {
                        1 => Tab::Audio,
                        2 => Tab::Effects,
                        _ => Tab::Media,
                    };
                }
                resp.on_hover_text(*label);
            }
        });
}

fn media_tab(ui: &mut Ui, st: &mut UiState, audio_only: bool) {
    if st.doc.assets.is_empty() {
        import_drop_zone(ui, st);
        empty_library_state(ui);
        return;
    }
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(if audio_only {
                "Аудиофайлы"
            } else {
                "Файлы проекта"
            })
            .small()
            .color(Palette::TEXT_DIM),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .small_button("+ Импорт")
                .on_hover_text("Импортировать файлы")
                .clicked()
            {
                st.want_import = true;
            }
        });
    });
    ui.add_space(4.);
    if audio_only && !st.doc.assets.iter().any(|a| a.kind == AssetKind::Audio) {
        ui.label("Аудиофайлов пока нет");
    } else {
        asset_list(ui, st, audio_only);
    }
}
fn import_drop_zone(ui: &mut Ui, st: &mut UiState) {
    let width = ui.available_width();
    let height = 64.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());

    let hovered = resp.hovered();
    let stroke = Stroke::new(
        1.4,
        if hovered {
            Palette::ACCENT
        } else {
            Palette::STROKE
        },
    );
    let painter = ui.painter();
    painter.rect(
        rect,
        CornerRadius::same(8),
        Color32::TRANSPARENT,
        stroke,
        egui::StrokeKind::Inside,
    );

    // Иконка плюс
    let icon_size = 20.0;
    let icon_rect = egui::Rect::from_center_size(
        egui::pos2(rect.center().x, rect.top() + 22.0),
        Vec2::splat(icon_size),
    );
    let icon_color = if hovered {
        Palette::ACCENT
    } else {
        Palette::TEXT_DIM
    };
    icons::Icon::Plus.paint(painter, icon_rect, icon_color);

    painter.text(
        egui::pos2(rect.center().x, rect.top() + 40.0),
        Align2::CENTER_CENTER,
        "Импортировать файлы",
        egui::TextStyle::Button.resolve(ui.style()),
        if hovered {
            Palette::TEXT
        } else {
            Palette::TEXT_DIM
        },
    );
    painter.text(
        egui::pos2(rect.center().x, rect.bottom() - 10.0),
        Align2::CENTER_CENTER,
        "или перетащите сюда",
        egui::TextStyle::Small.resolve(ui.style()),
        Palette::TEXT_FAINT,
    );
    if resp.clicked() {
        st.want_import = true;
    }
    resp.on_hover_text("Перетащите файлы или нажмите для выбора");
}

fn empty_library_state(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 120.0), Sense::hover());
    let painter = ui.painter();
    let icon_rect = egui::Rect::from_center_size(
        egui::pos2(rect.center().x, rect.center().y - 14.0),
        Vec2::splat(28.0),
    );
    icons::Icon::Film.paint(painter, icon_rect, Palette::TEXT_FAINT);
    painter.text(
        egui::pos2(rect.center().x, rect.center().y + 18.0),
        Align2::CENTER_CENTER,
        "Здесь будут ваши клипы",
        egui::TextStyle::Small.resolve(ui.style()),
        Palette::TEXT_DIM,
    );
}

fn asset_list(ui: &mut Ui, st: &mut UiState, audio_only: bool) {
    let available = ui.available_width();
    let cols = if available >= 210. { 2 } else { 1 };
    let gap = 7.;
    let width = ((available - gap * (cols - 1) as f32) / cols as f32).floor();
    let h = (width * 0.53).clamp(43., 78.);
    let selected_asset = st
        .selected_clip
        .and_then(|id| st.doc.timeline.find_clip(id))
        .map(|c| c.asset_id);
    let filtered = audio_only.then(|| {
        st.doc
            .assets
            .iter()
            .enumerate()
            .filter(|(_, a)| a.kind == AssetKind::Audio)
            .map(|(i, _)| i)
            .collect::<Vec<_>>()
    });
    let count = filtered.as_ref().map_or(st.doc.assets.len(), Vec::len);
    // Construct widgets and clone texture handles for visible rows only.
    egui::ScrollArea::vertical().show_rows(ui, h + 35., count.div_ceil(cols), |ui, rows| {
        let w = ((ui.available_width() - gap * (cols - 1) as f32) / cols as f32).floor();
        for row in rows {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for i in row * cols..((row + 1) * cols).min(count) {
                    let idx = filtered.as_ref().map_or(i, |v| v[i]);
                    let asset = st.doc.assets[idx].clone();
                    let thumb = st.thumbs.get(&asset.id).cloned();
                    let selected = selected_asset == Some(asset.id);
                    asset_row(ui, &asset, thumb.as_ref(), st, w, h, selected);
                }
            });
        }
    });
}

/// A real source contact sheet. Duration lives on the image; the full tile width is reserved for its name.
fn asset_row(
    ui: &mut Ui,
    asset: &Asset,
    thumb: Option<&egui::TextureHandle>,
    st: &mut UiState,
    width: f32,
    h: f32,
    selected: bool,
) {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, h + 35.), Sense::click_and_drag());
    let p = ui.painter_at(rect);
    let thumb_rect =
        egui::Rect::from_min_size(rect.min + Vec2::splat(1.), Vec2::new(width - 2., h));
    let video = asset.kind != AssetKind::Audio;
    p.rect_filled(
        rect,
        4,
        if selected || resp.hovered() {
            Palette::SURFACE
        } else {
            Palette::PANEL_UPPER
        },
    );
    if let Some(tex) = thumb {
        p.image(
            tex.id(),
            thumb_rect,
            crate::util::cover_uv(tex.size_vec2(), thumb_rect),
            Color32::WHITE,
        );
    } else {
        p.rect_filled(
            thumb_rect,
            3,
            if video {
                Palette::VIDEO_CLIP
            } else {
                Palette::AUDIO_CLIP
            },
        );
        let icon = if video {
            icons::Icon::Film
        } else {
            icons::Icon::MusicNote
        };
        icon.paint(
            &p,
            egui::Rect::from_center_size(thumb_rect.center(), Vec2::splat(22.)),
            Palette::TEXT,
        );
    }
    let duration = format!("{:.1} с", asset.duration);
    let g = p.layout_no_wrap(duration, theme::numbers(10.), Palette::TEXT);
    let badge = egui::Rect::from_min_size(
        egui::pos2(
            thumb_rect.right() - g.size().x - 8.,
            thumb_rect.bottom() - g.size().y - 4.,
        ),
        g.size() + Vec2::new(6., 2.),
    );
    p.rect_filled(badge, 2, Color32::from_black_alpha(210));
    p.galley(badge.min + Vec2::new(3., 1.), g, Palette::TEXT);
    // Extensions are redundant on every tile; keep the exact original on hover and in accessibility.
    let stem = std::path::Path::new(&asset.display_name)
        .file_stem()
        .and_then(|v| v.to_str())
        .filter(|v| !v.is_empty())
        .unwrap_or(&asset.display_name);
    let mut job = egui::text::LayoutJob::simple(
        stem.to_owned(),
        theme::medium(12.),
        Palette::TEXT,
        (width - 10.).max(1.),
    );
    job.wrap.max_rows = 2;
    let galley = p.layout_job(job);
    p.galley(
        egui::pos2(rect.left() + 5., thumb_rect.bottom() + 2.),
        galley,
        Palette::TEXT,
    );
    if selected || resp.has_focus() {
        p.rect_stroke(
            rect,
            4,
            Stroke::new(1.5, Palette::ACCENT),
            egui::StrokeKind::Inside,
        );
    }
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &asset.display_name));

    // Двойной клик — добавить в конец первой дорожки нужного типа.
    if resp.double_clicked() {
        let _ = st.add_asset_to_timeline(asset.id);
    }
    // Тянем строку — payload для дропа на дорожке таймлайна.
    if resp.dragged() {
        DragAndDrop::set_payload(
            ui.ctx(),
            AssetDragPayload {
                asset_id: asset.id,
                is_audio: asset.kind == AssetKind::Audio,
            },
        );
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let metadata = if asset.width > 0 {
        format!(
            "{} × {} · {:.1} кадр/с · {:.1} с",
            asset.width, asset.height, asset.fps, asset.duration
        )
    } else {
        format!("Аудио · {:.1} с", asset.duration)
    };
    resp.on_hover_text(format!(
        "{}\n{metadata}\nДвойной клик — добавить в таймлайн, или перетащите на дорожку",
        asset.display_name
    ));
}
