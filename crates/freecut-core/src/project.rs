//! Локальные файлы проекта, настройки и восстановление.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{Document, SCHEMA_VERSION, new_id};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct ExportSettings {
    pub height: u32,
    pub fps: u32,
    pub quality: u8,
    pub hevc: bool,
    pub bitrate_kbps: Option<u32>,
}

impl Default for ExportSettings {
    fn default() -> Self {
        Self {
            height: 1080,
            fps: 60,
            quality: 1,
            hevc: false,
            bitrate_kbps: None,
        }
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Settings {
    pub recents: Vec<PathBuf>,
    pub start_empty: bool,
    pub export_dir: Option<PathBuf>,
    pub export: ExportSettings,
}

#[derive(Deserialize, Serialize)]
pub struct Recovery {
    pub project_path: Option<PathBuf>,
    pub document: Document,
}

pub fn data_dir() -> PathBuf {
    #[cfg(windows)]
    let root = std::env::var_os("LOCALAPPDATA");
    #[cfg(not(windows))]
    let root = std::env::var_os("XDG_CONFIG_HOME").or_else(|| {
        std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config").into_os_string())
    });
    root.map_or_else(std::env::temp_dir, PathBuf::from)
        .join("FlowCutStudioR10Visual")
}

pub fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    serde_json::from_slice(&fs::read(path)?).map_err(io::Error::other)
}

pub fn read_json_limit<T: DeserializeOwned>(path: &Path, max: u64) -> io::Result<T> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(max.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(io::Error::other("Файл слишком велик для фонового открытия"));
    }
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}

pub fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    write_atomic(path, |file| {
        serde_json::to_writer_pretty(&mut *file, value)?;
        file.write_all(b"\n")
    })
}

pub fn write_text(path: &Path, text: &str) -> io::Result<()> {
    write_atomic(path, |file| file.write_all(text.as_bytes()))
}

pub(crate) fn write_atomic(
    path: &Path,
    content: impl FnOnce(&mut fs::File) -> io::Result<()>,
) -> io::Result<()> {
    with_atomic(path, content, |temp, dst| fs::rename(temp, dst))
}

/// Publish a recovered copy without ever replacing any existing path.
/// A same-directory hard link is the portable filesystem no-replace primitive.
/// On unsupported filesystems fail conservatively rather than overwriting.
pub fn write_new<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    with_atomic(
        path,
        |f| {
            serde_json::to_writer_pretty(&mut *f, value)?;
            f.write_all(b"\n")
        },
        |temp, dst| {
            fs::hard_link(temp, dst)?;
            // Publication already succeeded. A failed temp cleanup is not a false save failure.
            let _ = fs::remove_file(temp);
            Ok(())
        },
    )
}

