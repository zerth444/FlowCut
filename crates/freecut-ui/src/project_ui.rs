use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Instant;

use egui::{Context, Ui};
use freecut_core::{
    Document,
    project::{self, ExportSettings, Settings},
};

use crate::app::UiState;
use crate::theme::Palette;

#[cfg(test)]
mod tests {
    use super::*;
    use freecut_core::{Document, new_id};

    #[test]
    fn close_button_only_prompts_when_project_has_unsaved_changes() {
        for dirty in [false, true] {
            let mut st = UiState::new();
            st.project.data = std::env::temp_dir().join(format!("flowcut-close-test-{}", new_id()));
            st.dirty = dirty;
            let mut input = egui::RawInput::default();
            input
                .viewports
                .entry(egui::ViewportId::ROOT)
                .or_default()
                .events
                .push(egui::ViewportEvent::Close);
            let mut output =
                Context::default().run_ui(input, |ui| ProjectUi::handle_close(&mut st, ui.ctx()));
            output.textures_delta.clear();
            assert_eq!(
                matches!(st.project.confirmation, Some(ProjectAction::Close)),
                dirty
            );
            assert_eq!(
                output.viewport_output[&egui::ViewportId::ROOT]
                    .commands
                    .contains(&egui::ViewportCommand::CancelClose),
                dirty
            );
        }
    }

    #[test]
    fn unreadable_or_large_legacy_never_uses_in_place_save() -> std::io::Result<()> {
        use std::io::Write as _;
        let base = std::env::var_os("FLOWCUT_QA_DIR")
            .map_or_else(std::env::temp_dir, PathBuf::from)
            .join(format!("r9-legacy-save-{}", new_id()));
        std::fs::create_dir(&base)?;
        let file = base.join("старый большой.flowcut");
        let legacy = Document {
            schema_version: 5,
            name: "Legacy exact source".into(),
            ..Default::default()
        };
        project::write_json(&file, &legacy)?;
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&file)?;
            let spaces = [b' '; 64 * 1024];
            for _ in 0..513 {
                f.write_all(&spaces)?;
            }
        }
        let before = std::fs::read(&file)?;
        let ctx = Context::default();
        let mut st = UiState::new();
        st.project.data = base.clone();
        assert!(ProjectUi::perform(
            &mut st,
            &ctx,
            ProjectAction::OpenRecent(file.clone())
        ));
        assert!(st.project.opened_legacy);
        assert_eq!(st.doc.schema_version, freecut_core::SCHEMA_VERSION);
        assert!(ProjectUi::source_requires_new(&st));
        assert!(!ProjectUi::save_target(&mut st, &ctx, file.clone(), false));
        assert_eq!(std::fs::read(&file)?, before);
        let corrupted = base.join("внешне повреждённый.flowcut");
        std::fs::write(&corrupted, b"{broken")?;
        st.project.path = Some(corrupted);
        st.project.opened_legacy = false;
        assert!(ProjectUi::source_requires_new(&st));
        st.project.path = Some(base.join("отсутствующий.flowcut"));
        assert!(ProjectUi::source_requires_new(&st));
        Ok(())
    }

    #[test]
    fn discard_exit_starts_empty_and_keeps_saved_project_in_recents() -> std::io::Result<()> {
        let data = std::env::temp_dir().join(format!("flowcut-startup-test-{}", new_id()));
        let result = (|| {
            let path = data.join("saved.flowcut");
            let document = Document {
                name: "Saved project".into(),
                ..Document::default()
            };
            project::write_json(&path, &document)?;
            let mut st = UiState::new();
            st.project.data.clone_from(&data);
            st.project.remember(path.clone())?;
            st.doc = project::open(&path)?;
            assert_eq!(st.doc.name, "Saved project");
            st.doc.name = "Unsaved edit".into();
            st.dirty = true;
            project::write_json(
                &data.join("recovery.json"),
                &project::Recovery {
                    project_path: Some(path.clone()),
                    document: st.doc.clone(),
                },
            )?;

            ProjectUi::close(&mut st, &Context::default(), true);
            assert!(st.project.closing);
            let mut reopened = UiState::new();
            reopened.project.data.clone_from(&data);
            ProjectUi::restore(&mut reopened, &Context::default());
            assert!(reopened.doc.name.is_empty());
            assert!(reopened.project.path.is_none());
            assert_eq!(
                reopened.project.settings.recents,
                std::slice::from_ref(&path)
            );
            assert_eq!(project::open(&path)?.name, "Saved project");
            Ok(())
        })();
        let _ = std::fs::remove_file(data.join("saved.flowcut"));
        let _ = std::fs::remove_file(data.join("settings.json"));
        let _ = std::fs::remove_file(data.join("recovery.json"));
        let _ = std::fs::remove_dir(data);
        result
    }
}

