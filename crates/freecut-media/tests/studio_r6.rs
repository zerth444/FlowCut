//! Real local FFmpeg, synthetic SDR charts and no UI/desktop.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use freecut_core::{
    Asset, AssetKind, Document, Filters, Track, TrackKind, TransferTag,
    color::{Band, Grade, Point},
    new_id,
    project::ExportSettings,
};
use freecut_media::{decoder::FrameStream, export, probe, proxy, snapshot, timing};

const COLORS: [[u8; 4]; 8] = [
    [119, 119, 119, 0],
    [119, 119, 119, 64],
    [119, 119, 119, 128],
    [119, 119, 119, 255],
    [228, 39, 35, 255],
    [33, 174, 70, 255],
    [36, 75, 214, 255],
    [157, 108, 67, 255],
];
const BG: [u8; 3] = [48, 68, 110];
fn ff(args: &[&str]) -> Vec<u8> {
    let mut c = Command::new(probe::find_tool("ffmpeg").expect("local FFmpeg"));
    c.args([
        "-nostdin",
        "-v",
        "error",
        "-filter_threads",
        "1",
        "-threads",
        "2",
    ])
    .args(args);
    probe::hide_console(&mut c);
    let out = c.output().unwrap();
    assert!(
        out.status.success(),
        "{}: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}
fn dir() -> PathBuf {
    let p = std::env::var_os("FLOWCUT_QA_DIR")
        .map_or_else(std::env::temp_dir, PathBuf::from)
        .join(format!("r6-color-{}", new_id()));
    std::fs::create_dir(&p).unwrap();
    eprintln!("R6 QA {}", p.display());
    p
}
fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}
fn chart(path: &Path, colors: &[[u8; 4]]) {
    image::RgbaImage::from_fn(320, 180, |x, _| {
        image::Rgba(colors[(x as usize * colors.len() / 320).min(colors.len() - 1)])
    })
    .save(path)
    .unwrap();
}
fn scan_png(png: &[u8]) -> Vec<[u8; 4]> {
    let image = image::load_from_memory(png).unwrap().to_rgba8();
    (0..8)
        .map(|i| {
            image
                .get_pixel(image.width() * (i * 2 + 1) / 16, image.height() / 2)
                .0
        })
        .collect()
}
fn grade() -> Grade {
    let mut g = Grade {
        exposure: 45,
        temperature: 22,
        tint: 10,
        ..Default::default()
    };
    g.bands[0] = Band {
        hue: 28,
        saturation: 10,
        lightness: -6,
    };
    g.curves[0].insert(Point { x: 520, y: 600 });
    g.curves[3].insert(Point { x: 440, y: 390 });
    g
}
fn within(a: [u8; 3], b: [u8; 3], max: u8, label: &str) {
    assert!(
        a.into_iter().zip(b).all(|(a, b)| a.abs_diff(b) <= max),
        "{label}: {a:?} vs {b:?}"
    );
}
fn rgb([r, g, b, _]: [u8; 4]) -> [u8; 3] {
    [r, g, b]
}
fn model(g: Grade, color: [u8; 4]) -> [u8; 3] {
    g.compile()
        .unwrap()
        .apply(rgb(color).map(|c| f64::from(c) / 255.))
        .map(|v| (v * 255.).round() as u8)
}
fn asset(doc: &mut Document, file: &Path, kind: AssetKind) -> freecut_core::Clip {
    let meta = probe::probe(file).unwrap();
    let mut a = Asset::new(kind, file.to_owned());
    a.width = meta.width;
    a.height = meta.height;
    a.fps = meta.fps;
    a.has_audio = meta.has_audio;
    a.duration = if kind == AssetKind::Image {
        3.0
    } else {
        meta.duration
    };
    let id = a.id;
    doc.assets.push(a);
    doc.make_clip(id).unwrap()
}

#[test]
fn real_alpha_lut_matches_rgb_model_in_paused_and_stream_and_pip_export() {
    if probe::find_tool("ffmpeg").is_none() || probe::find_tool("ffprobe").is_none() {
        return;
    }
    let d = dir();
    let top = d.join("Синтетика с альфа.png");
    let back = d.join("Синий фон.png");
    chart(&top, &COLORS);
    let [r, g, b] = BG;
    chart(&back, &[[r, g, b, 255]]);
    let video = d.join("rgba-qtrle.mov");
    ff(&[
        "-loop",
        "1",
        "-framerate",
        "30",
        "-i",
        s(&top),
        "-frames:v",
        "24",
        "-c:v",
        "qtrle",
        "-pix_fmt",
        "argb",
        s(&video),
    ]);
    let original = snapshot::snapshot_png(&top, 0.0).unwrap();
    assert_eq!(scan_png(&original), COLORS);
    let mut nodes = Grade::default();
    nodes.curves[0].insert(Point { x: 580, y: 580 });
    assert_eq!(
        snapshot::snapshot_filtered(
            &top,
            0.0,
            Filters {
                grade: nodes,
                ..Default::default()
            }
        )
        .unwrap(),
        original
    );
    let grade = grade();
    let filters = Filters {
        grade,
        ..Default::default()
    };
    let still = scan_png(&snapshot::snapshot_filtered(&top, 0.0, filters).unwrap());
    let motion = scan_png(&snapshot::snapshot_filtered(&video, 0.13, filters).unwrap());
    let legacy = Filters {
        brightness: 0.12,
        contrast: 1.07,
        saturation: 0.91,
        ..Default::default()
    };
    let mixed =
        scan_png(&snapshot::snapshot_filtered(&video, 0.13, Filters { grade, ..legacy }).unwrap());
    let sample = FrameStream::start_filtered(&video, 0.13, [320, 180], 30., 1., filters).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let decoded = loop {
        if let Some(f) = sample.take_frame() {
            break f;
        }
        assert!(Instant::now() < deadline, "graded stream frame missing");
        std::thread::sleep(Duration::from_millis(2));
    };
    let stream = (0..8)
        .map(|j| {
            let p = (90 * 320 + (j * 2 + 1) * 20) * 4;
            decoded.rgba[p..p + 4].try_into().unwrap()
        })
        .collect::<Vec<[u8; 4]>>();
    for (i, c) in COLORS.into_iter().enumerate() {
        let wanted = model(grade, c);
        for (name, p) in [
            ("still", still[i]),
            ("motion", motion[i]),
            ("stream", stream[i]),
        ] {
            within(rgb(p), wanted, 3, name);
            assert_eq!(p[3], c[3], "{name} alpha {i}");
        }
        assert_eq!(mixed[i][3], c[3], "legacy EQ + LUT alpha {i}");
    }
    let mut doc = Document::new_empty();
    let mut lower = asset(&mut doc, &back, AssetKind::Image);
    lower.source_duration = 0.8;
    let mut upper = asset(&mut doc, &video, AssetKind::Video);
    upper.filters = filters;
    upper.source_duration = 0.8;
    doc.timeline.tracks[0].clips.push(upper);
    let mut background = Track::new("Нижний оригинал", TrackKind::Video);
    background.clips.push(lower);
    doc.timeline.tracks.insert(1, background);
    let documented = doc.timeline.tracks[0].clips[0].filters;
    let path = d.join("Сравнение.flowcut");
    freecut_core::project::write_json(&path, &doc).unwrap();
    let reopened = freecut_core::project::open(&path).unwrap();
    assert_eq!(reopened.timeline.tracks[0].clips[0].filters, documented);
    let out = export::render(
        &doc,
        &d,
        ExportSettings {
            height: 1080,
            fps: 30,
            quality: 2,
            ..Default::default()
        },
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap()
    .unwrap();
    let info = probe::probe(&out).unwrap();
    assert_eq!([info.width, info.height], [1920, 1080]);
    let raw = ff(&[
        "-ss",
        "0.4",
        "-i",
        s(&out),
        "-map",
        "0:v:0",
        "-frames:v",
        "1",
        "-vf",
        "scale=320:180",
        "-pix_fmt",
        "rgb24",
        "-threads",
        "1",
        "-f",
        "rawvideo",
        "pipe:1",
    ]);
    for (i, c) in COLORS.into_iter().enumerate() {
        let offset = (90 * 320 + (i * 2 + 1) * 20) * 3;
        let p = raw[offset..offset + 3].try_into().unwrap();
        let foreground = model(grade, c);
        let alpha = f64::from(c[3]) / 255.;
        let target = std::array::from_fn(|j| {
            (f64::from(foreground[j]) * alpha + f64::from(BG[j]) * (1. - alpha)).round() as u8
        });
        within(p, target, 8, &format!("MP4 blended [{i}]"));
    }
}

#[test]
fn real_4k_vfr_proxy_remains_raw_and_receives_the_same_color_intent() {
    if probe::find_tool("ffmpeg").is_none()
        || probe::find_tool("ffprobe").is_none()
        || std::env::var_os("FLOWCUT_QA_DIR").is_none()
    {
        return;
    }
    let d = dir();
    let base = d.join("opaque-swatch.png");
    let opaque = COLORS.map(|[r, g, b, _]| [r, g, b, 255]);
    chart(&base, &opaque);
    let file = d.join("wide-4k-vfr.mp4");
    let graph = "scale=3840:2160:flags=neighbor,drawbox=x=0:y=0:w=250:h=250:color=yellow:t=fill:enable='eq(mod(n,2),1)',settb=1/1000,setpts='100*floor(N/2)+27*mod(N,2)'";
    ff(&[
        "-loop",
        "1",
        "-framerate",
        "20",
        "-i",
        s(&base),
        "-vf",
        graph,
        "-frames:v",
        "12",
        "-fps_mode",
        "passthrough",
        "-enc_time_base",
        "1:1000",
        "-video_track_timescale",
        "1000",
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-bf",
        "2",
        "-g",
        "6",
        "-crf",
        "17",
        "-pix_fmt",
        "yuv420p",
        "-threads",
        "2",
        s(&file),
    ]);
    let cancel = AtomicBool::new(false);
    let pts = timing::index(&file, &cancel).unwrap();
    assert_eq!(pts.display_size(), [3840, 2160]);
    assert_eq!(
        pts.ticks().collect::<Vec<_>>(),
        [0, 27, 100, 127, 200, 227, 300, 327, 400, 427, 500, 527]
    );
    let small = proxy::prepare(&file, &pts, &cancel).unwrap();
    assert_eq!(small.index.display_size(), [640, 360]);
    let filters = Filters {
        grade: grade(),
        ..Default::default()
    };
    for (ms, expected) in [(6, 0), (32, 27), (116, 100), (318, 300), (439, 427)] {
        let picture = pts.picture(f64::from(ms) / 1000.).unwrap();
        assert_eq!(picture.tick, expected);
        let proxy_pic = small.picture(&pts, picture).unwrap();
        assert_eq!(proxy_pic.tick, expected);
        let decoded = |path, p, filters| {
            snapshot::snapshot_exact_filtered(path, p, filters, &cancel).unwrap()
        };
        let source = decoded(&file, picture, Filters::default());
        let proxy_png = decoded(small.path(), proxy_pic, Filters::default());
        let marker = |bytes: &[u8]| {
            let im = image::load_from_memory(bytes).unwrap().to_rgb8();
            im.get_pixel(12, 12).0[1] > 175
        };
        assert_eq!(marker(&source), expected % 100 == 27);
        assert_eq!(marker(&proxy_png), expected % 100 == 27);
        let base = scan_png(&source);
        let raw_small = scan_png(&proxy_png);
        let edited = scan_png(&decoded(&file, picture, filters));
        let edited_small = scan_png(&decoded(small.path(), proxy_pic, filters));
        for i in 0..COLORS.len() {
            within(
                rgb(edited[i]),
                rgb(edited_small[i]),
                7,
                "same grade on original and proxy",
            );
            for j in 0..3 {
                let original_step = i16::from(edited[i][j]) - i16::from(base[i][j]);
                let proxy_step = i16::from(edited_small[i][j]) - i16::from(raw_small[i][j]);
                assert!(
                    (original_step - proxy_step).abs() <= 6,
                    "color intent at tick={expected}, patch={i}"
                );
            }
        }
    }
    let mut doc = Document::new_empty();
    let mut upper = asset(&mut doc, &file, AssetKind::Video);
    upper.filters = filters;
    upper.track_start = 0.011;
    upper.source_in = 0.056;
    upper.source_duration = 0.40;
    upper.speed = 0.8;
    doc.timeline.tracks[0].clips.push(upper);
    let out = export::render_named_report(
        &doc,
        &d,
        "vfr-original-graded",
        ExportSettings {
            height: 1080,
            fps: 60,
            quality: 2,
            ..Default::default()
        },
        &cancel,
        |_| {},
        |p| panic!("wrong fallback: {}", p.display()),
    )
    .unwrap()
    .unwrap();
    let raw = ff(&[
        "-i",
        s(&out),
        "-map",
        "0:v:0",
        "-vf",
        "select='eq(n,6)',scale=320:180",
        "-frames:v",
        "1",
        "-pix_fmt",
        "rgb24",
        "-threads",
        "1",
        "-f",
        "rawvideo",
        "pipe:1",
    ]);
    let wanted = model(grade(), opaque[4]);
    let i = (90 * 320 + 9 * 20) * 3;
    within(
        raw[i..i + 3].try_into().unwrap(),
        wanted,
        8,
        "actual graded 4K VFR original → MP4",
    );
}

#[test]
fn grade_dissolve_is_clip_local_and_keeps_neutral_captions_and_tone() {
    if probe::find_tool("ffmpeg").is_none() || probe::find_tool("ffprobe").is_none() {
        return;
    }
    let d = dir();
    let left = d.join("left.png");
    let right = d.join("right.png");
    let sound = d.join("520hz.wav");
    let red = [151, 71, 45, 255];
    let blue = [40, 105, 187, 255];
    chart(&left, &[red]);
    chart(&right, &[blue]);
    ff(&[
        "-f",
        "lavfi",
        "-i",
        "sine=f=520:r=48000:d=1.1",
        "-c:a",
        "pcm_s16le",
        s(&sound),
    ]);
    let mut doc = Document::new_empty();
    let mut a = asset(&mut doc, &left, AssetKind::Image);
    a.source_duration = 0.9;
    a.filters.grade = grade();
    a.transition_out = Some(freecut_core::Transition {
        duration: 0.2,
        ..Default::default()
    });
    let mut b = asset(&mut doc, &right, AssetKind::Image);
    b.track_start = 0.7;
    b.source_duration = 0.5;
    doc.timeline.tracks[0].clips.extend([a, b]);
    let audio = asset(&mut doc, &sound, AssetKind::Audio);
    doc.timeline.tracks[1].clips.push(audio);
    let lane = doc.timeline.add_text_track("Синтетическая строка").unwrap();
    let mut cue = freecut_core::captions::Cue::new(401, 644, "Серый титр над цветом").unwrap();
    cue.style.color = [219; 3];
    doc.timeline.append_cues(lane, vec![cue]).unwrap();
    let out = export::render(
        &doc,
        &d,
        ExportSettings {
            height: 1080,
            fps: 30,
            quality: 2,
            ..Default::default()
        },
        &AtomicBool::new(false),
        |_| {},
    )
    .unwrap()
    .unwrap();
    let raw = |n| {
        ff(&[
            "-i",
            s(&out),
            "-vf",
            &format!("select='eq(n,{n})',scale=960:540"),
            "-frames:v",
            "1",
            "-pix_fmt",
            "rgb24",
            "-threads",
            "1",
            "-f",
            "rawvideo",
            "pipe:1",
        ])
    };
    let middle = |bytes: &[u8]| {
        let start = (270 * 960 + 480) * 3;
        bytes[start..start + 3].try_into().unwrap()
    };
    let old = model(grade(), red);
    let b = rgb(blue);
    within(middle(&raw(11)), old, 8, "corrected before dissolve");
    within(
        middle(&raw(24)),
        std::array::from_fn(|i| ((u16::from(old[i]) + u16::from(b[i])).div_ceil(2)) as u8),
        9,
        "midpoint graded→ungraded dissolve",
    );
    within(middle(&raw(32)), b, 8, "unchanged incoming clip");
    let neutral_text = |bytes: Vec<u8>| {
        let pixels = bytes.as_chunks::<3>().0;
        let mut count = 0;
        for y in 433..488 {
            for p in &pixels[y * 960 + 296..y * 960 + 664] {
                if p.iter().all(|&x| x > 155)
                    && p[0].abs_diff(p[1]) < 12
                    && p[1].abs_diff(p[2]) < 12
                {
                    count += 1;
                }
            }
        }
        count
    };
    assert_eq!(neutral_text(raw(11)), 0);
    assert!(neutral_text(raw(15)) > 100);
    assert_eq!(neutral_text(raw(20)), 0);
    let pcm = ff(&[
        "-ss",
        "0.1",
        "-t",
        "0.2",
        "-i",
        s(&out),
        "-vn",
        "-ar",
        "48000",
        "-ac",
        "1",
        "-f",
        "f32le",
        "pipe:1",
    ]);
    let samples = pcm.as_chunks::<4>().0;
    let wave = std::f64::consts::TAU * 520. / 48_000.;
    let (i, q) = samples.iter().enumerate().fold((0., 0.), |(i, q), (n, v)| {
        let t = n as f64 * wave;
        let v = f64::from(f32::from_le_bytes(*v));
        (i + v * t.cos(), q + v * t.sin())
    });
    assert!(samples.len() > 9400 && i.hypot(q) > 150.);
}

#[test]
fn explicit_hdr_tags_are_detected_without_implicitly_regrading() {
    if probe::find_tool("ffmpeg").is_none() || probe::find_tool("ffprobe").is_none() {
        return;
    }
    let d = dir();
    for (tag, expected) in [
        ("smpte2084", TransferTag::Pq),
        ("arib-std-b67", TransferTag::Hlg),
    ] {
        let file = d.join(format!("{tag}.mp4"));
        let vf = format!("setparams=color_primaries=bt2020:color_trc={tag}:colorspace=bt2020nc");
        ff(&[
            "-f",
            "lavfi",
            "-i",
            "color=gray:s=32x32:r=24:d=0.2",
            "-vf",
            &vf,
            "-movflags",
            "+write_colr",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-color_primaries",
            "bt2020",
            "-colorspace",
            "bt2020nc",
            "-color_trc",
            tag,
            s(&file),
        ]);
        assert_eq!(probe::probe(&file).unwrap().transfer, expected);
        assert_eq!(
            probe::transfer_tag(&file, &AtomicBool::new(false)).unwrap(),
            expected
        );
        let raw = snapshot::snapshot_png(&file, 0.0).unwrap();
        assert_eq!(
            snapshot::snapshot_filtered(&file, 0.0, Filters::default()).unwrap(),
            raw
        );
    }
}
