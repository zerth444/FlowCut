//! R9 recovery jobs: bounded/coalesced writer, no file IO on the egui frame.
use crate::{app::UiState, timing_ui::Job};
use egui::{Context, Ui};
use freecut_core::{
    Document, Id,
    drafts::{Catalog, Journal, Snapshot, Writer},
    new_id,
};
use std::{
    collections::{HashSet, VecDeque},
    io,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, mpsc},
    time::{Duration, Instant},
};

const QUIET: Duration = Duration::from_millis(1800);
const DEADLINE: Duration = Duration::from_secs(8);
const RETRY: Duration = Duration::from_secs(4);
#[derive(Debug)]
struct Write {
    session: Id,
    revision: u64,
    original: Option<PathBuf>,
    document: Document,
}
#[derive(Default)]
struct Queue {
    next: Option<Write>,
    retire: VecDeque<Id>,
    closed: bool,
}
struct Bus {
    queue: Mutex<Queue>,
    wake: Condvar,
}
enum Notice {
    Saved(Id, u64, io::Result<u64>),
    Retired(Id, io::Result<()>),
}
struct Worker {
    bus: Arc<Bus>,
    rx: mpsc::Receiver<Notice>,
}
impl Worker {
    fn start(profile: &Path, ctx: &Context) -> io::Result<Self> {
        let journal = Journal::new(profile);
        let bus = Arc::new(Bus {
            queue: Mutex::new(Queue::default()),
            wake: Condvar::new(),
        });
        let shared = bus.clone();
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::Builder::new()
            .name("flowcut_checkpoint".into())
            .spawn(move || {
                let mut writer: Option<Writer> = None;
                loop {
                    let command = {
                        let Ok(mut queue) = shared.queue.lock() else {
                            break;
                        };
                        while queue.retire.is_empty() && queue.next.is_none() && !queue.closed {
                            match shared.wake.wait(queue) {
                                Ok(q) => queue = q,
                                Err(_) => return,
                            }
                        }
                        if let Some(id) = queue.retire.pop_front() {
                            Some(Err(id))
                        } else if queue.closed {
                            None
                        } else {
                            queue.next.take().map(Ok)
                        }
                    };
                    let Some(command) = command else {
                        break;
                    };
                    let result = match command {
                        Ok(write) => {
                            let id = write.session;
                            let task = (|| {
                                if writer.as_ref().is_none_or(|w| w.id() != id) {
                                    writer = None;
                                    writer = Some(journal.writer(id)?);
                                }
                                writer
                                    .as_mut()
                                    .ok_or_else(|| io::Error::other("Черновик недоступен"))?
                                    .checkpoint(
                                        write.revision,
                                        write.original.as_deref(),
                                        &write.document,
                                    )
                            })();
                            Notice::Saved(id, write.revision, task)
                        }
                        Err(id) => {
                            let task = if writer.as_ref().is_some_and(|w| w.id() == id) {
                                writer.take().map_or(Ok(()), Writer::retire)
                            } else {
                                journal.discard(id)
                            };
                            Notice::Retired(id, task)
                        }
                    };
                    if tx.send(result).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
            })?;
        Ok(Self { bus, rx })
    }
    fn write(&self, write: Write) -> bool {
        if let Ok(mut q) = self.bus.queue.lock()
            && !q.closed
        {
            q.next = Some(write);
            self.bus.wake.notify_one();
            return true;
        }
        false
    }
    fn retire(&self, id: Id) -> bool {
        if let Ok(mut q) = self.bus.queue.lock()
            && !q.closed
            && q.retire.len() < 32
        {
            if q.next.as_ref().is_some_and(|p| p.session == id) {
                q.next = None;
            }
            if !q.retire.contains(&id) {
                q.retire.push_back(id);
            }
            self.bus.wake.notify_one();
            return true;
        }
        false
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        if let Ok(mut q) = self.bus.queue.lock() {
            q.closed = true;
            q.next = None;
            self.bus.wake.notify_one();
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Origin {
    pub id: Id,
    pub path: Option<PathBuf>,
}
type Answer<T> = Result<T, String>;
enum Request {
    Open(Id, u64),
    Discard(Id),
}
enum Reply {
    Open(Box<Snapshot>, bool),
    Discard,
}
pub(crate) struct State {
    session: Id,
    caught: Option<(u64, Instant, Instant)>,
    offered: Option<u64>,
    acked: Option<u64>,
    retry: Option<Instant>,
    owned: bool,
    worker: Option<Worker>,
    waiting: HashSet<Id>,
    pub origin: Option<Origin>,
    pub open: bool,
    pub note: Option<String>,
    catalog: Option<Catalog>,
    scan: Option<Job<Answer<Catalog>>>,
    action: Option<(Request, Job<Answer<Reply>>)>,
    confirm: Option<Id>,
    pub loading: bool,
    startup: bool,
}
impl Default for State {
    fn default() -> Self {
        Self {
            session: new_id(),
            caught: None,
            offered: None,
            acked: None,
            retry: None,
            owned: false,
            worker: None,
            waiting: HashSet::new(),
            origin: None,
            open: false,
            note: None,
            catalog: None,
            scan: None,
            action: None,
            confirm: None,
            loading: false,
            startup: false,
        }
    }
}
struct Edit<'a> {
    document: &'a Document,
    path: Option<&'a Path>,
    revision: u64,
    active: bool,
    editing: bool,
}

impl State {
    fn worker(&mut self, profile: &Path, ctx: &Context) -> io::Result<&Worker> {
        if self.worker.is_none() {
            self.worker = Some(Worker::start(profile, ctx)?);
        }
        self.worker
            .as_ref()
            .ok_or_else(|| io::Error::other("Черновик недоступен"))
    }
    pub fn ask_scan(&mut self, profile: &Path, ctx: &Context, automatic: bool) {
        if !automatic {
            self.open = true;
            self.startup = false;
        }
        if self.scan.is_some() {
            return;
        }
        let j = Journal::new(profile);
        self.startup = automatic;
        match Job::start(ctx, "flowcut_catalog", move |_| {
            j.scan().map_err(|e| e.to_string())
        }) {
            Ok(job) => {
                self.scan = Some(job);
                self.loading = true;
            }
            Err(e) => self.note = Some(format!("Список черновиков: {e}")),
        }
    }
    pub fn close_pending(&self) -> bool {
        !self.waiting.is_empty()
    }
    fn retire(&mut self, profile: &Path, id: Id, ctx: &Context) {
        if self.waiting.contains(&id) {
            return;
        }
        match self.worker(profile, ctx) {
            Ok(w) if w.retire(id) => {
                self.waiting.insert(id);
            }
            _ => self.note = Some("Проект сохранён, но черновик пока не убран.".into()),
        }
    }
    /// Successful save can retire the one abandoned draft it explicitly restored.
    /// Cancelled / failed saves never call this function.
    pub fn rotate(&mut self, profile: &Path, saved: bool, ctx: &Context) {
        if self.owned {
            self.retire(profile, self.session, ctx);
        }
        if let Some(old) = self.origin.take()
            && saved
        {
            self.retire(profile, old.id, ctx);
        }
        self.session = new_id();
        self.caught = None;
        self.offered = None;
        self.acked = None;
        self.retry = None;
        self.owned = false;
    }
    fn poll_worker(&mut self, ctx: &Context) {
        while let Some(outcome) = self.worker.as_ref().map(|w| w.rx.try_recv()) {
            let n = match outcome {
                Ok(n) => n,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.waiting.clear();
                    self.worker = None;
                    self.offered = None;
                    self.note =
                        Some("Модуль черновиков остановился; их очистка не подтверждена.".into());
                    self.retry = Some(Instant::now() + RETRY);
                    break;
                }
            };
            match n {
                Notice::Saved(id, rev, Ok(_)) if id == self.session => {
                    self.acked = Some(rev);
                    self.note = None;
                }
                Notice::Saved(id, rev, Err(e)) if id == self.session => {
                    if self.offered == Some(rev) {
                        self.offered = None;
                    }
                    self.retry = Some(Instant::now() + RETRY);
                    self.note = Some(format!("Черновик не записан: {e}"));
                }
                Notice::Retired(id, result) => {
                    self.waiting.remove(&id);
                    if let Err(e) = result {
                        self.note = Some(format!("Черновик не убран: {e}"));
                    }
                }
                _ => {}
            }
        }
        if self.close_pending() {
            ctx.request_repaint_after(Duration::from_millis(80));
        }
    }
    /// Snapshot is cloned only when a valid committed revision reached its deadline.
    fn pulse_write(&mut self, profile: &Path, ctx: &Context, update: Edit<'_>) {
        let Edit {
            document,
            path,
            revision,
            active,
            editing,
        } = update;
        self.poll_worker(ctx);
        if !active {
            return;
        }
        let now = Instant::now();
        if self.caught.is_none_or(|(r, _, _)| r != revision) {
            self.caught = Some((
                revision,
                now,
                self.caught
                    .filter(|(r, _, _)| Some(*r) != self.offered)
                    .map_or(now, |(_, _, first)| first),
            ));
        }
        if self.offered == Some(revision) || self.acked == Some(revision) {
            return;
        }
        let (_, last, first) = self.caught.unwrap_or((revision, now, now));
        let due = (last + QUIET)
            .min(first + DEADLINE)
            .max(self.retry.unwrap_or(now));
        if now < due {
            ctx.request_repaint_after(due.saturating_duration_since(now));
            return;
        }
        if editing {
            self.note = Some("Черновик ждёт завершения текущей правки.".into());
            ctx.request_repaint_after(Duration::from_millis(300));
            return;
        }
        let session = self.session;
        let original = self
            .origin
            .as_ref()
            .and_then(|o| o.path.as_deref())
            .or(path)
            .map(Path::to_owned);
        match self.worker(profile, ctx) {
            Ok(w)
                if w.write(Write {
                    session,
                    revision,
                    original,
                    document: document.clone(),
                }) =>
            {
                self.offered = Some(revision);
                self.owned = true;
                self.retry = None;
            }
            _ => {
                self.note = Some("Черновик недоступен; сохрани́те проект вручную.".into());
                self.retry = Some(now + RETRY);
                ctx.request_repaint_after(RETRY);
            }
        }
    }
    fn ask(&mut self, profile: &Path, ctx: &Context, req: Request) {
        if self.action.is_some() {
            return;
        }
        let j = Journal::new(profile);
        let id = match req {
            Request::Open(id, _) | Request::Discard(id) => id,
        };
        let reading = matches!(req, Request::Open(..));
        match Job::start(ctx, "flowcut_draft_action", move |_| {
            if reading {
                j.read(id).map(|(d, w)| Reply::Open(Box::new(d), w))
            } else {
                j.discard(id).map(|_| Reply::Discard)
            }
            .map_err(|e| e.to_string())
        }) {
            Ok(job) => self.action = Some((req, job)),
            Err(e) => self.note = Some(e.to_string()),
        }
    }
    /// Poll independently of whether the modal is visible.
    fn poll(&mut self, profile: &Path, ctx: &Context) -> Option<(u64, Snapshot, bool)> {
        let scanned = self.scan.as_ref().and_then(|j| match j.rx.try_recv() {
            Ok(r) => Some(r),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err("Фоновая проверка прервана".into())),
        });
        if let Some(result) = scanned {
            self.scan = None;
            self.loading = false;
            match result {
                Ok(c) => {
                    if self.startup {
                        self.open = !c.entries.is_empty() || c.invalid > 0 || c.limited;
                    }
                    self.catalog = Some(c);
                }
                Err(e) => self.note = Some(format!("Черновики: {e}")),
            }
        }
        let ready = self
            .action
            .as_ref()
            .and_then(|(_, j)| match j.rx.try_recv() {
                Ok(r) => Some(r),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(Err("Операция прервана".into())),
            });
        if let Some(r) = ready
            && let Some((request, _)) = self.action.take()
        {
            match (request, r) {
                (Request::Open(_, revision), Ok(Reply::Open(s, damaged))) => {
                    return Some((revision, *s, damaged));
                }
                (Request::Discard(_), Ok(Reply::Discard)) => {
                    let was_open = self.open;
                    self.ask_scan(profile, ctx, false);
                    self.open = was_open;
                }
                (_, Err(e)) => self.note = Some(format!("Черновик: {e}")),
                _ => {}
            }
        }
        None
    }
}

pub(crate) fn pulse(st: &mut UiState, ctx: &Context) -> bool {
    let profile = st.project.data.clone();
    let startup = st.project.recovery.startup;
    let was_loading = st.project.recovery.loading;
    let ready = st.project.recovery.poll(&profile, ctx);
    if startup
        && was_loading
        && !st.project.recovery.loading
        && st.dirty
        && st.project.recovery.open
    {
        st.project.recovery.open = false;
        st.project.recovery.note = Some("Черновики доступны через меню «Проект».".into());
    }
    let mut changed = false;
    if let Some((revision, snapshot, damaged)) = ready {
        if st.dirty || st.edit_revision != revision {
            st.project.recovery.note =
                Some("Текущий проект изменился. Сначала сохраните его.".into());
        } else {
            restore_copy(st, ctx, snapshot, damaged);
            changed = true;
        }
    }
    let editing = st.recovery_gesture_active();
    st.project.recovery.pulse_write(
        &profile,
        ctx,
        Edit {
            document: &st.doc,
            path: st.project.path.as_deref(),
            revision: st.edit_revision,
            active: st.dirty && !st.project.closing,
            editing,
        },
    );
    changed
}

pub(crate) fn restore_copy(st: &mut UiState, ctx: &Context, snapshot: Snapshot, damaged: bool) {
    let profile = st.project.data.clone();
    st.project.recovery.rotate(&profile, false, ctx);
    let mut document = snapshot.document;
    if let Some(parent) = snapshot.original.as_deref().and_then(Path::parent) {
        for a in &mut document.assets {
            if a.path.is_relative() && parent.is_absolute() {
                a.path = parent.join(&a.path);
            }
        }
    }
    st.replace_document(document);
    st.project.path = None;
    st.project.recovery.origin = Some(Origin {
        id: snapshot.id,
        path: snapshot.original,
    });
    st.project.recovery.open = false;
    st.changed();
    st.notice=Some(if damaged{
        "Открыта копия предыдущего черновика: одна запись повреждена. Ctrl+S предложит новое имя."
    }else{"Черновик открыт как отдельная копия. Ctrl+S предложит новое имя."}.into());
}

/// Gregorian UTC, explicitly labelled so two hosts/timezones cannot display the wrong date.
fn utc(ms: u64) -> String {
    let sec = ms / 1000;
    let z = (sec / 86400) as i64 + 719468;
    let era = z / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        (sec / 3600) % 24,
        (sec / 60) % 60,
        sec % 60
    )
}

