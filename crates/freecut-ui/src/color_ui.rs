//! Clip-local color inspector. The model is updated only once per gesture;
//! a pointer drag never emits a per-tick decoder job or undo record.
use std::path::PathBuf;
use std::sync::mpsc::TryRecvError;

use crate::{app::UiState, theme::Palette, timing_ui::Job};
use egui::{Color32, Pos2, RichText, Sense, Stroke, Ui, Vec2};
use freecut_core::{
    AssetKind, Clip, Filters, Id, TransferTag,
    color::{self, Curve, Point},
};

const SWATCHES: [(&str, Color32); 6] = [
    ("Красный", Color32::from_rgb(255, 122, 132)),
    ("Жёлтый", Color32::from_rgb(245, 211, 99)),
    ("Зелёный", Color32::from_rgb(122, 224, 142)),
    ("Голубой", Color32::from_rgb(96, 218, 225)),
    ("Синий", Color32::from_rgb(120, 157, 255)),
    ("Пурпурный", Color32::from_rgb(237, 141, 230)),
];
const CURVES: [(&str, Color32); 4] = [
    ("Общая", Color32::from_rgb(231, 235, 249)),
    ("R", Color32::from_rgb(255, 123, 135)),
    ("G", Color32::from_rgb(114, 221, 143)),
    ("B", Color32::from_rgb(118, 156, 249)),
];

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Page {
    #[default]
    Basic,
    Bands,
    Curves,
}

#[derive(Default)]
pub(crate) struct State {
    pub(crate) open: bool,
    pub(crate) original: bool,
    selection: Option<Id>,
    page: Page,
    band: usize,
    channel: usize,
    node: usize,
    draft: Option<Filters>,
    base: Filters,
    pub(crate) dragging: bool,
    tag: TransferTag,
    lookup: Option<TagLookup>,
}
struct TagLookup {
    path: PathBuf,
    done: bool,
    pending: Option<Job<TransferTag>>,
}

impl State {
    pub(crate) fn effective(&self, clip: &Clip) -> Filters {
        if self.original && self.selection == Some(clip.id) {
            return Filters::default();
        }
        let mut filters = clip.filters;
        // A new point on the diagonal is editable/undoable without causing
        // a re-decode if it did not change the actual color transformation.
        for c in &mut filters.grade.curves {
            if c.is_identity() {
                *c = Curve::default();
            }
        }
        filters
    }
    pub(crate) fn comparing(&self) -> bool {
        self.original && self.selection.is_some()
    }
    fn cancel(&mut self) {
        self.draft = None;
        self.dragging = false;
    }
    pub(crate) fn select(&mut self, id: Option<Id>, now: Filters, editable: bool) {
        if self.selection != id {
            self.original = false;
            self.selection = id;
            self.node = 0;
            self.cancel();
        }
        if self.base != now || !editable {
            self.cancel();
        }
        if !editable {
            self.original = false;
        }
        self.base = now;
    }
    fn poll_tag(&mut self, ctx: &egui::Context, source: Option<(PathBuf, TransferTag)>) {
        let Some((path, tag)) = source else {
            self.lookup = None;
            self.tag = TransferTag::Unspecified;
            return;
        };
        if !tag.is_unspecified() {
            self.lookup = None;
            self.tag = tag;
            return;
        }
        if self.lookup.as_ref().is_none_or(|x| x.path != path) {
            self.lookup = None; // Drop signals cancellation on selection/relink.
            self.tag = TransferTag::Unspecified;
            if !self.open || !path.is_file() {
                return;
            }
            let file = path.clone();
            let pending = Job::start(ctx, "flowcut_transfer", move |cancel| {
                freecut_media::probe::transfer_tag(&file, cancel).unwrap_or_default()
            })
            .ok();
            self.lookup = Some(TagLookup {
                path,
                done: pending.is_none(),
                pending,
            });
        }
        if let Some(lookup) = &mut self.lookup
            && !lookup.done
            && let Some(job) = &lookup.pending
        {
            match job.rx.try_recv() {
                Ok(tag) => {
                    self.tag = tag;
                    lookup.done = true;
                    lookup.pending = None;
                }
                Err(TryRecvError::Disconnected) => {
                    lookup.done = true;
                    lookup.pending = None;
                }
                Err(TryRecvError::Empty) => {}
            }
        }
    }
}

