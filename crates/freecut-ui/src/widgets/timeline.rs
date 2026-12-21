//! Таймлайн: линейка времени, дорожки, плейхед, зум и прокрутка.

use egui::{
    Align2, Color32, CornerRadius, CursorIcon, Pos2, Rect, Sense, Shape, Stroke, TextStyle, Ui,
    Vec2,
};

use freecut_core::TrackKind;

use crate::{
    app::{AssetDragPayload, TimelineDrop, TrimSide, TrimState, UiState},
    icons,
    theme::{self, Control, Palette, alpha},
};

/// Общая высота таймлайна.
pub const PANEL_HEIGHT: f32 = 262.0;

const TOOLBAR_H: f32 = 36.0;
const RULER_H: f32 = 26.0;
const HEADER_W: f32 = 96.0;
const ROW_GAP: f32 = 8.0;
const SCROLLBAR_HEIGHT: f32 = 20.0;
const MIN_PPS: f64 = 2.0;
const MAX_PPS: f64 = 2400.0;
const FIT_W: f32 = 76.0;
const ZOOM_BTN: f32 = 24.0;
const ZOOM_SLIDER_W: f32 = 120.0;

// ------------------------------------------------------------- show / frame --

pub(crate) fn show(ui: &mut Ui, st: &mut UiState) -> Option<TimelineDrop> {
    let mut destination = None;
    // Only the initial splitter position follows viewport height. A saved/manual split stays user-controlled.
    let viewport_h = ui.input(|i| {
        i.raw
            .screen_rect
            .unwrap_or_else(|| i.content_rect())
            .height()
    });
    let available_h = ui
        .available_height()
        .min(viewport_h - super::top_bar::BAR_HEIGHT);
    let default_h = ((available_h - 568.) * 0.18 + 232.).clamp(205., PANEL_HEIGHT);
    let min_h = if available_h < 630. { 153. } else { 190. };
    egui::Panel::bottom("timeline_panel")
        .default_size(default_h)
        .min_size(min_h)
        .max_size(600.0)
        .frame(egui::Frame::new().fill(Palette::PANEL))
        .show_separator_line(false)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0; // ряды вплотную: линейка, дорожки и плейхед совпадают по y
            let zone = ui.available_rect_before_wrap();
            // The tracks draw absolute hit regions, including the partially visible last row.
            // Those regions must never enlarge the outer Panel and persist an unintended splitter size.
            ui.allocate_exact_size(zone.size(), Sense::hover());
            let mut deck = ui.new_child(
                egui::UiBuilder::new()
                    .id_salt("timeline-deck-layout")
                    .max_rect(zone),
            );
            deck.set_clip_rect(deck.clip_rect().intersect(zone));
            toolbar(&mut deck, st);
            st.scroll = st
                .scroll
                .clamp(0.0, max_timeline_scroll(st, zone.width() - HEADER_W));
            ruler_row(&mut deck, st);
            destination = tracks_and_interactions(&mut deck, st);
            if st.trim.is_some() && !ui.input(|i| i.pointer.primary_down()) {
                st.finish_trim();
            }
            if !ui.input(|i| i.pointer.primary_down()) {
                st.moving = None;
            }
            // Колесо и Ctrl+колесо работают по всей высоте таймлайна.
            wheel_scroll_and_zoom(ui, zone, st);
        });
    track_dialogs(ui.ctx(), st);
    crate::text_ui::dialogs(ui.ctx(), st);
    destination
}

fn track_dialogs(ctx: &egui::Context, st: &mut UiState) {
    if let Some((id, clips, linked)) = st.pending_track_remove {
        egui::Modal::new(egui::Id::unique("remove_track_confirm")).show(ctx, |ui| {
            ui.heading("Удалить дорожку?");
            ui.label(format!(
                "Клипов на дорожке: {clips}. Связанных клипов вне неё: {linked}."
            ));
            ui.label("Исходные файлы и медиатека сохранятся. Действие можно отменить.");
            ui.horizontal(|ui| {
                if ui.button("Отмена").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape))
                {
                    st.pending_track_remove = None;
                }
                if ui.button("Удалить дорожку").clicked() {
                    st.remove_track(id, true);
                }
            });
        });
    }
    if let Some((id, mut name)) = st.rename_track_buffer.take() {
        let mut accept = false;
        let mut cancel = false;
        egui::Modal::new(egui::Id::unique("rename_track")).show(ctx, |ui| {
            ui.heading("Имя дорожки");
            let field = ui.add(
                egui::TextEdit::singleline(&mut name)
                    .char_limit(64)
                    .desired_width(230.0),
            );
            if !field.has_focus() && !field.lost_focus() {
                field.request_focus();
            }
            ui.horizontal(|ui| {
                cancel =
                    ui.button("Отмена").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape));
                accept = ui
                    .add_enabled(!name.trim().is_empty(), egui::Button::new("Сохранить"))
                    .clicked()
                    || (!name.trim().is_empty()
                        && field.lost_focus()
                        && ui.input(|i| i.key_pressed(egui::Key::Enter)));
            });
        });
        if accept && !cancel {
            st.rename_track(id, &name);
        } else if !cancel {
            st.rename_track_buffer = Some((id, name));
        }
    }
}

// ------------------------------------------------------------------ toolbar --