pub(crate) fn dialog(ui: &mut Ui, st: &mut UiState) {
    if !st.project.recovery.open {
        return;
    }
    let profile = st.project.data.clone();
    let mut request = None;
    let mut close = false;
    let mut refresh = false;
    let r = &mut st.project.recovery;
    let busy = r.action.is_some();
    let response=egui::Modal::new(egui::Id::unique("r9_draft_catalog")).show(ui.ctx(),|ui|{
        ui.set_width(475.);
        ui.heading(crate::theme::section_title("Черновики восстановления"));
        ui.label("Восстановление открывает отдельную копию. Сохранённый оригинал не меняется.");
        ui.label(egui::RichText::new("В черновике только завершённые правки; неприменённый ввод не сохраняется.").small());
        if r.loading||busy{
            ui.horizontal(|ui|{ui.spinner();ui.label(if busy{"Обрабатываем выбранный черновик…"}else{"Проверяем локальные черновики…"});});
        }
        if let Some(c)=&r.catalog{
            if c.entries.is_empty() && !r.loading{ui.label("Нет доступных черновиков.");}
            if c.invalid>0{ui.label(format!("Повреждённых черновиков без читаемой версии: {}. Безопасно оставить их на диске.",c.invalid));}
            if c.limited{ui.label("Показаны только последние доступные записи. Остальные не удалены.");}
            egui::ScrollArea::vertical().max_height(260.).show(ui,|ui|{
                for d in &c.entries{
                    ui.push_id(d.id,|ui|{
                        ui.separator();
                        ui.label(crate::theme::section_title(&d.name));
                        ui.label(utc(d.saved_ms));
                        if d.damaged{ui.label(egui::RichText::new("Доступно предыдущее поколение; одна запись повреждена").color(crate::theme::Palette::WARNING));}
                        if let Some(path)=&d.original{
                            ui.add(egui::Label::new(path.display().to_string()).truncate())
                                .on_hover_text(path.display().to_string());
                        }else{ui.label("Без сохранённого оригинала");}
                        ui.horizontal_wrapped(|ui|{
                            if ui.add_enabled(!busy&&!st.dirty,egui::Button::new("Восстановить как копию")).clicked(){
                                request=Some(Request::Open(d.id,st.edit_revision));
                            }
                            if ui.add_enabled(!busy,egui::Button::new("Удалить черновик…")).clicked(){r.confirm=Some(d.id);}
                        });
                        if r.confirm==Some(d.id){
                            ui.label("Удалить только эту резервную копию? Проект и медиа не затрагиваются.");
                            ui.horizontal(|ui|{
                                if ui.button(egui::RichText::new("Да, удалить черновик").color(crate::theme::Palette::DANGER)).clicked(){
                                    request=Some(Request::Discard(d.id));r.confirm=None;
                                }
                                if ui.button("Отмена").clicked(){r.confirm=None;}
                            });
                        }
                    });
                }
            });
        }
        if let Some(msg)=&r.note{ui.label(msg);}
        ui.horizontal(|ui|{
            if ui.button("Позже").clicked(){close=true;}
            if ui.add_enabled(!busy&&!r.loading,egui::Button::new("Обновить список")).clicked(){refresh=true;}
        });
    });
    if close || response.should_close() {
        r.open = false;
        r.confirm = None;
        r.startup = false;
        if r.action
            .as_ref()
            .is_some_and(|(req, _)| matches!(req, Request::Open(..)))
        {
            r.action = None;
        }
        request = None;
    }
    if refresh {
        r.ask_scan(&profile, ui.ctx(), false);
    }
    if let Some(req) = request {
        r.ask(&profile, ui.ctx(), req);
    }
}

#[cfg(test)]
#[path = "recovery_tests.rs"]
mod tests;
