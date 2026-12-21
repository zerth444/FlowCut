//! Mixer inspector and cancellable gain advice, never a device callback.
use crate::{
    app::UiState,
    theme::{self, Palette},
    timing_ui::Job,
};
use egui::{RichText, Ui};
use freecut_audio::mixer::{METERS, MeterSnapshot};
use freecut_core::{
    Id, TrackKind,
    audio::{self, AudioClipPlan, DecodeWindow, GainDb},
};
use freecut_media::audio::Measurement;
use std::path::PathBuf;
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, SystemTime};

#[derive(Default)]
pub(crate) struct State {
    pub open: bool,
    pub meters: MeterSnapshot,
    pub buffering: bool,
    pub limited: bool,
    pub unavailable: bool,
    pub error: Option<String>,
    selected: Option<Id>,
    last_clip: Option<Id>,
    draft: Option<(Option<Id>, f64)>,
    target: f64,
    job: Option<(Section, Job<Result<Measurement, String>>)>,
    result: Option<(Section, Result<Measurement, String>)>,
}
#[derive(Clone, PartialEq)]
struct Section {
    clip: Id,
    path: PathBuf,
    window: DecodeWindow,
    len: u64,
    modified: Option<SystemTime>,
}

fn section(st: &UiState) -> Option<Section> {
    let id = st.selected_clip?;
    let clicked = st.doc.timeline.find_clip(id)?;
    let clip_id = clicked.audio_parent.unwrap_or(id);
    let (track, c) = st
        .doc
        .timeline
        .tracks
        .iter()
        .find_map(|t| t.clips.iter().find(|c| c.id == clip_id).map(|c| (t, c)))?;
    if c.audio_detached && track.kind == TrackKind::Video {
        return None;
    }
    let asset = st.doc.asset(c.asset_id)?;
    if !asset.has_audio {
        return None;
    }
    let plan = AudioClipPlan::for_clip(track, c)?;
    let meta = asset.path.metadata().ok()?;
    Some(Section {
        clip: clip_id,
        path: asset.path.clone(),
        window: plan.window(plan.first)?,
        len: meta.len(),
        modified: meta.modified().ok(),
    })
}
pub(crate) fn pulse(ctx: &egui::Context, st: &mut UiState) {
    if st.mix.last_clip != st.selected_clip {
        st.mix.last_clip = st.selected_clip;
        st.mix.draft = None;
        if let Some(c) = st.selected_clip {
            st.mix.selected = st
                .doc
                .timeline
                .tracks
                .iter()
                .find(|t| t.clips.iter().any(|clip| clip.audio_parent == Some(c)))
                .or_else(|| {
                    st.doc
                        .timeline
                        .tracks
                        .iter()
                        .find(|t| t.clips.iter().any(|clip| clip.id == c))
                })
                .map(|t| t.id);
        }
    }
    if st.mix.job.is_some() || st.mix.result.is_some() {
        let now = section(st);
        if st
            .mix
            .job
            .as_ref()
            .is_some_and(|(s, _)| Some(s) != now.as_ref())
        {
            st.mix.job = None;
        }
        if st
            .mix
            .result
            .as_ref()
            .is_some_and(|(s, _)| Some(s) != now.as_ref())
        {
            st.mix.result = None;
        }
        if let Some((section, job)) = &st.mix.job {
            match job.rx.try_recv() {
                Ok(result) => {
                    st.mix.result = Some((section.clone(), result));
                    st.mix.job = None;
                }
                Err(TryRecvError::Disconnected) => {
                    st.mix.job = None;
                }
                Err(TryRecvError::Empty) => ctx.request_repaint_after(Duration::from_millis(150)),
            }
        }
    }
    if st.mix.open && (st.playing || st.mix.buffering) {
        ctx.request_repaint_after(Duration::from_millis(45));
    }
}
fn peak(ui: &mut Ui, label: &str, sample: f32, hold: f32, active: bool) {
    let db = audio::peak_dbfs(sample);
    let held = audio::peak_dbfs(hold);
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(label)
                .font(theme::numbers(12.))
                .color(Palette::TEXT_DIM),
        );
        let (r, _) = ui.allocate_exact_size(
            egui::vec2((ui.available_width() - 66.0).max(28.0), 7.0),
            egui::Sense::hover(),
        );
        ui.painter()
            .rect_filled(r, 1.5, ui.visuals().faint_bg_color);
        let fraction = |db: f32| ((db + 54.0) / 54.0).clamp(0., 1.);
        if active && let Some(db) = db {
            let upper = egui::pos2(r.left() + r.width() * fraction(db), r.bottom());
            let c = if db > 0.0 {
                Palette::DANGER
            } else {
                Palette::ACCENT
            };
            ui.painter()
                .rect_filled(egui::Rect::from_min_max(r.min, upper), 1.5, c);
        }
        if active && let Some(v) = held {
            let x = r.left() + r.width() * fraction(v);
            ui.painter().line_segment(
                [egui::pos2(x, r.top()), egui::pos2(x, r.bottom())],
                egui::Stroke::new(1.2, Palette::WARNING),
            );
        }
        let text = if !active {
            "—".to_owned()
        } else {
            db.map_or("−∞".to_owned(), |v| format!("{v:+.1}"))
        };
        let (cell, _) = ui.allocate_exact_size(egui::vec2(46., 15.), egui::Sense::hover());
        ui.painter().text(
            egui::pos2(cell.right(), cell.center().y),
            egui::Align2::RIGHT_CENTER,
            text,
            theme::numbers(12.),
            if active && sample > 1.0 {
                Palette::DANGER
            } else {
                Palette::TEXT
            },
        );
    });
}

