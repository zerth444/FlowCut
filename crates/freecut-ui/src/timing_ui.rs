//! One background index job and one opt-in proxy job, never in the egui/audio path.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver},
};
use std::time::{Duration, Instant};

use freecut_core::Id;
use freecut_media::{proxy::Proxy, timing::FrameIndex};

pub(crate) struct Job<T> {
    cancel: Arc<AtomicBool>,
    pub rx: Receiver<T>,
}
impl<T: Send + 'static> Job<T> {
    pub fn start(
        ctx: &egui::Context,
        name: &str,
        run: impl FnOnce(&AtomicBool) -> T + Send + 'static,
    ) -> std::io::Result<Self> {
        let cancel = Arc::new(AtomicBool::new(false));
        let signal = Arc::clone(&cancel);
        let repaint = ctx.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let value = run(&signal);
                let _ = tx.send(value);
                repaint.request_repaint();
            })?;
        Ok(Self { cancel, rx })
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}
impl<T> Drop for Job<T> {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

type Answer<T> = Result<T, String>;
type Task<T> = (Id, PathBuf, Job<Answer<T>>);
type Cached<T> = (PathBuf, Answer<T>, Instant, Instant);

#[derive(Default)]
pub(crate) struct Queue {
    indexed: HashMap<Id, Cached<Arc<FrameIndex>>>,
    proxies: HashMap<Id, Cached<Proxy>>,
    indexing: Option<Task<Arc<FrameIndex>>>,
    index_extended: bool,
    encoding: Option<Task<Proxy>>,
}

/// Original path always belongs to the model. A transient proxy only chooses
/// the decoder path after the original was found and the timing verified.
impl Queue {
    pub fn original(&self, id: Id, path: &Path) -> Option<Answer<&FrameIndex>> {
        self.indexed
            .get(&id)
            .filter(|p| p.0 == path)
            .map(|p| p.1.as_deref().map_err(Clone::clone))
    }
    pub fn proxy(&self, id: Id, path: &Path, index: &FrameIndex) -> Option<Answer<&Proxy>> {
        let cached = self.proxies.get(&id).filter(|p| p.0 == path)?;
        match &cached.1 {
            Ok(p) if p.matches(index) && p.path().is_file() => Some(Ok(p)),
            Ok(_) => None,
            Err(e) => Some(Err(e.clone())),
        }
    }
    pub fn pulse(&mut self, ctx: &egui::Context, active: &[(Id, PathBuf)], fast: bool) {
        let visible = |id, path: &Path| active.iter().any(|a| a.0 == id && a.1 == path);
        // Do not spawn the replacement before the cancelled worker terminates.
        if !fast
            && self.index_extended
            && let Some((_, _, job)) = &self.indexing
        {
            job.cancel();
        }
        settle(&mut self.indexing, &mut self.indexed, &visible);
        settle(&mut self.encoding, &mut self.proxies, &|id, path| {
            fast && visible(id, path)
        });
        if self.indexing.is_none()
            && let Some((id, path)) = active.iter().find(|(id, path)| {
                self.indexed.get(id).is_none_or(|r| {
                    r.0 != *path || (r.1.is_ok() && r.3.elapsed() > Duration::from_secs(15))
                })
            })
        {
            let file = path.clone();
            let fast_index = fast;
            match Job::start(ctx, "flowcut_pts", move |cancel| {
                freecut_media::timing::index_with_budget(&file, cancel, fast_index)
                    .map(Arc::new)
                    .map_err(|e| e.to_string())
            }) {
                Ok(job) => {
                    self.index_extended = fast_index;
                    self.indexing = Some((*id, path.clone(), job));
                }
                Err(e) => {
                    let now = Instant::now();
                    self.indexed
                        .insert(*id, (path.clone(), Err(e.to_string()), now, now));
                }
            }
        }
        if fast
            && self.encoding.is_none()
            && let Some((id, path, pts)) = active.iter().find_map(|(id, path)| {
                let pts = self
                    .indexed
                    .get(id)
                    .filter(|p| p.0 == *path)?
                    .1
                    .as_ref()
                    .ok()?;
                if self.proxy(*id, path, pts).is_some() {
                    return None;
                }
                let [w, h] = pts.display_size();
                if w.max(h) < 1920 {
                    return None;
                }
                Some((*id, path, Arc::clone(pts)))
            })
        {
            let file = path.clone();
            match Job::start(ctx, "flowcut_proxy", move |cancel| {
                freecut_media::proxy::prepare(&file, &pts, cancel).map_err(|e| e.to_string())
            }) {
                Ok(job) => self.encoding = Some((id, path.clone(), job)),
                Err(e) => {
                    let now = Instant::now();
                    self.proxies
                        .insert(id, (path.clone(), Err(e.to_string()), now, now));
                }
            }
        }
        // The next opt-in retries any original whose regular (short) scan expired.
        if !active.is_empty() {
            ctx.request_repaint_after(Duration::from_secs(5));
        }
        self.indexed.retain(|id, (p, _, last, _)| {
            if visible(*id, p) {
                *last = Instant::now();
            }
            last.elapsed() < Duration::from_secs(120)
        });
        self.proxies.retain(|id, (p, _, last, _)| {
            if visible(*id, p) {
                *last = Instant::now();
            }
            last.elapsed() < Duration::from_secs(120)
        });
        retain_recent(&mut self.indexed, 8, &visible);
        retain_recent(&mut self.proxies, 8, &visible);
    }
    pub fn retry(&mut self) {
        self.indexed.retain(|_, r| r.1.is_ok());
        self.proxies
            .retain(|_, r| r.1.as_ref().is_ok_and(|p| p.path().is_file()));
    }
}
fn settle<T: Send + 'static>(
    running: &mut Option<Task<T>>,
    out: &mut HashMap<Id, Cached<T>>,
    valid: &impl Fn(Id, &Path) -> bool,
) {
    let Some((id, path, job)) = running else {
        return;
    };
    let wanted = valid(*id, path);
    if !wanted {
        job.cancel();
    }
    match job.rx.try_recv() {
        Ok(value) => {
            if wanted && !job.cancelled() {
                let now = Instant::now();
                out.insert(*id, (path.clone(), value, now, now));
            }
            *running = None;
        }
        Err(mpsc::TryRecvError::Disconnected) => {
            if wanted && !job.cancelled() {
                out.insert(
                    *id,
                    (
                        path.clone(),
                        Err("Фоновая задача прервалась".into()),
                        Instant::now(),
                        Instant::now(),
                    ),
                );
            }
            *running = None;
        }
        Err(mpsc::TryRecvError::Empty) => {}
    }
}
fn retain_recent<T>(
    out: &mut HashMap<Id, Cached<T>>,
    cap: usize,
    valid: &impl Fn(Id, &Path) -> bool,
) {
    while out.len() > cap {
        let Some(id) = out
            .iter()
            .filter(|(i, (p, _, _, _))| !valid(**i, p))
            .min_by_key(|(_, (_, _, at, _))| *at)
            .map(|(i, _)| *i)
        else {
            break;
        };
        out.remove(&id);
    }
}
