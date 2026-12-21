//! Native FFmpeg preparation for the canonical 48 kHz stereo mixer/analysis.
use std::collections::{HashMap, VecDeque, hash_map::Entry};
use std::fmt::Write as _;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use freecut_core::{
    Document,
    audio::{self as sample, AudioClipPlan, DecodeWindow, Loudness, Stereo},
};
use serde_json::Value;

use crate::{
    Error, Result, bounded,
    probe::{find_tool, hide_console},
    timing::{self, Identity},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeekMode {
    Start,
    Pcm,
    VerifiedPackets,
}

#[derive(Clone, Copy, Debug)]
pub struct Metadata {
    id: Identity,
    pub origin: f64,
    pub channels: u32,
    pub sample_rate: u32,
    fast: SeekMode,
    preserve_clock: bool,
}
type Cache = Mutex<VecDeque<(Identity, Metadata)>>;
static META: OnceLock<Cache> = OnceLock::new();
const META_CAP: usize = 48;
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

fn numeric(value: &Value) -> Option<f64> {
    value
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| value.as_f64())
        .filter(|x| x.is_finite())
}
pub fn fingerprint(path: &Path) -> Result<[u64; 2]> {
    Ok(timing::fingerprint(path, false)?.1.0)
}
pub fn metadata(path: &Path, cancel: &AtomicBool) -> Result<Metadata> {
    bounded::check_cancel(cancel)?;
    let (path, id) = timing::fingerprint(path, false)?;
    let cache = META.get_or_init(|| Mutex::new(VecDeque::with_capacity(META_CAP)));
    if let Ok(mut cache) = cache.lock()
        && let Some(i) = cache.iter().position(|(cached, _)| *cached == id)
        && let Some(value) = cache.remove(i)
    {
        cache.push_front(value);
        return Ok(value.1);
    }
    let tool = find_tool("ffprobe").ok_or(Error::ToolchainMissing)?;
    let mut c = Command::new(tool);
    c.args(["-v","error","-protocol_whitelist","file","-show_entries",
        "format=start_time,format_name:stream=codec_type,codec_name,start_time,channels,sample_rate:stream_disposition=attached_pic",
        "-of","json"]).arg(&path);
    let out = bounded::capture(&mut c, 128 * 1024, PROBE_TIMEOUT, cancel)?;
    let json: Value = serde_json::from_slice(&out)
        .map_err(|_| Error::Parse("Не удалось прочитать звуковые метки источника".into()))?;
    let streams = json["streams"]
        .as_array()
        .ok_or_else(|| Error::Parse("В файле нет звукового потока".into()))?;
    let audio = streams
        .iter()
        .find(|s| s["codec_type"].as_str() == Some("audio"))
        .ok_or_else(|| Error::Parse("В файле нет звукового потока".into()))?;
    let video = streams.iter().find(|s| {
        s["codec_type"].as_str() == Some("video")
            && s.pointer("/disposition/attached_pic")
                .and_then(Value::as_u64)
                != Some(1)
    });
    let origin = numeric(&json["format"]["start_time"]).unwrap_or(0.);
    if origin.abs() > 14.0 * 86400.0 {
        return Err(Error::Parse(
            "Не поддерживается начало медиа вне диапазона".into(),
        ));
    }
    let format = json["format"]["format_name"].as_str().unwrap_or("");
    let codec = audio["codec_name"].as_str().unwrap_or("");
    let synchronous_audio = (numeric(&audio["start_time"]).unwrap_or(0.) - origin).abs() < 0.001;
    let synchronous_av = video
        .and_then(|v| numeric(&v["start_time"]))
        .is_some_and(|t| (t - origin).abs() < 0.001)
        && synchronous_audio;
    let fast = if video.is_none()
        && synchronous_audio
        && origin.abs() < 1e-7
        && codec.starts_with("pcm_")
        && matches!(format, "wav" | "aiff")
    {
        SeekMode::Pcm
    } else if synchronous_av
        && format.split(',').any(|m| matches!(m, "mov" | "mp4"))
        && (codec == "aac" || codec.starts_with("pcm_"))
    {
        SeekMode::VerifiedPackets
    } else {
        SeekMode::Start
    };
    let rate = numeric(&audio["sample_rate"]).unwrap_or(0.) as u32;
    let channels = audio["channels"].as_u64().unwrap_or(0) as u32;
    if rate == 0 || channels == 0 {
        return Err(Error::Parse("Нет частоты или каналов звука".into()));
    }
    let m = Metadata {
        id,
        origin,
        channels,
        sample_rate: rate,
        fast,
        preserve_clock: origin < -0.5e-6
            || !synchronous_audio
            || format.split(',').any(|m| matches!(m, "mpegts" | "mpeg")),
    };
    if let Ok(mut cache) = cache.lock() {
        cache.push_front((id, m));
        cache.truncate(META_CAP);
    }
    Ok(m)
}

