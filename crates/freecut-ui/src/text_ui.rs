//! Text commands and the compact text inspector. Every committed edit enters Timeline history.
use crate::{app::UiState, theme::Palette};
use egui::{Color32, Context, TextureHandle, Ui};
use freecut_core::{
    Canvas, Id, Timeline,
    captions::{Cue, MAX_CUE_MS, MAX_SRT_BYTES, TextAnchor, TextIssue},
    srt,
};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

#[derive(Default)]
pub(crate) struct State {
    pub selected: Option<Id>,
    pub track: Option<Id>,
    pub pending_remove: Option<(Id, usize)>,
    pub rename: Option<(Id, String)>,
    pub texture: Option<TextureHandle>,
    pub preview_problem: Option<String>,
    drafts: BTreeMap<Id, Cue>,
    renderer: freecut_media::captions::Renderer,
    cache: Option<(Canvas, u64, u64, u64)>,
    generation: u64,
}

impl State {
    pub fn invalidate(&mut self, timeline: &Timeline) {
        self.generation = self.generation.wrapping_add(1);
        self.selected = self.selected.filter(|id| timeline.cue(*id).is_some());
        self.track = self
            .track
            .filter(|id| timeline.text_track_index(*id).is_some());
        self.drafts.retain(|id, _| timeline.cue(*id).is_some());
    }
}

impl UiState {
    pub(crate) fn apply_pending_text(&mut self) -> bool {
        if self.text.drafts.is_empty() {
            return true;
        }
        if self.trim.is_some() {
            return false;
        }
        let mut next = self.doc.timeline.clone();
        let mut failure = None;
        for (&id, cue) in &self.text.drafts {
            let proposed = cue.clone().with_text(&cue.text);
            if let Err(e) = next.set_cue(proposed) {
                failure = Some((id, e));
                break;
            }
        }
        if let Some((id, e)) = failure {
            self.project.export_open = false;
            self.select_cue(id, false);
            self.notice = Some(format!("Сначала исправьте или отмените ввод титра: {e}"));
            return false;
        }
        self.text.drafts.clear();
        self.replace_text_timeline(next);
        true
    }

    pub(crate) fn has_text_draft(&self, id: Id) -> bool {
        self.text.drafts.contains_key(&id)
    }