pub(crate) fn pulse(ctx: &egui::Context, st: &mut UiState) {
    let selected = st
        .selected_clip
        .and_then(|id| st.doc.timeline.find_clip(id))
        .and_then(|clip| {
            st.doc
                .asset(clip.asset_id)
                .filter(|a| a.kind != AssetKind::Audio)
                .map(|a| (clip.id, clip.filters, a.path.clone(), a.transfer))
        })
        .filter(|_| st.text.selected.is_none());
    let id = selected.as_ref().map(|t| t.0);
    let enabled = id.is_some_and(|id| st.doc.timeline.may_edit_clip(id));
    st.color.select(
        id,
        selected.as_ref().map_or_else(Filters::default, |t| t.1),
        enabled,
    );
    st.color.poll_tag(ctx, selected.map(|s| (s.2, s.3)));
}

#[derive(Default)]
struct Touch {
    pressed: bool,
    changed: bool,
    commit: bool,
}
impl Touch {
    fn watch(&mut self, r: egui::Response) {
        self.pressed |= r.dragged() || r.is_pointer_button_down_on();
        self.changed |= r.changed();
    }
    fn discrete(&mut self, changed: bool) {
        self.changed |= changed;
        self.commit |= changed;
    }
}

pub(crate) fn inspector(ui: &mut Ui, st: &mut UiState, clip: &Clip) {
    let id = clip.id;
    let active = st.doc.timeline.may_edit_clip(id);
    st.color.select(Some(id), clip.filters, active);
    let mut candidate = st.color.draft.unwrap_or(clip.filters);
    // DragValue text editing may consume Enter during this UI pass.
    let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
    let mut t = Touch::default();
    ui.horizontal(|ui| {
        if ui
            .selectable_label(st.color.open, "Цвет")
            .on_hover_text("Открыть настройки цвета клипа")
            .clicked()
        {
            st.color.open = !st.color.open;
            if !st.color.open {
                st.color.cancel();
            }
        }
        let label = if st.color.original {
            "Исходник"
        } else if clip.filters.is_default() {
            "Без правок"
        } else {
            "Коррекция"
        };
        ui.label(RichText::new(label).small().color(if st.color.original {
            Palette::ACCENT
        } else {
            Palette::TEXT_DIM
        }));
        if ui
            .add_enabled(
                clip.filters != Filters::default(),
                egui::Button::new("Сброс").small(),
            )
            .on_hover_text("Сбросить все цветовые настройки этого клипа")
            .clicked()
        {
            candidate = Filters::default();
            t.discrete(true);
        }
    });
    if st.color.open {
        let tag = match st.color.tag {
            TransferTag::Pq => Some("PQ"),
            TransferTag::Hlg => Some("HLG"),
            TransferTag::Unspecified => None,
        };
        if let Some(tag) = tag {
            ui.label(
                RichText::new(format!(
                    "{tag}: коррекция рассчитана на SDR. Автоматического тонмаппинга нет."
                ))
                .small()
                .color(Palette::ACCENT),
            );
        }
        ui.horizontal(|ui| {
            ui.add_enabled_ui(st.color.draft.is_none(), |ui| {
                if ui
                    .selectable_label(st.color.original, "Исходник")
                    .on_hover_text("Временно выключить цвет только у этого клипа в превью")
                    .clicked()
                {
                    st.color.original = true;
                    ui.ctx().request_repaint();
                }
                if ui
                    .selectable_label(!st.color.original, "Коррекция")
                    .on_hover_text("Показать сохранённую коррекцию. Экспорт не зависит от A/B.")
                    .clicked()
                {
                    st.color.original = false;
                    ui.ctx().request_repaint();
                }
            });
        });
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 5.;
            for (page, label) in [
                (Page::Basic, "Основное"),
                (Page::Bands, "HSL"),
                (Page::Curves, "Кривые"),
            ] {
                ui.selectable_value(&mut st.color.page, page, RichText::new(label).small());
            }
        });
        match st.color.page {
            Page::Basic => basic(ui, &mut candidate, &mut t),
            Page::Bands => bands(ui, &mut candidate, &mut st.color.band, &mut t),
            Page::Curves => curves(
                ui,
                &mut candidate,
                &mut st.color.channel,
                &mut st.color.node,
                &mut t,
            ),
        }
    }
    if t.changed || st.color.draft.is_some() {
        st.color.draft = (candidate != clip.filters).then_some(candidate);
    }
    st.color.dragging |= t.pressed && st.color.draft.is_some();
    let released = st.color.dragging && ui.input(|i| !i.pointer.primary_down());
    let confirmed = st.color.draft.is_some() && enter;
    if st.color.open && st.color.draft.is_some() {
        ui.horizontal_wrapped(|ui| {
            let apply = ui
                .small_button("Применить")
                .on_hover_text("Подтвердить правки (Enter)")
                .clicked();
            t.commit |= apply;
            if ui
                .small_button("Отменить ввод")
                .on_hover_text("Отменить неподтверждённый ввод (Esc)")
                .clicked()
            {
                st.color.cancel();
            }
        });
    }
    if released || confirmed || t.commit {
        commit(st);
    }
}

