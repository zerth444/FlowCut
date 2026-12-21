//! Local, non-recursive relink planner. Probes describe compatibility, not identity.
use crate::{
    Error, Result,
    probe::{self, MediaInfo},
};
use freecut_core::{Asset, AssetKind, Document, Id};
use std::{
    collections::{HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime},
};
pub const DIRECTORY_LIMIT: usize = 4096;
pub const ASSET_LIMIT: usize = 1024;
const PROBE_LIMIT: usize = 20;
const WORK_BUDGET: Duration = Duration::from_secs(15);

#[derive(Clone, Debug)]
pub struct Need {
    pub expected: Asset,
    pub required_end: f64,
    pub used: bool,
}
#[derive(Default, Debug)]
pub struct Missing {
    pub rows: Vec<Need>,
    pub checked: usize,
    pub limited: bool,
}
#[derive(Clone, Debug)]
struct Stamp {
    canonical: PathBuf,
    len: u64,
    modified: SystemTime,
}
#[derive(Clone, Debug)]
pub struct Proposal {
    pub source: Need,
    pub path: Option<PathBuf>,
    pub replacement: Option<Asset>,
    pub detail: String,
    stamp: Option<Stamp>,
}
#[derive(Debug)]
pub struct Plan {
    pub rows: Vec<Proposal>,
    pub limited: bool,
}

pub fn needs(doc: &Document) -> Vec<Need> {
    let mut ranges: HashMap<Id, (f64, bool)> = HashMap::new();
    let audio: HashSet<_> = doc
        .assets
        .iter()
        .filter(|a| a.has_audio)
        .map(|a| a.id)
        .collect();
    for track in &doc.timeline.tracks {
        for clip in &track.clips {
            let pair = ranges.entry(clip.asset_id).or_default();
            pair.0 = pair.0.max(clip.source_in + clip.source_duration);
            pair.1 |=
                track.plays_video() || track.plays_audio(clip) && audio.contains(&clip.asset_id);
        }
    }
    doc.assets
        .iter()
        .map(|a| {
            let (required_end, used) = ranges.get(&a.id).copied().unwrap_or_default();
            Need {
                expected: a.clone(),
                required_end,
                used,
            }
        })
        .collect()
}

/// No UI caller: this is invoked only in a worker or export entry point.
pub fn missing_assets(jobs: Vec<Need>, cancel: &AtomicBool) -> Missing {
    let mut result = Missing {
        limited: jobs.len() > ASSET_LIMIT,
        ..Missing::default()
    };
    let start = Instant::now();
    for n in jobs.into_iter().take(ASSET_LIMIT) {
        if cancel.load(Ordering::Relaxed) || start.elapsed() > Duration::from_secs(2) {
            result.limited = true;
            break;
        }
        result.checked += 1;
        if !n.expected.path.is_file() {
            result.rows.push(n);
        }
    }
    result.rows.sort_by(|a, b| {
        b.used
            .cmp(&a.used)
            .then(a.expected.display_name.cmp(&b.expected.display_name))
    });
    result
}
/// Exact active-source blocking test used before FFmpeg/staging output.
pub fn export_missing(doc: &Document, cancel: &AtomicBool) -> Vec<Need> {
    needs(doc)
        .into_iter()
        .filter(|n| n.used && !cancel.load(Ordering::Relaxed) && !n.expected.path.is_file())
        .collect()
}
fn error(text: &str) -> Error {
    Error::Message(text.into())
}
fn name(path: &Path) -> Option<String> {
    Some(path.file_name()?.to_str()?.to_lowercase())
}
fn lexical(path: &Path) -> String {
    #[cfg(windows)]
    {
        path.to_string_lossy().replace('/', "\\").to_lowercase()
    }
    #[cfg(not(windows))]
    {
        path.to_string_lossy().into_owned()
    }
}
fn reparse(m: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        m.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        m.file_type().is_symlink()
    }
}
fn stamp(path: &Path, folder: Option<&Path>) -> io::Result<Stamp> {
    let m = fs::symlink_metadata(path)?;
    if !m.is_file() || reparse(&m) {
        return Err(io::Error::other("Ссылка или не обычный файл"));
    }
    let canonical = path.canonicalize()?;
    if let Some(folder) = folder
        && canonical.parent() != Some(folder)
    {
        return Err(io::Error::other("Файл вне выбранной папки"));
    }
    Ok(Stamp {
        canonical,
        len: m.len(),
        modified: m.modified()?,
    })
}
fn same_stamp(a: &Stamp, b: &Stamp) -> bool {
    a.canonical == b.canonical && a.len == b.len && a.modified == b.modified
}
fn reject(source: Need, path: Option<PathBuf>, detail: impl Into<String>) -> Proposal {
    Proposal {
        source,
        path,
        replacement: None,
        detail: detail.into(),
        stamp: None,
    }
}
fn compatible(
    source: &Need,
    path: &Path,
    m: MediaInfo,
    strict: bool,
) -> std::result::Result<Asset, &'static str> {
    let a = &source.expected;
    let kind = if m.has_video {
        if probe::guess_kind(path) == AssetKind::Image {
            AssetKind::Image
        } else {
            AssetKind::Video
        }
    } else {
        AssetKind::Audio
    };
    if a.kind != kind {
        return Err("Другой тип источника");
    }
    if (a.has_audio && !m.has_audio) || strict && a.has_audio != m.has_audio {
        return Err("Аудиопотоки не совпадают");
    }
    if a.kind != AssetKind::Audio && (m.width == 0 || m.height == 0) {
        return Err("Неизвестное разрешение");
    }
    let duration = if a.kind == AssetKind::Image {
        a.duration
    } else {
        m.duration
    };
    if !duration.is_finite() || duration <= 0. || duration + 1e-6 < source.required_end {
        return Err("Источника не хватает для используемого диапазона");
    }
    if strict {
        if a.transfer != freecut_core::TransferTag::Unspecified && m.transfer != a.transfer {
            return Err("Отличается цветовая характеристика источника");
        }
        if a.kind != AssetKind::Audio && (a.width != m.width || a.height != m.height) {
            return Err("Разрешение отличается");
        }
        if a.kind == AssetKind::Video
            && (a.fps <= 0. || m.fps <= 0. || (a.fps - m.fps).abs() > 0.03f64.max(a.fps * 0.003))
        {
            return Err("Частота кадров отличается или неизвестна");
        }
        if (a.duration - duration).abs() > 0.12f64.max((a.duration * 0.01).min(0.75)) {
            return Err("Длительность отличается");
        }
    }
    let mut replacement = a.clone();
    replacement.path = path.to_owned();
    replacement.duration = duration;
    replacement.width = m.width;
    replacement.height = m.height;
    replacement.fps = m.fps;
    replacement.has_audio = m.has_audio;
    replacement.transfer = m.transfer;
    Ok(replacement)
}
fn inspect(
    source: Need,
    path: PathBuf,
    folder: Option<&Path>,
    strict: bool,
    cancel: &AtomicBool,
) -> Proposal {
    let before = match stamp(&path, folder) {
        Ok(s) => s,
        Err(e) => return reject(source, Some(path), e.to_string()),
    };
    let replacement = match probe::probe_for_relink(&path, cancel) {
        Ok(info) => match compatible(&source, &path, info, strict) {
            Ok(asset) => asset,
            Err(e) => return reject(source, Some(path), e),
        },
        Err(e) => return reject(source, Some(path), e.to_string()),
    };
    match stamp(&path, folder) {
        Ok(after) if same_stamp(&before, &after) => Proposal {
            source,
            path: Some(path),
            replacement: Some(replacement),
            stamp: Some(after),
            detail: if strict {
                "Имя и параметры совпадают. Содержимое не сверялось."
            } else {
                "Ручной выбор: диапазон подходит. Проверьте, что это нужный файл."
            }
            .into(),
        },
        _ => reject(source, Some(path), "Файл изменился во время проверки"),
    }
}
pub fn manual(source: Need, path: PathBuf, cancel: &AtomicBool) -> Proposal {
    inspect(source, path, None, false, cancel)
}

