#![allow(clippy::unwrap_used, clippy::expect_used)]
use freecut_core::{
    Asset, AssetKind, Canvas, Clip, Document, TrackKind,
    animation::{Ease, Property},
    captions::Cue,
    project::ExportSettings,
};
use freecut_media::{
    export,
    probe::{find_tool, probe},
};
use std::{path::Path, process::Command, sync::atomic::AtomicBool};

fn ff(exe: &Path, args: &[&str], input: Option<&Path>, out: Option<&Path>) -> Vec<u8> {
    let mut c = Command::new(exe);
    c.args(["-v", "error", "-nostdin", "-filter_threads", "1"]);
    if let Some(p) = input {
        c.arg("-i").arg(p);
    }
    c.args(args);
    if let Some(p) = out {
        c.arg(p);
    }
    let result = c.output().expect("ffmpeg process");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    result.stdout
}
fn clip(doc: &mut Document, path: &Path, kind: AssetKind, duration: f64, start: f64) -> Clip {
    let mut a = Asset::new(kind, path.to_owned());
    a.duration = duration;
    if kind == AssetKind::Audio {
        a.has_audio = true;
    } else {
        a.width = 160;
        a.height = 90;
    }
    let id = a.id;
    doc.assets.push(a);
    let mut c = doc.make_clip(id).unwrap();
    c.track_start = start;
    c
}
fn rgb_frame(exe: &Path, output: &Path, frame: u64) -> Vec<u8> {
    let select = format!("select=eq(n\\,{frame})");
    ff(
        exe,
        &[
            "-map",
            "0:v:0",
            "-vf",
            &select,
            "-frames:v",
            "1",
            "-fps_mode",
            "passthrough",
            "-pix_fmt",
            "rgb24",
            "-threads",
            "1",
            "-f",
            "rawvideo",
            "pipe:1",
        ],
        Some(output),
        None,
    )
}
fn tones(exe: &Path, output: &Path) -> [f64; 2] {
    let samples = ff(
        exe,
        &[
            "-ss", "0.75", "-t", "0.25", "-vn", "-ar", "48000", "-ac", "1", "-f", "s16le", "pipe:1",
        ],
        Some(output),
        None,
    );
    let (samples, _) = samples.as_chunks::<2>();
    assert_eq!(samples.len(), 12_000);
    let mut accum = [(0.0, 0.0); 2];
    for (i, s) in samples.iter().enumerate() {
        let val = f64::from(i16::from_le_bytes(*s));
        for (j, tone) in [440.0, 880.0].into_iter().enumerate() {
            let phi = std::f64::consts::TAU * tone * i as f64 / 48000.0;
            accum[j].0 += val * phi.cos();
            accum[j].1 += val * phi.sin();
        }
    }
    accum.map(|(r, i)| r.hypot(i) * 2.0 / samples.len() as f64)
}