pub(crate) fn commit(st: &mut UiState) {
    let Some(candidate) = st.color.draft.take() else {
        st.color.dragging = false;
        return;
    };
    st.color.dragging = false;
    let Some(id) = st
        .color
        .selection
        .filter(|id| st.selected_clip == Some(*id))
    else {
        return;
    };
    if candidate.validate().is_err()
        || !st.doc.timeline.may_edit_clip(id)
        || st.trim.is_some()
        || st
            .doc
            .timeline
            .find_clip(id)
            .is_none_or(|c| c.filters == candidate || c.filters != st.color.base)
    {
        return;
    }
    st.update_clip(id, |c| c.filters = candidate);
    st.color.base = candidate;
    st.color.original = false;
}

fn basic(ui: &mut Ui, filters: &mut Filters, t: &mut Touch) {
    let g = &mut filters.grade;
    row(ui, "Экспозиция", |ui| {
        let mut value = f64::from(g.exposure) / 100.;
        let r = ui
            .add(
                egui::DragValue::new(&mut value)
                    .range(-2.50..=2.50)
                    .speed(0.025)
                    .fixed_decimals(2)
                    .suffix(" EV"),
            )
            .on_hover_text("Один стоп удваивает линейный свет SDR.");
        g.exposure = (value * 100.).round() as i16;
        t.watch(r);
    });
    int_row(
        ui,
        "Температура",
        &mut g.temperature,
        -100..=100,
        t,
        "От холодного синего к тёплому янтарному.",
    );
    int_row(
        ui,
        "Оттенок",
        &mut g.tint,
        -100..=100,
        t,
        "От зелёного к пурпурному.",
    );
    ui.collapsing("Яркость и контраст", |ui| {
        for (label, v, min, max) in [
            ("Яркость", &mut filters.brightness, -1., 1.),
            ("Контраст", &mut filters.contrast, 0., 2.),
            ("Насыщенность", &mut filters.saturation, 0., 2.),
        ] {
            row(ui, label, |ui| {
                t.watch(
                    ui.add(
                        egui::DragValue::new(v)
                            .range(min..=max)
                            .speed(0.01)
                            .fixed_decimals(2),
                    ),
                )
            });
        }
    });
}
fn int_row(
    ui: &mut Ui,
    label: &str,
    value: &mut i16,
    range: std::ops::RangeInclusive<i16>,
    t: &mut Touch,
    tip: &str,
) {
    row(ui, label, |ui| {
        t.watch(
            ui.add(egui::DragValue::new(value).range(range).speed(0.65))
                .on_hover_text(tip),
        )
    });
}
fn row(ui: &mut Ui, label: &str, control: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.label(label);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), control);
    });
}
fn bands(ui: &mut Ui, f: &mut Filters, selected: &mut usize, t: &mut Touch) {
    egui::Grid::new("flowcut_hsl_swatches")
        .num_columns(2)
        .spacing([5.0, 2.0])
        .show(ui, |ui| {
            for (i, (label, color)) in SWATCHES.iter().enumerate() {
                if ui
                    .selectable_label(*selected == i, RichText::new(*label).color(*color))
                    .clicked()
                {
                    *selected = i;
                }
                if i % 2 == 1 {
                    ui.end_row();
                }
            }
        });
    let b = &mut f.grade.bands[*selected];
    int_row(
        ui,
        "Сдвиг тона",
        &mut b.hue,
        -color::HUE_MAX..=color::HUE_MAX,
        t,
        "Сдвиг оттенка (°) только у выбранной группы.",
    );
    int_row(
        ui,
        "Насыщенность",
        &mut b.saturation,
        -100..=100,
        t,
        "Плавно меняет насыщенность группы.",
    );
    int_row(
        ui,
        "Светлота",
        &mut b.lightness,
        -100..=100,
        t,
        "Плавно меняет светлоту группы; нейтральные цвета не окрашиваются.",
    );
    if ui
        .add_enabled(
            *b != color::Band::default(),
            egui::Button::new("Сбросить диапазон").small(),
        )
        .clicked()
    {
        *b = color::Band::default();
        t.discrete(true);
    }
}
fn curves(ui: &mut Ui, f: &mut Filters, channel: &mut usize, node: &mut usize, t: &mut Touch) {
    ui.horizontal_wrapped(|ui| {
        for (i, (label, color)) in CURVES.iter().enumerate() {
            if ui
                .selectable_label(*channel == i, RichText::new(*label).color(*color))
                .on_hover_text(
                    [
                        "Общая кривая",
                        "Красный канал",
                        "Зелёный канал",
                        "Синий канал",
                    ][i],
                )
                .clicked()
            {
                *channel = i;
                *node = 0;
            }
        }
    });
    let c = &mut f.grade.curves[*channel];
    *node = (*node).min(c.points().len() - 1);
    draw_curve(ui, c, *node, CURVES[*channel].1);
    let count = c.points().len();
    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled(*node > 0, egui::Button::new("Назад").small())
            .on_hover_text("Предыдущий узел")
            .clicked()
        {
            *node -= 1;
        }
        ui.label(format!("Узел {} / {count}", *node + 1));
        if ui
            .add_enabled(*node + 1 < count, egui::Button::new("Вперёд").small())
            .on_hover_text("Следующий узел")
            .clicked()
        {
            *node += 1;
        }
    });
    let mut p = c.points()[*node];
    let low = c
        .points()
        .get(node.saturating_sub(1))
        .map_or(0, |p| p.x + color::MIN_NODE_GAP);
    let high = c
        .points()
        .get(*node + 1)
        .map_or(color::LEVEL_MAX, |p| p.x - color::MIN_NODE_GAP);
    let x = |ui: &mut Ui| {
        let range = if *node > 0 && *node + 1 < count {
            low..=high
        } else {
            p.x..=p.x
        };
        t.watch(ui.add_enabled(
            *node > 0 && *node + 1 < count,
            egui::DragValue::new(&mut p.x).range(range).speed(1.),
        ));
    };
    row(ui, "Вход · 0–1000", x);
    row(ui, "Выход · 0–1000", |ui| {
        t.watch(
            ui.add(
                egui::DragValue::new(&mut p.y)
                    .range(0..=color::LEVEL_MAX)
                    .speed(1.),
            ),
        );
    });
    let _ = c.set(*node, Point { x: p.x, y: p.y });
    ui.horizontal_wrapped(|ui| {
        let room = count < color::NODES
            && c.points()
                .windows(2)
                .any(|w| w[1].x - w[0].x >= 2 * color::MIN_NODE_GAP);
        if ui
            .add_enabled(room, egui::Button::new("+ Узел").small())
            .clicked()
            && let Some(i) = c.add_in_largest_gap()
        {
            *node = i;
            t.discrete(true);
        }
        if ui
            .add_enabled(
                *node > 0 && *node + 1 < count,
                egui::Button::new("Удалить").small(),
            )
            .clicked()
            && c.remove(*node)
        {
            *node = (*node).min(c.points().len() - 1);
            t.discrete(true);
        }
        if ui
            .add_enabled(
                *c != Curve::default(),
                egui::Button::new("Сброс кривой").small(),
            )
            .clicked()
        {
            *c = Curve::default();
            *node = 0;
            t.discrete(true);
        }
    });
}
fn draw_curve(ui: &mut Ui, curve: &Curve, node: usize, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(ui.available_width().max(1.0), 104.),
        Sense::hover(),
    );
    let painter = ui.painter_at(rect);
    painter.rect(
        rect,
        5.0,
        Palette::BG_DEEP,
        Stroke::new(1., Palette::STROKE_SOFT),
        egui::StrokeKind::Inside,
    );
    let rect = rect.shrink(8.0);
    let at = |x: f64, y: f64| {
        Pos2::new(
            rect.left() + x as f32 * rect.width(),
            rect.bottom() - y as f32 * rect.height(),
        )
    };
    let grid = Stroke::new(1.0, Palette::STROKE_SOFT);
    for d in [0.25, 0.50, 0.75] {
        painter.line_segment([at(d, 0.), at(d, 1.)], grid);
        painter.line_segment([at(0., d), at(1., d)], grid);
    }
    painter.line_segment(
        [at(0., 0.), at(1., 1.)],
        Stroke::new(1.0, Palette::TEXT_FAINT),
    );
    let points = (0..=64)
        .map(|i| {
            let x = f64::from(i) / 64.;
            at(x, curve.sample(x))
        })
        .collect();
    painter.add(egui::Shape::line(points, Stroke::new(1.8, color)));
    for (i, p) in curve.points().iter().enumerate() {
        let p = at(f64::from(p.x) / 1000., f64::from(p.y) / 1000.);
        painter.circle(
            p,
            if i == node { 4.0 } else { 2.7 },
            Palette::BG_DEEP,
            Stroke::new(1.5, color),
        );
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    #[test]
    fn draft_is_atomic_ab_is_not_history_and_locked_or_replaced_clip_stays_clean() {
        let mut st = UiState::new();
        let mut asset = freecut_core::Asset::new(AssetKind::Video, "synthetic-unopened.mp4".into());
        asset.duration = 3.0;
        let asset_id = asset.id;
        st.doc.assets.push(asset);
        let track = st.doc.timeline.tracks[0].id;
        let id = st.insert_clip(asset_id, track, 0.0).unwrap();
        st.select_only(id);
        st.color.select(Some(id), Filters::default(), true);
        let changed = Filters {
            grade: color::Grade {
                exposure: 50,
                ..Default::default()
            },
            ..Default::default()
        };
        st.color.draft = Some(changed);
        assert_eq!(
            st.doc.timeline.find_clip(id).unwrap().filters,
            Filters::default()
        );
        commit(&mut st);
        assert_eq!(st.doc.timeline.find_clip(id).unwrap().filters, changed);
        st.color.original = true;
        assert_eq!(
            st.color.effective(st.doc.timeline.find_clip(id).unwrap()),
            Filters::default()
        );
        assert_eq!(st.doc.timeline.find_clip(id).unwrap().filters, changed);
        st.undo();
        assert_eq!(
            st.doc.timeline.find_clip(id).unwrap().filters,
            Filters::default()
        );
        st.redo();
        assert_eq!(st.doc.timeline.find_clip(id).unwrap().filters, changed);
        st.paste(true);
        assert!(
            st.doc.timeline.tracks[0]
                .clips
                .iter()
                .any(|c| c.id != id && c.filters == changed)
        );
        st.select_only(id);
        st.color.select(Some(id), changed, true);
        st.color.draft = Some(Filters::default());
        st.toggle_track_lock(track);
        commit(&mut st);
        assert_eq!(st.doc.timeline.find_clip(id).unwrap().filters, changed);
        st.color.select(None, Filters::default(), false);
        assert!(!st.color.comparing());
        assert!(st.color.draft.is_none());
    }
}