    pub(crate) fn edit_text<R>(
        &mut self,
        edit: impl FnOnce(&mut Timeline) -> Result<R, TextIssue>,
    ) -> Option<R> {
        if self.trim.is_some() {
            return None;
        }
        let mut next = self.doc.timeline.clone();
        let result = match edit(&mut next) {
            Ok(r) => r,
            Err(e) => {
                self.notice = Some(e.to_string());
                return None;
            }
        };
        self.replace_text_timeline(next);
        Some(result)
    }
    pub fn select_cue(&mut self, id: Id, seek: bool) {
        let Some((r, i)) = self.doc.timeline.cue_location(id) else {
            return;
        };
        let track = self.doc.timeline.text_tracks[r].id;
        let start = self.doc.timeline.text_tracks[r].cues[i].start_ms;
        self.clear_selection();
        self.text.selected = Some(id);
        self.text.track = Some(track);
        if seek {
            self.seek(start as f64 / 1000.0);
        }
    }
    pub(crate) fn add_cue_at_playhead(&mut self, destination: Option<Id>) {
        let ms = (self.playhead.max(0.0) * 1_000.0).round() as u64;
        let result = self.edit_text(|t| {
            let id = match destination {
                Some(id) => id,
                None => t.add_text_track("Титры")?,
            };
            let cue = Cue::new(ms, ms.saturating_add(2_000).min(MAX_CUE_MS), "Новый титр")?;
            let cid = cue.id;
            t.append_cues(id, vec![cue])?;
            Ok(cid)
        });
        if let Some(id) = result {
            self.select_cue(id, false);
            self.tracks_scroll = 0.0;
        }
    }
    pub(crate) fn can_split_text(&self) -> bool {
        let Some((row, i)) = self
            .text
            .selected
            .and_then(|id| self.doc.timeline.cue_location(id))
        else {
            return false;
        };
        let row = &self.doc.timeline.text_tracks[row];
        let ms = (self.playhead.max(0.0) * 1_000.0).round() as u64;
        !row.locked && row.cues[i].active_at(ms) && row.cues[i].start_ms < ms
    }
    pub(crate) fn split_or_media(&mut self) {
        if let Some(id) = self.text.selected {
            let ms = (self.playhead.max(0.0) * 1_000.0).round() as u64;
            if let Some(right) = self.edit_text(|t| t.split_cue(id, ms)) {
                self.select_cue(right, false);
            }
        } else {
            self.split_at_playhead();
        }
    }
    pub(crate) fn delete_or_media(&mut self, ripple: bool) {
        if let Some(id) = self.text.selected {
            self.edit_text(|t| t.remove_cue(id));
        } else {
            self.delete_selected(ripple);
        }
    }
    pub(crate) fn update_caption_image(&mut self, ctx: &Context) {
        let canvas = self.doc.timeline.canvas;
        let ms = (self.playhead.max(0.0) * 1_000.0 + 1e-7).floor() as u64;
        if self.text.cache.is_some_and(|(c, g, a, b)| {
            c == canvas && g == self.text.generation && a <= ms && ms < b
        }) {
            return;
        }
        let mut start = 0;
        let mut end = u64::MAX;
        let mut active = Vec::new();
        for row in self.doc.timeline.text_tracks.iter().filter(|t| !t.hidden) {
            for cue in &row.cues {
                for evt in [cue.start_ms, cue.end_ms] {
                    if evt <= ms {
                        start = start.max(evt);
                    } else {
                        end = end.min(evt);
                    }
                }
                if cue.active_at(ms) {
                    active.push(cue);
                }
            }
        }
        self.text.cache = Some((canvas, self.text.generation, start, end));
        self.text.preview_problem = None;
        if active.is_empty() {
            self.text.texture = None;
            return;
        }
        match self.text.renderer.render(canvas, &active) {
            Ok(r) => {
                let image =
                    egui::ColorImage::from_rgba_unmultiplied(r.size.map(|n| n as usize), &r.rgba);
                if let Some(tex) = &mut self.text.texture {
                    tex.set(image, egui::TextureOptions::LINEAR);
                } else {
                    self.text.texture =
                        Some(ctx.load_texture("timed_text", image, egui::TextureOptions::LINEAR));
                }
            }
            Err(e) => {
                self.text.texture = None;
                self.text.preview_problem = Some(e.to_string());
            }
        }
    }
}