pub fn folder(path: &Path, sources: Vec<Need>, cancel: &AtomicBool) -> Result<Plan> {
    let folder = path.canonicalize()?;
    if !folder.is_dir() {
        return Err(error("Выберите папку"));
    }
    let mut limited = false;
    let mut owners: HashMap<String, HashSet<String>> = HashMap::new();
    for s in &sources {
        if let Some(n) = name(&s.expected.path) {
            owners
                .entry(n)
                .or_default()
                .insert(lexical(&s.expected.path));
        }
    }
    let mut candidates: HashMap<String, Vec<PathBuf>> = HashMap::new();
    let started = Instant::now();
    for (i, row) in fs::read_dir(path)?.enumerate() {
        crate::bounded::check_cancel(cancel)?;
        if i >= DIRECTORY_LIMIT || started.elapsed() > Duration::from_secs(3) {
            limited = true;
            break;
        }
        let row = row?;
        let p = row.path();
        let Some(key) = name(&p) else {
            continue;
        };
        if owners.contains_key(&key) {
            // Keep matching aliases in the count too; don't choose one of two silently.
            let list = candidates.entry(key).or_default();
            if list.len() < 2 {
                list.push(p);
            }
        }
    }
    let mut rows = Vec::new();
    let mut probes = 0;
    for source in sources {
        crate::bounded::check_cancel(cancel)?;
        let key = name(&source.expected.path).unwrap_or_default();
        let matches = candidates.get(&key).map_or(&[][..], Vec::as_slice);
        if limited {
            rows.push(reject(
                source,
                matches.first().cloned(),
                "Папка слишком большая: используйте ручной выбор",
            ));
        } else if owners.get(&key).is_some_and(|m| m.len() > 1) || matches.len() > 1 {
            rows.push(reject(
                source,
                None,
                "Несколько путей с таким именем. Выберите файл вручную.",
            ));
        } else if let Some(f) = matches.first() {
            if probes >= PROBE_LIMIT || started.elapsed() > WORK_BUDGET {
                rows.push(reject(
                    source,
                    Some(f.clone()),
                    "Лимит фоновой проверки; выберите файл вручную",
                ));
            } else {
                probes += 1;
                rows.push(inspect(source, f.clone(), Some(&folder), true, cancel));
            }
        } else {
            rows.push(reject(source, None, "Точное имя в этой папке не найдено"));
        }
    }
    Ok(Plan { rows, limited })
}
/// Transactional confirmation: verify the file metadata again in a worker.
pub fn verify(rows: Vec<Proposal>, cancel: &AtomicBool) -> Result<Vec<Asset>> {
    let mut chosen = Vec::new();
    for p in rows {
        crate::bounded::check_cancel(cancel)?;
        let (Some(a), Some(before)) = (p.replacement, p.stamp) else {
            continue;
        };
        if p.source.expected.path.is_file()
            || !stamp(&a.path, None).is_ok_and(|after| same_stamp(&before, &after))
        {
            return Err(error(
                "Файл или исходный путь изменился. Обновите предложения.",
            ));
        }
        chosen.push(a);
    }
    Ok(chosen)
}