fn toolbar(ui: &mut Ui, st: &mut UiState) {
    let narrow = ui.available_width() < 615.;
    let height = if narrow { TOOLBAR_H + 28. } else { TOOLBAR_H };
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
    let c = if narrow {
        rect.top() + 17.
    } else {
        rect.center().y
    };
    let deck_title = rect.width() > 730.;
    ui.painter().rect_filled(rect, 0, Palette::PANEL_UPPER);
    if deck_title {
        ui.painter().text(
            Pos2::new(rect.left() + 12., c),
            Align2::LEFT_CENTER,
            "Монтаж",
            theme::semibold(16.),
            Palette::TEXT,
        );
        ui.painter().line_segment(
            [
                Pos2::new(rect.left() + HEADER_W - 4., c - 8.),
                Pos2::new(rect.left() + HEADER_W - 4., c + 8.),
            ],
            Stroke::new(1., Palette::STROKE),
        );
    }
    // Слева: split и магнит.
    let buttons_rect = Rect::from_min_size(
        Pos2::new(
            rect.left() + if deck_title { HEADER_W + 4. } else { 8. },
            c - 13.0,
        ),
        Vec2::new(312.0, 26.0),
    );
    let mut buttons = ui.new_child(
        egui::UiBuilder::new()
            .id_salt("timeline_tools")
            .max_rect(buttons_rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    let split = icons::icon_button(
        &mut buttons,
        icons::Icon::Split,
        Vec2::new(28.0, 26.0),
        if st.text.selected.is_some() {
            st.can_split_text()
        } else {
            st.split_target().is_some()
        },
    );
    if split
        .on_hover_text("Разделить клип по плейхеду (S)")
        .clicked()
    {
        st.split_or_media();
    }
    magnet_toggle(&mut buttons, st);
    if buttons
        .add_enabled(
            st.selected_clip.is_some() || st.text.selected.is_some(),
            egui::Button::new(egui::RichText::new("Удалить").color(Palette::DANGER)),
        )
        .clicked()
    {
        st.delete_or_media(true);
    }

    buttons
        .menu_button(
            if rect.width() < 560.0 {
                "+"
            } else {
                "+ Дорожка"
            },
            |ui| {
                if ui.button("Видеодорожка").clicked() {
                    st.add_track(TrackKind::Video);
                    ui.close();
                }
                if ui.button("Аудиодорожка").clicked() {
                    st.add_track(TrackKind::Audio);
                    ui.close();
                }
                ui.separator();
                ui.label("Верхние видеодорожки рисуются поверх нижних.");
            },
        )
        .response
        .on_hover_text("Добавить дорожку");

    crate::text_ui::toolbar(&mut buttons, st);

    // Справа (справа налево): «Подогнать», плюс, слайдер, минус.
    // Сплошные константные шаги, привязка к правому краю — ничего не «съезжает».
    let c = if narrow { rect.bottom() - 15. } else { c };
    let right = rect.right() - 10.0;
    let gap = 6.0;
    let slot_h = 12.0;
    // egui places a native horizontal Slider at the top of an undersized put()
    // slot and expands it to the larger of Body text height and interact height.
    // Register the exact-size buttons in the original Fit, +, rail, − order.
    let thickness = ui
        .text_style_height(&TextStyle::Body)
        .max(ui.spacing().interact_size.y);
    let cy = c + (thickness - slot_h).max(0.0) * 0.5;
    let fit_rect = Rect::from_min_size(Pos2::new(right - FIT_W, cy - 13.0), Vec2::new(FIT_W, 26.0));
    let plus_rect = Rect::from_min_size(
        Pos2::new(fit_rect.left() - 10.0 - ZOOM_BTN, cy - ZOOM_BTN / 2.0),
        Vec2::splat(ZOOM_BTN),
    );
    let slider_rect = Rect::from_min_size(
        Pos2::new(
            plus_rect.left() - gap - ui.spacing().slider_width,
            c - slot_h / 2.0,
        ),
        Vec2::new(ZOOM_SLIDER_W, slot_h),
    );
    let minus_rect = Rect::from_min_size(
        Pos2::new(slider_rect.left() - gap - ZOOM_BTN, plus_rect.top()),
        Vec2::splat(ZOOM_BTN),
    );
    ui.painter()
        .rect_filled(minus_rect.union(plus_rect), 5, Palette::PANEL);

    let fit = ui.interact(fit_rect, ui.scope_id().with("timeline_fit"), Sense::click());
    fit.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Подогнать таймлайн"));
    let color = theme::paint_control(ui, fit_rect, &fit, Control::Quiet, true);
    ui.painter().text(
        fit_rect.center(),
        Align2::CENTER_CENTER,
        "Подогнать",
        theme::medium(12.),
        color,
    );
    if fit.clicked() {
        st.pps =
            ((rect.width() - HEADER_W) as f64 / st.duration().max(1.0)).clamp(MIN_PPS, MAX_PPS);
        st.scroll = 0.0;
    }
    fit.on_hover_text("Показать весь таймлайн");

    let plus_resp = ui.interact(
        plus_rect,
        ui.scope_id().with("timeline_zoom_plus"),
        Sense::click(),
    );
    if plus_resp.clicked() {
        st.pps = (st.pps * 1.25).min(MAX_PPS);
    }
    let slider = egui::Slider::new(&mut st.pps, MIN_PPS..=MAX_PPS)
        .logarithmic(true)
        .show_value(false);
    zoom_btn(ui, plus_rect, &plus_resp, true);
    ui.put(slider_rect, theme::precision_slider(slider));
    let minus_resp = ui.interact(
        minus_rect,
        ui.scope_id().with("timeline_zoom_minus"),
        Sense::click(),
    );
    zoom_btn(ui, minus_rect, &minus_resp, false);
    if minus_resp.clicked() {
        st.pps = (st.pps * 0.8).max(MIN_PPS);
    }
}

/// Both squared targets carry the same optical bar. Only plus adds a second,
/// perpendicular arm centered on that same intersection.
fn zoom_btn(ui: &mut Ui, rect: Rect, resp: &egui::Response, plus: bool) {
    let label = if plus {
        icons::Icon::Plus
    } else {
        icons::Icon::Minus
    }
    .label();
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    let ink = theme::paint_control(ui, rect, resp, Control::Quiet, true);
    let center = rect.center();
    if plus {
        ui.painter()
            .rect_filled(Rect::from_center_size(center, Vec2::new(1.6, 12.)), 0, ink);
    }
    ui.painter()
        .rect_filled(Rect::from_center_size(center, Vec2::new(12., 1.6)), 0, ink);
}

fn magnet_toggle(ui: &mut Ui, st: &mut UiState) {
    let magnet_on = st.doc.timeline.magnetic;
    let resp = icons::icon_button(
        ui,
        if magnet_on {
            icons::Icon::Magnet
        } else {
            icons::Icon::MagnetOff
        },
        Vec2::new(30.0, 26.0),
        true,
    )
    .on_hover_text(if magnet_on {
        "Магнит включён: привязка при перемещении и уплотнение при вставке"
    } else {
        "Магнит выключен"
    });
    if resp.clicked() {
        st.toggle_magnet();
    }
}

// ------------------------------------------------------------------- ruler --

fn ruler_row(ui: &mut Ui, st: &mut UiState) {
    let (rect, _) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), RULER_H), Sense::hover());

    // Зона заголовков — точно над колонкой заголовков дорожек.
    let header = Rect::from_min_max(
        Pos2::new(rect.left() + 8.0, rect.top() + 4.0),
        Pos2::new(rect.left() + HEADER_W - 4.0, rect.bottom() - 4.0),
    );
    ui.painter()
        .rect_filled(header, CornerRadius::same(7), Palette::PANEL_UPPER);
    ui.painter().text(
        Pos2::new(header.left() + 8.0, header.center().y),
        Align2::LEFT_CENTER,
        "ДОРОЖКИ",
        theme::medium(10.),
        Palette::TEXT_DIM,
    );

    // Шкала начинается строго правее колонки заголовков.
    // Тот же lanes_left, что и у дорожек (rect.left() + HEADER_W).
    let lanes_left = rect.left() + HEADER_W;
    let lanes_rect = Rect::from_min_max(
        Pos2::new(lanes_left, rect.top()),
        Pos2::new(rect.right(), rect.bottom()),
    );
    let (pps, scroll) = (st.pps, st.scroll);

    let scrub = ui.interact(
        lanes_rect,
        ui.scope_id().with("timeline_scrub"),
        Sense::click_and_drag(),
    );
    if (scrub.dragged() || scrub.clicked())
        && let Some(pos) = scrub.interact_pointer_pos()
    {
        st.seek(x_to_time(pps, scroll, lanes_left, pos.x));
        st.playing = false;
    }

    let painter = ui.painter_at(rect);
    painter.rect_filled(lanes_rect, CornerRadius::same(0), Palette::PANEL_UPPER);

    let step = major_step(pps);
    let last_t = scroll + lanes_rect.width() as f64 / pps;
    let mut t = (scroll / step).floor() * step;
    if t < 0.0 {
        t = 0.0;
    }
    while t <= last_t {
        let x = time_to_x(pps, scroll, lanes_left, t);
        if x > lanes_rect.right() {
            break;
        }
        painter.line_segment(
            [
                Pos2::new(x, rect.bottom() - 7.0),
                Pos2::new(x, rect.bottom()),
            ],
            Stroke::new(1.0, Palette::STROKE),
        );
        painter.text(
            Pos2::new(x + 7.0, rect.top() + 4.0),
            Align2::LEFT_TOP,
            time_label(t, step),
            theme::numbers(12.),
            Palette::TEXT_FAINT,
        );
        t += step;
    }

    let ph_x = time_to_x(pps, scroll, lanes_left, st.playhead);
    if ph_x >= lanes_rect.left() && ph_x <= lanes_rect.right() {
        painter.add(Shape::convex_polygon(
            vec![
                Pos2::new(ph_x - 6.0, rect.top() + 1.0),
                Pos2::new(ph_x + 6.0, rect.top() + 1.0),
                Pos2::new(ph_x, rect.top() + 10.0),
            ],
            Palette::PLAYHEAD,
            Stroke::NONE,
        ));
        painter.rect_filled(
            Rect::from_min_max(
                Pos2::new(ph_x - 1.0, rect.top() + 3.0),
                Pos2::new(ph_x + 1.0, rect.bottom()),
            ),
            CornerRadius::same(0),
            Palette::PLAYHEAD,
        );
    }

    if scrub.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
    }
}

// --------------------------------------------------------------- координаты --

fn time_to_x(pps: f64, scroll: f64, lanes_left: f32, t: f64) -> f32 {
    lanes_left + ((t - scroll) * pps) as f32
}

fn x_to_time(pps: f64, scroll: f64, lanes_left: f32, x: f32) -> f64 {
    scroll + ((x - lanes_left) as f64 / pps)
}

fn major_step(pps: f64) -> f64 {
    for step in [
        0.05, 0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0,
    ] {
        if step * pps >= 78.0 {
            return step;
        }
    }
    600.0
}

fn time_label(t: f64, step: f64) -> String {
    let t = t.max(0.0);
    if step < 1.0 {
        let centiseconds = (t * 100.0).round() as u64;
        return format!(
            "{}:{:02}.{:02}",
            centiseconds / 6000,
            centiseconds / 100 % 60,
            centiseconds % 100
        );
    }
    let min = (t / 60.0).floor() as u32;
    let sec = (t - f64::from(min) * 60.0).floor() as u32;
    if min == 0 {
        format!("0:{sec:02}")
    } else {
        format!("{min}:{sec:02}")
    }
}

// ------------------------------------------------------------------ дорожки --

