//! End-to-end PIP, z-order, layer visibility and audible mute with real FFmpeg.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use freecut_core::{
    Asset, AssetKind, Canvas, Document, TrackKind, Transform, project::ExportSettings,
};
use freecut_media::{
    export,
    probe::{find_tool, probe},
};
use std::{path::Path, process::Command, sync::atomic::AtomicBool};

fn source(ff: &Path, path: &Path, filter: &str, output: &[&str]) {
    let result = Command::new(ff)
        .args(["-v", "error", "-f", "lavfi", "-i", filter])
        .args(output)
        .arg(path)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}
fn pixel(ff: &Path, path: &Path, time: &str, x: usize, y: usize) -> [u8; 3] {
    let result = Command::new(ff)
        .args(["-v", "error", "-ss", time, "-i"])
        .arg(path)
        .args([
            "-map",
            "0:v:0",
            "-frames:v",
            "1",
            "-vf",
            "scale=64:64",
            "-pix_fmt",
            "rgb24",
            "-f",
            "rawvideo",
            "pipe:1",
        ])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let p = (y * 64 + x) * 3;
    result.stdout[p..p + 3].try_into().unwrap()
}
fn color(got: [u8; 3], expected: [u8; 3]) {
    assert!(
        got.iter().zip(expected).all(|(&a, b)| a.abs_diff(b) <= 20),
        "{got:?} expected {expected:?}"
    );
}
fn tones(ff: &Path, path: &Path) -> [f64; 2] {
    let res = Command::new(ff)
        .args(["-v", "error", "-ss", "1", "-i"])
        .arg(path)
        .args([
            "-vn", "-ac", "1", "-ar", "48000", "-t", "0.5", "-f", "s16le", "pipe:1",
        ])
        .output()
        .unwrap();
    assert!(res.status.success());
    let mut acc = [(0.0, 0.0); 2];
    let (pairs, _) = res.stdout.as_chunks::<2>();
    assert_eq!(pairs.len(), 24_000);
    for (n, pair) in pairs.iter().enumerate() {
        let sample = f64::from(i16::from_le_bytes(*pair));
        for (i, f) in [440.0, 880.0].into_iter().enumerate() {
            let theta = std::f64::consts::TAU * f * n as f64 / 48000.0;
            acc[i].0 += sample * theta.cos();
            acc[i].1 += sample * theta.sin();
        }
    }
    acc.map(|(x, y)| x.hypot(y) * 2.0 / pairs.len() as f64)
}