#[derive(Clone)]
pub(crate) enum ProjectAction {
    Save,
    SaveAs,
    Open,
    OpenRecent(PathBuf),
    New,
    Close,
    Recovery,
    FindMedia,
}

enum ExportEvent {
    Progress(f64),
    TimingFallback,
    Missing(Vec<freecut_media::relink::Need>),
    Done(freecut_media::Result<Option<PathBuf>>),
}

struct ExportJob {
    rx: Receiver<ExportEvent>,
    cancel: Arc<AtomicBool>,
    started: Instant,
    progress: f64,
    timing_fallback: bool,
}

impl Drop for ExportJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

type RecentJob = crate::timing_ui::Job<Option<(PathBuf, Document, u32)>>;

pub(crate) struct ProjectUi {
    pub path: Option<PathBuf>,
    opened_legacy: bool,
    pub settings: Settings,
    pub action: Option<ProjectAction>,
    pub confirmation: Option<ProjectAction>,
    pub export_open: bool,
    pub completed: Option<PathBuf>,
    pub closing: bool,
    pub export_name: Option<String>,
    export: Option<ExportJob>,
    pub(crate) data: PathBuf,
    pub(crate) recovery: crate::recovery_ui::State,
    pub(crate) relink: crate::relink_ui::State,
    startup: Option<(u64, RecentJob)>,
}

impl Default for ProjectUi {
    fn default() -> Self {
        Self {
            path: None,
            opened_legacy: false,
            settings: Settings::default(),
            action: None,
            confirmation: None,
            export_open: false,
            completed: None,
            closing: false,
            export_name: None,
            export: None,
            data: project::data_dir(),
            recovery: Default::default(),
            relink: Default::default(),
            startup: None,
        }
    }
}

impl ProjectUi {
    pub fn restore(st: &mut UiState, ctx: &Context) {
        let project = &mut st.project;
        project.settings =
            project::read_json_limit(&project.data.join("settings.json"), 128 * 1024)
                .unwrap_or_default();
        project.recovery.ask_scan(&project.data, ctx, true);
        if !project.settings.start_empty && !project.settings.recents.is_empty() {
            let recents: Vec<_> = project.settings.recents.iter().take(12).cloned().collect();
            let rev = st.edit_revision;
            if let Ok(job) = crate::timing_ui::Job::start(ctx, "flowcut_recent", move |cancel| {
                recents
                    .into_iter()
                    .take_while(|_| !cancel.load(Ordering::Relaxed))
                    .find_map(|p| {
                        project::open_limit_with_schema(&p, 32 * 1024 * 1024)
                            .ok()
                            .map(|(d, schema)| (p, d, schema))
                    })
            }) {
                project.startup = Some((rev, job));
            }
        }
    }

    fn pulse_recent(st: &mut UiState) -> bool {
        if st.project.recovery.open {
            return false;
        }
        let Some((rev, job)) = &st.project.startup else {
            return false;
        };
        match job.rx.try_recv() {
            Ok(Some((path, doc, schema)))
                if *rev == st.edit_revision
                    && !st.dirty
                    && st.project.path.is_none()
                    && !st.project.recovery.open
                    && st.project.action.is_none() =>
            {
                st.project.startup = None;
                st.replace_document(doc);
                st.project.path = Some(path);
                st.project.opened_legacy = schema < freecut_core::SCHEMA_VERSION;
                true
            }
            Err(TryRecvError::Empty) => false,
            _ => {
                st.project.startup = None;
                false
            }
        }
    }

    fn save_settings(&self) -> std::io::Result<()> {
        project::write_json(&self.data.join("settings.json"), &self.settings)
    }

    fn rotate_draft(st: &mut UiState, saved: bool, ctx: &Context) {
        st.project.recovery.rotate(&st.project.data, saved, ctx);
    }

    fn remember(&mut self, path: PathBuf) -> std::io::Result<()> {
        self.path = Some(path.clone());
        self.settings.recents.retain(|recent| recent != &path);
        self.settings.recents.insert(0, path);
        self.settings.recents.truncate(12);
        self.save_settings()
    }

