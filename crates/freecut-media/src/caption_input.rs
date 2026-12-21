//! One alpha-video input for all timed text. The concat list never contains user text or paths.
use crate::{Error, Result, captions::Renderer};
use freecut_core::{Document, new_id};
use image::ImageEncoder;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) struct CaptionInput {
    path: PathBuf,
    canonical: PathBuf,
    files: usize,
    wrote_list: bool,
    pub list: PathBuf,
}
impl Drop for CaptionInput {
    fn drop(&mut self) {
        if fs::canonicalize(&self.path).is_ok_and(|p| p == self.canonical) {
            for i in 0..self.files {
                let _ = fs::remove_file(self.path.join(format!("{i}.png")));
            }
            if self.wrote_list {
                let _ = fs::remove_file(&self.list);
            }
            let _ = fs::remove_dir(&self.path);
        }
    }
}

fn frame_at(ms: u64, fps: u32) -> u64 {
    (ms * u64::from(fps)).div_ceil(1000)
}
fn micros(frame: u64, fps: u32) -> u64 {
    (frame * 1_000_000 + u64::from(fps) / 2) / u64::from(fps)
}

pub(crate) fn prepare(
    doc: &Document,
    dir: &Path,
    fps: u32,
    duration: f64,
    cancel: &AtomicBool,
) -> Result<Option<CaptionInput>> {
    if doc
        .timeline
        .text_tracks
        .iter()
        .all(|t| t.hidden || t.cues.is_empty())
    {
        return Ok(None);
    }
    let mut events: BTreeMap<u64, Vec<(bool, usize, usize)>> = BTreeMap::new();
    for (row, track) in doc
        .timeline
        .text_tracks
        .iter()
        .enumerate()
        .filter(|(_, t)| !t.hidden)
    {
        for (i, cue) in track.cues.iter().enumerate() {
            let a = frame_at(cue.start_ms, fps);
            let b = frame_at(cue.end_ms, fps);
            if a < b {
                events.entry(a).or_default().push((true, row, i));
                events.entry(b).or_default().push((false, row, i));
            }
        }
    }
    if events.is_empty() {
        return Ok(None);
    }
    let end = (duration * f64::from(fps) - 1e-7).ceil() as u64;
    events.entry(0).or_default();
    events.entry(end).or_default();
    let path = dir.join(format!(".flowcut-text-{}", new_id()));
    fs::create_dir(&path)?;
    let canonical = fs::canonicalize(&path)?;
    if canonical.parent() != Some(fs::canonicalize(dir)?.as_path()) {
        return Err(Error::Message(
            "Недопустимая папка для временных титров".into(),
        ));
    }
    let mut input = CaptionInput {
        list: path.join("overlay.ffconcat"),
        path,
        canonical,
        files: 0,
        wrote_list: false,
    };
    let mut ordered = events.into_iter().peekable();
    let mut active = BTreeSet::new();
    let mut cached = HashMap::<Vec<(usize, usize)>, usize>::new();
    let mut renderer = Renderer::default();
    let mut script = String::from("ffconcat version 1.0\n");
    let mut final_id = 0;
    while let Some((frame, changes)) = ordered.next() {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let Some((next, _)) = ordered.peek() else {
            break;
        };
        for add in [false, true] {
            for &(_, r, i) in changes.iter().filter(|(put, _, _)| *put == add) {
                if add {
                    active.insert((r, i));
                } else {
                    active.remove(&(r, i));
                }
            }
        }
        if active.len() > crate::captions::MAX_SIMULTANEOUS {
            return Err(Error::Message(format!(
                "Слишком много одновременных титров на {:.3} с. Уменьшите число пересечений.",
                frame as f64 / f64::from(fps)
            )));
        }
        let key: Vec<_> = active.iter().copied().collect();
        let k = if let Some(&k) = cached.get(&key) {
            k
        } else {
            let cues: Vec<_> = active
                .iter()
                .map(|&(r, i)| &doc.timeline.text_tracks[r].cues[i])
                .collect();
            let raster = renderer.render(doc.timeline.canvas, &cues).map_err(|e| {
                Error::Message(format!(
                    "Титры, {:.3} с: {e}",
                    frame as f64 / f64::from(fps)
                ))
            })?;
            let k = cached.len();
            let file = fs::File::options()
                .create_new(true)
                .write(true)
                .open(input.path.join(format!("{k}.png")))?;
            input.files += 1;
            image::codecs::png::PngEncoder::new(std::io::BufWriter::new(file))
                .write_image(
                    &raster.rgba,
                    raster.size[0],
                    raster.size[1],
                    image::ExtendedColorType::Rgba8,
                )
                .map_err(|e| Error::Message(format!("Кадр титров: {e}")))?;
            cached.insert(key, k);
            k
        };
        let duration = micros(*next, fps) - micros(frame, fps);
        let _ = writeln!(
            script,
            "file '{k}.png'\noption framerate {fps}\nduration {}.{:06}",
            duration / 1_000_000,
            duration % 1_000_000
        );
        final_id = k;
    }
    // A final packet lets FFmpeg honour the last duration instead of the PNG demuxer duration.
    let _ = writeln!(script, "file '{final_id}.png'\noption framerate {fps}");
    let mut list = fs::File::options()
        .create_new(true)
        .write(true)
        .open(&input.list)?;
    input.wrote_list = true;
    list.write_all(script.as_bytes())?;
    Ok(Some(input))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn frame_boundary_uses_ceil_without_float_rounding() {
        assert_eq!([frame_at(501, 30), frame_at(1067, 30)], [16, 33]);
        assert_eq!([frame_at(501, 60), frame_at(1067, 60)], [31, 65]);
        assert_eq!([frame_at(1000, 30), frame_at(1000, 60)], [30, 60]);
        assert_eq!(micros(60, 60), 1_000_000);
    }
}