#[test]
fn renders_two_video_and_two_audio_tracks_with_reorder_and_mute() {
    let ff = find_tool("ffmpeg").expect("FFmpeg required for R2 integration test");
    assert!(find_tool("ffprobe").is_some());
    let saved = std::env::var_os("FLOWCUT_QA_DIR");
    let base = saved
        .clone()
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from);
    let dir = base.join(format!("fc-r2-{}", freecut_core::new_id()));
    std::fs::create_dir(&dir).unwrap();
    source(
        &ff,
        &dir.join("blue.mp4"),
        "color=blue:s=160x90:r=30:d=4",
        &["-c:v", "libx264"],
    );
    source(
        &ff,
        &dir.join("red.png"),
        "color=red:s=160x90:r=30:d=1",
        &["-frames:v", "1", "-update", "1"],
    );
    source(&ff, &dir.join("440.wav"), "sine=f=440:r=48000:d=4", &[]);
    source(&ff, &dir.join("880.wav"), "sine=f=880:r=48000:d=4", &[]);

    let mut doc = Document::default();
    let blue = doc.timeline.tracks[0].id;
    let a = doc.timeline.tracks[1].id;
    let red = doc.timeline.add_track(TrackKind::Video);
    let b = doc.timeline.add_track(TrackKind::Audio);
    for (file, row, kind, dur, pos) in [
        ("blue.mp4", blue, AssetKind::Video, 4.0, 0.0),
        ("red.png", red, AssetKind::Image, 2.0, 1.0),
        ("440.wav", a, AssetKind::Audio, 4.0, 0.0),
        ("880.wav", b, AssetKind::Audio, 4.0, 0.0),
    ] {
        let mut asset = Asset::new(kind, dir.join(file));
        asset.duration = dur;
        asset.width = 160;
        asset.height = 90;
        asset.has_audio = kind == AssetKind::Audio;
        let id = asset.id;
        doc.assets.push(asset);
        let mut clip = doc.make_clip(id).unwrap();
        clip.track_start = pos;
        if row == red {
            clip.transform = Transform {
                scale: 50,
                x: 38,
                y: 0,
                opacity: 50,
            };
        }
        let index = doc.timeline.track_index(row).unwrap();
        doc.timeline.tracks[index].clips.push(clip);
    }
    let settings = ExportSettings {
        height: 720,
        fps: 30,
        ..Default::default()
    };
    let render = |doc: &Document, name: &str| {
        let path = dir.join(format!("{name}.flowcut"));
        freecut_core::project::write_json(&path, doc).unwrap();
        let reopened = freecut_core::project::open(&path).unwrap();
        assert_eq!(reopened.timeline.tracks.len(), doc.timeline.tracks.len());
        export::render_named(
            &reopened,
            &dir,
            name,
            settings,
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap()
        .unwrap()
    };
    for (canvas, name, dims) in [
        (Canvas::Wide, "wide", [1280, 720]),
        (Canvas::Portrait, "portrait", [720, 1280]),
        (Canvas::Square, "square", [720, 720]),
    ] {
        doc.timeline.canvas = canvas;
        let out = render(&doc, name);
        let info = probe(&out).unwrap();
        assert_eq!([info.width, info.height], dims);
        assert!(info.has_audio && (info.duration - 4.0).abs() < 0.1);
        color(pixel(&ff, &out, "2.0", 45, 32), [128, 0, 128]);
        color(pixel(&ff, &out, "2.0", 13, 32), [0, 0, 255]);
        color(pixel(&ff, &out, "0.5", 45, 32), [0, 0, 255]);
        color(pixel(&ff, &out, "3.5", 45, 32), [0, 0, 255]);
    }
    let t = doc.timeline.track_index(red).unwrap();
    doc.timeline.tracks[t].locked = true;
    let before = tones(&ff, &render(&doc, "both"));
    let idx = doc.timeline.track_index(b).unwrap();
    doc.timeline.tracks[idx].muted = true;
    let muted = render(&doc, "muted");
    color(pixel(&ff, &muted, "2.0", 45, 32), [128, 0, 128]); // locked still renders.
    let after = tones(&ff, &muted);
    assert!(before[0] > 1000.0 && before[1] > 1000.0, "{before:?}");
    assert!(
        20.0 * (after[1] / before[1]).log10() < -30.0,
        "{before:?} -> {after:?}"
    );
    assert!((20.0 * (after[0] / before[0]).log10()).abs() < 2.0);
    println!("440/880 before={before:?}; after={after:?}");
    doc.timeline.tracks[t].hidden = true;
    let hidden = render(&doc, "hidden");
    color(pixel(&ff, &hidden, "2.0", 45, 32), [0, 0, 255]);
    doc.timeline.tracks[t].hidden = false;
    doc.timeline.tracks[t].locked = false;
    assert!(doc.timeline.reorder_track(red, false).unwrap());
    color(
        pixel(&ff, &render(&doc, "z-order"), "2.0", 45, 32),
        [0, 0, 255],
    );

    // Different translucent transform on each half of a dissolve, over a real third layer.
    let lime = dir.join("lime.mp4");
    source(
        &ff,
        &lime,
        "color=lime:s=160x90:r=30:d=4",
        &["-c:v", "libx264"],
    );
    let mut dissolve = Document::default();
    let top = dissolve.timeline.add_track(TrackKind::Video);
    let mut bkg = Asset::new(AssetKind::Video, lime);
    bkg.duration = 4.0;
    bkg.width = 160;
    bkg.height = 90;
    let id = bkg.id;
    dissolve.assets.push(bkg);
    let floor = dissolve.make_clip(id).unwrap();
    dissolve.timeline.tracks[1].clips.push(floor);
    for (i, file) in ["red.png", "blue.mp4"].into_iter().enumerate() {
        let kind = if i == 0 {
            AssetKind::Image
        } else {
            AssetKind::Video
        };
        let mut asset = Asset::new(kind, dir.join(file));
        asset.duration = 2.0;
        asset.width = 160;
        asset.height = 90;
        let id = asset.id;
        dissolve.assets.push(asset);
        let mut clip = dissolve.make_clip(id).unwrap();
        clip.track_start = i as f64;
        clip.transform = Transform {
            scale: 65,
            x: if i == 0 { -15 } else { 15 },
            y: 0,
            opacity: if i == 0 { 50 } else { 25 },
        };
        if i == 0 {
            clip.transition_out = Some(freecut_core::Transition {
                duration: 1.0,
                ..Default::default()
            });
        }
        let row = dissolve.timeline.track_index(top).unwrap();
        dissolve.timeline.tracks[row].clips.push(clip);
    }
    let out = render(&dissolve, "alpha-dissolve");
    color(pixel(&ff, &out, "0.5", 32, 32), [128, 128, 0]);
    color(pixel(&ff, &out, "1.5", 32, 32), [64, 159, 32]);
    color(pixel(&ff, &out, "2.4", 32, 32), [0, 191, 64]);
    color(pixel(&ff, &out, "3.5", 32, 32), [0, 255, 0]);
    if saved.is_none() {
        std::fs::remove_dir_all(&dir).unwrap();
    } else {
        println!("QA: {}", dir.display());
    }
}