#[derive(Clone, Debug)]
pub struct Input {
    pub path: PathBuf,
    pub mode: SeekMode,
    pub seek: Option<f64>,
    stamp_origin: f64,
    mono: bool,
}
impl Input {
    pub fn append(&self, cmd: &mut Command, path: &Path) {
        cmd.args(["-threads", "2", "-protocol_whitelist", "file", "-vn"]);
        if let Some(t) = self.seek {
            cmd.args(["-noaccurate_seek", "-ss", &format!("{t:.6}")]);
        }
        cmd.arg("-i").arg(path);
    }
}
pub fn input(
    path: &Path,
    w: DecodeWindow,
    clock: Metadata,
    copyts: bool,
    cancel: &AtomicBool,
) -> Result<Input> {
    bounded::check_cancel(cancel)?;
    // Do not ask the video demuxer to seek to its first keyframe when the
    // original audio starts earlier: only verified synchronous media qualify.
    let candidate = ((w.source_start - 2.0).max(0.) * 1_000_000.).floor() / 1_000_000.;
    let mode = if candidate < 1.0
        || (clock.fast == SeekMode::VerifiedPackets
            && !packets_precede(path, candidate, clock.origin, w.source_start, cancel))
    {
        SeekMode::Start
    } else {
        clock.fast
    };
    let seek = (mode != SeekMode::Start).then_some(candidate);
    let stamp_origin = if copyts {
        clock.origin
    } else {
        -seek.unwrap_or(0.)
    };
    Ok(Input {
        path: path.to_owned(),
        mode,
        seek,
        stamp_origin,
        mono: clock.channels == 1,
    })
}
fn packets_precede(path: &Path, seek: f64, origin: f64, want: f64, cancel: &AtomicBool) -> bool {
    let Some(tool) = find_tool("ffprobe") else {
        return false;
    };
    let mut c = Command::new(tool);
    c.args([
        "-v",
        "error",
        "-protocol_whitelist",
        "file",
        "-select_streams",
        "a:0",
        "-read_intervals",
        &format!("{seek:.6}%+#48"),
        "-show_entries",
        "packet=pts_time",
        "-of",
        "csv=p=0",
    ])
    .arg(path);
    let Ok(raw) = bounded::capture(&mut c, 8192, Duration::from_secs(2), cancel) else {
        return false;
    };
    let first = std::str::from_utf8(&raw).ok().and_then(|raw| {
        raw.lines().find_map(|l| {
            l.split(',')
                .next()?
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite())
        })
    });
    first.is_some_and(|f| f - origin + 0.1 < want)
}

fn decimal(s: f64) -> String {
    format!("{s:.12}")
}

/// Shared decode before all user gain. PTS of first decoded packet is not the
/// start of the editor cut: preserve any legitimate leading silence.
pub fn decode_chain(w: DecodeWindow, i: &Input) -> String {
    let start = decimal(i.stamp_origin + w.source_start);
    let end = decimal(i.stamp_origin + w.source_end);
    let mut graph = format!(
        "atrim=start={start}:end={end},asetpts=PTS-({start})/TB,aresample=48000:async=1:first_pts=0,asetpts=N/SR/TB,"
    );
    if i.mono {
        // Equal-power mono duplication. Measuring the same mapped stereo
        // preserves units/headroom; stereo L/R itself is never attenuated.
        graph.push_str("pan=stereo|c0=0.707106781187*c0|c1=0.707106781187*c0,");
    }
    graph.push_str("aformat=sample_fmts=flt:sample_rates=48000:channel_layouts=stereo,");
    if let Some(stages) = crate::export::tempo_chain(w.speed) {
        for rate in stages {
            let _ = write!(graph, "atempo={rate},");
        }
    }
    let end_frame = w.frames.saturating_add(w.preroll);
    let _ = write!(
        graph,
        "aformat=sample_fmts=flt:sample_rates=48000:channel_layouts=stereo,apad=whole_len={end_frame},atrim=start_sample={}:end_sample={end_frame},asetpts=N/SR/TB",
        w.preroll
    );
    graph
}
fn command_for(path: &Path, w: DecodeWindow, cancel: &AtomicBool) -> Result<(Command, Input)> {
    let tool = find_tool("ffmpeg").ok_or(Error::ToolchainMissing)?;
    let m = metadata(path, cancel)?;
    let input = input(path, w, m, true, cancel)?;
    let mut cmd = Command::new(tool);
    cmd.args([
        "-nostdin",
        "-hide_banner",
        "-filter_threads",
        "1",
        "-copyts",
    ]);
    input.append(&mut cmd, path);
    Ok((cmd, input))
}

