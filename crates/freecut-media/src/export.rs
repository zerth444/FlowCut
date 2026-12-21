//! Фоновый экспорт таймлайна в MP4 через локальный FFmpeg.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use freecut_core::{AssetKind, Document, Fade, new_id, project::ExportSettings};

use crate::{
    Error, Result,
    probe::{find_tool, hide_console},
};

pub fn tempo_chain(speed: f64) -> Option<Vec<f64>> {
    let mut rate = speed.clamp(0.25, 4.0);
    if (rate - 1.0).abs() < 1e-6 {
        return None;
    }
    let mut stages = Vec::new();
    while rate < 0.5 {
        stages.push(0.5);
        rate *= 2.0;
    }
    while rate > 2.0 {
        stages.push(2.0);
        rate /= 2.0;
    }
    stages.push(rate);
    Some(stages)
}

pub fn render(
    doc: &Document,
    dir: &Path,
    settings: ExportSettings,
    cancel: &AtomicBool,
    progress: impl Fn(f64) + Sync,
) -> Result<Option<PathBuf>> {
    render_named(doc, dir, &doc.display_name(), settings, cancel, progress)
}

pub fn render_named(
    doc: &Document,
    dir: &Path,
    name: &str,
    settings: ExportSettings,
    cancel: &AtomicBool,
    progress: impl Fn(f64) + Sync,
) -> Result<Option<PathBuf>> {
    render_named_report(doc, dir, name, settings, cancel, progress, |_| {})
}