fn gain(ui: &mut Ui, st: &mut UiState, track: Option<Id>, current: GainDb, enabled: bool) {
    let mut value = st
        .mix
        .draft
        .filter(|(t, _)| *t == track)
        .map_or(current.db(), |(_, v)| v);
    ui.horizontal(|ui| {
        let r = ui
            .add_enabled(
                enabled,
                egui::DragValue::new(&mut value)
                    .speed(0.1)
                    .range(-60.0..=12.0)
                    .min_decimals(1)
                    .suffix(" дБ"),
            )
            .on_hover_text(
                "Усиление. 0 дБ не изменяет звук. Значение применяется после завершения ввода.",
            );
        if r.changed() {
            st.mix.draft = Some((track, value));
        }
        let key_done = r.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if (r.drag_stopped()
            || r.lost_focus()
            || key_done
            || (r.changed() && !r.has_focus() && !r.is_pointer_button_down_on()))
            && let Some((t, db)) = st.mix.draft.filter(|(t, _)| *t == track)
        {
            st.mix.draft = None;
            if let Some(db) = GainDb::from_db(db) {
                st.set_mix_gain(t, db);
            }
        }
        if ui
            .add_enabled(enabled && !current.is_unity(), egui::Button::new("0 дБ"))
            .clicked()
        {
            st.mix.draft = None;
            st.set_mix_gain(track, GainDb::default());
        }
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            st.mix.draft = None;
        }
    });
}

fn normalize(ui: &mut Ui, st: &mut UiState) {
    let Some(s) = section(st) else {
        return;
    };
    let editable = st.doc.timeline.may_edit_clip(s.clip)
        && st
            .selected_clip
            .is_none_or(|c| st.doc.timeline.may_edit_clip(c));
    let current = st
        .doc
        .timeline
        .find_clip(s.clip)
        .map_or_else(GainDb::default, |c| c.normalize_gain);
    ui.separator();
    ui.label(RichText::new("Выровнять клип").font(theme::semibold(13.)))
        .on_hover_text("Измеряются только выбранная обрезка и скорость до громкости клипа, ключей, фейдов и микса. Меняется только постоянное усиление, не динамика.");
    ui.horizontal(|ui| {
        let target = if st.mix.target == 0.0 {
            -16.0
        } else {
            st.mix.target
        };
        st.mix.target = target;
        ui.selectable_value(&mut st.mix.target, -16.0, "−16 LUFS")
            .on_hover_text("Редакторская цель для речи, не стандарт вещания.");
        ui.selectable_value(&mut st.mix.target, -23.0, "−23 LUFS")
            .on_hover_text("Цель R128 для программы. Здесь измеряется отдельный клип.");
    });
    if st.mix.job.is_some() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label("Измеряем…");
            if ui.small_button("Отмена").clicked() {
                st.mix.job = None;
            }
        });
    } else if ui
        .add_enabled(editable, egui::Button::new("Измерить клип"))
        .clicked()
    {
        let (path, window) = (s.path.clone(), s.window);
        match Job::start(ui.ctx(), "flowcut_loudness", move |cancel| {
            freecut_media::audio::measure(&path, window, cancel).map_err(|e| e.to_string())
        }) {
            Ok(job) => {
                st.mix.job = Some((s.clone(), job));
                st.mix.result = None;
            }
            Err(e) => st.mix.result = Some((s.clone(), Err(e.to_string()))),
        }
    }
    if let Some((tested, result)) = st.mix.result.clone().filter(|(section, _)| section == &s) {
        match result {
            Err(e) => {
                ui.label(RichText::new(e).small().color(Palette::TEXT_DIM));
            }
            Ok(m) => {
                let l = m.loudness;
                ui.label(
                    RichText::new(format!(
                        "{:.2} LUFS-I · {:+.2} dBTP",
                        l.integrated, l.true_peak
                    ))
                    .small(),
                );
                if let Some(g) = audio::advise(l, st.mix.target) {
                    let reply = format!("{:+.2} дБ → {:.2} LUFS-I", g.gain.db(), g.predicted_lufs);
                    ui.label(RichText::new(reply).small())
                        .on_hover_text(format!(
                            "Ожидаемый true peak {:+.2} dBTP для клипа до микса.",
                            g.predicted_peak
                        ));
                    if g.limited {
                        ui.label(
                            RichText::new("Цель ограничена пиком или пределом усиления")
                                .small()
                                .color(Palette::WARNING),
                        );
                    }
                    if ui
                        .add_enabled(
                            editable && current != g.gain,
                            egui::Button::new("Применить усиление"),
                        )
                        .clicked()
                    {
                        let unchanged = section(st).is_some_and(|x| x == tested)
                            && freecut_media::audio::fingerprint(&tested.path)
                                .is_ok_and(|fp| fp == m.fingerprint);
                        if unchanged {
                            st.update_clip(s.clip, |c| c.normalize_gain = g.gain);
                        } else {
                            st.mix.result = Some((
                                s.clone(),
                                Err("Источник изменился. Измерьте заново.".into()),
                            ));
                        }
                    }
                }
            }
        }
    }
    if !current.is_unity() {
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("Клип {:+.2} дБ", current.db())).small());
            if ui
                .add_enabled(editable, egui::Button::new("Сбросить"))
                .clicked()
            {
                st.update_clip(s.clip, |c| c.normalize_gain = GainDb::default());
            }
        });
    }
    if !editable {
        ui.label(RichText::new("Клип или связанная дорожка заблокированы").small());
    }
}

