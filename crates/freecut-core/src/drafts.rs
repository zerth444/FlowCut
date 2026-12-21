//! Isolated crash checkpoint ring. Never writes the project's original.
use crate::{Document, Id, new_id, project};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashSet},
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const VERSION: u32 = 1;
pub const CAP: u64 = 24 * 1024 * 1024;
pub const LIST_CAP: usize = 32;
const WALK_CAP: usize = 8192;
const CHECK_CAP: usize = 96;

#[derive(Debug, Serialize, Deserialize)]
pub struct Snapshot {
    version: u32,
    pub id: Id,
    pub generation: u64,
    pub revision: u64,
    pub saved_ms: u64,
    pub original: Option<PathBuf>,
    pub document: Document,
}
#[derive(Clone, Debug)]
pub struct Draft {
    pub id: Id,
    pub name: String,
    pub original: Option<PathBuf>,
    pub saved_ms: u64,
    pub generation: u64,
    pub damaged: bool,
}
#[derive(Debug, Default)]
pub struct Catalog {
    pub entries: Vec<Draft>,
    pub invalid: usize,
    pub limited: bool,
}
#[derive(Clone, Debug)]
pub struct Journal {
    root: PathBuf,
}

fn denied(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}
fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
fn reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}
fn file_metadata(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() && !reparse(&m) => Ok(Some(m)),
        Ok(_) => Err(denied("Небезопасный маршрут черновика")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
fn directory(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() && !reparse(&m) => Ok(true),
        Ok(_) => Err(denied("Папка черновиков не может быть ссылкой")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
fn reasonable(d: &Document) -> io::Result<()> {
    let clips = d
        .timeline
        .tracks
        .iter()
        .map(|r| r.clips.len())
        .sum::<usize>();
    if d.name.len() > 4096
        || d.assets.len() > 10_000
        || d.timeline.tracks.len() > 256
        || clips > 30_000
    {
        return Err(invalid("Черновик превышает безопасный предел"));
    }
    let mut seen = HashSet::with_capacity(d.assets.len());
    if d.assets.iter().any(|a| {
        !seen.insert(a.id)
            || a.path.as_os_str().len() > 32_768
            || a.display_name.len() > 4096
            || !a.duration.is_finite()
            || a.duration < 0.0
            || !a.fps.is_finite()
            || a.fps < 0.0
    }) {
        return Err(invalid("Неверная ссылка в черновике"));
    }
    project::validate(d)
}
impl Journal {
    pub fn new(profile: impl AsRef<Path>) -> Self {
        Self {
            root: profile.as_ref().join("drafts-v1"),
        }
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    fn entry(&self, id: Id, suffix: &str) -> PathBuf {
        self.root.join(format!("{id}.{suffix}"))
    }
    fn ensure(&self) -> io::Result<()> {
        if let Some(parent) = self.root.parent()
            && !directory(parent)?
        {
            fs::create_dir_all(parent)?;
        }
        if !directory(&self.root)? {
            match fs::create_dir(&self.root) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && directory(&self.root)? => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
    fn available(&self) -> io::Result<bool> {
        if let Some(parent) = self.root.parent()
            && !directory(parent)?
        {
            return Ok(false);
        }
        directory(&self.root)
    }
    fn retired(&self, id: Id) -> io::Result<bool> {
        Ok(file_metadata(&self.entry(id, "retired"))?.is_some())
    }
    fn lease(&self, id: Id, create: bool) -> io::Result<Option<File>> {
        let path = self.entry(id, "lease");
        let old = file_metadata(&path)?;
        if old.is_none() && !create {
            return Ok(None);
        }
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(create)
            .truncate(false)
            .open(path)?;
        f.try_lock().map_err(|e| match e {
            TryLockError::WouldBlock => {
                io::Error::new(io::ErrorKind::WouldBlock, "Черновик открыт в другом окне")
            }
            TryLockError::Error(e) => e,
        })?;
        Ok(Some(f))
    }
    fn slot(&self, id: Id, n: u64) -> PathBuf {
        self.entry(
            id,
            if n.is_multiple_of(2) {
                "0.json"
            } else {
                "1.json"
            },
        )
    }
    fn read_slot(&self, id: Id, path: &Path) -> io::Result<Option<Snapshot>> {
        let Some(meta) = file_metadata(path)? else {
            return Ok(None);
        };
        if meta.len() > CAP {
            return Err(invalid("Черновик превышает 24 МиБ"));
        }
        let mut input = Vec::new();
        File::open(path)?.take(CAP + 1).read_to_end(&mut input)?;
        if input.len() as u64 > CAP {
            return Err(invalid("Черновик превышает 24 МиБ"));
        }
        let snap: Snapshot = serde_json::from_slice(&input).map_err(io::Error::other)?;
        if snap.id != id
            || snap.version != VERSION
            || snap.generation == 0
            || snap
                .original
                .as_ref()
                .is_some_and(|p| p.as_os_str().len() > 32_768)
        {
            return Err(invalid("Неверная версия черновика"));
        }
        reasonable(&snap.document)?;
        Ok(Some(snap))
    }
    fn latest(&self, id: Id) -> io::Result<(Option<Snapshot>, bool)> {
        let (mut best, mut damaged): (Option<Snapshot>, bool) = (None, false);
        for n in [0, 1] {
            match self.read_slot(id, &self.slot(id, n)) {
                Ok(Some(item)) if best.as_ref().is_none_or(|b| b.generation < item.generation) => {
                    best = Some(item)
                }
                Err(_) => damaged = true,
                _ => {}
            }
        }
        if best.is_none() && damaged {
            return Err(invalid("Обе версии черновика недоступны"));
        }
        Ok((best, damaged))
    }
    pub fn read(&self, id: Id) -> io::Result<(Snapshot, bool)> {
        if !self.available()? || self.retired(id)? {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Черновик уже закрыт",
            ));
        }
        let _lease = self.lease(id, false)?;
        if self.retired(id)? {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Черновик уже закрыт",
            ));
        }
        let (snapshot, damaged) = self.latest(id)?;
        snapshot
            .map(|s| (s, damaged))
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Нет черновика"))
    }
    pub fn scan(&self) -> io::Result<Catalog> {
        if !self.available()? {
            return Ok(Catalog::default());
        }
        let started = std::time::Instant::now();
        let mut report = Catalog::default();
        let mut ids = BTreeSet::new();
        let mut ordered = Vec::new();
        for (index, item) in fs::read_dir(&self.root)?.enumerate() {
            if index >= WALK_CAP || started.elapsed() > std::time::Duration::from_secs(3) {
                report.limited = true;
                break;
            }
            let item = item?;
            let name = item.file_name();
            let (id, ext) = name
                .to_str()
                .and_then(|s| s.split_once('.'))
                .unwrap_or_default();
            if !matches!(ext, "0.json" | "1.json") {
                continue;
            }
            let Ok(id) = id.parse::<Id>() else {
                continue;
            };
            if !ids.insert(id) {
                continue;
            }
            let age = [0, 1]
                .into_iter()
                .filter_map(|n| {
                    file_metadata(&self.slot(id, n))
                        .ok()
                        .flatten()
                        .and_then(|x| x.modified().ok())
                })
                .max()
                .unwrap_or(UNIX_EPOCH);
            ordered.push((age, id));
        }
        ordered.sort_unstable_by(|a, b| b.cmp(a));
        if ordered.len() > CHECK_CAP {
            report.limited = true;
        }
        for (_, id) in ordered.into_iter().take(CHECK_CAP) {
            if report.entries.len() == LIST_CAP
                || started.elapsed() > std::time::Duration::from_secs(3)
            {
                report.limited = true;
                break;
            }
            match self.read(id) {
                Ok((s, damaged)) => report.entries.push(Draft {
                    id,
                    name: s.document.display_name(),
                    original: s.original,
                    saved_ms: s.saved_ms,
                    generation: s.generation,
                    damaged,
                }),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::WouldBlock
                    ) => {}
                Err(_) => report.invalid += 1,
            }
        }
        report
            .entries
            .sort_unstable_by_key(|a| std::cmp::Reverse(a.saved_ms));
        Ok(report)
    }
    pub fn begin(&self) -> io::Result<Writer> {
        self.writer(new_id())
    }
    pub fn writer(&self, id: Id) -> io::Result<Writer> {
        self.ensure()?;
        let Some(guard) = self.lease(id, true)? else {
            return Err(denied("Не удалось открыть блокировку"));
        };
        if self.retired(id)? {
            return Err(denied("Черновик уже закрыт"));
        }
        let (current, _) = self.latest(id)?;
        Ok(Writer {
            journal: self.clone(),
            id,
            generation: current.map_or(0, |s| s.generation),
            _guard: guard,
        })
    }
    pub fn discard(&self, id: Id) -> io::Result<()> {
        if !self.available()? || self.retired(id)? {
            return Ok(());
        }
        let Some(_guard) = self.lease(id, true)? else {
            return Err(denied("Не удалось открыть блокировку"));
        };
        self.retire_locked(id)
    }
    fn retire_locked(&self, id: Id) -> io::Result<()> {
        project::write_text(&self.entry(id, "retired"), "retired\n")?;
        for n in [0, 1] {
            let path = self.slot(id, n);
            if file_metadata(&path)?.is_some() {
                fs::remove_file(&path)?;
            }
        }
        Ok(())
    }
}
pub struct Writer {
    journal: Journal,
    id: Id,
    generation: u64,
    _guard: File,
}
impl Writer {
    pub fn id(&self) -> Id {
        self.id
    }
    pub fn checkpoint(
        &mut self,
        revision: u64,
        original: Option<&Path>,
        document: &Document,
    ) -> io::Result<u64> {
        reasonable(document)?;
        if self.journal.retired(self.id)? {
            return Err(denied("Черновик уже закрыт"));
        }
        #[derive(Serialize)]
        struct Borrowed<'a> {
            version: u32,
            id: Id,
            generation: u64,
            revision: u64,
            saved_ms: u64,
            original: Option<&'a Path>,
            document: &'a Document,
        }
        let generation = self
            .generation
            .checked_add(1)
            .ok_or_else(|| invalid("Переполнение поколения"))?;
        let old = Borrowed {
            version: VERSION,
            id: self.id,
            generation,
            revision,
            saved_ms: now(),
            original,
            document,
        };
        let path = self.journal.slot(self.id, generation);
        project::write_atomic(&path, |f| {
            struct Bounded<'a>(&'a mut File, u64);
            impl Write for Bounded<'_> {
                fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                    if b.len() as u64 > self.1 {
                        return Err(invalid("Черновик превышает 24 МиБ"));
                    }
                    let n = self.0.write(b)?;
                    self.1 -= n as u64;
                    Ok(n)
                }
                fn flush(&mut self) -> io::Result<()> {
                    self.0.flush()
                }
            }
            serde_json::to_writer(Bounded(f, CAP), &old).map_err(io::Error::other)
        })?;
        self.generation = generation;
        Ok(generation)
    }
    pub fn retire(self) -> io::Result<()> {
        self.journal.retire_locked(self.id)
    }
}