fn read_srt(path: &Path) -> Result<Vec<Cue>, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.take(MAX_SRT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    srt::parse(&bytes).map_err(|e| e.to_string())
}
pub(crate) fn import_path(st: &mut UiState, path: &Path) -> Result<(), String> {
    let cues = read_srt(path)?;
    let first = cues.first().map(|c| c.id);
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Субтитры");
    let mut next = st.doc.timeline.clone();
    let id = next.add_text_track(name).map_err(|e| e.to_string())?;
    next.append_cues(id, cues).map_err(|e| e.to_string())?;
    st.replace_text_timeline(next);
    if let Some(first) = first {
        st.select_cue(first, true);
    }
    st.tracks_scroll = (st.doc.timeline.text_track_index(id).unwrap_or(0) as f32) * 28.0;
    Ok(())
}
pub(crate) fn toolbar(ui: &mut Ui, st: &mut UiState) {
    ui.menu_button(
        if st.text.drafts.is_empty() {
            "Текст"
        } else {
            "Текст *"
        },
        |ui| {
            if ui.button("Титр у плейхеда").clicked() {
                let dest = st
                    .text
                    .track
                    .and_then(|id| st.doc.timeline.text_track_index(id))
                    .map(|i| &st.doc.timeline.text_tracks[i])
                    .filter(|t| !t.locked)
                    .map(|t| t.id);
                let dest = dest.or_else(|| {
                    st.doc
                        .timeline
                        .text_tracks
                        .iter()
                        .find(|t| !t.locked)
                        .map(|t| t.id)
                });
                st.add_cue_at_playhead(dest);
                ui.close();
            }
            if ui.button("Импорт SRT…").clicked() {
                ui.close();
                st.playing = false;
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("Субтитры SRT", &["srt"])
                    .pick_file()
                {
                    match import_path(st, &path) {
                        Ok(()) => {
                            st.notice = Some("SRT добавлен отдельной текстовой дорожкой".into())
                        }
                        Err(e) => st.notice = Some(format!("Импорт не выполнен: {e}")),
                    }
                }
            }
            let visible = st
                .doc
                .timeline
                .text_tracks
                .iter()
                .any(|t| !t.hidden && !t.cues.is_empty());
            if ui
                .add_enabled(visible, egui::Button::new("Сохранить видимые в SRT…"))
                .clicked()
            {
                ui.close();
                st.playing = false;
                if !st.apply_pending_text() {
                    return;
                }
                if let Some(path) = rfd::FileDialog::new()
                    .set_file_name("Субтитры.srt")
                    .add_filter("Субтитры SRT", &["srt"])
                    .save_file()
                {
                    let content = srt::write(st.doc.timeline.text_cues());
                    match freecut_core::project::write_text(&path, &content) {
                        Ok(()) => st.notice = Some("Субтитры сохранены в SRT".into()),
                        Err(e) => st.notice = Some(format!("Не удалось сохранить SRT: {e}")),
                    }
                }
            }
        },
    )
    .response
    .on_hover_text("Титры, импорт и выгрузка субтитров");
}

pub(crate) fn inspector(ui: &mut Ui, st: &mut UiState, id: Id) {
    let Some((r, i)) = st.doc.timeline.cue_location(id) else {
        return;
    };
    let row = &st.doc.timeline.text_tracks[r];
    let cue = row.cues[i].clone();
    let locked = row.locked;
    let label = row.name.clone();
    let mut draft = st.text.drafts.remove(&id).unwrap_or_else(|| cue.clone());
    ui.label(crate::theme::section_title("Текст"));
    ui.label(label);
    if locked {
        ui.label("Текстовая дорожка заблокирована");
    } else if row.hidden {
        ui.label("Текстовая дорожка скрыта");
    }
    let mut apply = false;
    let mut reset = false;
    egui::ScrollArea::vertical().show(ui, |ui| {
        ui.add_enabled_ui(!locked, |ui| {
            ui.add_space(6.0);
            ui.add(
                egui::TextEdit::multiline(&mut draft.text)
                    .id_salt(("cue_text", id))
                    .desired_width(f32::INFINITY)
                    .desired_rows(4)
                    .char_limit(4096),
            );
            ui.label(
                egui::RichText::new(format!(
                    "{} → {}",
                    srt::format_time(draft.start_ms),
                    srt::format_time(draft.end_ms)
                ))
                .small()
                .color(Palette::TEXT_DIM),
            );
            for (name, value) in [
                ("Начало", &mut draft.start_ms),
                ("Конец", &mut draft.end_ms),
            ] {
                ui.horizontal(|ui| {
                    ui.label(name);
                    ui.add(
                        egui::DragValue::new(value)
                            .speed(1.0)
                            .range(0..=MAX_CUE_MS)
                            .suffix(" мс"),
                    );
                });
            }
            ui.add_space(4.0);
            ui.separator();
            ui.add(crate::theme::precision_slider(
                egui::Slider::new(&mut draft.style.size, 3..=12)
                    .text("Размер")
                    .suffix("%"),
            ));
            ui.horizontal(|ui| {
                ui.label("Цвет");
                ui.color_edit_button_srgb(&mut draft.style.color);
            });
            ui.checkbox(&mut draft.style.background, "Контрастная подложка");
            ui.horizontal(|ui| {
                for (pos, name) in [(TextAnchor::Top, "Сверху"), (TextAnchor::Bottom, "Снизу")]
                {
                    ui.selectable_value(&mut draft.style.anchor, pos, name);
                }
            });
            let changed = draft != cue;
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                apply = ui
                    .add_enabled(changed, egui::Button::new("Применить"))
                    .clicked();
                if changed && ui.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::Enter)) {
                    apply = true;
                }
                reset = ui
                    .add_enabled(changed, egui::Button::new("Отменить ввод"))
                    .clicked();
            });
            ui.label(
                egui::RichText::new(if changed {
                    "Изменения в черновике. Применить: Ctrl+Enter."
                } else {
                    "Применить: Ctrl+Enter."
                })
                .small()
                .color(Color32::GRAY),
            );
        });
    });
    if apply {
        let normalized = draft.clone().with_text(&draft.text);
        if st.edit_text(|t| t.set_cue(normalized)).is_some() {
            return;
        }
    }
    if !reset && draft != cue {
        st.text.drafts.insert(id, draft);
    }
}

