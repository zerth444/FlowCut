//! Explicit relink: an editable proposal, not a scan that swaps paths in the background.
use crate::{app::UiState, theme::Palette, timing_ui::Job};
use egui::{Context, Ui};
use freecut_core::{Asset, Id};
use freecut_media::relink::{self, Missing, Need, Plan, Proposal};
use std::{
    collections::HashSet,
    path::PathBuf,
    sync::mpsc::TryRecvError,
    time::{Duration, Instant},
};
const REFRESH: Duration = Duration::from_secs(6);
#[derive(Default)]
pub(crate) struct State {
    pub open: bool,
    pub missing: Missing,
    pending: Option<Pending>,
    scan: Option<(u64, Job<Missing>)>,
    scanned: Option<u64>,
    stamped: Option<Instant>,
    pub note: Option<String>,
    plan: Option<(u64, Plan)>,
}
enum Event {
    Plan(Plan),
    Verified(Vec<Asset>),
}
struct Pending {
    revision: u64,
    job: Job<Result<Event, String>>,
}

impl State {
    pub fn force_missing(&mut self, rows: Vec<Need>) {
        self.missing = Missing {
            checked: rows.len(),
            rows,
            limited: false,
        };
        self.stamped = None;
        self.open = true;
    }
    fn clear_plan(&mut self) {
        self.pending = None;
        self.plan = None;
    }
}

