//! Opt-in disposable local preview copies. Never changes a Document or export.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::{
    Error, Result, bounded,
    probe::find_tool,
    timing::{self, FrameIndex, IndexedPicture},
};

static ENCODING: AtomicBool = AtomicBool::new(false);
const BUDGET: u64 = 2 * 1024 * 1024 * 1024;
const MAX_COPY: u64 = 512 * 1024 * 1024;
const KIND: &str = "-p5b.mp4";

pub struct Proxy {
    path: PathBuf,
    pub index: FrameIndex,
    pub bytes: u64,
    origin: Option<[u64; 2]>,
}
impl Proxy {
    pub fn matches(&self, source: &FrameIndex) -> bool {
        self.origin.is_some() && self.origin == source.cache_token()
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn picture(&self, original: &FrameIndex, frame: IndexedPicture) -> Option<IndexedPicture> {
        original.index_of(frame).map(|i| self.index.picture_at(i))
    }
}

struct EncodePermit;
impl Drop for EncodePermit {
    fn drop(&mut self) {
        ENCODING.store(false, Ordering::Release);
    }
}

struct Stage(PathBuf);
impl Drop for Stage {
    fn drop(&mut self) {
        if timing::cache_file(&self.0) {
            let _ = fs::remove_file(&self.0);
        }
    }
}

/// One bounded transcode in the R5 profile. Original timing is checked before
/// reuse and after encode; only a passed proxy is committed or returned.
pub fn prepare(path: &Path, original: &FrameIndex, cancel: &AtomicBool) -> Result<Proxy> {
    bounded::check_cancel(cancel)?;
    let (source, identity) = timing::identify(path)?;
    if original.cache_token() != Some(identity.0) {
        return Err(Error::Message(
            "Оригинал изменился: прокси для него не соответствует индексу".into(),
        ));
    }
    if original.alpha {
        return Err(Error::Message(
            "Прозрачный исходник: используется оригинал, чтобы не потерять альфа-канал".into(),
        ));
    }
    let dir = timing::local_cache("proxy")?;
    let published = dir.join(format!("{}{KIND}", identity.stem()));
    if ENCODING.swap(true, Ordering::Acquire) {
        return Err(Error::Message("Очередь прокси уже занята".into()));
    }
    let _permit = EncodePermit;
    if timing::cache_file(&published) {
        match verify(&published, original, cancel) {
            Ok(proxy) => return Ok(proxy),
            Err(error) => {
                bounded::check_cancel(cancel)?;
                tracing::warn!(%error,"Старый прокси не прошёл проверку; используется оригинал");
            }
        }
    }
    if original.sar[0] != original.sar[1] || original.rotation % 90 != 0 {
        return Err(Error::Message(
            "Прокси недоступен для этого поворота или формы пикселя; используется оригинал".into(),
        ));
    }
    timing::prune(&dir, KIND, &published, BUDGET - MAX_COPY)?;
    let ffmpeg = find_tool("ffmpeg").ok_or(Error::ToolchainMissing)?;
    let stage = Stage(dir.join(format!("{}.part.mp4", freecut_core::new_id())));
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&stage.0)?;
    // Match exact seek and export when two decoded pictures share a PTS.
    // MP4 muxing must not silently keep the second picture at that time.
    let scale = "select='isnan(prev_selected_pts)+gt(pts,prev_selected_pts)',scale=w='min(iw,640)':h='min(ih,360)':force_original_aspect_ratio=decrease:force_divisible_by=2,setsar=1";
    let mut command = Command::new(ffmpeg);
    command
        .args([
            "-y",
            "-nostdin",
            "-v",
            "error",
            "-threads",
            "2",
            "-filter_threads",
            "1",
            "-copyts",
            "-start_at_zero",
            "-protocol_whitelist",
            "file",
            "-i",
        ])
        .arg(&source)
        .args([
            "-map",
            "0:V:0",
            "-an",
            "-sn",
            "-dn",
            "-map_metadata",
            "-1",
            "-vf",
            scale,
            "-fps_mode",
            "passthrough",
            "-enc_time_base",
            &original.base.to_string(),
            "-video_track_timescale",
            &original.base.den.to_string(),
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-threads",
            "2",
            "-preset",
            "veryfast",
            "-crf",
            "23",
            "-g",
            "12",
            "-keyint_min",
            "1",
            "-bf",
            "0",
            "-avoid_negative_ts",
            "disabled",
            "-fs",
            &MAX_COPY.to_string(),
            "-f",
            "mp4",
        ])
        .arg(&stage.0);
    bounded::capture(&mut command, 0, Duration::from_secs(10 * 60), cancel)?;
    let computed = verify(&stage.0, original, cancel)?;
    if identity != timing::identify(&source)?.1 {
        return Err(Error::Message(
            "Оригинал изменился при создании прокси".into(),
        ));
    }
    bounded::check_cancel(cancel)?;
    if published.exists() && !timing::cache_file(&published) {
        return Err(Error::Message("Небезопасный путь к прокси".into()));
    }
    fs::rename(&stage.0, &published)?;
    timing::prune(&dir, KIND, &published, BUDGET)?;
    Ok(Proxy {
        path: published,
        ..computed
    })
}
fn verify(path: &Path, original: &FrameIndex, cancel: &AtomicBool) -> Result<Proxy> {
    if !timing::cache_file(path) {
        return Err(Error::Message("Временный прокси не является файлом".into()));
    }
    let bytes = fs::metadata(path)?.len();
    if bytes == 0 || bytes > MAX_COPY {
        return Err(Error::Message("Прокси вышел за предел размера".into()));
    }
    let proxy = timing::scan(path, cancel)?;
    let (a, b) = (original.base, proxy.base);
    let pa = |t: i64| i128::from(t) * i128::from(a.num) * i128::from(b.den);
    let pb = |t: i64| i128::from(t) * i128::from(b.num) * i128::from(a.den);
    let oa = original.ticks().next().unwrap_or(0);
    let ob = proxy.ticks().next().unwrap_or(0);
    let [w, h] = original.display_size();
    let [x, y] = proxy.display_size();
    let shape_error = (i128::from(w) * i128::from(y) - i128::from(h) * i128::from(x)).abs();
    if proxy.len() != original.len()
        || !original
            .ticks()
            .zip(proxy.ticks())
            .all(|(ta, tb)| pa(ta - oa) == pb(tb - ob))
        || shape_error > 2 * i128::from(w.max(h))
        || proxy.rotation != 0
        || proxy.sar[0] != proxy.sar[1]
        || x > 640
        || y > 360
    {
        return Err(Error::Message(
            "Прокси не прошёл покадровую проверку времени или геометрии; используется оригинал"
                .into(),
        ));
    }
    Ok(Proxy {
        path: path.to_owned(),
        index: proxy,
        bytes,
        origin: original.cache_token(),
    })
}