#[derive(Clone, Copy, Debug)]
pub struct DecodeReport {
    pub mode: SeekMode,
    pub frames: u64,
    pub first_block: Duration,
}
const PIPE_BLOCK: usize = 1024;

/// The audio worker's exact raw-stereo decoder. It streams only the visible
/// range, bounds first output and honors cancellation including stalled pipes.
pub fn stream_pcm(
    path: &Path,
    w: DecodeWindow,
    cancel: &AtomicBool,
    mut add: impl FnMut(&[Stereo]) -> bool + Send,
) -> Result<DecodeReport> {
    let started = Instant::now();
    let (mut cmd, input) = command_for(path, w, cancel)?;
    cmd.args([
        "-v",
        "error",
        "-map",
        "0:a:0",
        "-af",
        &decode_chain(w, &input),
        "-f",
        "f32le",
        "-c:a",
        "pcm_f32le",
        "pipe:1",
    ])
    .stdout(Stdio::piped())
    .stderr(Stdio::null())
    .stdin(Stdio::null());
    hide_console(&mut cmd);
    let mut child = cmd.spawn()?;
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Error::Parse("FFmpeg не открыл PCM".into()));
    };
    let first = OnceLock::new();
    let stopped = AtomicBool::new(false);
    let read_result = std::thread::scope(|scope| {
        let worker = scope.spawn(|| -> std::io::Result<u64> {
            let mut read = BufReader::new(stdout);
            let mut bytes = [0_u8; PIPE_BLOCK * 8];
            let mut frames = [[0.0; 2]; PIPE_BLOCK];
            let mut total = 0_u64;
            while total < w.frames {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let target = w.frames.saturating_sub(total).min(PIPE_BLOCK as u64) as usize * 8;
                let mut n = 0;
                while n < target {
                    let got = read.read(&mut bytes[n..target])?;
                    if got == 0 {
                        break;
                    }
                    n += got;
                }
                if n == 0 {
                    break;
                }
                let count = n / 8;
                for (dst, raw) in frames.iter_mut().zip(bytes[..n].as_chunks::<8>().0) {
                    *dst = [sample_f32(&raw[..4]), sample_f32(&raw[4..])];
                }
                first.get_or_init(|| started.elapsed());
                if !add(&frames[..count]) {
                    stopped.store(true, Ordering::Release);
                    break;
                }
                total += count as u64;
                if n < target {
                    break;
                }
            }
            Ok(total)
        });
        let status = loop {
            if cancel.load(Ordering::Relaxed)
                || stopped.load(Ordering::Acquire)
                || (first.get().is_none() && started.elapsed() > Duration::from_secs(12))
            {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::Message(
                    "Отменено или источник не подготовил звук за 12 с".into(),
                ));
            }
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => std::thread::sleep(Duration::from_millis(3)),
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(e.into());
                }
            }
        };
        let frames = worker
            .join()
            .map_err(|_| Error::Parse("PCM reader завершился неожиданно".into()))??;
        if !status.success() {
            return Err(Error::Parse(format!("FFmpeg PCM {status}")));
        }
        Ok(frames)
    })?;
    if read_result != w.frames {
        return Err(Error::Parse(format!(
            "Ожидалось {} звуковых сэмплов, получено {read_result}",
            w.frames
        )));
    }
    Ok(DecodeReport {
        mode: input.mode,
        frames: read_result,
        first_block: first.get().copied().unwrap_or_default(),
    })
}
fn sample_f32(b: &[u8]) -> f32 {
    let out = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    if out.is_finite() { out } else { 0.0 }
}