fn with_atomic(
    path: &Path,
    content: impl FnOnce(&mut fs::File) -> io::Result<()>,
    publish: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let temp = parent.join(format!(".flowcut-{}.tmp", new_id()));
    let result = (|| {
        let mut file = fs::File::options()
            .create_new(true)
            .write(true)
            .open(&temp)?;
        content(&mut file)?;
        file.sync_all()?;
        drop(file);
        publish(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

pub fn open(path: &Path) -> io::Result<Document> {
    open_with_schema(path).map(|(doc, _)| doc)
}

/// Report the on-disk version separately from the migrated in-memory model.
pub fn open_with_schema(path: &Path) -> io::Result<(Document, u32)> {
    let doc: Document = read_json(path)?;
    let schema = doc.schema_version;
    finish_open(path, doc).map(|d| (d, schema))
}

pub fn open_limit_with_schema(path: &Path, max: u64) -> io::Result<(Document, u32)> {
    let doc: Document = read_json_limit(path, max)?;
    let schema = doc.schema_version;
    finish_open(path, doc).map(|d| (d, schema))
}

fn finish_open(path: &Path, mut doc: Document) -> io::Result<Document> {
    if matches!(doc.schema_version, 1..=5) {
        // Missing representation fields have compatible serde defaults.
        doc.schema_version = SCHEMA_VERSION;
    }
    if let Some(parent) = path.parent() {
        for asset in &mut doc.assets {
            if asset.path.is_relative() {
                asset.path = parent.join(&asset.path);
            }
        }
    }
    validate(&doc)?;
    Ok(doc)
}

pub fn validate(doc: &Document) -> io::Result<()> {
    if doc.schema_version != SCHEMA_VERSION {
        return Err(io::Error::other(format!(
            "Версия проекта {} не поддерживается",
            doc.schema_version
        )));
    }
    doc.timeline.validate_text().map_err(io::Error::other)?;
    if !doc.timeline.master_gain.valid()
        || doc.timeline.tracks.iter().any(|t| !t.audio_gain.valid())
    {
        return Err(io::Error::other(
            "Громкость микса вне допустимого диапазона",
        ));
    }
    for clip in doc.timeline.tracks.iter().flat_map(|t| &t.clips) {
        clip.filters.validate().map_err(io::Error::other)?;
        if !clip.normalize_gain.valid()
            || !(0.0..=2.0).contains(&clip.volume)
            || !clip.audio_fade.duration.is_finite()
            || !clip.audio_fade_out.duration.is_finite()
        {
            return Err(io::Error::other(
                "Громкость или затухание клипа вне допустимых значений",
            ));
        }
    }
    if doc
        .timeline
        .tracks
        .iter()
        .flat_map(|t| &t.clips)
        .any(|clip| {
            let Some(asset) = doc.asset(clip.asset_id) else {
                return true;
            };
            !clip.track_start.is_finite()
                || clip.track_start < 0.0
                || !clip.source_in.is_finite()
                || clip.source_in < 0.0
                || !clip.source_duration.is_finite()
                || clip.source_duration <= 0.0
                || !asset.duration.is_finite()
                || clip.source_in + clip.source_duration > asset.duration + 1e-6
                || !(0.25..=4.0).contains(&clip.speed)
                || !clip.end().is_finite()
                || clip.animation.validate().is_err()
        })
    {
        return Err(io::Error::other(
            "Проект содержит клип с неверным диапазоном или отсутствующим ассетом",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Asset, AssetKind};

    #[test]
    fn opening_legacy_migrates_all_tracks_in_memory_without_overwriting() -> io::Result<()> {
        let folder = std::env::temp_dir().join(format!("flowcut-migrate-{}", new_id()));
        let path = folder.join("legacy.flowcut");
        let mut doc = Document {
            schema_version: 1,
            ..Document::default()
        };
        for _ in 0..8 {
            doc.timeline.add_track(crate::TrackKind::Video);
        }
        let ids: Vec<_> = doc.timeline.tracks.iter().map(|t| t.id).collect();
        for version in [1, 2, 3, 4, 5] {
            doc.schema_version = version;
            write_json(&path, &doc)?;
            let loaded = open(&path)?;
            assert_eq!(loaded.schema_version, SCHEMA_VERSION);
            assert!(
                loaded
                    .timeline
                    .tracks
                    .iter()
                    .map(|t| t.id)
                    .eq(ids.iter().copied())
            );
            assert_eq!(read_json::<Document>(&path)?.schema_version, version);
        }
        fs::remove_file(path)?;
        fs::remove_dir(folder)?;
        Ok(())
    }

    #[test]
    fn save_replace_and_open_resolves_relative_paths() -> io::Result<()> {
        let folder = std::env::temp_dir().join(format!("flowcut-test-{}", new_id()));
        let path = folder.join("Тест.flowcut");
        let mut doc = Document::default();
        let mut asset = Asset::new(AssetKind::Video, "video.mp4".into());
        asset.duration = 3.0;
        let id = asset.id;
        doc.assets.push(asset);
        if let Some(clip) = doc.make_clip(id) {
            doc.timeline.tracks[0].clips.push(clip);
        }
        write_json(&path, &doc)?;
        doc.name = "Сохранено повторно".into();
        write_json(&path, &doc)?;
        let read = open(&path)?;
        assert_eq!(read.name, doc.name);
        assert_eq!(read.assets[0].path, folder.join("video.mp4"));
        assert_eq!(read.timeline.end_time(), 3.0);
        fs::remove_file(path)?;
        fs::remove_dir(folder)?;
        Ok(())
    }
}