pub(crate) fn pulse(st: &mut UiState, ctx: &Context) {
    let rev = st.edit_revision;
    if let Some((stamp, job)) = &st.project.relink.scan {
        match job.rx.try_recv() {
            Ok(m) => {
                if *stamp == rev {
                    st.project.relink.missing = m;
                    st.project.relink.scanned = Some(*stamp);
                }
                st.project.relink.scan = None;
                st.project.relink.stamped = Some(Instant::now());
            }
            Err(TryRecvError::Disconnected) => st.project.relink.scan = None,
            Err(TryRecvError::Empty) => {}
        }
    }
    if st.doc.assets.is_empty() {
        st.project.relink.missing = Missing::default();
    } else if st.project.relink.scan.is_none()
        && st.project.relink.stamped.is_none_or(|last| {
            last.elapsed() >= REFRESH
                || st.project.relink.scanned != Some(rev)
                    && last.elapsed() >= Duration::from_millis(900)
        })
    {
        let input = relink::needs(&st.doc);
        match Job::start(ctx, "flowcut_missing_media", move |cancel| {
            relink::missing_assets(input, cancel)
        }) {
            Ok(job) => st.project.relink.scan = Some((rev, job)),
            Err(e) => st.project.relink.note = Some(e.to_string()),
        }
        st.project.relink.stamped = Some(Instant::now());
    }
    if !st.doc.assets.is_empty() {
        ctx.request_repaint_after(REFRESH);
    }
    let event = st.project.relink.pending.as_ref().and_then(|p| {
        if rev != p.revision {
            return Some(Err("Проект изменился, повторите проверку.".to_owned()));
        }
        match p.job.rx.try_recv() {
            Ok(event) => Some(event),
            Err(TryRecvError::Disconnected) => Some(Err("Проверка прервана.".into())),
            Err(TryRecvError::Empty) => None,
        }
    });
    if let Some(event) = event {
        st.project.relink.pending = None;
        match event {
            Err(e) => st.project.relink.note = Some(e),
            Ok(Event::Plan(plan)) => {
                st.project.relink.plan = Some((rev, plan));
                st.project.relink.note = None;
            }
            Ok(Event::Verified(items)) => {
                let count = items.len();
                if st.apply_relinked_media(rev, items) {
                    st.project.relink.plan = None;
                    st.project.relink.stamped = None;
                    st.project.relink.note =
                        Some(format!("Связано: {count}. Ctrl+Z отменяет весь пакет."));
                    st.notice = st.project.relink.note.clone();
                } else {
                    st.project.relink.note = Some(
                        "Ничего не заменено. Проверьте выбранные файлы и завершите текущую правку."
                            .into(),
                    );
                }
            }
        }
    }
}
fn start(
    st: &mut UiState,
    ctx: &Context,
    name: &str,
    task: impl FnOnce(&std::sync::atomic::AtomicBool) -> Result<Event, String> + Send + 'static,
) {
    if st.project.relink.pending.is_some() {
        return;
    }
    match Job::start(ctx, name, task) {
        Ok(job) => {
            st.project.relink.pending = Some(Pending {
                revision: st.edit_revision,
                job,
            });
            st.project.relink.note = None;
        }
        Err(e) => st.project.relink.note = Some(e.to_string()),
    }
}
pub(crate) fn offer_folder(st: &mut UiState, ctx: &Context, path: PathBuf) {
    let ids: HashSet<_> = st
        .project
        .relink
        .missing
        .rows
        .iter()
        .map(|n| n.expected.id)
        .collect();
    let needs = relink::needs(&st.doc)
        .into_iter()
        .filter(|n| ids.contains(&n.expected.id))
        .collect();
    st.project.relink.plan = None;
    start(st, ctx, "flowcut_relink_folder", move |cancel| {
        relink::folder(&path, needs, cancel)
            .map(Event::Plan)
            .map_err(|e| e.to_string())
    });
}
fn offer_manual(st: &mut UiState, ctx: &Context, id: Id, path: PathBuf) {
    let Some(need) = relink::needs(&st.doc)
        .into_iter()
        .find(|n| n.expected.id == id)
    else {
        return;
    };
    st.project.relink.plan = None;
    start(st, ctx, "flowcut_relink_file", move |cancel| {
        Ok(Event::Plan(Plan {
            rows: vec![relink::manual(need, path, cancel)],
            limited: false,
        }))
    });
}
pub(crate) fn confirm_plan(st: &mut UiState, ctx: &Context, only: Option<Id>) {
    let Some((rev, plan)) = &st.project.relink.plan else {
        return;
    };
    if *rev != st.edit_revision {
        st.project.relink.note =
            Some("Проект изменился, сначала перепроверьте предложения.".into());
        return;
    }
    let rows: Vec<Proposal> = plan
        .rows
        .iter()
        .filter(|row| {
            row.replacement.is_some() && only.is_none_or(|id| id == row.source.expected.id)
        })
        .cloned()
        .collect();
    if rows.is_empty() {
        return;
    }
    start(st, ctx, "flowcut_relink_confirm", move |cancel| {
        relink::verify(rows, cancel)
            .map(Event::Verified)
            .map_err(|e| e.to_string())
    });
}
enum Action {
    Folder,
    File(Id),
    Apply(Option<Id>),
    Clear,
    Refresh,
    Close,
}
pub(crate) fn dialog(ui: &mut Ui, st: &mut UiState) {
    if !st.project.relink.open {
        return;
    }
    let mut action = None;
    let state = &st.project.relink;
    let busy = state.pending.is_some();
    let modal=egui::Modal::new(egui::Id::unique("r9_relink")).show(ui.ctx(),|ui|{
        ui.set_width(530.);
        ui.heading(crate::theme::section_title("Найти исходники"));
        ui.label("Проверяем только выбранную папку, без вложенных папок. Ни один файл не заменяется без подтверждения.");
        if let Some(note)=&state.note{ui.label(note);}
        if state.missing.limited{ui.label("Список ограничен. Перед экспортом активные исходники проверяются заново.");}
        let missing=state.missing.rows.len();
        ui.horizontal_wrapped(|ui|{
            if ui.add_enabled(!busy&&missing>0,egui::Button::new("Выбрать папку…")).clicked(){action=Some(Action::Folder);}
            if ui.add_enabled(!busy,egui::Button::new("Обновить список")).clicked(){action=Some(Action::Refresh);}
            if busy{
                ui.spinner();
                ui.label("Проверяем пути и заголовки…");
                if ui.button("Отменить проверку").clicked(){action=Some(Action::Clear);}
            }
        });
        if !busy&&missing==0{ui.label("Не найдено отсутствующих исходников.");}
        egui::ScrollArea::vertical().max_height(305.).show(ui,|ui|{
            for row in &state.missing.rows{
                let id=row.expected.id;
                ui.push_id(id,|ui|{
                    ui.separator();
                    ui.label(crate::theme::section_title(&row.expected.display_name));
                    ui.label(if row.used{"На таймлайне · отсутствует"}else{"Не участвует в экспорте · отсутствует"});
                    ui.add(egui::Label::new(row.expected.path.display().to_string()).truncate())
                        .on_hover_text(row.expected.path.display().to_string());
                    if let Some(p)=state.plan.as_ref().and_then(|(_,p)|p.rows.iter().find(|p|p.source.expected.id==id)){
                        if let Some(path)=&p.path{
                            let label=format!("→ {}",path.display());
                            ui.add(egui::Label::new(&label).truncate()).on_hover_text(&label);
                        }
                        ui.label(egui::RichText::new(&p.detail).color(if p.replacement.is_some(){Palette::TEXT_DIM}else{Palette::WARNING}));
                        if ui.add_enabled(!busy&&p.replacement.is_some(),egui::Button::new("Применить этот путь")).clicked(){action=Some(Action::Apply(Some(id)));}
                    }
                    if ui.add_enabled(!busy,egui::Button::new("Выбрать файл вручную…")).clicked(){action=Some(Action::File(id));}
                });
            }
        });
        ui.horizontal_wrapped(|ui|{
            if state.plan.is_some(){
                let n=state.plan.as_ref().map_or(0,|(_,p)|p.rows.iter().filter(|r|r.replacement.is_some()).count());
                if ui.add_enabled(!busy&&n>0,egui::Button::new(format!("Применить совместимые ({n})"))).clicked(){action=Some(Action::Apply(None));}
                if ui.add_enabled(!busy,egui::Button::new("Отменить предложения")).clicked(){action=Some(Action::Clear);}
            }
            if ui.button("Закрыть поиск").clicked(){action=Some(Action::Close);}
        });
    });
    if modal.should_close() {
        action = Some(Action::Close);
    }
    match action {
        Some(Action::Folder) => {
            if let Some(path) = rfd::FileDialog::new().pick_folder() {
                offer_folder(st, ui.ctx(), path);
            }
        }
        Some(Action::File(id)) => {
            if let Some(path) = rfd::FileDialog::new().pick_file() {
                offer_manual(st, ui.ctx(), id, path);
            }
        }
        Some(Action::Apply(id)) => confirm_plan(st, ui.ctx(), id),
        Some(Action::Clear) => st.project.relink.clear_plan(),
        Some(Action::Refresh) => {
            st.project.relink.stamped = None;
            ui.ctx().request_repaint();
        }
        Some(Action::Close) => {
            st.project.relink.open = false;
            st.project.relink.clear_plan();
        }
        None => {}
    }
}

#[cfg(test)]
#[path = "relink_timing.rs"]
mod tests;