#[test]
fn r4_vfr_diagnostic_and_invisible_subframe_transition_keep_audio() {
    let exe = find_tool("ffmpeg").expect("FFmpeg required for R4 test");
    let ffprobe = find_tool("ffprobe").expect("FFprobe required");
    let keep = std::env::var_os("FLOWCUT_QA_DIR");
    let base = keep
        .clone()
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from);
    let dir = base.join(format!("fc-r4-vfr-{}", freecut_core::new_id()));
    std::fs::create_dir(&dir).unwrap();
    let mut concat = String::from("ffconcat version 1.0\n");
    for (index, (color, duration)) in [("red", 137), ("lime", 292), ("blue", 173), ("yellow", 199)]
        .into_iter()
        .enumerate()
    {
        let color = format!("color={color}:s=160x90");
        ff(
            &exe,
            &[
                "-f",
                "lavfi",
                "-i",
                &color,
                "-frames:v",
                "1",
                "-update",
                "1",
            ],
            None,
            Some(&dir.join(format!("{index}.png"))),
        );
        use std::fmt::Write as _;
        writeln!(
            concat,
            "file '{index}.png'\noption framerate 1000\nduration 0.{duration:03}"
        )
        .unwrap();
    }
    concat.push_str("file '3.png'\noption framerate 1000\n");
    let list = dir.join("input.ffconcat");
    let vfr = dir.join("vfr.mp4");
    std::fs::write(&list, concat).unwrap();
    ff(
        &exe,
        &[
            "-f",
            "concat",
            "-safe",
            "0",
            "-i",
            list.to_str().unwrap(),
            "-fps_mode",
            "vfr",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
        ],
        None,
        Some(&vfr),
    );
    let pts = Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "frame=best_effort_timestamp_time",
            "-of",
            "csv=p=0",
        ])
        .arg(&vfr)
        .output()
        .unwrap();
    assert!(pts.status.success());
    let pts: Vec<_> = String::from_utf8(pts.stdout)
        .unwrap()
        .lines()
        .filter_map(|s| s.trim().trim_end_matches(',').parse::<f64>().ok())
        .collect();
    assert!(
        pts.len() >= 4 && (pts[2] - pts[1] - (pts[1] - pts[0])).abs() > 0.02,
        "{pts:?}"
    );
    let rate = probe(&vfr).unwrap().fps;
    let mut doc = Document::default();
    let mut v = clip(&mut doc, &vfr, AssetKind::Video, 0.79, 0.351);
    v.speed = 2.0;
    v.animation
        .put(Property::Scale, 0, [35.0, 0.0], Ease::Linear)
        .unwrap();
    v.animation
        .put(Property::Scale, 700, [75.0, 0.0], Ease::Linear)
        .unwrap();
    v.animation
        .put(Property::Position, 0, [-20.0, 0.0], Ease::Linear)
        .unwrap();
    v.animation
        .put(Property::Position, 700, [25.0, 0.0], Ease::Linear)
        .unwrap();
    doc.timeline.tracks[0].clips.push(v.clone());
    let duration_track = doc.timeline.add_text_track("Конец теста").unwrap();
    doc.timeline
        .append_cues(duration_track, vec![Cue::new(0, 850, "Хвост").unwrap()])
        .unwrap();
    doc.timeline.text_tracks[0].hidden = true;
    let mut wanted = 0;
    for fps in [30, 60] {
        let settings = ExportSettings {
            height: 720,
            fps,
            ..Default::default()
        };
        let out = export::render_named(
            &doc,
            &dir,
            &format!("animated-{fps}"),
            settings,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap()
        .unwrap();
        let mut static_doc = doc.clone();
        static_doc.timeline.tracks[0].clips[0].animation = Default::default();
        let old = export::render_named(
            &static_doc,
            &dir,
            &format!("static-{fps}"),
            settings,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap()
        .unwrap();
        let w = 1280_u32;
        let h = 720_u32;
        for target in [0.08, 0.32, 0.55, 0.71] {
            let n = ((v.track_start + target / v.speed) * f64::from(fps)).ceil() as u64;
            let t = n as f64 / f64::from(fps);
            let source = v.key_time(t) / 1000.0;
            if v.keyable_at(t).is_none() {
                continue;
            }
            wanted += 1;
            let preview_t = (source * rate + 1e-7).floor() / rate;
            let snapshot = freecut_media::snapshot::snapshot_png(&vfr, preview_t).unwrap();
            let image = image::load_from_memory(&snapshot).unwrap().to_rgb8();
            let preview_color = image.get_pixel(image.width() / 2, image.height() / 2).0;
            let ar = rgb_frame(&exe, &out, n);
            let old = rgb_frame(&exe, &old, n);
            let pixel = |buf: &[u8], x: u32, y: u32| {
                let i = ((y * w + x) * 3) as usize;
                <[u8; 3]>::try_from(&buf[i..i + 3]).unwrap()
            };
            let p = v.placement_at([160, 90], [w, h], t).frame;
            let expected = [
                p.offset[0] as u32,
                p.offset[1] as u32,
                p.offset[0] as u32 + p.size[0] - 1,
                p.offset[1] as u32 + p.size[1] - 1,
            ];
            let mut bounds = None::<[u32; 4]>;
            for (i, c) in ar.as_chunks::<3>().0.iter().enumerate() {
                if c.iter().copied().max().unwrap_or(0) > 40 {
                    let x = i as u32 % w;
                    let y = i as u32 / w;
                    bounds = Some(bounds.map_or([x, y, x, y], |b| {
                        [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)]
                    }));
                }
            }
            let bounds = bounds.expect("visible VFR foreground");
            assert!(
                bounds
                    .iter()
                    .zip(expected)
                    .all(|(&a, b)| a.abs_diff(b) <= 2),
                "{fps}:{n}, bbox {bounds:?} vs {expected:?}"
            );
            let animated_color = pixel(
                &ar,
                expected[0] + p.size[0] / 2,
                expected[1] + p.size[1] / 2,
            );
            let static_color = pixel(&old, w / 2, h / 2);
            let source_index = pts
                .partition_point(|&stamp| stamp <= source + 1e-8)
                .saturating_sub(1);
            let expected_source = [
                [255, 0, 0],
                [0, 255, 0],
                [0, 0, 255],
                [255, 255, 0],
                [255, 255, 0],
            ][source_index.min(4)];
            assert!(
                animated_color
                    .iter()
                    .zip(expected_source)
                    .all(|(&x, y)| x.abs_diff(y) <= 12),
                "actual VFR material at source {source:.4}s: {animated_color:?} vs {expected_source:?}"
            );
            println!(
                "VFR {fps}:{n}, source {source:.4}/{preview_t:.4}: preview {preview_color:?}, animated {animated_color:?}, static {static_color:?}"
            );
        }
    }
    assert!(wanted >= 6);
    let mut exact = doc.clone();
    exact.timeline.text_tracks.clear();
    let exact_out = export::render_named(
        &exact,
        &dir,
        "exact-end",
        ExportSettings {
            height: 720,
            fps: 30,
            ..Default::default()
        },
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap()
    .unwrap();
    let tail = rgb_frame(&exe, &exact_out, 22);
    assert!(
        tail.iter().any(|&c| c > 45),
        "active last CFR frame must be present even with no later clips"
    );

    let av = dir.join("short-audio.mkv");
    ff(
        &exe,
        &[
            "-f",
            "lavfi",
            "-i",
            "color=red:s=160x90:r=30:d=1",
            "-f",
            "lavfi",
            "-i",
            "sine=f=440:r=48000:d=1",
            "-c:v",
            "libx264",
            "-c:a",
            "pcm_s16le",
            "-shortest",
        ],
        None,
        Some(&av),
    );
    let mut short = Document::default();
    let mut a = clip(&mut short, &dir.join("2.png"), AssetKind::Image, 1.025, 0.0);
    a.transition_out = Some(freecut_core::Transition::default());
    let mut b = clip(&mut short, &av, AssetKind::Video, 0.003, 1.018);
    short.assets.last_mut().unwrap().has_audio = true;
    b.animation
        .put(Property::Opacity, 0, [42.0, 0.0], Ease::Linear)
        .unwrap();
    b.animation
        .put(Property::Volume, 0, [1.0, 0.0], Ease::Linear)
        .unwrap();
    short.timeline.tracks[0].clips = vec![a, b];
    let path = export::render_named(
        &short,
        &dir,
        "subframe",
        ExportSettings {
            height: 720,
            fps: 30,
            ..Default::default()
        },
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap()
    .unwrap();
    assert!(probe(&path).unwrap().has_audio);
    let raw = ff(
        &exe,
        &[
            "-ss", "1.012", "-t", "0.014", "-vn", "-ar", "48000", "-ac", "1", "-f", "s16le",
            "pipe:1",
        ],
        Some(&path),
        None,
    );
    assert!(
        raw.as_chunks::<2>()
            .0
            .iter()
            .any(|s| i16::from_le_bytes(*s).unsigned_abs() > 80)
    );
    if keep.is_some() {
        println!("QA VFR R4: {}", dir.display());
    } else {
        for file in [
            "0.png",
            "1.png",
            "2.png",
            "3.png",
            "input.ffconcat",
            "vfr.mp4",
            "static-30.mp4",
            "static-60.mp4",
            "animated-30.mp4",
            "animated-60.mp4",
            "short-audio.mkv",
            "subframe.mp4",
            "exact-end.mp4",
        ] {
            std::fs::remove_file(dir.join(file)).unwrap();
        }
        std::fs::remove_dir(&dir).unwrap();
    }
}

#[test]
fn studio_r4_pip_curve_geometry_alpha_nonframe_boundaries_and_audio() {
    let exe = find_tool("ffmpeg").expect("FFmpeg required for R4 test");
    let keep = std::env::var_os("FLOWCUT_QA_DIR");
    let base = keep
        .clone()
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from);
    let dir = base.join(format!("fc-r4-{}", freecut_core::new_id()));
    std::fs::create_dir(&dir).unwrap();
    let blue = dir.join("blue.mp4");
    let red = dir.join("alpha-half.png");
    let low = dir.join("tone-440.wav");
    let high = dir.join("tone-880.wav");
    ff(
        &exe,
        &[
            "-f",
            "lavfi",
            "-i",
            "color=blue:s=160x90:r=29.97:d=2",
            "-c:v",
            "libx264",
        ],
        None,
        Some(&blue),
    );
    ff(
        &exe,
        &[
            "-f",
            "lavfi",
            "-i",
            "color=red@0.5:s=160x90,format=rgba",
            "-frames:v",
            "1",
            "-update",
            "1",
        ],
        None,
        Some(&red),
    );
    ff(
        &exe,
        &["-f", "lavfi", "-i", "sine=f=440:r=48000:d=2"],
        None,
        Some(&low),
    );
    ff(
        &exe,
        &["-f", "lavfi", "-i", "sine=f=880:r=48000:d=2"],
        None,
        Some(&high),
    );
    let mut doc = Document {
        name: "Ключевые кадры".into(),
        ..Default::default()
    };
    let back = clip(&mut doc, &blue, AssetKind::Video, 2.0, 0.0);
    let mut foreground = clip(&mut doc, &red, AssetKind::Image, 0.566, 0.501);
    for (property, first, mid, last) in [
        (Property::Position, [-40.0, 0.0], [10.0, 0.0], [42.0, 0.0]),
        (Property::Scale, [24.0, 0.0], [35.0, 0.0], [48.0, 0.0]),
        (Property::Opacity, [55.0, 0.0], [90.0, 0.0], [100.0, 0.0]),
    ] {
        for (t, v, e) in [
            (0, first, Ease::Linear),
            (200, mid, Ease::Smooth),
            (500, last, Ease::Hold),
        ] {
            foreground.animation.put(property, t, v, e).unwrap();
        }
    }
    let mut a = clip(&mut doc, &low, AssetKind::Audio, 2.0, 0.0);
    a.animation
        .put(Property::Volume, 0, [0.25, 0.0], Ease::Linear)
        .unwrap();
    a.animation
        .put(Property::Volume, 2000, [1.0, 0.0], Ease::Hold)
        .unwrap();
    let b = clip(&mut doc, &high, AssetKind::Audio, 2.0, 0.0);
    doc.timeline.tracks[0].clips.push(back);
    doc.timeline.tracks[1].clips.push(a);
    let a2 = doc.timeline.add_track(TrackKind::Audio);
    let ar = doc.timeline.track_index(a2).unwrap();
    doc.timeline.tracks[ar].clips.push(b);
    let top = doc.timeline.add_track(TrackKind::Video);
    let tr = doc.timeline.track_index(top).unwrap();
    doc.timeline.tracks[tr].clips.push(foreground.clone());
    let tt = doc.timeline.add_text_track("Титры R3").unwrap();
    doc.timeline
        .append_cues(tt, vec![Cue::new(80, 301, "Титр R3").unwrap()])
        .unwrap();

    for (canvas, name, fps) in [
        (Canvas::Wide, "wide-30", 30),
        (Canvas::Portrait, "portrait-60", 60),
        (Canvas::Square, "square-30", 30),
    ] {
        doc.timeline.canvas = canvas;
        let flow = dir.join(format!("{name}.flowcut"));
        freecut_core::project::write_json(&flow, &doc).unwrap();
        let restored = freecut_core::project::open(&flow).unwrap();
        assert_eq!(
            restored.timeline.tracks[tr].clips[0].animation,
            foreground.animation
        );
        let settings = ExportSettings {
            height: 720,
            fps,
            ..Default::default()
        };
        let begin = std::time::Instant::now();
        let result = export::render_named(
            &restored,
            &dir,
            name,
            settings,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap()
        .unwrap();
        println!(
            "R4 animated render {name} {:.1} ms",
            begin.elapsed().as_secs_f64() * 1000.0
        );
        let meta = probe(&result).unwrap();
        let dims = canvas.dimensions(720);
        assert_eq!([meta.width, meta.height], dims);
        assert!(meta.has_audio && (meta.duration - 2.0).abs() < 0.05);
        let n = |ms: u64| (ms * u64::from(fps)).div_ceil(1000);
        for index in [n(501) - 1, n(501), n(731), n(1067) - 1, n(1067)] {
            let rgb = rgb_frame(&exe, &result, index);
            let [w, h] = dims;
            assert_eq!(rgb.len(), (w * h * 3) as usize, "{name}:{index}");
            let t = index as f64 / f64::from(fps);
            let active = (n(501)..n(1067)).contains(&index);
            let mut bbox = None::<[u32; 4]>;
            for (p, color) in rgb.as_chunks::<3>().0.iter().enumerate() {
                if color[0] > 25 {
                    let x = p as u32 % w;
                    let y = p as u32 / w;
                    bbox = Some(bbox.map_or([x, y, x, y], |b| {
                        [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)]
                    }));
                }
            }
            if !active {
                assert!(
                    bbox.is_none(),
                    "{name}:{index} old alpha outside interval: {bbox:?}"
                );
                continue;
            }
            let predicted = foreground.placement_at([160, 90], dims, t);
            let [dx, dy] = predicted.frame.offset;
            let [bw, bh] = predicted.frame.size;
            let expected = [dx as u32, dy as u32, dx as u32 + bw - 1, dy as u32 + bh - 1];
            let measured = bbox.expect("visible overlay");
            assert!(
                measured
                    .iter()
                    .zip(expected)
                    .all(|(&a, b)| a.abs_diff(b) <= 2),
                "{name}:{index} measured {measured:?}, expected {expected:?}"
            );
            let point = (((dy as u32 + bh / 2) * w + dx as u32 + bw / 2) * 3) as usize;
            let alpha = predicted.opacity / 200.0;
            let target = [
                (255.0 * alpha).round() as u8,
                0,
                (255.0 * (1.0 - alpha)).round() as u8,
            ];
            assert!(
                rgb[point..point + 3]
                    .iter()
                    .zip(target)
                    .all(|(&a, b)| a.abs_diff(b) <= 8),
                "{name}:{index} RGB {:?} vs {target:?}",
                &rgb[point..point + 3]
            );
        }
        let amp = tones(&exe, &result);
        let g0 = 0.25 + 0.75 * 0.75 / 2.0;
        let g1 = 0.25 + 0.75 * 1.0 / 2.0;
        let rms = ((g0 * g0 + g0 * g1 + g1 * g1) / 3.0_f64).sqrt();
        let error = 20.0 * (amp[0] / amp[1] / rms).log10();
        assert!(
            amp[1] > 1000.0 && error.abs() < 0.8,
            "{name}: {amp:?} expected ratio {rms}, {error} dB"
        );
        if canvas == Canvas::Wide {
            let mut fading = restored.clone();
            let fading_clip = &mut fading.timeline.tracks[tr].clips[0];
            fading_clip.video_fade = freecut_core::Fade::with(0.18);
            let fading_clip = fading_clip.clone();
            let out = export::render_named(
                &fading,
                &dir,
                "key-fade",
                settings,
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap()
            .unwrap();
            for n in [16, 17, 19] {
                let t = n as f64 / f64::from(fps);
                let shape = fading_clip.placement_at([160, 90], dims, t);
                let frame = rgb_frame(&exe, &out, n);
                let [x, y] = shape.frame.offset;
                let [w, h] = shape.frame.size;
                let i = (((y as u32 + h / 2) * dims[0] + x as u32 + w / 2) * 3) as usize;
                let a = shape.opacity / 200.0;
                let shade = fading_clip.video_gain(t);
                let expected = [
                    (255.0 * a * shade).round() as u8,
                    0,
                    (255.0 * (1.0 - a)).round() as u8,
                ];
                assert!(
                    frame[i..i + 3]
                        .iter()
                        .zip(expected)
                        .all(|(&a, b)| a.abs_diff(b) <= 4),
                    "fade phase {n}: {:?}, {expected:?}",
                    &frame[i..i + 3]
                );
            }
            let mut dissolve = restored.clone();
            let first = &mut dissolve.timeline.tracks[tr].clips[0];
            first.transition_out = Some(freecut_core::Transition {
                duration: 0.16,
                ..Default::default()
            });
            let first = first.clone();
            let mut second = first.clone();
            second.id = freecut_core::new_id();
            second.transition_out = None;
            second.track_start = 0.901;
            second.animation = Default::default();
            second
                .animation
                .put(Property::Opacity, 0, [52.0, 0.0], Ease::Linear)
                .unwrap();
            second
                .animation
                .put(Property::Position, 0, [15.0, 0.0], Ease::Linear)
                .unwrap();
            second
                .animation
                .put(Property::Scale, 0, [55.0, 0.0], Ease::Linear)
                .unwrap();
            dissolve.timeline.tracks[tr].clips.push(second.clone());
            let out = export::render_named(
                &dissolve,
                &dir,
                "key-dissolve",
                settings,
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap()
            .unwrap();
            let n = 29_u64;
            let t = n as f64 / f64::from(fps);
            let a = first.placement_at([160, 90], dims, t);
            let b = second.placement_at([160, 90], dims, t);
            let mix = ((t - second.track_start) / dissolve.timeline.tracks[tr].overlap(1))
                .clamp(0.0, 1.0);
            let alpha = (a.opacity * (1.0 - mix) + b.opacity * mix) / 200.0;
            let intersect = |axis: usize| {
                let left = a.frame.offset[axis].max(b.frame.offset[axis]);
                let right = (a.frame.offset[axis] + a.frame.size[axis] as i32)
                    .min(b.frame.offset[axis] + b.frame.size[axis] as i32);
                assert!(right > left);
                ((left + right) / 2) as u32
            };
            let i = ((intersect(1) * dims[0] + intersect(0)) * 3) as usize;
            let frame = rgb_frame(&exe, &out, n);
            let expected = [
                (255.0 * alpha).round() as u8,
                0,
                (255.0 * (1.0 - alpha)).round() as u8,
            ];
            assert!(
                frame[i..i + 3]
                    .iter()
                    .zip(expected)
                    .all(|(&a, b)| a.abs_diff(b) <= 8),
                "animated dissolve: {:?}, {expected:?}",
                &frame[i..i + 3]
            );
            let mut muted = restored.clone();
            let muted_index = muted.timeline.track_index(a2).unwrap();
            muted.timeline.tracks[muted_index].muted = true;
            let out = export::render_named(
                &muted,
                &dir,
                "mute-880",
                settings,
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap()
            .unwrap();
            let next = tones(&exe, &out);
            println!("R4 audio original {amp:?}; muted 880 {next:?}");
            assert!(
                (20.0 * (next[0] / amp[0]).log10()).abs() < 0.8 && next[1] / amp[1] < 0.025,
                "mute {amp:?} -> {next:?}"
            );
        }
    }
    if keep.is_some() {
        println!("QA R4: {}", dir.display());
    } else {
        for path in [
            "blue.mp4",
            "alpha-half.png",
            "tone-440.wav",
            "tone-880.wav",
            "wide-30.flowcut",
            "wide-30.mp4",
            "portrait-60.flowcut",
            "portrait-60.mp4",
            "square-30.flowcut",
            "square-30.mp4",
            "mute-880.mp4",
            "key-fade.mp4",
            "key-dissolve.mp4",
        ] {
            std::fs::remove_file(dir.join(path)).unwrap();
        }
        std::fs::remove_dir(dir).unwrap();
    }
}