fn tracks_and_interactions(ui: &mut Ui, st: &mut UiState) -> Option<TimelineDrop> {
    let (area, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
    let painter = ui.painter_at(area);
    painter.rect_filled(area, CornerRadius::same(0), Palette::BG);
    let tracks_area = area
        .with_max_y(area.bottom() - SCROLLBAR_HEIGHT)
        .with_max_x(area.right() - 11.0);
    let rows_painter = painter.with_clip_rect(tracks_area);

    let lanes_rect = Rect::from_min_max(
        Pos2::new(tracks_area.left() + HEADER_W, tracks_area.top()),
        tracks_area.right_bottom(),
    );
    let drop_pos = ui.input(|input| {
        if input.raw.dropped_files.is_empty() {
            None
        } else {
            input
                .pointer
                .latest_pos()
                .filter(|pos| lanes_rect.contains(*pos))
        }
    });
    let mut destination = None;

    // Сначала только заголовки; клипы копируются лишь у видимых строк.
    let snapshot: Vec<_> = st
        .doc
        .timeline
        .tracks
        .iter()
        .map(|t| (t.id, t.kind, t.name.clone(), t.muted))
        .collect();

    let text_rows: Vec<_> = st.doc.timeline.text_tracks.iter().map(|t| t.id).collect();
    let is_empty = snapshot.is_empty() && text_rows.is_empty();
    let requested_height: f32 = snapshot
        .iter()
        .map(|(_, kind, _, _)| match kind {
            TrackKind::Video => st.video_row_h,
            TrackKind::Audio => st.audio_row_h,
        })
        .sum();
    let joined = st
        .doc
        .timeline
        .tracks
        .windows(2)
        .filter(|pair| pair[0].kind == TrackKind::Video && pair[1].video_sound)
        .count();
    let gaps = ROW_GAP * (snapshot.len() - joined) as f32 + 28.0 * text_rows.len() as f32;
    st.tracks_scroll_max = (requested_height + gaps - tracks_area.height()).max(0.0);
    st.tracks_scroll = st.tracks_scroll.clamp(0.0, st.tracks_scroll_max);
    let mut y = tracks_area.top() - st.tracks_scroll;
    ui.scope(|ui| {
        ui.set_clip_rect(ui.clip_rect().intersect(tracks_area));
        for id in text_rows {
            let row = Rect::from_min_size(
                egui::pos2(tracks_area.left(), y),
                Vec2::new(tracks_area.width(), 25.0),
            );
            if row.intersects(tracks_area) {
                text_row(ui, &rows_painter, row, lanes_rect, id, st);
            }
            y += 28.0;
        }
        for (row_index, (track_id, kind, name, muted)) in snapshot.into_iter().enumerate() {
            let row_h = match kind {
                TrackKind::Video => st.video_row_h,
                TrackKind::Audio => st.audio_row_h,
            };
            if y > tracks_area.bottom() {
                break;
            }
            let row_rect = Rect::from_min_max(
                Pos2::new(area.left(), y),
                Pos2::new(tracks_area.right(), y + row_h),
            );
            if let Some(pos) = drop_pos
                && row_rect.contains(pos)
            {
                destination = Some(TimelineDrop {
                    track_id,
                    time: x_to_time(st.pps, st.scroll, lanes_rect.left(), pos.x).max(0.0),
                });
            }
            if row_rect.intersects(tracks_area) {
                let clips = st
                    .doc
                    .timeline
                    .track_index(track_id)
                    .map(|i| st.doc.timeline.tracks[i].clips.clone())
                    .unwrap_or_default();
                track_row(
                    rows_painter.clone(),
                    row_rect,
                    lanes_rect,
                    track_id,
                    kind,
                    name,
                    muted,
                    &clips,
                    st,
                    ui,
                );
            }
            y += row_h;
            let joined_next = st
                .doc
                .timeline
                .tracks
                .get(row_index + 1)
                .is_some_and(|next| kind == TrackKind::Video && next.video_sound);
            if joined_next {
                continue;
            }

            // Разделитель между строками: тяни, чтобы менять высоту дорожки.
            let divider_rect = Rect::from_min_max(
                Pos2::new(area.left(), y),
                Pos2::new(area.right(), y + ROW_GAP),
            );
            let resp = ui.interact(
                divider_rect,
                ui.scope_id().with(("row_divider", track_id)),
                Sense::drag(),
            );
            let active = resp.hovered() || resp.dragged();
            rows_painter.line_segment(
                [
                    Pos2::new(divider_rect.left() + 4.0, divider_rect.center().y),
                    Pos2::new(divider_rect.right() - 4.0, divider_rect.center().y),
                ],
                Stroke::new(
                    if active { 2.0 } else { 0.0 },
                    if active {
                        Palette::ACCENT
                    } else {
                        Color32::TRANSPARENT
                    },
                ),
            );
            if resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
            }
            if resp.dragged() {
                match kind {
                    TrackKind::Video => {
                        st.video_row_h = (st.video_row_h + resp.drag_delta().y).clamp(40.0, 240.0);
                    }
                    TrackKind::Audio => {
                        st.audio_row_h = (st.audio_row_h + resp.drag_delta().y).clamp(28.0, 240.0);
                    }
                }
            } else if resp.hovered() {
                resp.on_hover_text("Тяни, чтобы изменить высоту дорожки");
            }

            y += ROW_GAP;
        }
    });

    if is_empty {
        painter.text(
            lanes_rect.center(),
            Align2::CENTER_CENTER,
            "Дорожек нет",
            TextStyle::Small.resolve(ui.style()),
            Palette::TEXT_FAINT,
        );
    }

    draw_playhead(&painter, tracks_area, lanes_rect, st);
    vertical_scrollbar(ui, &painter, tracks_area, st);
    h_scrollbar(ui, &painter, area, st);
    destination
}

fn dots_menu(ui: &mut Ui, rect: Rect) -> egui::Response {
    let response = ui.put(rect, egui::Button::new("   ").frame(false));
    icons::paint_button(ui, rect, &response, icons::Icon::More, Control::Quiet, true);
    response
}

fn text_row(
    ui: &mut Ui,
    painter: &egui::Painter,
    rect: Rect,
    lanes: Rect,
    id: freecut_core::Id,
    st: &mut UiState,
) {
    let Some(i) = st.doc.timeline.text_track_index(id) else {
        return;
    };
    let row = st.doc.timeline.text_tracks[i].clone();
    let lane = Rect::from_min_max(egui::pos2(lanes.left(), rect.top()), rect.right_bottom());
    let head = Rect::from_min_max(
        egui::pos2(rect.left() + 8.0, rect.top()),
        egui::pos2(lanes.left() - 4.0, rect.bottom()),
    );
    painter.rect_filled(head, 5, Palette::PANEL_UPPER);
    painter.rect_filled(lane, 5, alpha(Palette::ACCENT, 18));
    draw_grid(painter, lane, st.pps, st.scroll);
    let status = if row.locked {
        "Замок"
    } else if row.hidden {
        "Скрыта"
    } else {
        ""
    };
    let name_text = if status.is_empty() {
        row.name.as_str()
    } else {
        status
    };
    painter
        .with_clip_rect(head.with_max_x(head.right() - 20.0))
        .text(
            egui::pos2(head.left() + 5.0, head.center().y),
            Align2::LEFT_CENTER,
            name_text,
            TextStyle::Small.resolve(ui.style()),
            if st.text.track == Some(id) {
                Palette::ACCENT
            } else {
                Palette::TEXT_DIM
            },
        );
    let opts = Rect::from_center_size(
        egui::pos2(head.right() - 10.0, head.center().y),
        Vec2::new(19.0, 20.0),
    );
    let menu = dots_menu(ui, opts).on_hover_text(row.name);
    egui::Popup::menu(&menu).show(|ui| {
        crate::text_ui::row_options(ui, st, id);
        if !row.cues.is_empty() {
            ui.separator();
            ui.label("Титры дорожки");
            egui::ScrollArea::vertical()
                .max_height(240.0)
                .show(ui, |ui| {
                    for c in &row.cues {
                        let short = c
                            .text
                            .lines()
                            .next()
                            .unwrap_or("")
                            .chars()
                            .take(36)
                            .collect::<String>();
                        if ui
                            .selectable_label(
                                st.text.selected == Some(c.id),
                                format!("{}  {short}", freecut_core::srt::format_time(c.start_ms)),
                            )
                            .clicked()
                        {
                            st.select_cue(c.id, true);
                            ui.close();
                        }
                    }
                });
        }
    });
    let whitespace = ui.interact(lane, ui.scope_id().with(("text_lane", id)), Sense::click());
    if whitespace.clicked() {
        st.clear_selection();
        st.text.track = Some(id);
    }
    let mut occupied = [0_u64; 2];
    let mut cues = row.cues;
    cues.sort_by_key(|c| c.start_ms);
    for cue in cues {
        let slot = if cue.start_ms >= occupied[0] { 0 } else { 1 };
        occupied[slot] = occupied[slot].max(cue.end_ms);
        let x = time_to_x(st.pps, st.scroll, lane.left(), cue.start_ms as f64 / 1000.0);
        let end = time_to_x(st.pps, st.scroll, lane.left(), cue.end_ms as f64 / 1000.0);
        let y = rect.top() + 1.0 + slot as f32 * 12.0;
        let bounds = Rect::from_min_max(egui::pos2(x, y), egui::pos2(end.max(x + 3.0), y + 11.5))
            .intersect(lane);
        if !bounds.is_positive() {
            continue;
        }
        let selected = st.text.selected == Some(cue.id);
        let response = ui.interact(
            bounds,
            ui.scope_id().with(("caption", cue.id)),
            if row.locked || st.has_text_draft(cue.id) {
                Sense::click()
            } else {
                Sense::click_and_drag()
            },
        );
        let moved = response.dragged() || response.drag_stopped();
        let delta_ms = (f64::from(response.drag_delta().x) / st.pps * 1000.0).round() as i64;
        if response.clicked() {
            st.select_cue(cue.id, true);
        }
        if response.drag_started() {
            st.select_cue(cue.id, false);
        }
        let start = cue
            .start_ms
            .saturating_add_signed(delta_ms)
            .min(freecut_core::captions::MAX_CUE_MS - (cue.end_ms - cue.start_ms));
        if response.drag_stopped() && start != cue.start_ms {
            let mut cue = cue.clone();
            cue.end_ms = start + (cue.end_ms - cue.start_ms);
            cue.start_ms = start;
            let _ = st.edit_text(|t| t.set_cue(cue));
        }
        let fill = if row.hidden {
            alpha(Palette::TEXT_DIM, 50)
        } else if selected || response.hovered() {
            alpha(Palette::ACCENT, 130)
        } else {
            alpha(Palette::ACCENT, 71)
        };
        painter.rect_filled(bounds, 3, fill);
        if response.has_focus() || selected {
            painter.rect_stroke(
                bounds,
                3,
                Stroke::new(1.0, Palette::ACCENT),
                egui::StrokeKind::Inside,
            );
        }
        if moved {
            let ghost = bounds
                .translate(Vec2::new(response.drag_delta().x, 0.0))
                .intersect(lane);
            painter.rect_filled(ghost, 3, alpha(Palette::ACCENT, 80));
        }
        if bounds.width() > 18.0 {
            painter.with_clip_rect(bounds.shrink(1.0)).text(
                egui::pos2(bounds.left() + 3.0, bounds.center().y),
                Align2::LEFT_CENTER,
                cue.text.lines().next().unwrap_or(""),
                egui::FontId::proportional(10.0),
                Palette::TEXT,
            );
        }
        response.on_hover_text(format!(
            "{} – {}\n{}",
            freecut_core::srt::format_time(cue.start_ms),
            freecut_core::srt::format_time(cue.end_ms),
            cue.text
        ));
    }
}