pub(crate) fn inspector_toggle(ui: &mut Ui, st: &mut UiState) {
    ui.horizontal(|ui| {
        let label = if st.mix.open {
            "Микс · скрыть"
        } else {
            "Микс"
        };
        if ui.small_button(label).clicked() {
            st.mix.open = !st.mix.open;
        }
        if st.mix.meters.overload {
            let (flag, _) = ui.allocate_exact_size(egui::vec2(14., 16.), egui::Sense::hover());
            crate::icons::Icon::Alert.paint(ui.painter(), flag.shrink(1.), Palette::DANGER);
            ui.label(
                RichText::new("Перегруз")
                    .font(theme::medium(12.))
                    .color(Palette::DANGER),
            );
        }
    });
}

pub(crate) fn inspector_body(ui: &mut Ui, st: &mut UiState) {
    if !st.mix.open {
        return;
    }
    let help = "Пики сэмплов L/R в dBFS перед ограничением мастера. Жёлтая риска — удержанный пик. dBTP у выравнивания измеряется отдельно.";
    let m = st.mix.meters.clone();
    ui.label(RichText::new("Мастер · dBFS").font(theme::semibold(13.)))
        .on_hover_text(help);
    peak(ui, "L", m.master[0], m.master_hold[0], m.available);
    peak(ui, "R", m.master[1], m.master_hold[1], m.available);
    if m.overload {
        ui.label(
            RichText::new("Мастер выше 0 dBFS")
                .small()
                .color(Palette::DANGER),
        );
    } else if !m.available {
        ui.label(
            RichText::new(if st.mix.unavailable {
                "Аудиовыход недоступен"
            } else if st.mix.buffering {
                "Подготовка звука…"
            } else {
                "Измерение при воспроизведении"
            })
            .small()
            .color(Palette::TEXT_DIM),
        );
    }
    let master = st.doc.timeline.master_gain;
    gain(ui, st, None, master, true);
    let rows: Vec<_> = st
        .doc
        .timeline
        .tracks
        .iter()
        .enumerate()
        .filter(|(_, t)| {
            t.kind == TrackKind::Audio
                || t.clips.iter().any(|c| {
                    st.doc.asset(c.asset_id).is_some_and(|a| a.has_audio) && !c.separate_audio
                })
        })
        .map(|(i, t)| (i, t.id, t.name.clone(), t.locked, t.audio_gain))
        .collect();
    if st
        .mix
        .selected
        .is_none_or(|id| !rows.iter().any(|x| x.1 == id))
    {
        st.mix.selected = rows.first().map(|x| x.1);
    }
    if let Some((slot, id, name, locked, value)) =
        rows.iter().find(|x| Some(x.1) == st.mix.selected)
    {
        ui.separator();
        egui::ComboBox::from_id_salt("mix-track")
            .selected_text(name)
            .width((ui.available_width() - 20.).max(110.))
            .show_ui(ui, |ui| {
                for (_, id, label, _, _) in &rows {
                    ui.selectable_value(&mut st.mix.selected, Some(*id), label);
                }
            });
        if *slot < METERS {
            let p = m.tracks[*slot];
            let h = m.track_holds[*slot];
            peak(ui, "L", p[0], h[0], m.available);
            peak(ui, "R", p[1], h[1], m.available);
        } else {
            ui.label("Уровни доступны для первых 32 дорожек.");
        }
        gain(ui, st, Some(*id), *value, !locked);
    }
    if st.mix.limited {
        ui.label("Предпросмотр: до 16 одновременных клипов. Экспорт включает все.");
    }
    if let Some(error) = &st.mix.error {
        ui.label(RichText::new(error).small().color(Palette::TEXT_DIM));
    }
    normalize(ui, st);
}
