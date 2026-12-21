//! One color plan for frame snapshots, live decoder and the export graph.
//! No project/user LUT paths enter a filter graph. On the advanced path FFmpeg
//! resolves a generated ASCII filename in an isolated internal cache folder.
use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, SystemTime};

use freecut_core::{Filters, color::Grade};

use crate::{Error, Result, timing};

const GRID: usize = 33;
const RECENT: usize = 12;
const LEASES: usize = 96;
const CACHE_BYTES: u64 = 160 * 1024 * 1024;
const TABLE_BYTES: u64 = (GRID * GRID * GRID * 30 + 256) as u64;
static OPEN: AtomicUsize = AtomicUsize::new(0);
type TableCache = Mutex<VecDeque<(Grade, Arc<TableSlot>)>>;
static CACHE: OnceLock<TableCache> = OnceLock::new();
type TableSlot = OnceLock<Result<Arc<Table>, String>>;
static CLEANUP: OnceLock<()> = OnceLock::new();

struct Permit;
impl Permit {
    fn take() -> Result<Self> {
        loop {
            let n = OPEN.load(Ordering::Relaxed);
            if n >= LEASES {
                return Err(Error::Message(
                    "Лимит цветовых таблиц: уменьшите число одновременно используемых коррекций"
                        .into(),
                ));
            }
            if OPEN
                .compare_exchange_weak(n, n + 1, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                return Ok(Self);
            }
        }
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        OPEN.fetch_sub(1, Ordering::Release);
    }
}
struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        if self
            .0
            .parent()
            .is_some_and(|p| fs::canonicalize(p).is_ok_and(|c| c == p))
            && timing::cache_file(&self.0)
        {
            let _ = fs::remove_file(&self.0);
        }
    }
}
#[derive(Clone)]
struct Table {
    dir: PathBuf,
    leaf: String,
    // The last plan/cache entry closes access to its own table, no shared
    // process ever opens a file by a database/user-controlled path.
    _file: Arc<Temp>,
    _permit: Arc<Permit>,
}

#[derive(Clone, Default)]
pub(crate) struct Plan {
    table: Option<Arc<Table>>,
    legacy: Option<String>,
}
impl Plan {
    pub(crate) fn new(filters: Filters) -> Result<Self> {
        filters
            .validate()
            .map_err(|e| Error::Parse(e.to_string()))?;
        let legacy = (!filters.legacy_neutral()).then(|| crate::color_filter(filters));
        if filters.grade.is_neutral() {
            return Ok(Self {
                table: None,
                legacy,
            });
        }
        let cache = CACHE.get_or_init(|| Mutex::new(VecDeque::with_capacity(RECENT)));
        let slot = {
            let mut queue = cache
                .lock()
                .map_err(|_| Error::Parse("Недоступен кэш цвета".into()))?;
            let slot = match queue.iter().position(|(g, _)| *g == filters.grade) {
                Some(i) => queue.remove(i).map(|(_, s)| s).unwrap_or_default(),
                None => Arc::default(),
            };
            queue.push_front((filters.grade, Arc::clone(&slot)));
            queue.truncate(RECENT);
            slot
        };
        match slot.get_or_init(|| {
            compile(filters.grade)
                .map(Arc::new)
                .map_err(|e| e.to_string())
        }) {
            Ok(table) => Ok(Self {
                table: Some(Arc::clone(table)),
                legacy,
            }),
            Err(error) => {
                if let Ok(mut q) = cache.lock() {
                    q.retain(|(_, s)| !Arc::ptr_eq(s, &slot));
                }
                Err(Error::Message(error.clone()))
            }
        }
    }
    pub(crate) fn advanced(&self) -> bool {
        self.table.is_some()
    }
    pub(crate) fn chain(&self, id: usize) -> Option<String> {
        let Some(table) = &self.table else {
            return self.legacy.clone();
        };
        let lut = format!("lut3d=file={}:interp=tetrahedral", table.leaf);
        if let Some(legacy) = &self.legacy {
            // eq crosses YUV. Isolate alpha in RGB space before that trip,
            // then reattach the original alpha, not the quantized YUV one.
            Some(format!(
                "format=gbrap,split[fc{id}c][fc{id}a];[fc{id}a]alphaextract[fc{id}m];[fc{id}c]{legacy},format=gbrap,{lut}[fc{id}r];[fc{id}r][fc{id}m]alphamerge"
            ))
        } else {
            Some(format!("format=gbrap,{lut}"))
        }
    }
    pub(crate) fn dir(&self) -> Option<&Path> {
        self.table.as_ref().map(|a| a.dir.as_path())
    }
    pub(crate) fn command(&self, ffmpeg: &Path) -> Result<Command> {
        command(ffmpeg, self.dir())
    }
    pub(crate) fn path<'a>(&self, path: &'a Path) -> Result<Cow<'a, Path>> {
        child_path(path, self.advanced())
    }
}
#[derive(Default)]
pub(crate) struct Batch {
    // All referenced tables stay alive until FFmpeg consumes our graph.
    tables: HashMap<Grade, Arc<Table>>,
}
impl Batch {
    pub(crate) fn plan(&mut self, filters: Filters) -> Result<Plan> {
        if let Some(table) = self.tables.get(&filters.grade) {
            filters
                .validate()
                .map_err(|e| Error::Parse(e.to_string()))?;
            return Ok(Plan {
                table: Some(Arc::clone(table)),
                legacy: (!filters.legacy_neutral()).then(|| crate::color_filter(filters)),
            });
        }
        let plan = Plan::new(filters)?;
        if let Some(table) = &plan.table {
            self.tables.insert(filters.grade, Arc::clone(table));
        }
        Ok(plan)
    }
    pub(crate) fn dir(&self) -> Option<&Path> {
        self.tables.values().next().map(|t| t.dir.as_path())
    }
}
pub(crate) fn command(ffmpeg: &Path, dir: Option<&Path>) -> Result<Command> {
    let mut cmd = Command::new(child_path(ffmpeg, dir.is_some())?.as_ref());
    if let Some(dir) = dir {
        cmd.current_dir(dir);
    }
    Ok(cmd)
}
pub(crate) fn child_path(path: &Path, changed_cwd: bool) -> Result<Cow<'_, Path>> {
    if changed_cwd && !path.is_absolute() {
        Ok(Cow::Owned(std::path::absolute(path)?))
    } else {
        Ok(Cow::Borrowed(path))
    }
}