#[allow(clippy::too_many_arguments)]
fn track_row(
    painter: egui::Painter,
    row_rect: Rect,
    lanes_rect: Rect,
    track_id: freecut_core::Id,
    kind: TrackKind,
    name: String,
    muted: bool,
    clips: &[freecut_core::Clip],
    st: &mut UiState,
    ui: &mut Ui,
) {
    let tracks = &st.doc.timeline.tracks;
    let position = tracks.iter().position(|track| track.id == track_id);

    let (hidden, locked, automatic) = position.map_or((false, false, false), |i| {
        let row = &tracks[i];
        (row.hidden, row.locked, row.video_sound)
    });

    let joined_above = position.is_some_and(|index| {
        tracks[index].video_sound && index > 0 && tracks[index - 1].kind == TrackKind::Video
    });
    let joined_below = position.is_some_and(|index| {
        kind == TrackKind::Video && tracks.get(index + 1).is_some_and(|track| track.video_sound)
    });
    let lane_rect = Rect::from_min_max(
        Pos2::new(
            lanes_rect.left(),
            row_rect.top() + if joined_above { 0.0 } else { 5.0 },
        ),
        Pos2::new(
            row_rect.right(),
            row_rect.bottom() - if joined_below { 0.0 } else { 5.0 },
        ),
    );

    let lane_bg = match kind {
        TrackKind::Video => Palette::BG_DEEP,
        TrackKind::Audio => alpha(Palette::AUDIO_CLIP, 24),
    };
    painter.rect_filled(lane_rect, CornerRadius::same(7), lane_bg);
    painter.rect(
        lane_rect,
        CornerRadius::same(7),
        Color32::TRANSPARENT,
        Stroke::new(1.0, Palette::STROKE_SOFT),
        egui::StrokeKind::Inside,
    );

    draw_grid(&painter, lane_rect, st.pps, st.scroll);

    // Заголовок дорожки.
    let header_rect = Rect::from_min_max(
        Pos2::new(row_rect.left() + 8.0, row_rect.top() + 5.0),
        Pos2::new(row_rect.left() + HEADER_W - 4.0, row_rect.bottom() - 5.0),
    );
    painter.rect_filled(header_rect, CornerRadius::same(7), Palette::PANEL_UPPER);

    let icon = if kind == TrackKind::Video {
        icons::Icon::Film
    } else {
        icons::Icon::MusicNote
    };
    if !hidden && !locked && !automatic {
        icon.paint(
            &painter,
            Rect::from_center_size(
                Pos2::new(header_rect.left() + 34.0, header_rect.bottom() - 11.0),
                Vec2::splat(14.0),
            ),
            icons_color(muted),
        );
    }
    let marker = if kind == TrackKind::Video {
        Palette::VIDEO_CLIP_SOFT
    } else {
        Palette::AUDIO_WAVE
    };
    painter.rect_filled(
        Rect::from_min_size(
            header_rect.min + Vec2::new(0., 3.),
            Vec2::new(3., header_rect.height() - 6.),
        ),
        1,
        marker,
    );
    let at = Pos2::new(header_rect.left() + 7., header_rect.top() + 10.);
    let width = (header_rect.right() - 3. - at.x).max(0.);
    theme::paint_elided(
        &painter,
        at,
        &name,
        theme::medium(13.),
        Palette::TEXT_DIM,
        width,
        false,
    );
    let title_hit = Rect::from_min_size(at - Vec2::new(0., 8.), Vec2::new(width, 16.));
    ui.interact(
        title_hit,
        ui.scope_id().with(("track_name_hover", track_id)),
        Sense::hover(),
    )
    .on_hover_text(&name);

    // Кнопка mute: внизу заголовка.
    let mute_rect = Rect::from_center_size(
        Pos2::new(header_rect.left() + 12.0, header_rect.bottom() - 11.0),
        Vec2::splat(16.0),
    );
    let mute_resp = ui.interact(
        mute_rect,
        ui.scope_id().with(("timeline_mute", track_id)),
        Sense::click(),
    );
    let mute_icon = if muted {
        icons::Icon::VolumeMuted
    } else {
        icons::Icon::Volume
    };
    icons::paint_button(
        ui,
        mute_rect,
        &mute_resp,
        mute_icon,
        if muted {
            Control::Selected
        } else {
            Control::Quiet
        },
        true,
    );
    if mute_resp.clicked() {
        st.toggle_track_mute(track_id);
    }
    mute_resp.on_hover_text(if muted {
        "Включить дорожку"
    } else {
        "Заглушить дорожку"
    });

    let options = Rect::from_center_size(
        Pos2::new(header_rect.right() - 12.0, header_rect.bottom() - 11.0),
        Vec2::new(19.0, 19.0),
    );
    let response = dots_menu(ui, options).on_hover_text(if automatic {
        "Связанный звук с видеодорожек"
    } else {
        "Управление дорожкой"
    });
    egui::Popup::menu(&response).show(|ui| {
        ui.label(crate::theme::section_title(if automatic {
            "Связанный звук"
        } else {
            "Дорожка"
        }));
        if kind == TrackKind::Video
            && ui
                .selectable_label(
                    hidden,
                    if hidden {
                        "Показать видео"
                    } else {
                        "Скрыть видео"
                    },
                )
                .clicked()
        {
            st.toggle_track_visibility(track_id);
            ui.close();
        }
        if ui
            .selectable_label(
                locked,
                if locked {
                    "Разблокировать монтаж"
                } else {
                    "Заблокировать монтаж"
                },
            )
            .clicked()
        {
            st.toggle_track_lock(track_id);
            ui.close();
        }
        if ui
            .add_enabled(!locked, egui::Button::new("Переименовать"))
            .clicked()
        {
            st.rename_track_buffer = Some((track_id, name.clone()));
            ui.close();
        }
        if !automatic {
            ui.separator();
            for (up, label) in [(true, "Выше"), (false, "Ниже")] {
                if ui.add_enabled(!locked, egui::Button::new(label)).clicked() {
                    st.reorder_track(track_id, up);
                    ui.close();
                }
            }
            if ui
                .add_enabled(
                    !locked,
                    egui::Button::new(
                        egui::RichText::new("Удалить дорожку").color(Palette::DANGER),
                    ),
                )
                .clicked()
            {
                st.remove_track(track_id, false);
                ui.close();
            }
        }
    });
    for (i, icon) in [
        hidden.then_some(icons::Icon::EyeOff),
        locked.then_some(icons::Icon::Lock),
        automatic.then_some(icons::Icon::Link),
    ]
    .into_iter()
    .flatten()
    .enumerate()
    {
        let r = Rect::from_center_size(
            Pos2::new(
                header_rect.left() + 27. + i as f32 * 13.,
                header_rect.bottom() - 11.,
            ),
            Vec2::splat(12.),
        );
        icon.paint(
            &painter,
            r,
            if locked {
                Palette::WARNING
            } else {
                Palette::TEXT_DIM
            },
        );
        ui.interact(
            r,
            ui.scope_id().with(("track_state", track_id, i)),
            Sense::hover(),
        )
        .on_hover_text(icon.label());
    }

    // Зона дорожки в целом: клик по пустому месту снимает выделение.
    // Регистрируется до клипов, чтобы клипы лежали «выше» и ловили клик первыми.
    let lane_resp = ui.interact(
        lane_rect,
        ui.scope_id().with(("timeline_lane", track_id)),
        Sense::click(),
    );

    // --- Приём перетащенного ассета из медиатеки. ---------------------------
    // Payload совпадает по типу дорожки; на ховере рисуем «призрак» вставки,
    // на отпускании кнопки вставляем клип магнитно.
    let payload = egui::DragAndDrop::payload::<AssetDragPayload>(ui.ctx());
    let dropped_asset = payload
        .filter(|_| {
            !st.doc
                .timeline
                .tracks
                .iter()
                .any(|track| track.id == track_id && (track.video_sound || track.locked))
        })
        .filter(|p| p.is_audio == (kind == TrackKind::Audio))
        .map(|p| p.asset_id);
    if let Some(asset_id) = dropped_asset {
        let (hover_pos, dragging, released) = ui.ctx().input(|i| {
            (
                i.pointer.hover_pos(),
                i.pointer.is_decidedly_dragging(),
                i.pointer.any_released(),
            )
        });
        let over_lane = hover_pos.is_some_and(|pos| lane_rect.contains(pos));
        let asset_dur = st
            .doc
            .asset(asset_id)
            .map(|a| a.duration.max(0.0))
            .unwrap_or_default();
        if let Some(pos) = hover_pos
            && over_lane
            && (dragging || released)
        {
            let t = x_to_time(
                st.pps,
                st.scroll,
                lanes_rect.left(),
                pos.x.max(lanes_rect.left()),
            );
            let Some((start, _idx)) = st.plan_insert(track_id, asset_id, t) else {
                return;
            };
            if released {
                if st.insert_clip(asset_id, track_id, t).is_some() {
                    ui.ctx().request_repaint();
                }
                egui::DragAndDrop::clear_payload(ui.ctx());
            } else if dragging {
                // Призрак: место, куда встанет клип при отпускании.
                let gx0 =
                    time_to_x(st.pps, st.scroll, lanes_rect.left(), start).max(lane_rect.left());
                let gx1 = time_to_x(st.pps, st.scroll, lanes_rect.left(), start + asset_dur)
                    .min(lane_rect.right());
                let ghost = Rect::from_min_max(
                    Pos2::new(gx0, lane_rect.top() + 2.0),
                    Pos2::new(gx1.max(gx0 + 2.0), lane_rect.bottom() - 2.0),
                );
                painter.rect(
                    ghost,
                    CornerRadius::same(5),
                    alpha(Palette::ACCENT, 48),
                    Stroke::new(2.0, alpha(Palette::ACCENT, 190)),
                    egui::StrokeKind::Inside,
                );
                ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
            }
        }
    }

    // Клипы дорожки.
    let (pps, scroll) = (st.pps, st.scroll);
    let mut clip_clicked = false;
    for (index, clip) in clips.iter().enumerate() {
        let x0 = time_to_x(pps, scroll, lanes_rect.left(), clip.track_start);
        let x1 = time_to_x(pps, scroll, lanes_rect.left(), clip.end());
        let full_clip_rect = Rect::from_min_max(
            Pos2::new(x0, lane_rect.top() + if joined_above { 0.0 } else { 2.0 }),
            Pos2::new(
                x1,
                lane_rect.bottom() - if joined_below { 0.0 } else { 2.0 },
            ),
        );
        let clip_rect = full_clip_rect.intersect(lane_rect);
        if !clip_rect.is_positive() {
            continue;
        }
        // Уводим скругление и внутреннюю обводку за границу видимости.
        let mut paint_rect = clip_rect;
        if x0 < clip_rect.left() {
            paint_rect.min.x -= 6.0;
        }
        if x1 > clip_rect.right() {
            paint_rect.max.x += 6.0;
        }

        let fill = match kind {
            TrackKind::Video => Palette::VIDEO_CLIP,
            TrackKind::Audio => Palette::AUDIO_CLIP,
        };

        // Тело клипа со скруглением; миниатюра не вылезает за скруглённые углы.
        let thumb_painter = painter.with_clip_rect(clip_rect);
        thumb_painter.rect_filled(paint_rect, CornerRadius::same(5), fill);

        // Кадр-миниатюра слева наполном-высоте клипа, без искажений (обложка).
        let label_h = if clip_rect.height() >= 26. { 17. } else { 0. };
        if kind == TrackKind::Video
            && let Some(tex) = st.thumbs.get(&clip.asset_id)
        {
            let size = tex.size_vec2();
            if size.x > 0.0 && size.y > 0.0 {
                let h = (clip_rect.height() - label_h).max(1.);
                let strip_w = (h * size.x / size.y).min(full_clip_rect.width());
                let strip = Rect::from_min_max(
                    full_clip_rect.min,
                    Pos2::new(
                        full_clip_rect.left() + strip_w,
                        full_clip_rect.bottom() - label_h,
                    ),
                );
                thumb_painter.image(
                    tex.id(),
                    strip,
                    crate::util::cover_uv(size, strip),
                    Color32::WHITE,
                );
            }
        }
        if kind == TrackKind::Audio
            && let Some(tex) = st.waves.get(&clip.asset_id)
        {
            let asset_duration = st.asset_duration(clip.asset_id);
            if asset_duration > 0.0 {
                let to_uv = |x: f32| {
                    let local = f64::from(x - x0) / pps;
                    ((clip.source_in + local * clip.speed) / asset_duration).clamp(0.0, 1.0) as f32
                };
                let height = if kind == TrackKind::Video {
                    18.0
                } else {
                    clip_rect.height()
                };
                let wave_rect = Rect::from_min_max(
                    Pos2::new(clip_rect.left(), clip_rect.bottom() - height),
                    clip_rect.max,
                );
                let uv = Rect::from_min_max(
                    Pos2::new(to_uv(clip_rect.left()), 0.0),
                    Pos2::new(to_uv(clip_rect.right()), 1.0),
                );
                thumb_painter.image(tex.id(), wave_rect, uv, Color32::from_white_alpha(170));
            }
        }

        let selected = st.is_selected(clip.id);
        if selected {
            paint_keyframes(&painter, clip, clip_rect, lanes_rect.left(), pps, scroll);
        }
        let hovered = ui
            .ctx()
            .pointer_hover_pos()
            .is_some_and(|pos| clip_rect.contains(pos));

        // Тело клипа регистрируется ПЕРВЫМ: позже зарегистрированные зоны
        // (края для тримминга) получают приоритет в egui-хит-тесте.
        let linked = clip.audio_parent.is_some();
        let body = ui.interact(
            clip_rect,
            ui.scope_id().with(("timeline_clip", clip.id)),
            if linked || locked {
                Sense::click()
            } else {
                Sense::click_and_drag()
            },
        );
        if body.clicked() {
            body.surrender_focus();
            st.select_clip(clip.id, ui.input(|input| input.modifiers));
            clip_clicked = true;
        }
        if body.drag_started() {
            st.select_only(clip.id);
            if let Some(origin) = ui.input(|input| input.pointer.press_origin()) {
                let grab = x_to_time(pps, scroll, lanes_rect.left(), origin.x) - clip.track_start;
                st.moving = Some((clip.id, grab));
            }
        }
        if body.dragged() {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
            if let Some((id, grab)) = st.moving
                && id == clip.id
                && let Some(pos) = body.interact_pointer_pos()
            {
                let candidates: Vec<_> =
                    clips.iter().filter(|item| item.id != id).cloned().collect();
                let target =
                    x_to_time(pps, scroll, lanes_rect.left(), pos.x) - grab + clip.duration() * 0.5;
                let (start, _) = st.plan_move(&candidates, clip.duration(), target);
                let left = time_to_x(pps, scroll, lanes_rect.left(), start);
                let right = time_to_x(pps, scroll, lanes_rect.left(), start + clip.duration());
                let ghost = Rect::from_min_max(
                    Pos2::new(left, clip_rect.top()),
                    Pos2::new(right, clip_rect.bottom()),
                )
                .intersect(lane_rect);
                if ghost.is_positive() {
                    painter.rect(
                        ghost,
                        5,
                        alpha(Palette::ACCENT, 45),
                        Stroke::new(1.5, Palette::ACCENT),
                        egui::StrokeKind::Inside,
                    );
                }
            }
        }
        if st.trim.is_none()
            && let Some((id, grab)) = st.moving
            && id == clip.id
            && ui.input(|input| input.pointer.primary_released())
            && let Some(pos) = ui.input(|input| input.pointer.latest_pos())
        {
            st.moving = None;
            let time = x_to_time(pps, scroll, lanes_rect.left(), pos.x);
            st.move_clip(clip.id, time - grab + clip.duration() * 0.5);
        }
        if body.hovered() && st.trim.is_none() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            let asset_name = st
                .doc
                .asset(clip.asset_id)
                .map(|a| a.display_name.clone())
                .unwrap_or_default();
            if !asset_name.is_empty() {
                body.on_hover_text(asset_name.as_str());
            }
        }

        // Тримминг: края с зажимаемыми «краешками»; registered поверх тела.
        let asset_dur = st.asset_duration(clip.asset_id);
        let asset_name = st
            .doc
            .asset(clip.asset_id)
            .map(|a| a.display_name.clone())
            .unwrap_or_default();
        let edge_w = 7.0_f32.min(clip_rect.width() * 0.35);
        for (side, cursor) in [
            (TrimSide::Left, CursorIcon::ResizeWest),
            (TrimSide::Right, CursorIcon::ResizeEast),
        ] {
            if linked || locked {
                break;
            }
            let trimming = st
                .trim
                .is_some_and(|t| t.clip_id == clip.id && t.side == side);
            if !trimming
                && ((side == TrimSide::Left && x0 < lane_rect.left())
                    || (side == TrimSide::Right && x1 > lane_rect.right()))
            {
                continue;
            }
            let side_rect = match side {
                TrimSide::Left => Rect::from_min_max(
                    clip_rect.min,
                    Pos2::new(clip_rect.left() + edge_w, clip_rect.max.y),
                ),
                TrimSide::Right => Rect::from_min_max(
                    Pos2::new(clip_rect.right() - edge_w, clip_rect.min.y),
                    clip_rect.max,
                ),
            };
            let resp = ui.interact(
                side_rect,
                ui.scope_id().with(("clip_edge", clip.id, side)),
                Sense::click_and_drag(),
            );
            if resp.hovered() || trimming {
                ui.ctx().set_cursor_icon(cursor);
            }
            if resp.clicked() {
                resp.surrender_focus();
                st.select_clip(clip.id, ui.input(|input| input.modifiers));
            }
            if resp.drag_started()
                && !trimming
                && let Some(pos) = resp.interact_pointer_pos()
            {
                let origin_x = ui.input(|i| i.pointer.press_origin().map_or(pos.x, |p| p.x));
                st.begin_trim(TrimState {
                    clip_id: clip.id,
                    side,
                    anchor_t: x_to_time(pps, scroll, lanes_rect.left(), origin_x),
                    orig_track_start: clip.track_start,
                    orig_source_in: clip.source_in,
                    orig_source_duration: clip.source_duration,
                    speed: clip.speed,
                    min_start: index.checked_sub(1).map_or(0.0, |prev| clips[prev].end()),
                    max_end: clips
                        .get(index + 1)
                        .map_or(f64::INFINITY, |next| next.track_start),
                });
                clip_clicked = true;
            }
            if trimming || resp.drag_started() {
                if let Some(pos) = resp.interact_pointer_pos() {
                    apply_trim(
                        st,
                        clip.id,
                        side,
                        pos.x,
                        pps,
                        scroll,
                        lanes_rect.left(),
                        asset_dur,
                    );
                }
                if resp.drag_stopped() {
                    st.finish_trim();
                }
            }
            // Подсветка края при наведении/тримме: видимые «ручки».
            if hovered || selected || trimming {
                let grip_color = if trimming {
                    Palette::ACCENT
                } else {
                    alpha(Color32::WHITE, 140)
                };
                match side {
                    TrimSide::Left => {
                        thumb_painter.rect_filled(
                            Rect::from_min_max(
                                Pos2::new(clip_rect.left() + 2.0, clip_rect.min.y + 3.0),
                                Pos2::new(clip_rect.left() + 4.5, clip_rect.max.y - 3.0),
                            ),
                            CornerRadius::same(2),
                            grip_color,
                        );
                    }
                    TrimSide::Right => {
                        thumb_painter.rect_filled(
                            Rect::from_min_max(
                                Pos2::new(clip_rect.right() - 4.5, clip_rect.min.y + 3.0),
                                Pos2::new(clip_rect.right() - 2.0, clip_rect.max.y - 3.0),
                            ),
                            CornerRadius::same(2),
                            grip_color,
                        );
                    }
                }
            }
        }

        // Контур клипа поверх миниатюры (и выделение).
        if selected {
            thumb_painter.rect(
                paint_rect,
                CornerRadius::same(5),
                Color32::TRANSPARENT,
                Stroke::new(2.0, Palette::ACCENT),
                egui::StrokeKind::Inside,
            );
        } else {
            thumb_painter.rect(
                paint_rect,
                CornerRadius::same(5),
                Color32::TRANSPARENT,
                Stroke::new(1.0, alpha(Color32::BLACK, 90)),
                egui::StrokeKind::Inside,
            );
        }

        // A dedicated caption rail keeps video frames and audio waveform readable, even for short clips.
        if !asset_name.is_empty() && clip_rect.width() > 19. && label_h > 0. {
            let band = Rect::from_min_max(
                Pos2::new(clip_rect.left() + 2., clip_rect.bottom() - label_h),
                clip_rect.max - Vec2::splat(2.),
            );
            if band.is_positive() {
                let col = if selected {
                    Palette::ACCENT
                } else if kind == TrackKind::Audio {
                    Palette::AUDIO_CLIP
                } else {
                    Palette::VIDEO_CLIP
                };
                let ink = if selected {
                    Palette::ACCENT_TEXT
                } else {
                    Palette::TEXT
                };
                thumb_painter.rect_filled(band, 1, col);
                theme::paint_elided(
                    &thumb_painter,
                    Pos2::new(band.left() + 4., band.center().y),
                    &asset_name,
                    theme::medium(11.),
                    ink,
                    (band.width() - 8.).max(0.),
                    true,
                );
            }
        }
    }

    if lane_resp.clicked() && !clip_clicked {
        st.clear_selection();
    }
}