pub(crate) fn row_options(ui: &mut Ui, st: &mut UiState, id: Id) {
    let Some(index) = st.doc.timeline.text_track_index(id) else {
        return;
    };
    let row = &st.doc.timeline.text_tracks[index];
    let (hidden, locked, name, n) = (row.hidden, row.locked, row.name.clone(), row.cues.len());
    ui.label(crate::theme::section_title("Текстовая дорожка"));
    if ui.button("Добавить титр у плейхеда").clicked() {
        st.add_cue_at_playhead(Some(id));
        ui.close();
    }
    if ui
        .selectable_label(
            hidden,
            if hidden {
                "Показать"
            } else {
                "Скрыть"
            },
        )
        .clicked()
    {
        let _ = st.edit_text(|t| {
            t.text_tracks[index].hidden = !hidden;
            Ok(())
        });
        ui.close();
    }
    if ui
        .selectable_label(
            locked,
            if locked {
                "Разблокировать"
            } else {
                "Заблокировать"
            },
        )
        .clicked()
    {
        let _ = st.edit_text(|t| {
            t.text_tracks[index].locked = !locked;
            Ok(())
        });
        ui.close();
    }
    if ui
        .add_enabled(!locked, egui::Button::new("Переименовать"))
        .clicked()
    {
        st.text.rename = Some((id, name));
        ui.close();
    }
    for (delta, label) in [(-1, "Выше"), (1, "Ниже")] {
        let other = index
            .checked_add_signed(delta)
            .filter(|&j| j < st.doc.timeline.text_tracks.len());
        let enabled = !locked && other.is_some_and(|j| !st.doc.timeline.text_tracks[j].locked);
        if ui.add_enabled(enabled, egui::Button::new(label)).clicked()
            && let Some(j) = other
        {
            let _ = st.edit_text(|t| {
                t.text_tracks.swap(index, j);
                Ok(())
            });
            ui.close();
        }
    }
    if ui
        .add_enabled(!locked, egui::Button::new("Удалить дорожку"))
        .clicked()
    {
        if n == 0 {
            remove_row(st, id);
        } else {
            st.text.pending_remove = Some((id, n));
        }
        ui.close();
    }
}