type LoudnessKey = (Identity, u64, u64, u64, u64, u64);
type LoudnessCache = Mutex<VecDeque<(LoudnessKey, Loudness)>>;
static LOUDNESS: OnceLock<LoudnessCache> = OnceLock::new();
#[derive(Clone, Copy, Debug)]
pub struct Measurement {
    pub loudness: Loudness,
    pub fingerprint: [u64; 2],
    pub cached: bool,
}
/// Integrated loudness and true peak of the actual trimmed/mapped stereo PCM;
/// loudnorm's *input* numbers only. No dynamic processing is saved or applied.
pub fn measure(path: &Path, w: DecodeWindow, cancel: &AtomicBool) -> Result<Measurement> {
    if w.frames < u64::from(sample::RATE) * 2 / 5 {
        return Err(Error::Message(
            "Слишком короткий звук для измерения LUFS (нужно от 0,4 с)".into(),
        ));
    }
    let m = metadata(path, cancel)?;
    let key = (
        m.id,
        w.source_start.to_bits(),
        w.source_end.to_bits(),
        w.speed.to_bits(),
        w.frames,
        w.preroll,
    );
    let cache = LOUDNESS.get_or_init(|| Mutex::new(VecDeque::with_capacity(32)));
    if let Ok(mut db) = cache.lock()
        && let Some(pos) = db.iter().position(|(x, _)| *x == key)
        && let Some(entry) = db.remove(pos)
    {
        db.push_front(entry);
        return Ok(Measurement {
            loudness: entry.1,
            fingerprint: m.id.0,
            cached: true,
        });
    }
    let (mut cmd, input) = command_for(path, w, cancel)?;
    let graph = format!(
        "{},loudnorm=I=-16:TP=-1:LRA=7:print_format=json",
        decode_chain(w, &input)
    );
    cmd.args([
        "-v", "info", "-nostats", "-map", "0:a:0", "-af", &graph, "-f", "null", "-",
    ]);
    let (_, stderr) = bounded::capture_logs(&mut cmd, 1024, Duration::from_secs(75), cancel)?;
    let log = String::from_utf8_lossy(&stderr);
    let json = log
        .rfind('{')
        .and_then(|start| {
            log.rfind('}')
                .filter(|&end| end > start)
                .map(|end| &log[start..=end])
        })
        .and_then(|data| serde_json::from_str::<Value>(data).ok())
        .ok_or_else(|| Error::Parse("FFmpeg не вернул измерение LUFS/dBTP".into()))?;
    let measured = numeric(&json["input_i"]).zip(numeric(&json["input_tp"]));
    let Some((integrated, true_peak)) = measured else {
        return Err(Error::Message(
            "Недостаточно сигнала: тишина или слишком короткий фрагмент".into(),
        ));
    };
    let loudness = Loudness {
        integrated,
        true_peak,
    };
    bounded::check_cancel(cancel)?;
    if m.id.0 != fingerprint(path)? {
        return Err(Error::Message("Исходник изменился при измерении".into()));
    }
    if let Ok(mut db) = cache.lock() {
        db.push_front((key, loudness));
        db.truncate(32);
    }
    Ok(Measurement {
        loudness,
        fingerprint: m.id.0,
        cached: false,
    })
}