    pub fn handle_close(st: &mut UiState, ctx: &Context) {
        if !ctx.input(|i| i.viewport().close_requested()) {
            return;
        }
        if st.project.closing {
            if st.project.export.is_some() || st.project.recovery.close_pending() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
            return;
        }
        if !st.apply_pending_text() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            return;
        }
        if st.dirty {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            st.project.confirmation = Some(ProjectAction::Close);
            st.playing = false;
            ctx.request_repaint();
        } else if st.project.export.is_some() || st.project.recovery.close_pending() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            Self::close(st, ctx, st.project.settings.start_empty);
        }
    }

    pub fn tick(st: &mut UiState, ctx: &Context) -> bool {
        let mut replaced = crate::recovery_ui::pulse(st, ctx);
        replaced |= Self::pulse_recent(st);
        if let Some(action) = st.project.action.take() {
            match action {
                ProjectAction::Recovery => {
                    st.project.recovery.ask_scan(&st.project.data, ctx, false)
                }
                ProjectAction::FindMedia => st.project.relink.open = true,
                action if st.apply_pending_text() => match action {
                    ProjectAction::Save => {
                        Self::save(st, ctx, false);
                    }
                    ProjectAction::SaveAs => {
                        Self::save(st, ctx, true);
                    }
                    _ if st.dirty => st.project.confirmation = Some(action),
                    _ => replaced |= Self::perform(st, ctx, action),
                },
                _ => {}
            }
        }
        crate::relink_ui::pulse(st, ctx);
        Self::poll_export(st);
        if st.project.closing && st.project.export.is_none() && !st.project.recovery.close_pending()
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        replaced
    }

    fn source_requires_new(st: &UiState) -> bool {
        st.project.opened_legacy
            || st.project.path.as_deref().is_some_and(|path| {
                project::read_json_limit::<Document>(path, 32 * 1024 * 1024)
                    .map_or(true, |d| d.schema_version != freecut_core::SCHEMA_VERSION)
            })
    }

    fn save(st: &mut UiState, ctx: &Context, as_copy: bool) -> bool {
        crate::color_ui::commit(st);
        if !st.apply_pending_text() {
            return false;
        }
        st.playing = false;
        st.sync_video_sound();
        let recovered = st.project.recovery.origin.is_some();
        let legacy = Self::source_requires_new(st);
        let name = if recovered {
            format!("{} (восстановлено).flowcut", st.doc.display_name())
        } else if legacy {
            format!("{} (R9).flowcut", st.doc.display_name())
        } else {
            format!("{}.flowcut", st.doc.display_name())
        };
        let on_disk = if recovered || as_copy || legacy {
            None
        } else {
            st.project.path.clone()
        };
        let path = on_disk.or_else(|| {
            rfd::FileDialog::new()
                .add_filter("Проект FlowCut", &["flowcut"])
                .set_file_name(name)
                .save_file()
                .map(|x| {
                    if x.extension().is_none() {
                        x.with_extension("flowcut")
                    } else {
                        x
                    }
                })
        });
        let Some(path) = path else {
            return false;
        };
        Self::save_target(st, ctx, path, legacy || recovered)
    }

    /// Actual manual-save seam, also used by synthetic app tests without a desktop dialog.
    pub(crate) fn save_target(
        st: &mut UiState,
        ctx: &Context,
        path: PathBuf,
        force_new: bool,
    ) -> bool {
        let must_create =
            force_new || st.project.opened_legacy || st.project.recovery.origin.is_some();
        let mut doc = st.doc.clone();
        if doc.name.trim().is_empty() {
            doc.name = path
                .file_stem()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        }
        let result = project::validate(&doc).and_then(|()| {
            if must_create {
                project::write_new(&path, &doc)
            } else {
                project::write_json(&path, &doc)
            }
        });
        match result {
            Ok(()) => {
                st.doc.name = doc.name;
                st.project.opened_legacy = false;
                st.dirty = false;
                Self::rotate_draft(st, true, ctx);
                st.project.completed = Some(path.clone());
                st.notice = Some("Проект сохранён".into());
                if let Err(error) = st.project.remember(path) {
                    st.notice = Some(format!("Проект сохранён. Настройки: {error}"));
                }
                true
            }
            Err(e) => {
                st.notice = Some(if must_create {
                    format!(
                        "Копия не сохранена: нужно новое имя на диске с поддержкой файловых ссылок. Черновик не удалён. {e}"
                    )
                } else {
                    format!("Не удалось сохранить проект: {e}")
                });
                false
            }
        }
    }

    fn perform(st: &mut UiState, ctx: &Context, action: ProjectAction) -> bool {
        let path = match action {
            ProjectAction::Open => {
                let Some(path) = rfd::FileDialog::new()
                    .add_filter("Проект FlowCut", &["flowcut", "freecut"])
                    .pick_file()
                else {
                    return false;
                };
                Some(path)
            }
            ProjectAction::OpenRecent(path) => Some(path),
            ProjectAction::New => None,
            ProjectAction::Close => {
                Self::close(st, ctx, false);
                return false;
            }
            ProjectAction::Save
            | ProjectAction::SaveAs
            | ProjectAction::Recovery
            | ProjectAction::FindMedia => return false,
        };
        let (doc, schema) = match path.as_deref().map(project::open_with_schema).transpose() {
            Ok(doc) => doc.unwrap_or((Document::default(), freecut_core::SCHEMA_VERSION)),
            Err(error) => {
                st.notice = Some(format!("Не удалось открыть проект: {error}"));
                return false;
            }
        };
        Self::rotate_draft(st, false, ctx);
        st.project.startup = None;
        st.project.relink = Default::default();
        st.replace_document(doc);
        st.project.opened_legacy = schema < freecut_core::SCHEMA_VERSION;
        st.project.path = None;
        if let Some(path) = path
            && let Err(error) = st.project.remember(path)
        {
            st.notice = Some(format!("Настройки: {error}"));
        }
        true
    }

    fn close(st: &mut UiState, ctx: &Context, start_empty: bool) {
        let previous = st.project.settings.start_empty;
        st.project.settings.start_empty = start_empty;
        if previous != start_empty
            && let Err(error) = st.project.save_settings()
        {
            st.project.settings.start_empty = previous;
            st.notice = Some(format!("Не удалось сохранить настройки запуска: {error}"));
            return;
        }
        Self::rotate_draft(st, false, ctx);
        st.project.closing = true;
        if let Some(export) = &st.project.export {
            export.cancel.store(true, Ordering::Relaxed);
            st.notice = Some("Останавливаем экспорт перед закрытием…".into());
        } else if !st.project.recovery.close_pending() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    pub fn confirmation(ui: &mut Ui, st: &mut UiState) -> bool {
        let Some(action) = st.project.confirmation.take() else {
            return false;
        };
        let mut replaced = false;
        let mut keep = true;
        let closing = matches!(action, ProjectAction::Close);
        let dialog =
            egui::Modal::new(egui::Id::unique("project_confirmation")).show(ui.ctx(), |ui| {
                ui.heading(if closing {
                    "Закрыть FlowCut?"
                } else {
                    "Сохранить проект?"
                });
                ui.label(if st.dirty {
                    "В проекте есть несохранённые изменения."
                } else if st.project.export.is_some() {
                    "Экспорт ещё выполняется."
                } else {
                    "Проект можно сохранить перед выходом."
                });
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .button(if closing {
                            "Сохранить и выйти"
                        } else {
                            "Сохранить и продолжить"
                        })
                        .clicked()
                        && Self::save(st, ui.ctx(), false)
                    {
                        replaced = Self::perform(st, ui.ctx(), action.clone());
                        keep = closing && !st.project.closing;
                    }
                    if ui
                        .button(if closing {
                            "Выйти без сохранения"
                        } else {
                            "Продолжить без сохранения"
                        })
                        .clicked()
                    {
                        if closing {
                            Self::close(st, ui.ctx(), true);
                            keep = !st.project.closing;
                        } else {
                            replaced = Self::perform(st, ui.ctx(), action.clone());
                            keep = false;
                        }
                    }
                    if ui
                        .button(if closing {
                            "Отменить выход"
                        } else {
                            "Отмена"
                        })
                        .clicked()
                    {
                        keep = false;
                    }
                });
            });
        if keep && !dialog.should_close() {
            st.project.confirmation = Some(action);
        }
        replaced
    }

    pub fn show_export(ui: &mut Ui, st: &mut UiState) {
        egui::Panel::right("export_panel")
            .default_size(300.0)
            .min_size(240.0)
            .frame(egui::Frame::new().fill(Palette::PANEL).inner_margin(12))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(crate::theme::section_title("Экспорт MP4"));
                    if ui.small_button("Закрыть").clicked() {
                        st.project.export_open = false;
                    }
                });
                ui.separator();
                if let Some(job) = &st.project.export {
                    ui.add(egui::ProgressBar::new(job.progress as f32).show_percentage());
                    if job.progress > 0.01 {
                        let remaining = job.started.elapsed().as_secs_f64() * (1.0 - job.progress)
                            / job.progress;
                        ui.label(format!("Осталось примерно {:.0} с", remaining));
                    }
                    if ui
                        .add_enabled(
                            !job.cancel.load(Ordering::Relaxed),
                            egui::Button::new("Отменить экспорт"),
                        )
                        .clicked()
                    {
                        job.cancel.store(true, Ordering::Relaxed);
                    }
                    return;
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    let start = ui
                        .add_enabled(st.duration() > 0., egui::Button::new("Экспортировать"))
                        .clicked();
                    ui.separator();
                    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.label("Имя файла");
                                let name = st
                                    .project
                                    .export_name
                                    .get_or_insert_with(|| st.doc.display_name());
                                ui.add(
                                    egui::TextEdit::singleline(name).desired_width(f32::INFINITY),
                                );
                                ui.label(
                                    egui::RichText::new(
                                        "Расширение .mp4 добавляется автоматически",
                                    )
                                    .small(),
                                );
                                let before = st.project.settings.export;
                                export_settings(ui, &mut st.project.settings.export);
                                let [w, h] = st
                                    .doc
                                    .timeline
                                    .canvas
                                    .dimensions(st.project.settings.export.height);
                                ui.label(format!(
                                    "Холст {}  ·  {w} × {h}",
                                    st.doc.timeline.canvas.label()
                                ));
                                let mut persist = before != st.project.settings.export;
                                ui.separator();
                                if let Some(path) = &st.project.settings.export_dir {
                                    ui.label(path.display().to_string());
                                }
                                if ui.button("Выбрать папку").clicked() {
                                    persist |= Self::choose_export_dir(st);
                                }
                                if persist {
                                    Self::persist_settings(st);
                                }
                            })
                    });
                    if start {
                        Self::start_export(st, ui.ctx());
                    }
                });
            });
    }

    fn choose_export_dir(st: &mut UiState) -> bool {
        let mut dialog = rfd::FileDialog::new();
        if let Some(path) = &st.project.settings.export_dir {
            dialog = dialog.set_directory(path);
        }
        if let Some(path) = dialog.pick_folder() {
            st.project.settings.export_dir = Some(path);
            true
        } else {
            false
        }
    }

    fn persist_settings(st: &mut UiState) {
        if let Err(error) = st.project.save_settings() {
            st.notice = Some(format!("Не удалось сохранить настройки: {error}"));
        }
    }

    fn start_export(st: &mut UiState, ctx: &Context) {
        crate::color_ui::commit(st);
        if !st.apply_pending_text() {
            return;
        }
        st.playing = false;
        let raw_name = st.project.export_name.as_deref().unwrap_or("").trim();
        let name = if raw_name.len() >= 4
            && raw_name
                .get(raw_name.len() - 4..)
                .is_some_and(|suffix| suffix.eq_ignore_ascii_case(".mp4"))
        {
            raw_name[..raw_name.len() - 4].trim()
        } else {
            raw_name
        };
        if name.is_empty()
            || name.ends_with('.')
            || name
                .chars()
                .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
        {
            st.notice = Some("Введите имя файла без символов \\ / : * ? \" < > |".into());
            return;
        }
        let name = name.to_owned();
        if st
            .project
            .settings
            .export_dir
            .as_ref()
            .is_none_or(|dir| !dir.is_dir())
            && !Self::choose_export_dir(st)
        {
            return;
        }
        let Some(dir) = st.project.settings.export_dir.clone() else {
            return;
        };
        Self::persist_settings(st);
        let doc = st.doc.clone();
        let settings = st.project.settings.export;
        let cancel = Arc::new(AtomicBool::new(false));
        let signal = Arc::clone(&cancel);
        let (tx, rx) = std::sync::mpsc::channel();
        let repaint = ctx.clone();
        match std::thread::Builder::new()
            .name("flowcut_export".into())
            .spawn(move || {
                let absent = freecut_media::relink::export_missing(&doc, &signal);
                if !absent.is_empty() {
                    let _ = tx.send(ExportEvent::Missing(absent));
                    repaint.request_repaint();
                    return;
                }
                let result = freecut_media::export::render_named_report(
                    &doc,
                    &dir,
                    &name,
                    settings,
                    &signal,
                    |progress| {
                        let _ = tx.send(ExportEvent::Progress(progress));
                        repaint.request_repaint();
                    },
                    |_| {
                        let _ = tx.send(ExportEvent::TimingFallback);
                        repaint.request_repaint();
                    },
                );
                let _ = tx.send(ExportEvent::Done(result));
                repaint.request_repaint();
            }) {
            Ok(_) => {
                st.project.export = Some(ExportJob {
                    rx,
                    cancel,
                    started: Instant::now(),
                    progress: 0.0,
                    timing_fallback: false,
                });
                st.project.completed = None;
                st.notice = None;
            }
            Err(error) => st.notice = Some(error.to_string()),
        }
    }

    fn poll_export(st: &mut UiState) {
        let Some(job) = &mut st.project.export else {
            return;
        };
        loop {
            let notice = match job.rx.try_recv() {
                Ok(ExportEvent::Progress(progress)) => {
                    if progress < job.progress {
                        job.started = Instant::now();
                    }
                    job.progress = progress;
                    continue;
                }
                Ok(ExportEvent::Missing(rows)) => {
                    st.project.relink.force_missing(rows);
                    "Экспорт не начат: отсутствуют используемые исходники. Найдите их в списке."
                        .into()
                }
                Ok(ExportEvent::TimingFallback) => {
                    job.timing_fallback = true;
                    continue;
                }
                Ok(ExportEvent::Done(Ok(Some(path)))) => {
                    st.project.completed = Some(path);
                    if job.timing_fallback {
                        "Экспорт готов. Для части исходников использована приблизительная синхронизация кадров.".into()
                    } else {
                        "Экспорт готов".into()
                    }
                }
                Ok(ExportEvent::Done(Ok(None))) => "Экспорт отменён".into(),
                Ok(ExportEvent::Done(Err(error))) => format!("Ошибка экспорта: {error}"),
                Err(TryRecvError::Disconnected) => "Экспорт неожиданно завершился".into(),
                Err(TryRecvError::Empty) => return,
            };
            st.notice = Some(notice);
            st.project.export = None;
            break;
        }
    }
}