/// Also report which originals could not be indexed, without silently promising
/// exact frame timing for the legacy fallback.
pub fn render_named_report(
    doc: &Document,
    dir: &Path,
    name: &str,
    settings: ExportSettings,
    cancel: &AtomicBool,
    progress: impl Fn(f64) + Sync,
    fallback: impl Fn(&Path),
) -> Result<Option<PathBuf>> {
    freecut_core::project::validate(doc)?;
    let missing = crate::relink::export_missing(doc, cancel);
    if cancel.load(Ordering::Relaxed) {
        return Ok(None);
    }
    if !missing.is_empty() {
        let shown = missing
            .iter()
            .take(6)
            .map(|n| n.expected.display_name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(Error::Message(format!(
            "Файл источника отсутствует. Недоступно активных исходников ({}): {shown}. Откройте «Найти исходники».",
            missing.len()
        )));
    }
    let duration = doc.timeline.end_time();
    if duration <= 0.0 {
        return Err(Error::Message(
            "Добавьте клипы на таймлайн перед экспортом".into(),
        ));
    }
    let ffmpeg = find_tool("ffmpeg").ok_or(Error::ToolchainMissing)?;
    let fps = settings.fps;
    let height = settings.height;
    if ![24, 25, 30, 50, 60].contains(&fps) || ![720, 1080, 1440, 2160].contains(&height) {
        return Err(Error::Message("Неверные настройки экспорта".into()));
    }
    let [width, height] = doc.timeline.canvas.dimensions(height);
    let mut exact = HashMap::new();
    let mut by_original = BTreeMap::<&Path, Vec<&freecut_core::Clip>>::new();
    for clip in doc
        .timeline
        .video_tracks()
        .filter(|t| t.plays_video())
        .flat_map(|t| &t.clips)
    {
        let Some(asset) = doc
            .asset(clip.asset_id)
            .filter(|a| a.kind == AssetKind::Video)
        else {
            continue;
        };
        if !asset.path.is_file() {
            return Err(Error::Message(format!(
                "Файл источника отсутствует: {}",
                asset.path.display()
            )));
        }
        by_original.entry(&asset.path).or_default().push(clip);
    }
    for (path, clips) in by_original {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        match crate::timing::index(path, cancel) {
            Ok(index) => {
                for clip in clips {
                    if let Some(plan) = index.exact_clip(clip, fps) {
                        exact.insert(clip.id, plan);
                    }
                }
            }
            Err(_) if cancel.load(Ordering::Relaxed) => return Ok(None),
            Err(error) => {
                tracing::warn!(?path,%error,"Экспорт без точного индекса кадров");
                fallback(path);
            }
        }
    }
    if cancel.load(Ordering::Relaxed) {
        return Ok(None);
    }
    let animated_video = !exact.is_empty()
        || doc
            .timeline
            .video_tracks()
            .filter(|t| t.plays_video())
            .flat_map(|t| &t.clips)
            .any(|clip| {
                clip.animation.video_animated()
                    && freecut_core::animation::FrameSpan::new(
                        clip.track_start,
                        clip.duration(),
                        fps,
                    )
                    .frames()
                        > 0
            });
    // An animated export includes every CFR frame whose PTS is in [0,duration).
    // Keep exact audio duration; do not change the legacy static command path.
    let output_time = if animated_video {
        freecut_core::animation::FrameSpan::new(0.0, duration, fps).end as f64 / f64::from(fps)
    } else {
        duration
    };

    let id = new_id();
    let script = dir.join(format!(".flowcut-{id}.txt"));
    let output = dir.join(format!(".flowcut-{id}.mp4"));
    let result = (|| {
        let caption_input = crate::caption_input::prepare(doc, dir, fps, duration, cancel)?;
        let mut grades = crate::grade::Batch::default();
        let (inputs, graph, copyts) = render_graph(
            doc,
            [width, height],
            fps,
            caption_input.is_some(),
            &exact,
            &mut grades,
            cancel,
        )?;
        fs::write(&script, graph)?;
        let hardware: &[&str] = if cfg!(target_os = "macos") {
            if settings.hevc {
                &["hevc_videotoolbox"]
            } else {
                &["h264_videotoolbox"]
            }
        } else if cfg!(windows) {
            if settings.hevc {
                &["hevc_nvenc", "hevc_qsv", "hevc_amf"]
            } else {
                &["h264_nvenc", "h264_qsv", "h264_amf"]
            }
        } else {
            &[]
        };
        let software = if settings.hevc { "libx265" } else { "libx264" };
        for codec in hardware.iter().copied().chain([software]) {
            if cancel.load(Ordering::Relaxed) {
                return Ok(None);
            }
            progress(0.0);
            let mut command = crate::grade::command(&ffmpeg, grades.dir())?;
            let changed_cwd = grades.dir().is_some();
            command.args(["-y", "-nostdin", "-hide_banner", "-loglevel", "error"]);
            if copyts {
                command.arg("-copyts");
            }
            for input in &inputs {
                match input {
                    Input::Audio(a) => a.append(
                        &mut command,
                        crate::grade::child_path(&a.path, changed_cwd)?.as_ref(),
                    ),
                    Input::Video {
                        path,
                        offset,
                        length,
                        exact,
                    } => {
                        command.args(["-protocol_whitelist", "file"]);
                        if *exact {
                            command.arg("-noaccurate_seek");
                        }
                        command.args(["-ss", offset]);
                        if let Some(length) = length {
                            command.args(["-t", &seconds(*length)]);
                        }
                        command
                            .arg("-i")
                            .arg(crate::grade::child_path(path, changed_cwd)?.as_ref());
                    }
                }
            }
            if let Some(text) = &caption_input {
                command
                    .args([
                        "-f",
                        "concat",
                        "-safe",
                        "0",
                        "-protocol_whitelist",
                        "file",
                        "-i",
                    ])
                    .arg(crate::grade::child_path(&text.list, changed_cwd)?.as_ref());
            }
            command
                .arg("-/filter_complex")
                .arg(crate::grade::child_path(&script, changed_cwd)?.as_ref())
                .args([
                    "-map",
                    "[video]",
                    "-map",
                    "[audio]",
                    "-t",
                    &seconds(output_time),
                    "-c:v",
                    codec,
                    "-pix_fmt",
                    "yuv420p",
                    "-c:a",
                    "aac",
                    "-b:a",
                    "192k",
                    "-movflags",
                    "+faststart",
                    "-progress",
                    "pipe:1",
                ]);
            if settings.hevc {
                command.args(["-tag:v", "hvc1"]);
            }
            if let Some(kbps) = settings.bitrate_kbps {
                command.args(["-b:v", &format!("{}k", kbps.clamp(500, 100_000))]);
            } else if codec == software {
                let crf = ["28", "21", "17"][usize::from(settings.quality.min(2))];
                command.args(["-preset", "fast", "-crf", crf]);
            } else {
                let base = [4_u64, 8, 16][usize::from(settings.quality.min(2))];
                let kbps =
                    (base * 1000 * u64::from(width) * u64::from(height) / (1920 * 1080)).max(500);
                command.args(["-b:v", &format!("{kbps}k")]);
            }
            command
                .arg(crate::grade::child_path(&output, changed_cwd)?.as_ref())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            hide_console(&mut command);
            match run(&mut command, duration, cancel, &progress) {
                Ok(true) if cancel.load(Ordering::Relaxed) => return Ok(None),
                Ok(true) => {
                    return publish(&output, dir, name).map(Some).map_err(Error::from);
                }
                Ok(false) => return Ok(None),
                Err(error) if codec != software => {
                    tracing::debug!(codec, %error, "кодировщик недоступен")
                }
                Err(error) => return Err(error),
            }
        }
        Err(Error::Message("Нет доступного кодировщика".into()))
    })();
    let _ = fs::remove_file(script);
    let _ = fs::remove_file(output);
    if cancel.load(Ordering::Relaxed) {
        Ok(None)
    } else {
        result
    }
}

enum Input {
    Video {
        path: PathBuf,
        offset: String,
        length: Option<f64>,
        exact: bool,
    },
    Audio(crate::audio::Input),
}

fn render_graph(
    doc: &Document,
    [width, height]: [u32; 2],
    fps: u32,
    captions: bool,
    exact: &HashMap<freecut_core::Id, crate::timing::ExactClip>,
    grades: &mut crate::grade::Batch,
    cancel: &AtomicBool,
) -> Result<(Vec<Input>, String, bool)> {
    use std::fmt::Write;
    let copyts = !exact.is_empty() || crate::audio::requires_copyts(doc, cancel)?;
    let mut inputs = Vec::new();
    let mut graph = format!("color=c=black:s={width}x{height}:r={fps}[base];\n");
    let mut video = "base".to_owned();

    for track in doc.timeline.tracks.iter().rev() {
        let mut under_previous = None;
        for (index, clip) in track.clips.iter().enumerate() {
            let Some(asset) = doc.asset(clip.asset_id) else {
                continue;
            };
            let span =
                freecut_core::animation::FrameSpan::new(clip.track_start, clip.duration(), fps);
            let plan = exact.get(&clip.id);
            let in_picture_range = |clip: &freecut_core::Clip| {
                exact.get(&clip.id).map_or_else(
                    || {
                        !clip.animation.video_animated()
                            || freecut_core::animation::FrameSpan::new(
                                clip.track_start,
                                clip.duration(),
                                fps,
                            )
                            .frames()
                                > 0
                    },
                    |p| p.visible_start.max(p.span.first) < p.span.end,
                )
            };
            let has_video =
                track.plays_video() && asset.kind != AssetKind::Audio && in_picture_range(clip);
            if !has_video {
                continue;
            }
            if !asset.path.is_file() {
                return Err(Error::Message(format!(
                    "Файл источника отсутствует: {}",
                    asset.path.display()
                )));
            }
            let idx = inputs.len();
            let image = asset.kind == AssetKind::Image;
            if let Some(plan) = plan {
                inputs.push(Input::Video {
                    path: asset.path.clone(),
                    offset: crate::snapshot::seek_seconds(plan.seek_us),
                    length: None,
                    exact: true,
                });
            } else {
                inputs.push(Input::Video {
                    path: asset.path.clone(),
                    offset: seconds(if image { 0.0 } else { clip.source_in }),
                    length: (!image).then_some(clip.source_duration),
                    exact: false,
                });
            }
            let len = clip.duration();
            let start = clip.track_start;
            if has_video {
                if let Some(plan) = plan {
                    // Preroll preserves timestamps. Normalize using the container's
                    // presentation origin, not the first video picture (it may be
                    // delayed relative to separately rendered original audio).
                    let clock = crate::timing::clip_clock(
                        plan.base,
                        plan.origin_tick,
                        plan.origin_us,
                        clip.source_in / clip.speed + plan.span.phase,
                        clip.speed,
                    );
                    let _ = write!(graph, "[{idx}:V:0]{clock},");
                } else {
                    let _ = write!(graph, "[{idx}:V:0]setpts=(PTS-STARTPTS)/{},", clip.speed);
                }
                if !clip.filters.is_default() {
                    let grade = grades.plan(clip.filters)?;
                    if let Some(chain) = grade.chain(idx) {
                        let _ = write!(graph, "{chain},");
                    }
                }
                let size = if asset.width > 0 && asset.height > 0 {
                    [asset.width, asset.height]
                } else {
                    let info = crate::probe::probe(&asset.path)?;
                    [info.width, info.height]
                };
                let (dx, dy, enable) = if clip.animation.video_animated() || plan.is_some() {
                    let tail = crate::animated_filter::video(
                        &mut graph,
                        idx,
                        clip,
                        size,
                        [width, height],
                        fps,
                        image,
                        len,
                        span,
                        plan,
                    );
                    (tail.x, tail.y, tail.enable)
                } else {
                    let layout = clip.transform.place(clip.framing, size, [width, height]);
                    let [x, y, cw, ch] = layout.source;
                    if [cw, ch] != size {
                        let _ = write!(graph, "crop={cw}:{ch}:{x}:{y}:exact=1,");
                    }
                    let [dx, dy] = layout.offset;
                    let [dw, dh] = layout.size;
                    let _ = write!(graph, "scale={dw}:{dh},setsar=1,");
                    if layout.opacity < 100 {
                        let opacity = f64::from(layout.opacity) / 100.0;
                        let _ = write!(graph, "format=rgba,colorchannelmixer=aa={opacity},");
                    }
                    graph.push_str("format=yuva420p,");
                    // Клонирование последнего кадра сохраняет длительность стоп-кадров и VFR.
                    let _ = write!(
                        graph,
                        "tpad=stop_mode=clone:stop_duration={},fps={fps},trim=duration={},",
                        seconds(if image { len } else { 2.0 / f64::from(fps) }),
                        seconds(len)
                    );
                    push_fades(
                        &mut graph,
                        "fade",
                        clip.video_fade,
                        clip.video_fade_out,
                        len,
                    );
                    let _ = writeln!(graph, "setpts=PTS-STARTPTS+{}/TB[v{idx}];", seconds(start));
                    (
                        dx.to_string(),
                        dy.to_string(),
                        format!("gte(t,{})*lt(t,{})", seconds(start), seconds(start + len)),
                    )
                };
                let overlap = track.overlap(index);
                let old = under_previous.take();
                if track.overlap(index + 1) > 0.0
                    && track
                        .clips
                        .get(index + 1)
                        .filter(|next| in_picture_range(next))
                        .and_then(|c| doc.asset(c.asset_id))
                        .is_some_and(|a| a.kind != AssetKind::Audio)
                {
                    let _ = writeln!(graph, "[{video}]split[q{idx}][u{idx}];");
                    under_previous = Some(format!("u{idx}"));
                    video = format!("q{idx}");
                }
                // Dissolve uses two composites over the same opaque backdrop, not two
                // sequential alpha fades. Outside the overlap only the current clip is used.
                let branch = old.as_deref().unwrap_or(&video);
                let _ = writeln!(
                    graph,
                    "[{branch}][v{idx}]overlay=x={dx}:y={dy}:alpha=straight:eof_action=pass:repeatlast=0:enable='{enable}'[o{idx}];"
                );
                if old.is_some() && overlap > 0.0 {
                    let blend = format!("clip((T-{})/{},0,1)", seconds(start), seconds(overlap));
                    let cutoff = if clip.animation.video_animated() || plan.is_some() {
                        format!("gte(round(T*{fps}),{})", span.end)
                    } else {
                        format!("gte(T,{})", seconds(start + len))
                    };
                    let _ = writeln!(
                        graph,
                        "[{video}][o{idx}]blend=all_expr='if({cutoff},A,A*(1-{blend})+B*{blend})'[d{idx}];"
                    );
                    video = format!("d{idx}");
                } else {
                    video = format!("o{idx}");
                }
            }
        }
    }
    let soundtrack = crate::audio::graph(doc, inputs.len(), copyts, cancel)?;
    inputs.extend(soundtrack.inputs.into_iter().map(Input::Audio));
    if captions {
        let i = inputs.len();
        let _ = writeln!(
            graph,
            "[{i}:v:0]setpts=PTS-STARTPTS,fps={fps}:round=near,scale={width}:{height},format=rgba[caption];\n[{video}][caption]overlay=alpha=straight:eof_action=pass:repeatlast=0[video];"
        );
    } else {
        let _ = writeln!(graph, "[{video}]null[video];");
    }
    graph.push_str(&soundtrack.graph);
    Ok((inputs, graph, copyts))
}

fn seconds(value: f64) -> String {
    format!("{value:.8}")
}

pub(crate) fn push_fades(graph: &mut String, name: &str, input: Fade, output: Fade, len: f64) {
    use std::fmt::Write;
    for (kind, fade) in [("in", input), ("out", output)] {
        let span = fade.effective_duration(len);
        if span > 0.0 {
            let start = if kind == "in" { 0.0 } else { len - span };
            let _ = write!(
                graph,
                "{name}=t={kind}:st={}:d={},",
                seconds(start),
                seconds(span)
            );
        }
    }
}

fn run(
    command: &mut Command,
    duration: f64,
    cancel: &AtomicBool,
    progress: &(impl Fn(f64) + Sync),
) -> Result<bool> {
    let mut child = command.spawn()?;
    std::thread::scope(|scope| {
        let stdout = child.stdout.take();
        scope.spawn(move || {
            if let Some(stdout) = stdout {
                for line in BufReader::new(stdout)
                    .lines()
                    .map_while(std::result::Result::ok)
                {
                    if let Some(us) = line
                        .strip_prefix("out_time_us=")
                        .and_then(|value| value.parse::<f64>().ok())
                    {
                        progress((us / 1_000_000.0 / duration).clamp(0.0, 1.0));
                    }
                }
            }
        });
        let stderr = child.stderr.take();
        let error = scope.spawn(move || {
            let mut log = Vec::new();
            if let Some(mut stderr) = stderr {
                let _ = stderr.read_to_end(&mut log);
            }
            log
        });
        loop {
            if cancel.load(Ordering::Relaxed) {
                let _ = child.kill();
                let _ = child.wait();
                return Ok(false);
            }
            match child.try_wait() {
                Ok(Some(status)) if status.success() => return Ok(true),
                Ok(Some(status)) => {
                    let log = error.join().unwrap_or_default();
                    return Err(Error::Message(format!(
                        "FFmpeg ({status}): {}",
                        String::from_utf8_lossy(&log).trim()
                    )));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(40)),
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error.into());
                }
            }
        }
    })
}

fn publish(source: &Path, dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    let safe: String = name
        .chars()
        .take(100)
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let safe = safe.trim_matches([' ', '.']);
    let stem = if safe.is_empty() { "FlowCut" } else { safe };
    for n in 0.. {
        let suffix = if n == 0 {
            String::new()
        } else {
            format!("_{n}")
        };
        let path = dir.join(format!("{stem}{suffix}.mp4"));
        match fs::hard_link(source, &path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => {
                let mut target = match fs::File::options().write(true).create_new(true).open(&path)
                {
                    Ok(file) => file,
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => return Err(error),
                };
                let result = fs::File::open(source)
                    .and_then(|mut from| std::io::copy(&mut from, &mut target));
                drop(target);
                if let Err(error) = result {
                    let _ = fs::remove_file(path);
                    return Err(error);
                }
                return Ok(path);
            }
        }
    }
    unreachable!()
}