fn owned_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|x| x.to_str())
        .and_then(|x| x.strip_prefix("r6-"))
        .and_then(|x| x.strip_suffix(".cube").or_else(|| x.strip_suffix(".part")))
        .is_some_and(|x| x.len() == 32 && x.bytes().all(|b| b.is_ascii_hexdigit()))
        && timing::cache_file(path)
}
fn compile(grade: Grade) -> Result<Table> {
    let permit = Arc::new(Permit::take()?);
    let transform = grade.compile().map_err(|e| Error::Parse(e.to_string()))?;
    let dir = timing::local_cache("color-r6")?;
    CLEANUP.get_or_init(|| {
        // Only expired tables published by FlowCut, whose names contain a UUID
        // and no path components. Temp storage remains in the private profile.
        let expired = Duration::from_secs(24 * 60 * 60);
        if let Ok(entries) = fs::read_dir(&dir) {
            for e in entries.flatten() {
                let p = e.path();
                let owned = p
                    .file_name()
                    .and_then(|x| x.to_str())
                    .and_then(|x| x.strip_prefix("r6-"))
                    .and_then(|x| x.strip_suffix(".cube").or_else(|| x.strip_suffix(".part")))
                    .is_some_and(|x| x.len() == 32 && x.bytes().all(|b| b.is_ascii_hexdigit()));
                if owned
                    && p.parent() == Some(dir.as_path())
                    && timing::cache_file(&p)
                    && e.metadata().and_then(|m| m.modified()).is_ok_and(|t| {
                        SystemTime::now()
                            .duration_since(t)
                            .is_ok_and(|d| d > expired)
                    })
                {
                    let _ = fs::remove_file(p);
                }
            }
        }
    });
    let mut used = 0_u64;
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        if owned_file(&entry.path()) {
            used = used.saturating_add(entry.metadata()?.len());
        }
    }
    if used.saturating_add(TABLE_BYTES) > CACHE_BYTES {
        return Err(Error::Message(
            "Лимит локальных цветовых таблиц (160 МиБ) исчерпан".into(),
        ));
    }
    let stem = format!("r6-{}", freecut_core::new_id().simple());
    let leaf = format!("{stem}.cube");
    let dest = dir.join(&leaf);
    let temp = Temp(dir.join(format!("{stem}.part")));
    let file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temp.0)?;
    let mut w = BufWriter::with_capacity(64 * 1024, file);
    writeln!(w, "TITLE \"FlowCut internal SDR\"")?;
    writeln!(w, "LUT_3D_SIZE {GRID}\nDOMAIN_MIN 0 0 0\nDOMAIN_MAX 1 1 1")?;
    let max = (GRID - 1) as f64;
    // .cube red fastest, then green, then blue. Exact neutral bypass never
    // opens/creates a cache file or pays this loop.
    for b in 0..GRID {
        for g in 0..GRID {
            for r in 0..GRID {
                let [r, g, b] = transform.apply([r as f64 / max, g as f64 / max, b as f64 / max]);
                writeln!(w, "{r:.7} {g:.7} {b:.7}")?;
            }
        }
    }
    w.flush()?;
    drop(w);
    fs::rename(&temp.0, &dest)?;
    Ok(Table {
        dir,
        leaf,
        _file: Arc::new(Temp(dest)),
        _permit: permit,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn neutral_and_old_eq_do_not_touch_cache() {
        let neutral = Plan::new(Filters::default()).ok();
        assert!(neutral.is_some_and(|p| p.dir().is_none() && p.chain(1).is_none()));
        let old = Filters {
            brightness: 0.19,
            ..Filters::default()
        };
        assert!(
            Plan::new(old)
                .is_ok_and(|p| p.dir().is_none() && p.chain(42) == Some(crate::color_filter(old)))
        );
    }
}
