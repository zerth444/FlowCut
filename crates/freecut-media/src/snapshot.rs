//! One bounded local FFmpeg picture extraction, with an indexed exact path.
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::probe::find_tool;
use crate::{Error, Result, bounded, timing::IndexedPicture};

const MAX_SNAPSHOT_HEIGHT: u32 = 540;
const MAX_PNG: usize = 4 * 1024 * 1024;

pub fn snapshot_png(path: &Path, t: f64) -> Result<Vec<u8>> {
    snapshot_filtered(path, t, freecut_core::Filters::default())
}
pub fn snapshot_filtered(path: &Path, t: f64, filters: freecut_core::Filters) -> Result<Vec<u8>> {
    snapshot_cancelable(path, t, filters, &AtomicBool::new(false))
}
pub fn snapshot_cancelable(
    path: &Path,
    t: f64,
    filters: freecut_core::Filters,
    cancel: &AtomicBool,
) -> Result<Vec<u8>> {
    let t = t.max(0.0);
    decode(path, &format!("{t:.6}"), None, filters, cancel)
}

pub fn snapshot_exact_filtered(
    path: &Path,
    picture: IndexedPicture,
    filters: freecut_core::Filters,
    cancel: &AtomicBool,
) -> Result<Vec<u8>> {
    let seek = seek_seconds(picture.seek_us);
    match decode(path, &seek, Some(picture), filters, cancel) {
        Err(e) if picture.seek_us > 0 => {
            bounded::check_cancel(cancel)?;
            // Some containers index a random-access point after its display
            // timestamp. Try the canonical start, still requiring the exact tick.
            decode(path, "0", Some(picture), filters, cancel).map_err(|_| e)
        }
        result => result,
    }
}

pub(crate) fn seek_seconds(us: u64) -> String {
    format!("{}.{:06}", us / 1_000_000, us % 1_000_000)
}

fn decode(
    path: &Path,
    at: &str,
    exact: Option<IndexedPicture>,
    filters: freecut_core::Filters,
    cancel: &AtomicBool,
) -> Result<Vec<u8>> {
    let ffmpeg = find_tool("ffmpeg").ok_or(Error::ToolchainMissing)?;
    if !path.is_file() {
        return Err(Error::Unsupported {
            path: path.to_string_lossy().into_owned(),
        });
    }
    let plan = crate::grade::Plan::new(filters)?;
    bounded::check_cancel(cancel)?;
    let mut filter = format!(
        "scale=w='min(iw,960)':h='min(ih,{MAX_SNAPSHOT_HEIGHT})':force_original_aspect_ratio=decrease"
    );
    if let Some(color) = plan.chain(0) {
        filter = if plan.advanced() {
            format!("{filter},{color}")
        } else {
            format!("{color},{filter}")
        };
    }
    let mut command = plan.command(&ffmpeg)?;
    command.args([
        "-v",
        "error",
        "-nostdin",
        "-filter_threads",
        "1",
        "-threads",
        "2",
        "-protocol_whitelist",
        "file",
    ]);
    if let Some(picture) = exact {
        command.args(["-copyts", "-noaccurate_seek"]);
        filter = format!(
            "settb={},select='eq(pts,{})',{filter}",
            picture.base, picture.tick
        );
    }
    command
        .args(["-ss", at, "-i"])
        .arg(plan.path(path)?.as_ref())
        .args([
            "-map",
            "0:V:0",
            "-frames:v",
            "1",
            "-vf",
            &filter,
            "-fps_mode",
            "passthrough",
            "-f",
            "image2pipe",
            "-c:v",
            "png",
            "-threads",
            "1",
            "pipe:1",
        ]);
    let output = bounded::capture(&mut command, MAX_PNG, Duration::from_secs(6), cancel)?;
    if output.is_empty() {
        return Err(Error::Parse(
            "FFmpeg не вернул запрошенную метку кадра".into(),
        ));
    }
    Ok(output)
}
