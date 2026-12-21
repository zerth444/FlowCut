//! Decoded picture timestamps shared by scrub, proxies and the render planner.
use std::fs::{self, File, Metadata};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use freecut_core::{
    Clip,
    animation::{FrameSpan, source_time},
};
use serde_json::Value;

use crate::{Error, Result, bounded, probe::find_tool};

const MAX_FRAMES: usize = 300_000;
const MAX_INDEX_OUTPUT: usize = 24 * 1024 * 1024;
const MAX_SIDECAR: u64 = 128 + MAX_FRAMES as u64 * 9;
const MAX_CACHE_BYTES: u64 = 128 * 1024 * 1024;
static PROBES: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimeBase {
    pub num: u32,
    pub den: u32,
}
impl TimeBase {
    pub fn seconds(self, tick: i64) -> f64 {
        tick as f64 * f64::from(self.num) / f64::from(self.den)
    }
}
impl std::fmt::Display for TimeBase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.num, self.den)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Picture {
    tick: i64,
    sync: bool,
}

#[derive(Debug)]
pub struct FrameIndex {
    pub base: TimeBase,
    pub origin_us: i64,
    pub origin_tick: Option<i64>,
    pub rotation: i16,
    pub coded_size: [u32; 2],
    pub sar: [u32; 2],
    pub alpha: bool,
    identity: Option<Identity>,
    pictures: Vec<Picture>,
    syncs: Vec<usize>,
    uniform: bool,
    regular_rate: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IndexedPicture {
    pub tick: i64,
    pub seek_us: u64,
    pub base: TimeBase,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ExactClip {
    pub span: FrameSpan,
    pub visible_start: u64,
    pub seek_us: u64,
    pub origin_us: i64,
    pub origin_tick: Option<i64>,
    pub base: TimeBase,
}

impl FrameIndex {
    pub fn cache_token(&self) -> Option<[u64; 2]> {
        self.identity.map(|i| i.0)
    }
    pub fn len(&self) -> usize {
        self.pictures.len()
    }
    pub fn is_empty(&self) -> bool {
        self.pictures.is_empty()
    }
    pub fn is_variable(&self) -> bool {
        !self.uniform
    }
    pub fn ticks(&self) -> impl ExactSizeIterator<Item = i64> + '_ {
        self.pictures.iter().map(|p| p.tick)
    }
    pub fn relative_seconds(&self, tick: i64) -> f64 {
        let n = self.origin_tick.map_or_else(
            || {
                i128::from(tick) * i128::from(self.base.num) * 1_000_000
                    - i128::from(self.origin_us) * i128::from(self.base.den)
            },
            |origin| {
                (i128::from(tick) - i128::from(origin)) * i128::from(self.base.num) * 1_000_000
            },
        );
        n as f64 / (f64::from(self.base.den) * 1_000_000.)
    }
    fn preroll(&self, i: usize) -> u64 {
        let key = self.syncs.partition_point(|&idx| idx <= i).checked_sub(1);
        let seconds = key.map_or(0.0, |k| {
            self.relative_seconds(self.pictures[self.syncs[k]].tick)
        });
        // Input -ss is relative to format start. Keep a one-µs margin because
        // rounding an indexed 1/90000 tick upwards can skip the desired sync.
        ((seconds * 1_000_000.0).floor() - 1.0).max(0.0) as u64
    }
    /// Last available picture, never the next picture. Allow only machine epsilon
    /// at exact client frame boundaries (far below the shortest supported tick).
    pub fn picture(&self, t: f64) -> Option<IndexedPicture> {
        if !t.is_finite() {
            return None;
        }
        let limit = t + 1e-10;
        let i = self
            .pictures
            .partition_point(|p| self.relative_seconds(p.tick) <= limit)
            .checked_sub(1)?;
        Some(self.picture_at(i))
    }
    pub fn first_relative(&self) -> f64 {
        self.relative_seconds(self.pictures[0].tick)
    }
    pub fn picture_at(&self, index: usize) -> IndexedPicture {
        IndexedPicture {
            tick: self.pictures[index].tick,
            seek_us: self.preroll(index),
            base: self.base,
        }
    }
    pub fn index_of(&self, picture: IndexedPicture) -> Option<usize> {
        self.pictures
            .binary_search_by_key(&picture.tick, |p| p.tick)
            .ok()
    }
    pub fn display_size(&self) -> [u32; 2] {
        let [w, h] = self.coded_size;
        if self.rotation.rem_euclid(180) == 90 {
            [h, w]
        } else {
            [w, h]
        }
    }

    fn new(
        base: TimeBase,
        origin_us: i64,
        origin_tick: Option<i64>,
        rotation: i16,
        coded_size: [u32; 2],
        sar: [u32; 2],
        mut pictures: Vec<Picture>,
    ) -> Result<Self> {
        if pictures.is_empty()
            || pictures.len() > MAX_FRAMES
            || base.den == 0
            || base.num == 0
            || base.den > 1_000_000_000
            || base.num > 1_000_000
            || coded_size.contains(&0)
            || pictures
                .iter()
                .any(|p| (base.seconds(p.tick) - origin_us as f64 / 1e6).abs() > 7.0 * 86400.0)
        {
            return Err(Error::Parse(
                "неподдерживаемый или слишком большой индекс кадров".into(),
            ));
        }
        // Presentation order can differ from packet order (B frames). Keep the
        // first decoded picture when timestamps are equal; the filter uses the
        // same first-at-timestamp rule. Nonmonotonic decoder PTS are unusual;
        // mark them for fallback rather than falsely match frame content.
        if pictures.windows(2).any(|p| p[0].tick > p[1].tick) {
            return Err(Error::Parse(
                "немонотонные метки декодированных кадров".into(),
            ));
        }
        let raw_count = pictures.len();
        pictures.dedup_by_key(|p| p.tick);
        let duplicates = pictures.len() != raw_count;
        let syncs = pictures
            .iter()
            .enumerate()
            .filter_map(|(i, p)| p.sync.then_some(i))
            .collect();
        let mut timing = Self {
            base,
            origin_us,
            origin_tick,
            rotation,
            coded_size,
            sar,
            alpha: false,
            identity: None,
            pictures,
            syncs,
            uniform: true,
            regular_rate: None,
        };
        if timing.pictures.len() > 2 {
            let (mut min, mut max) = (i64::MAX, 0);
            for p in timing.pictures.windows(2) {
                let step = p[1].tick - p[0].tick;
                min = min.min(step);
                max = max.max(step);
            }
            timing.uniform = max - min <= 1;
        }
        if timing.uniform
            && !duplicates
            && timing.pictures.len() >= 2
            && timing.first_relative().abs() < 1e-9
        {
            let rate = ((timing.pictures.len() - 1) as f64
                / timing.relative_seconds(timing.pictures[timing.pictures.len() - 1].tick))
            .round() as u32;
            if [24, 25, 30, 50, 60].contains(&rate)
                && timing.pictures.iter().enumerate().all(|(n, p)| {
                    let actual = timing.relative_seconds(p.tick);
                    let desired = n as f64 / f64::from(rate);
                    (actual - desired).abs() < 1e-9
                })
            {
                timing.regular_rate = Some(rate);
            }
        }
        Ok(timing)
    }

    /// Keep the R4 path only for proven 1:1 synchronous samples.
    pub(crate) fn exact_clip(&self, clip: &Clip, fps: u32) -> Option<ExactClip> {
        let span = FrameSpan::new(clip.track_start, clip.duration(), fps);
        let aligned = (clip.source_in * f64::from(fps)).fract().abs() < 1e-9
            || ((clip.source_in * f64::from(fps)).fract().abs() - 1.).abs() < 1e-9;
        if self.regular_rate == Some(fps)
            && aligned
            && span.phase < 1e-9
            && (clip.speed - 1.0).abs() < 1e-9
        {
            return None;
        }
        let near = source_time(clip.source_in, span.phase, clip.speed);
        let seek_us = self.picture(near).map_or(0, |p| p.seek_us);
        let present = clip.track_start + ((self.first_relative() - clip.source_in) / clip.speed);
        let visible_start = FrameSpan::new(present.max(clip.track_start), 0.0, fps).first;
        Some(ExactClip {
            span,
            seek_us,
            visible_start,
            origin_us: self.origin_us,
            origin_tick: self.origin_tick,
            base: self.base,
        })
    }
}

/// Input PTS → exact clip-local output clock before the up-rounded CFR filter.
/// Shared by export and indexed streaming preview; all interpolated numbers
/// originate from validated local clip settings and the rational index.
pub(crate) fn clip_clock(
    base: TimeBase,
    origin_tick: Option<i64>,
    origin_us: i64,
    shift_seconds: f64,
    speed: f64,
) -> String {
    let mutable_origin = origin_tick.map_or(String::new(), |t| format!("setpts=PTS-({t}),"));
    let origin_ns = if origin_tick.is_some() {
        0
    } else {
        i128::from(origin_us) * 1000
    };
    let shift_ns = shift_seconds * 1e9;
    format!(
        "settb={base},select='isnan(prev_selected_pts)+gt(pts,prev_selected_pts)',{mutable_origin}settb=1/1000000000,setpts='ceil((PTS-({origin_ns}))/{speed:.12}-({shift_ns:.8})-0.1)'"
    )
}

fn timing_failure() -> Error {
    Error::Parse("ffprobe не вернул реальные метки декодированных кадров".into())
}

/// Non-cryptographic cache identity, never used to authenticate data. The three
/// sampled ranges also notice common file swaps with the same size and mtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Identity(pub [u64; 2]);
impl Identity {
    pub fn stem(self) -> String {
        format!("{:016x}{:016x}", self.0[0], self.0[1])
    }
}
pub(crate) fn identify(path: &Path) -> Result<(PathBuf, Identity)> {
    fingerprint(path, true)
}
pub(crate) fn fingerprint(path: &Path, video_only: bool) -> Result<(PathBuf, Identity)> {
    let path = fs::canonicalize(path)?;
    let mut file = File::open(&path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(Error::Unsupported {
            path: path.to_string_lossy().into_owned(),
        });
    }
    // File protocol alone does not stop ffmpeg manifest/demuxers opening other
    // local files. This feature only indexes known single-container suffixes.
    if video_only
        && !path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "mp4"
                        | "mov"
                        | "m4v"
                        | "mkv"
                        | "webm"
                        | "avi"
                        | "mts"
                        | "m2ts"
                        | "mpg"
                        | "mpeg"
                        | "ts"
                        | "3gp"
                        | "wmv"
                        | "ogv"
                )
            })
    {
        return Err(Error::Parse(
            "для этого контейнера точный локальный индекс недоступен".into(),
        ));
    }
    let mut a = 0xcbf2_9ce4_8422_2325_u64;
    let mut b = 0x6eed_0e9d_a4d9_4a4f_u64;
    let mut mix = |bytes: &[u8]| {
        for &x in bytes {
            a = (a ^ u64::from(x)).wrapping_mul(0x100_0000_01b3);
            b = (b ^ (u64::from(x) + 1))
                .rotate_left(7)
                .wrapping_mul(0x9e37_79b1);
        }
    };
    mix(path.as_os_str().as_encoded_bytes());
    mix(&metadata.len().to_le_bytes());
    if let Ok(m) = metadata.modified() {
        match m.duration_since(UNIX_EPOCH) {
            Ok(d) => mix(&d.as_nanos().to_le_bytes()),
            Err(e) => {
                mix(&(-i128::try_from(e.duration().as_nanos()).unwrap_or(i128::MAX)).to_le_bytes())
            }
        }
    }
    let mut sample = [0; 4096];
    for start in [
        0,
        metadata.len().saturating_sub(4096) / 2,
        metadata.len().saturating_sub(4096),
    ] {
        file.seek(SeekFrom::Start(start))?;
        let n = file.read(&mut sample)?;
        mix(&sample[..n]);
    }
    Ok((path, Identity([a, b])))
}