pub(crate) struct MixGraph {
    pub inputs: Vec<Input>,
    pub graph: String,
}
fn build_mix(
    doc: &Document,
    offset: usize,
    copyts: bool,
    clamp: bool,
    cancel: &AtomicBool,
) -> Result<MixGraph> {
    let mut inputs = Vec::new();
    let mut graph = String::new();
    let mut sources = HashMap::new();
    let mut master = String::new();
    let mut track_count = 0;
    for track in doc.timeline.tracks.iter().rev() {
        let mut scratch = String::new();
        let mut count = 0;
        for clip in &track.clips {
            let Some(plan) = AudioClipPlan::audible(track, clip) else {
                continue;
            };
            let Some(asset) = doc.asset(plan.asset).filter(|a| a.has_audio) else {
                continue;
            };
            let Some(w) = plan.window(plan.first) else {
                continue;
            };
            let m = match sources.entry(&asset.path) {
                Entry::Occupied(e) => *e.get(),
                Entry::Vacant(v) => *v.insert(metadata(&asset.path, cancel)?),
            };
            let input = input(&asset.path, w, m, copyts, cancel)?;
            let idx = offset + inputs.len();
            let _ = write!(graph, "[{idx}:a:0]{},", decode_chain(w, &input));
            inputs.push(input);
            let phase = decimal(plan.local_at(plan.first));
            let loc = format!("(n/48000+{phase})");
            let source_ms = format!(
                "({}+({loc})*{})",
                decimal(1000. * plan.source_in),
                decimal(1000. * plan.speed)
            );
            let e = &plan.envelope;
            let mut vol = crate::animated_filter::value(&e.volume, 0, &source_ms, e.base);
            if e.base == 0.0
                && let Some(first) = e.volume.keys().first()
            {
                vol = format!("if(lt({source_ms},{}),0,({vol}))", first.source_ms);
            }
            let gain = decimal(e.gain.linear());
            let mut g = format!("({vol})*({gain})");
            for (fade, pos) in [
                (e.fade_in, loc.clone()),
                (e.fade_out, format!("({}-({loc}))", decimal(plan.duration))),
            ] {
                let duration = fade.effective_duration(plan.duration);
                if duration > 0.0 {
                    let _ = write!(g, "*clip(({pos})/{},0,1)", decimal(duration));
                }
            }
            let _ = writeln!(
                graph,
                "aeval='val(0)*({g})|val(1)*({g})':c=stereo,aformat=sample_fmts=flt:sample_rates=48000:channel_layouts=stereo,adelay={}S:all=1,asetpts=N/SR/TB[m{idx}];",
                plan.first
            );
            let _ = write!(scratch, "[m{idx}]");
            count += 1;
        }
        if count > 0 {
            let gain = decimal(track.audio_gain.linear());
            let _ = writeln!(
                graph,
                "{scratch}amix=inputs={count}:normalize=0:dropout_transition=0,volume={gain}[t{track_count}];"
            );
            let _ = write!(master, "[t{track_count}]");
            track_count += 1;
        }
    }
    let frames = sample::at(doc.timeline.end_time());
    if track_count == 0 {
        let _ = write!(
            graph,
            "anullsrc=r=48000:cl=stereo,atrim=end_sample={frames},asetpts=N/SR/TB[audio]"
        );
    } else {
        let gain = decimal(doc.timeline.master_gain.linear());
        let _ = write!(
            graph,
            "{master}amix=inputs={track_count}:normalize=0:dropout_transition=0,volume={gain},apad,atrim=end_sample={frames},asetpts=N/SR/TB"
        );
        if clamp {
            graph.push_str(",aeval='clip(val(0),-1,1)|clip(val(1),-1,1)':c=stereo,aformat=sample_rates=48000:channel_layouts=stereo");
        }
        graph.push_str("[audio]");
    }
    Ok(MixGraph { inputs, graph })
}
/// Keep original timestamps for signed/offset streams and MPEG discontinuity
/// formats: native rebasing can collapse distinct starts independent of sign.
pub(crate) fn requires_copyts(doc: &Document, cancel: &AtomicBool) -> Result<bool> {
    let mut checked = std::collections::HashSet::new();
    for row in &doc.timeline.tracks {
        for clip in &row.clips {
            if row.plays_audio(clip)
                && let Some(a) = doc.asset(clip.asset_id)
                && a.has_audio
                && checked.insert(a.path.as_path())
                && metadata(&a.path, cancel)?.preserve_clock
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub(crate) fn graph(
    doc: &Document,
    offset: usize,
    copyts: bool,
    cancel: &AtomicBool,
) -> Result<MixGraph> {
    build_mix(doc, offset, copyts, true, cancel)
}

/// Raw test/export monitor output from the production graph, valid without an
/// audio device. Bounded to 180s and both timestamp modes are tested.
pub fn export_pcm(
    doc: &Document,
    copyts: bool,
    clamp: bool,
    cancel: &AtomicBool,
) -> Result<Vec<Stereo>> {
    let frames = sample::at(doc.timeline.end_time());
    if frames > 180 * u64::from(sample::RATE) {
        return Err(Error::Message("PCM diagnostic limit is 180 s".into()));
    }
    let copyts = copyts || requires_copyts(doc, cancel)?;
    let prepared = build_mix(doc, 0, copyts, clamp, cancel)?;
    let ff = find_tool("ffmpeg").ok_or(Error::ToolchainMissing)?;
    let mut c = Command::new(ff);
    c.args(["-nostdin", "-v", "error", "-filter_complex_threads", "1"]);
    if copyts {
        c.arg("-copyts");
    }
    for i in &prepared.inputs {
        i.append(&mut c, &i.path);
    }
    c.args([
        "-filter_complex",
        &prepared.graph,
        "-map",
        "[audio]",
        "-ac",
        "2",
        "-ar",
        "48000",
        "-f",
        "f32le",
        "-c:a",
        "pcm_f32le",
        "pipe:1",
    ]);
    let bytes = bounded::capture(
        &mut c,
        frames as usize * 8 + 16,
        Duration::from_secs(30),
        cancel,
    )?;
    let values = bytes
        .as_chunks::<8>()
        .0
        .iter()
        .map(|b| [sample_f32(&b[..4]), sample_f32(&b[4..])])
        .collect::<Vec<_>>();
    if values.len() != frames as usize {
        return Err(Error::Parse(format!(
            "Неполный PCM export: {} != {frames}",
            values.len()
        )));
    }
    Ok(values)
}