fn remove_row(st: &mut UiState, id: Id) {
    st.edit_text(|t| {
        let i = t.text_track_index(id).ok_or(TextIssue::Missing)?;
        if t.text_tracks[i].locked {
            return Err(TextIssue::Locked);
        }
        t.text_tracks.remove(i);
        Ok(())
    });
}
pub(crate) fn dialogs(ctx: &egui::Context, st: &mut UiState) {
    if let Some((id, count)) = st.text.pending_remove {
        egui::Modal::new(egui::Id::unique("remove_text_track")).show(ctx, |ui| {
            ui.heading("Удалить текстовую дорожку?");
            ui.label(format!(
                "Титров на ней: {count}. Удаление можно отменить (Ctrl+Z)."
            ));
            ui.horizontal(|ui| {
                if ui.button("Отмена").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape))
                {
                    st.text.pending_remove = None;
                }
                if ui.button("Удалить").clicked() {
                    remove_row(st, id);
                    st.text.pending_remove = None;
                }
            });
        });
    }
    if let Some((id, mut name)) = st.text.rename.take() {
        let mut accept = false;
        let mut cancel = false;
        egui::Modal::new(egui::Id::unique("rename_text_track")).show(ctx, |ui| {
            ui.heading("Имя текстовой дорожки");
            let field = ui.add(
                egui::TextEdit::singleline(&mut name)
                    .desired_width(230.0)
                    .char_limit(64),
            );
            if !field.has_focus() && !field.lost_focus() {
                field.request_focus();
            }
            ui.horizontal(|ui| {
                cancel =
                    ui.button("Отмена").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape));
                accept = !name.trim().is_empty()
                    && (ui.button("Сохранить").clicked()
                        || (field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))));
            });
        });
        if accept && !cancel {
            let _ = st.edit_text(|t| {
                let i = t.text_track_index(id).ok_or(TextIssue::Missing)?;
                if t.text_tracks[i].locked {
                    return Err(TextIssue::Locked);
                }
                t.text_tracks[i].name = name.trim().to_owned();
                Ok(())
            });
        } else if !cancel {
            st.text.rename = Some((id, name));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn import_is_atomic_drafts_are_editable_and_commits_undo_cleanly()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("fc-r3-text-test-{}", freecut_core::new_id()));
        std::fs::create_dir(&dir)?;
        let srt = dir.join("Пример.srt");
        let project = dir.join("Тест.flowcut");
        let mut state = UiState::new();
        state.add_cue_at_playhead(None);
        let id = state.text.selected.ok_or("selected cue")?;
        freecut_core::project::write_text(
            &srt,
            "1\n00:00:00,501 --> 00:00:01,067\nПривет\n\n2\n00:00:17,100 --> 00:00:02,002\nОшибка\n",
        )?;
        assert!(import_path(&mut state, &srt).is_err());
        assert_eq!(state.doc.timeline.text_tracks.len(), 1);
        assert!(state.doc.timeline.cue(id).is_some());
        freecut_core::project::write_text(
            &srt,
            "\u{feff}1\r\n00:00:00,501 --> 00:00:01,067\r\nПривет\r\nмир\r\n",
        )?;
        import_path(&mut state, &srt).map_err(std::io::Error::other)?;
        let imported = state.text.selected.ok_or("selected imported cue")?;
        let mut draft = state.doc.timeline.cue(imported).ok_or("find cue")?.clone();
        draft.text = "Обновлённый титр".into();
        draft.end_ms = 1_333;
        state.text.drafts.insert(imported, draft);
        state.select_cue(id, false);
        assert!(state.has_text_draft(imported));
        assert!(state.apply_pending_text());
        assert_eq!(
            state.doc.timeline.cue(imported).map(|c| c.end_ms),
            Some(1_333)
        );
        state.undo();
        assert_eq!(
            state.doc.timeline.cue(imported).map(|c| c.end_ms),
            Some(1_067)
        );
        state.redo();
        assert_eq!(
            state.doc.timeline.cue(imported).map(|c| c.end_ms),
            Some(1_333)
        );
        freecut_core::project::write_json(&project, &state.doc)?;
        let loaded = freecut_core::project::open(&project)?;
        assert_eq!(
            loaded.timeline.cue(imported).map(|c| c.text.as_str()),
            Some("Обновлённый титр")
        );
        let mut invalid = loaded.timeline.cue(imported).ok_or("restored cue")?.clone();
        invalid.end_ms = invalid.start_ms;
        state.text.drafts.insert(imported, invalid);
        assert!(!state.apply_pending_text());
        assert!(state.has_text_draft(imported));
        std::fs::remove_file(srt)?;
        std::fs::remove_file(project)?;
        std::fs::remove_dir(dir)?;
        Ok(())
    }
}