fn is_reparse(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// The root may live on another volume but no cache component may be a
/// junction or symlink. Eviction only removes direct owned child files.
pub(crate) fn local_cache(child: &str) -> Result<PathBuf> {
    let profile = freecut_core::project::data_dir();
    fs::create_dir_all(&profile)?;
    if is_reparse(&fs::symlink_metadata(&profile)?) {
        return Err(Error::Message("Профиль кэша является ссылкой".into()));
    }
    let dir = profile.join(child);
    fs::create_dir_all(&dir)?;
    let canonical = fs::canonicalize(&dir)?;
    if is_reparse(&fs::symlink_metadata(&dir)?)
        || canonical.parent() != Some(fs::canonicalize(&profile)?.as_path())
    {
        return Err(Error::Message("Папка кэша находится вне профиля".into()));
    }
    Ok(canonical)
}

pub(crate) fn cache_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && !is_reparse(&m))
}

pub(crate) fn prune(dir: &Path, suffix: &str, keep: &Path, limit: u64) -> Result<()> {
    let mut list = Vec::new();
    let mut total = 0_u64;
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(stem) = name.strip_suffix(suffix) else {
            continue;
        };
        if stem.len() != 32 || !stem.bytes().all(|b| b.is_ascii_hexdigit()) || !cache_file(&path) {
            continue;
        }
        let meta = fs::metadata(&path)?;
        total = total.saturating_add(meta.len());
        list.push((meta.modified().unwrap_or(UNIX_EPOCH), meta.len(), path));
    }
    list.sort_unstable_by_key(|i| i.0);
    for (_, size, path) in list {
        if total <= limit {
            break;
        }
        if path != keep
            && path.parent() == Some(dir)
            && cache_file(&path)
            && fs::remove_file(&path).is_ok()
        {
            total = total.saturating_sub(size);
        }
    }
    if total > limit {
        return Err(Error::Message("Лимит локального кэша исчерпан".into()));
    }
    Ok(())
}