/// Применить перетаскивание края клипа (тримминг): меняет track_start/source_in
/// или source_duration с ограничениями по границам ассета и привязкой к плейхеду.
fn paint_keyframes(
    painter: &egui::Painter,
    clip: &freecut_core::Clip,
    rect: Rect,
    lane_left: f32,
    pps: f64,
    scroll: f64,
) {
    use freecut_core::animation::Property;
    let painter = painter.with_clip_rect(rect);
    for (i, p) in Property::ALL.into_iter().enumerate() {
        let y = (rect.top() + 7.0 + i as f32 * 5.0).min(rect.bottom() - 4.0);
        let color = if p == Property::Volume {
            Palette::AUDIO_CLIP
        } else {
            Palette::ACCENT
        };
        let mut prior = f32::NEG_INFINITY;
        for key in clip.animation.curve(p).keys() {
            let t =
                clip.track_start + (key.source_ms as f64 / 1000.0 - clip.source_in) / clip.speed;
            if t < clip.track_start - 1e-9 || t >= clip.end() {
                continue;
            }
            let x = time_to_x(pps, scroll, lane_left, t);
            if x < rect.left() || x > rect.right() || x - prior < 3.5 {
                continue;
            }
            prior = x;
            painter.add(crate::key_ui::diamond(
                egui::pos2(x, y),
                2.7,
                color,
                Stroke::new(0.7, Palette::BG_DEEP),
            ));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_trim(
    st: &mut UiState,
    clip_id: freecut_core::Id,
    side: TrimSide,
    pointer_x: f32,
    pps: f64,
    scroll: f64,
    lanes_left: f32,
    asset_dur: f64,
) {
    let Some(trim) = st.trim else {
        return;
    };
    if trim.clip_id != clip_id {
        return;
    }
    let min_content = 0.05_f64.min(trim.orig_source_duration);
    let t = x_to_time(pps, scroll, lanes_left, pointer_x);
    let speed = trim.speed.max(0.01);
    let original_edge = match side {
        TrimSide::Left => trim.orig_track_start,
        TrimSide::Right => trim.orig_track_start + trim.orig_source_duration / speed,
    };
    let requested_edge = original_edge + t - trim.anchor_t;
    let edge = if (requested_edge - st.playhead).abs() * pps <= 10.0 {
        st.playhead
    } else {
        requested_edge
    };
    let dt = edge - original_edge;
    let old_end = st
        .doc
        .timeline
        .find_clip(clip_id)
        .map_or(original_edge, |clip| clip.end());

    match side {
        TrimSide::Left => {
            // Сдвиг левого края = сдвиг внутрь источника на dt·speed.
            let lower =
                (trim.orig_source_in + (trim.min_start - trim.orig_track_start) * speed).max(0.0);
            let upper = trim.orig_source_in + trim.orig_source_duration - min_content;
            let source_in = (trim.orig_source_in + dt * speed).clamp(lower.min(upper), upper);
            let consumed = source_in - trim.orig_source_in;
            let new_start = trim.orig_track_start + consumed / speed;
            st.update_clip(clip_id, |clip| {
                clip.track_start = new_start;
                clip.source_in = source_in;
                clip.source_duration = trim.orig_source_duration - consumed;
            });
        }
        TrimSide::Right => {
            // Сдвиг правого края: длительность содержимого + dt·speed.
            let mut max_duration = asset_dur - trim.orig_source_in;
            if !st.doc.timeline.magnetic {
                max_duration = max_duration.min((trim.max_end - trim.orig_track_start) * speed);
            }
            let source_duration = (trim.orig_source_duration + dt * speed)
                .clamp(min_content, max_duration.max(min_content));
            st.update_clip(clip_id, |clip| {
                clip.source_duration = source_duration;
            });
        }
    }
    if side == TrimSide::Right
        && st.doc.timeline.magnetic
        && let Some(track) = st
            .doc
            .timeline
            .tracks
            .iter_mut()
            .find(|track| track.clips.iter().any(|clip| clip.id == clip_id))
        && let Some(index) = track.clips.iter().position(|clip| clip.id == clip_id)
    {
        let delta = track.clips[index].end() - old_end;
        for clip in &mut track.clips[index + 1..] {
            clip.track_start += delta;
        }
    }
}

fn icons_color(muted: bool) -> Color32 {
    if muted {
        Palette::TEXT_FAINT
    } else {
        Palette::TEXT_DIM
    }
}

fn draw_grid(painter: &egui::Painter, lane_rect: Rect, pps: f64, scroll: f64) {
    let step = major_step(pps);
    let last_t = scroll + lane_rect.width() as f64 / pps;
    let mut t = (scroll / step).floor() * step;
    if t < 0.0 {
        t = 0.0;
    }
    while t <= last_t {
        let x = time_to_x(pps, scroll, lane_rect.left(), t);
        if x > lane_rect.right() {
            break;
        }
        painter.line_segment(
            [
                Pos2::new(x, lane_rect.top()),
                Pos2::new(x, lane_rect.bottom()),
            ],
            Stroke::new(1.0, alpha(Color32::WHITE, 7)),
        );
        t += step;
    }
}

// -------------------------------------------------------------- скролл/зум --

fn wheel_scroll_and_zoom(ui: &mut Ui, rect: Rect, st: &mut UiState) {
    let lanes_left = rect.left() + HEADER_W;
    // Важно: при Ctrl egui зануляет smooth_scroll_delta и отдаёт зум
    // мультипликатором через zoom_delta() (см. egui 0.37 input_state/mod.rs).
    let (ctrl, shift, zoom, dy, dx, pointer_in) = ui.ctx().input(|i| {
        (
            i.modifiers.ctrl,
            i.modifiers.shift,
            i.zoom_delta(),
            i.smooth_scroll_delta.y,
            i.smooth_scroll_delta.x,
            i.pointer.hover_pos().is_some_and(|pos| rect.contains(pos)),
        )
    });
    if !pointer_in {
        return;
    }
    if ctrl {
        if (zoom - 1.0).abs() < 1e-4 {
            return; // Ctrl зажат, но колесо не крутится
        }
        if let Some(pos) = ui.ctx().input(|i| i.pointer.hover_pos()) {
            // Зум вокруг точки под курсором (та же шкала, что у ползунка).
            let anchor_x = pos.x.max(lanes_left); // над колонкой заголовков зум тоже работает
            let t = x_to_time(st.pps, st.scroll, lanes_left, anchor_x);
            let factor = f64::from(zoom).clamp(0.75, 1.5);
            st.pps = (st.pps * factor).clamp(MIN_PPS, MAX_PPS);
            st.scroll = (t - (anchor_x - lanes_left) as f64 / st.pps).max(0.0);
        }
    } else if !shift && dx.abs() <= 0.5 && st.tracks_scroll_max > 0.0 {
        st.tracks_scroll = (st.tracks_scroll - dy).clamp(0.0, st.tracks_scroll_max);
    } else if dy.abs() > 0.5 || dx.abs() > 0.5 {
        let delta = if dx.abs() > 0.5 { dx } else { dy };
        st.scroll -= f64::from(delta) / st.pps;
    }
    st.scroll = st
        .scroll
        .clamp(0.0, max_timeline_scroll(st, rect.width() - HEADER_W));
}

fn draw_playhead(painter: &egui::Painter, area: Rect, lanes_rect: Rect, st: &mut UiState) {
    let ph_x = time_to_x(st.pps, st.scroll, lanes_rect.left(), st.playhead);
    if ph_x < lanes_rect.left() - 1.0 || ph_x > lanes_rect.right() + 1.0 {
        return;
    }

    painter.rect_filled(
        Rect::from_min_max(
            Pos2::new(ph_x - 1.0, area.top()),
            Pos2::new(ph_x + 1.0, area.bottom()),
        ),
        CornerRadius::same(0),
        Palette::PLAYHEAD,
    );
}

fn max_timeline_scroll(st: &UiState, lane_width: f32) -> f64 {
    (st.duration().max(st.playhead) + 30.0 - f64::from(lane_width.max(0.0)) / st.pps).max(0.0)
}

fn vertical_scrollbar(ui: &mut Ui, painter: &egui::Painter, clip: Rect, st: &mut UiState) {
    if st.tracks_scroll_max <= 0.0 || clip.height() < 25.0 {
        return;
    }
    let rail = Rect::from_min_max(
        Pos2::new(clip.right() + 2.0, clip.top() + 1.0),
        Pos2::new(clip.right() + 10.0, clip.bottom() - 1.0),
    );
    let thumb_h = (rail.height() * clip.height() / (clip.height() + st.tracks_scroll_max))
        .clamp(20.0, rail.height());
    let travel = rail.height() - thumb_h;
    let control = ui.interact(
        rail,
        ui.scope_id().with("timeline_vertical_scroll"),
        Sense::click_and_drag(),
    );
    if travel > 0.0
        && (control.clicked() || control.dragged())
        && let Some(p) = control.interact_pointer_pos()
    {
        st.tracks_scroll =
            ((p.y - rail.top() - thumb_h * 0.5) / travel).clamp(0.0, 1.0) * st.tracks_scroll_max;
    }
    let y = rail.top() + st.tracks_scroll / st.tracks_scroll_max * travel;
    let thumb = Rect::from_min_size(Pos2::new(rail.left(), y), Vec2::new(rail.width(), thumb_h));
    painter.rect_filled(rail, 4, Palette::BG_DEEP);
    painter.rect_filled(
        thumb,
        4,
        if control.hovered() || control.dragged() {
            Palette::ACCENT
        } else {
            Palette::STROKE_SOFT
        },
    );
    control.on_hover_text("Прокрутить дорожки. Shift+колесо прокручивает время.");
}

fn h_scrollbar(ui: &mut Ui, painter: &egui::Painter, area: Rect, st: &mut UiState) {
    let lane_width = area.width() - HEADER_W;
    let max_scroll = max_timeline_scroll(st, lane_width);
    let bar = Rect::from_min_max(
        Pos2::new(
            area.left() + HEADER_W + 4.0,
            area.bottom() - SCROLLBAR_HEIGHT + 3.0,
        ),
        Pos2::new(area.right() - 4.0, area.bottom() - 3.0),
    );
    if !bar.is_positive() {
        return;
    }
    let viewport_seconds = f64::from(lane_width) / st.pps;
    let visible_ratio = viewport_seconds / (viewport_seconds + max_scroll);
    let thumb_width = (bar.width() * visible_ratio as f32)
        .max(32.0)
        .min(bar.width());
    let travel = bar.width() - thumb_width;
    let left = |scroll: f64| {
        let ratio = if max_scroll > 0.0 {
            (scroll / max_scroll).clamp(0.0, 1.0)
        } else {
            0.0
        };
        bar.left() + travel * ratio as f32
    };
    let thumb = |scroll| {
        Rect::from_min_size(
            Pos2::new(left(scroll), bar.top()),
            Vec2::new(thumb_width, bar.height()),
        )
    };
    let id = ui.scope_id().with("timeline_h_scrollbar");
    let response = ui.interact(bar, id, Sense::click_and_drag());
    if travel > 0.0 && max_scroll > 0.0 {
        if response.drag_started()
            && let Some(origin) = ui.input(|input| input.pointer.press_origin())
        {
            let grab = if thumb(st.scroll).contains(origin) {
                origin.x - left(st.scroll)
            } else {
                thumb_width * 0.5
            };
            ui.data_mut(|data| data.insert_temp(id, grab));
        }
        if let Some(pos) = response.interact_pointer_pos() {
            let grab = if response.dragged() || response.drag_stopped() {
                ui.data(|data| data.get_temp::<f32>(id))
            } else if response.clicked() && !thumb(st.scroll).contains(pos) {
                Some(thumb_width * 0.5)
            } else {
                None
            };
            if let Some(grab) = grab {
                let ratio = ((pos.x - grab - bar.left()) / travel).clamp(0.0, 1.0);
                st.scroll = f64::from(ratio) * max_scroll;
                ui.ctx().request_repaint();
            }
        }
        if response.hovered() || response.dragged() {
            ui.ctx().set_cursor_icon(if response.dragged() {
                CursorIcon::Grabbing
            } else {
                CursorIcon::Grab
            });
        }
    }
    painter.rect_filled(bar, 5, Palette::SURFACE_HOVER);
    let color = if response.dragged() {
        Palette::ACCENT
    } else if response.hovered() && travel > 0.0 {
        Palette::TEXT
    } else if travel > 0.0 {
        Palette::TEXT_DIM
    } else {
        Palette::TEXT_FAINT
    };
    painter.rect_filled(thumb(st.scroll).shrink2(Vec2::new(0.0, 2.0)), 4, color);
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use egui::{Event, Modifiers, PointerButton, RawInput};
    use freecut_core::{Asset, AssetKind};

    #[test]
    fn scrollbar_keeps_grab_point_and_reaches_the_end() {
        let mut st = UiState::new();
        let ctx = egui::Context::default();
        let area = Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 200.0));
        let start = Pos2::new(120.0, 190.0);
        let pointer = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let mut frame = |events| {
            ctx.run_ui(
                RawInput {
                    screen_rect: Some(area),
                    events,
                    ..Default::default()
                },
                |ui| {
                    h_scrollbar(ui, &ui.painter_at(area), area, &mut st);
                },
            )
            .textures_delta
            .clear();
            st.scroll
        };
        frame(vec![Event::PointerMoved(start)]);
        frame(vec![pointer(start, true)]);
        let right = Pos2::new(980.0, start.y);
        let max_scroll = 30.0 - f64::from(area.width() - HEADER_W) / UiState::new().pps;
        assert!((frame(vec![Event::PointerMoved(right)]) - max_scroll).abs() < 1e-6);
        assert!(frame(vec![Event::PointerMoved(start)]).abs() < 1e-6);
        assert!(frame(vec![pointer(start, false)]).abs() < 1e-6);
    }

    #[test]
    fn trim_snaps_both_edges_to_playhead_at_different_speeds_and_zoom() {
        for magnetic in [false, true] {
            for speed in [0.5, 1.0, 2.0] {
                for pps in [20.0, 100.0, 1200.0] {
                    for side in [TrimSide::Left, TrimSide::Right] {
                        let mut st = UiState::new();
                        let mut asset = Asset::new(AssetKind::Video, "test.mp4".into());
                        asset.duration = 20.0;
                        let asset_id = asset.id;
                        st.doc.assets.push(asset);
                        let track = st.doc.timeline.tracks[0].id;
                        let id = st.insert_clip(asset_id, track, f64::INFINITY).unwrap();
                        st.update_clip(id, |clip| {
                            clip.track_start = 5.0;
                            clip.source_duration = 10.0;
                            clip.speed = speed;
                        });
                        st.doc.timeline.magnetic = magnetic;
                        let clip = st.doc.timeline.find_clip(id).unwrap().clone();
                        let original = if side == TrimSide::Left {
                            clip.track_start
                        } else {
                            clip.end()
                        };
                        let target = if side == TrimSide::Left {
                            original + 2.0
                        } else {
                            original - 2.0
                        };
                        st.seek(target);
                        let anchor = original + 3.0 / pps;
                        st.begin_trim(TrimState {
                            clip_id: id,
                            side,
                            anchor_t: anchor,
                            orig_track_start: clip.track_start,
                            orig_source_in: clip.source_in,
                            orig_source_duration: clip.source_duration,
                            speed,
                            min_start: 0.0,
                            max_end: f64::INFINITY,
                        });
                        // Grab three pixels inside the handle and stop five pixels from the playhead.
                        let pointer_time = anchor + target - original + 5.0 / pps;
                        apply_trim(
                            &mut st,
                            id,
                            side,
                            (pointer_time * pps) as f32,
                            pps,
                            0.0,
                            0.0,
                            20.0,
                        );
                        let result = st.doc.timeline.find_clip(id).unwrap();
                        let edge = if side == TrimSide::Left {
                            result.track_start
                        } else {
                            result.end()
                        };
                        assert!(
                            (edge - target).abs() < 1e-6,
                            "{side:?}, speed={speed}, pps={pps}, magnetic={magnetic}"
                        );
                        // Continuing beyond the snap radius releases the edge.
                        let pointer_time = anchor + target - original + 20.0 / pps;
                        apply_trim(
                            &mut st,
                            id,
                            side,
                            (pointer_time * pps) as f32,
                            pps,
                            0.0,
                            0.0,
                            20.0,
                        );
                        let result = st.doc.timeline.find_clip(id).unwrap();
                        let edge = if side == TrimSide::Left {
                            result.track_start
                        } else {
                            result.end()
                        };
                        assert!((edge - target - 20.0 / pps).abs() < 1e-5);
                    }
                }
            }
        }
    }

    #[test]
    fn free_trim_moves_left_edge_and_keeps_right_edge() {
        let mut st = UiState::new();
        let mut asset = Asset::new(AssetKind::Video, "test.mp4".into());
        asset.duration = 5.0;
        let id = asset.id;
        st.doc.assets.push(asset);
        let track = st.doc.timeline.tracks[0].id;
        let clip_id = st.insert_clip(id, track, f64::INFINITY).unwrap();
        st.move_clip(clip_id, 7.5);
        let clip = st.doc.timeline.find_clip(clip_id).unwrap().clone();
        assert_eq!(clip.track_start, 5.0);
        st.begin_trim(TrimState {
            clip_id,
            side: TrimSide::Left,
            anchor_t: 5.0,
            orig_track_start: clip.track_start,
            orig_source_in: clip.source_in,
            orig_source_duration: clip.source_duration,
            speed: clip.speed,
            min_start: 0.0,
            max_end: f64::INFINITY,
        });
        apply_trim(
            &mut st,
            clip_id,
            TrimSide::Left,
            600.0,
            100.0,
            0.0,
            0.0,
            5.0,
        );
        st.finish_trim();
        let clip = st.doc.timeline.find_clip(clip_id).unwrap();
        assert_eq!(clip.track_start, 6.0);
        assert_eq!(clip.end(), 10.0);
        st.seek(30.0);
        assert_eq!(st.playhead, 30.0);
        assert!(st.clip_under_playhead().is_none());
    }

    #[test]
    fn left_handle_drag_moves_left_edge_with_magnet_enabled() {
        let mut st = UiState::new();
        st.doc.timeline.magnetic = true;
        let mut asset = Asset::new(AssetKind::Video, "test.mp4".into());
        asset.duration = 5.0;
        let id = asset.id;
        st.doc.assets.push(asset);
        let track = st.doc.timeline.tracks[0].id;
        let _ = st.insert_clip(id, track, f64::INFINITY);
        let _ = st.insert_clip(id, track, f64::INFINITY);
        let ctx = egui::Context::default();
        let row = Rect::from_min_size(Pos2::new(0.0, 40.0), Vec2::new(1000.0, 74.0));
        let lanes = Rect::from_min_max(Pos2::new(HEADER_W, row.top()), row.max);
        let start = Pos2::new(HEADER_W + 3.0, 70.0);
        let end = start + Vec2::new(st.pps as f32, 0.0);
        let pointer = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        for events in [
            vec![Event::PointerMoved(start)],
            vec![pointer(start, true)],
            vec![Event::PointerMoved(end)],
            vec![pointer(end, false)],
        ] {
            let clips = st.doc.timeline.tracks[0].clips.clone();
            ctx.run_ui(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 200.0))),
                    events,
                    ..Default::default()
                },
                |ui| {
                    track_row(
                        ui.painter_at(row),
                        row,
                        lanes,
                        track,
                        TrackKind::Video,
                        "Видео".into(),
                        false,
                        &clips,
                        &mut st,
                        ui,
                    );
                    if st.trim.is_some() && !ui.input(|input| input.pointer.primary_down()) {
                        st.finish_trim();
                    }
                },
            )
            .textures_delta
            .clear();
        }
        let clips = &st.doc.timeline.tracks[0].clips;
        assert!((clips[0].source_in - 1.0).abs() < 1e-6, "{:?}", clips[0]);
        assert!((clips[0].track_start - 1.0).abs() < 1e-6);
        assert!((clips[0].end() - 5.0).abs() < 1e-6);
        assert!((clips[1].track_start - 5.0).abs() < 1e-6);
        st.undo();
        assert_eq!(st.doc.timeline.tracks[0].clips[0].source_in, 0.0);
        st.redo();
        assert!((st.doc.timeline.tracks[0].clips[0].source_in - 1.0).abs() < 1e-6);
    }
}