fn export_settings(ui: &mut Ui, settings: &mut ExportSettings) {
    egui::ComboBox::from_label("Разрешение")
        .selected_text(format!("{}p", settings.height))
        .show_ui(ui, |ui| {
            for height in [720, 1080, 1440, 2160] {
                ui.selectable_value(&mut settings.height, height, format!("{height}p"));
            }
        });
    egui::ComboBox::from_label("Кадров в секунду")
        .selected_text(settings.fps.to_string())
        .show_ui(ui, |ui| {
            for fps in [24, 25, 30, 50, 60] {
                ui.selectable_value(&mut settings.fps, fps, fps.to_string());
            }
        });
    egui::ComboBox::from_label("Кодек")
        .selected_text(if settings.hevc { "H.265" } else { "H.264" })
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut settings.hevc, false, "H.264");
            ui.selectable_value(&mut settings.hevc, true, "H.265");
        });
    let labels = ["Низкое", "Среднее", "Высокое"];
    if let Some(kbps) = &mut settings.bitrate_kbps {
        ui.add(
            egui::DragValue::new(kbps)
                .range(500..=100_000)
                .suffix(" кбит/с"),
        );
        if ui.button("Пресет качества").clicked() {
            settings.bitrate_kbps = None;
        }
    } else {
        egui::ComboBox::from_label("Качество")
            .selected_text(labels[usize::from(settings.quality.min(2))])
            .show_ui(ui, |ui| {
                for (quality, label) in labels.into_iter().enumerate() {
                    ui.selectable_value(&mut settings.quality, quality as u8, label);
                }
            });
        if ui.button("Задать битрейт").clicked() {
            settings.bitrate_kbps = Some(8_000);
        }
    }
}

pub(crate) fn reveal(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut command = std::process::Command::new("explorer.exe");
        command
            .raw_arg(format!("/select,\"{}\"", path.display()))
            .spawn()?;
    }
    #[cfg(target_os = "macos")]
    std::process::Command::new("open")
        .arg("-R")
        .arg(path)
        .spawn()?;
    #[cfg(all(not(windows), not(target_os = "macos")))]
    if let Some(dir) = path.parent() {
        std::process::Command::new("xdg-open").arg(dir).spawn()?;
    }
    Ok(())
}