/// Optional use of disk cache; failure to read/write does not affect correctness.
pub fn index(path: &Path, cancel: &AtomicBool) -> Result<FrameIndex> {
    index_with_budget(path, cancel, false)
}
/// An explicit proxy request can spend longer on the same bounded index.
pub fn index_with_budget(path: &Path, cancel: &AtomicBool, extended: bool) -> Result<FrameIndex> {
    let (path, id) = identify(path)?;
    let disk = local_cache("pts")
        .ok()
        .map(|dir| dir.join(format!("{}.fci", id.stem())));
    if let Some(disk) = &disk
        && let Some(found) = read_sidecar(disk, id)
    {
        bounded::check_cancel(cancel)?;
        return Ok(found);
    }
    let mut pts = scan_with_budget(&path, cancel, extended)?;
    if id != identify(&path)?.1 {
        return Err(Error::Parse("Исходник изменился во время анализа".into()));
    }
    pts.identity = Some(id);
    if let Some(path) = disk {
        let _ = write_sidecar(&path, id, &pts);
    }
    Ok(pts)
}

struct ProbeSlot;
impl ProbeSlot {
    fn get(cancel: &AtomicBool) -> Result<Self> {
        let until = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            bounded::check_cancel(cancel)?;
            if PROBES.load(Ordering::Relaxed) < 2 && {
                let n = PROBES.load(Ordering::Relaxed);
                n < 2
                    && PROBES
                        .compare_exchange_weak(n, n + 1, Ordering::Acquire, Ordering::Relaxed)
                        .is_ok()
            } {
                return Ok(Self);
            }
            if std::time::Instant::now() >= until {
                return Err(Error::Message("Очередь анализа медиа занята".into()));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
impl Drop for ProbeSlot {
    fn drop(&mut self) {
        PROBES.fetch_sub(1, Ordering::Release);
    }
}

pub(crate) fn scan(path: &Path, cancel: &AtomicBool) -> Result<FrameIndex> {
    scan_with_budget(path, cancel, true)
}
fn scan_with_budget(path: &Path, cancel: &AtomicBool, extended: bool) -> Result<FrameIndex> {
    let _slot = ProbeSlot::get(cancel)?;
    let tool = find_tool("ffprobe").ok_or(Error::ToolchainMissing)?;
    let mut cmd = Command::new(&tool);
    // Determine container identity from the actual stream header before
    // interpreting decoded PTS, select non-attachment video as in FFmpeg.
    cmd.args(["-v","error","-protocol_whitelist","file","-select_streams","V:0","-show_entries",
        "stream=index,codec_name,width,height,start_pts,time_base,sample_aspect_ratio,pix_fmt:stream_tags=alpha_mode:stream_side_data=rotation:format=start_time",
        "-of","json"]).arg(path);
    let metadata = bounded::capture(&mut cmd, 128 * 1024, Duration::from_secs(5), cancel)?;
    let value: Value = serde_json::from_slice(&metadata).map_err(|_| timing_failure())?;
    let stream = value.pointer("/streams/0").ok_or_else(timing_failure)?;
    let frac = |value: &str, separator: char| -> Option<[u32; 2]> {
        let (a, b) = value.split_once(separator)?;
        let (a, b) = (a.parse().ok()?, b.parse().ok()?);
        (a > 0 && b > 0).then_some([a, b])
    };
    let [num, den] = stream["time_base"]
        .as_str()
        .and_then(|r| frac(r, '/'))
        .ok_or_else(timing_failure)?;
    let base = TimeBase { num, den };
    let origin_us = value
        .pointer("/format/start_time")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|t| t.is_finite())
        .map(|s| (s * 1_000_000.).round() as i64)
        .or_else(|| {
            stream["start_pts"]
                .as_i64()
                .map(|p| (base.seconds(p) * 1e6).round() as i64)
        })
        .unwrap_or(0);
    let origin_tick = stream["start_pts"].as_i64().filter(|p| {
        let micros = i128::from(*p) * i128::from(base.num) * 1_000_000
            - i128::from(origin_us) * i128::from(base.den);
        micros.abs() * 2 <= i128::from(base.den)
    });
    let rotation = stream["side_data_list"]
        .as_array()
        .and_then(|all| all.iter().find_map(|s| s["rotation"].as_i64()))
        .unwrap_or(0)
        .rem_euclid(360) as i16;
    let coded_size = ["width", "height"]
        .map(|s| stream[s].as_u64().unwrap_or(0).min(u64::from(u32::MAX)) as u32);
    let sar = stream["sample_aspect_ratio"]
        .as_str()
        .and_then(|r| frac(r, ':'))
        .unwrap_or([1, 1]);
    let mut cmd = Command::new(tool);
    cmd.args([
        "-v",
        "error",
        "-threads",
        "2",
        "-protocol_whitelist",
        "file",
        "-select_streams",
        "V:0",
        "-show_frames",
        "-show_entries",
        "frame=key_frame,best_effort_timestamp",
        "-of",
        "compact=p=0:nk=0",
    ])
    .arg(path);
    let output = bounded::capture(
        &mut cmd,
        MAX_INDEX_OUTPUT,
        Duration::from_secs(if extended { 180 } else { 30 }),
        cancel,
    )?;
    let out = std::str::from_utf8(&output).map_err(|_| timing_failure())?;
    let mut pictures = Vec::new();
    for line in out.lines().filter(|l| l.starts_with("key_frame=")) {
        let mut fields = line.split('|');
        let sync = fields.next() == Some("key_frame=1");
        let tick = fields
            .find_map(|field| field.strip_prefix("best_effort_timestamp="))
            .and_then(|s| s.parse::<i64>().ok())
            .ok_or_else(timing_failure)?;
        if pictures.len() >= MAX_FRAMES {
            return Err(Error::Message(
                "Индекс больше 300 000 кадров; доступно обычное превью".into(),
            ));
        }
        pictures.push(Picture { tick, sync });
    }
    let mut frames = FrameIndex::new(
        base,
        origin_us,
        origin_tick,
        rotation,
        coded_size,
        sar,
        pictures,
    )?;
    let pix_fmt = stream["pix_fmt"].as_str().unwrap_or("");
    frames.alpha = [
        "yuva", "rgba", "argb", "bgra", "abgr", "gbrap", "ayuv", "ya", "pal8", "vuya",
    ]
    .iter()
    .any(|format| pix_fmt.starts_with(format))
        || stream
            .pointer("/tags/alpha_mode")
            .and_then(Value::as_str)
            .is_some_and(|flag| flag == "1");
    Ok(frames)
}

fn write_sidecar(path: &Path, id: Identity, pts: &FrameIndex) -> Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    // Atomic create/rename; only this operation's uniquely named temp is removed.
    let tmp = parent.join(format!("{}.part", freecut_core::new_id()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)?;
    let result = (|| -> Result<()> {
        let mut buf = Vec::with_capacity(64 + pts.pictures.len() * 9);
        buf.extend(b"FCPTS008");
        for word in id.0 {
            buf.extend(word.to_le_bytes());
        }
        buf.extend(pts.origin_us.to_le_bytes());
        buf.extend(pts.origin_tick.unwrap_or(i64::MIN).to_le_bytes());
        buf.extend(pts.regular_rate.unwrap_or(0).to_le_bytes());
        buf.push(u8::from(pts.alpha));
        buf.extend(pts.rotation.to_le_bytes());
        for word in [
            pts.base.num,
            pts.base.den,
            pts.coded_size[0],
            pts.coded_size[1],
            pts.sar[0],
            pts.sar[1],
        ] {
            buf.extend(word.to_le_bytes());
        }
        for picture in &pts.pictures {
            buf.extend(picture.tick.to_le_bytes());
            buf.push(u8::from(picture.sync));
        }
        let checksum = sidecar_checksum(&buf);
        buf.extend(checksum.to_le_bytes());
        file.write_all(&buf)?;
        drop(file);
        if !path.exists() || cache_file(path) {
            fs::rename(&tmp, path)?;
        }
        prune(parent, ".fci", path, MAX_CACHE_BYTES)
    })();
    let _ = fs::remove_file(tmp);
    result
}

fn sidecar_checksum(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |state, &byte| {
            (state ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
        })
}
fn read_sidecar(path: &Path, id: Identity) -> Option<FrameIndex> {
    if !cache_file(path) {
        return None;
    }
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(MAX_SIDECAR + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_SIDECAR {
        return None;
    }
    let (mut s, check) = bytes.split_at_checked(bytes.len().checked_sub(8)?)?;
    if check != sidecar_checksum(s).to_le_bytes() {
        return None;
    }
    if s.split_off(..8)? != b"FCPTS008" {
        return None;
    }
    for word in id.0 {
        if s.split_off(..8)? != word.to_le_bytes() {
            return None;
        }
    }
    let origin_us = i64::from_le_bytes(s.split_off(..8)?.try_into().ok()?);
    let tick = i64::from_le_bytes(s.split_off(..8)?.try_into().ok()?);
    let origin_tick = (tick != i64::MIN).then_some(tick);
    let regular = u32::from_le_bytes(s.split_off(..4)?.try_into().ok()?);
    let alpha = s.split_off(..1)?[0] == 1;
    let rotation = i16::from_le_bytes(s.split_off(..2)?.try_into().ok()?);
    let mut word = || Some(u32::from_le_bytes(s.split_off(..4)?.try_into().ok()?));
    let base = TimeBase {
        num: word()?,
        den: word()?,
    };
    let coded_size = [word()?, word()?];
    let sar = [word()?, word()?];
    let list = s.as_chunks::<9>();
    if !list.1.is_empty() || list.0.is_empty() || list.0.len() > MAX_FRAMES {
        return None;
    }
    let pictures = list
        .0
        .iter()
        .map(|p| Picture {
            tick: i64::from_le_bytes(*p.first_chunk::<8>().unwrap_or(&[0; 8])),
            sync: p[8] == 1,
        })
        .collect();
    let mut index = FrameIndex::new(
        base,
        origin_us,
        origin_tick,
        rotation,
        coded_size,
        sar,
        pictures,
    )
    .ok()?;
    if index.regular_rate != Some(regular) {
        index.regular_rate = None;
    }
    index.alpha = alpha;
    index.identity = Some(id);
    Some(index)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rational_oracle_signed_offset_duplicates_and_hold() {
        let pts = FrameIndex::new(
            TimeBase { num: 1, den: 24000 },
            0,
            None,
            90,
            [96, 64],
            [1, 1],
            [48001, 48673, 48673, 49591]
                .into_iter()
                .map(|tick| Picture {
                    tick,
                    sync: tick == 48001,
                })
                .collect(),
        )
        .ok();
        let Some(pts) = pts else {
            panic!("fixture index");
        };
        assert_eq!(pts.ticks().collect::<Vec<_>>(), [48001, 48673, 49591]);
        assert_eq!(pts.display_size(), [64, 96]);
        assert_eq!(pts.picture(1.999), None);
        assert_eq!(pts.picture(2.027).map(|p| p.tick), Some(48001));
        assert_eq!(pts.picture(48673. / 24000.).map(|p| p.tick), Some(48673));
        assert_eq!(pts.picture(2.064).map(|p| p.tick), Some(48673));
        assert_eq!(pts.picture(400.).map(|p| p.tick), Some(49591));
        assert_eq!(pts.picture(2.04).map(|p| p.seek_us), Some(2_000_040));
        let signed = FrameIndex::new(
            TimeBase { num: 1, den: 1000 },
            -37_000,
            Some(-37),
            0,
            [2, 2],
            [1, 1],
            [-37, -14, 105]
                .into_iter()
                .map(|tick| Picture {
                    tick,
                    sync: tick == -37,
                })
                .collect(),
        )
        .ok();
        assert_eq!(
            signed.and_then(|p| p.picture(0.001)).map(|p| p.tick),
            Some(-37)
        );
    }
}
