//! Real FFmpeg fixtures: Unicode raster, 30/60fps exact time intervals, and R2 audio.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use freecut_core::{
    Asset, AssetKind, Canvas, Document,
    captions::{Cue, TextAnchor},
    project::ExportSettings,
};
use freecut_media::{
    export,
    probe::{find_tool, probe},
};
use std::{path::Path, process::Command, sync::atomic::AtomicBool};
const SAMPLE: [usize; 2] = [320, 240];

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
fn has(frame: &[u8], f: impl Fn(&[u8; 3]) -> bool) -> bool {
    frame.as_chunks::<3>().0.iter().filter(|p| f(p)).count() > 5
}

#[test]
fn r3_burnin_cyrillic_overlaps_accurate_frames_and_export_aspects() {
    let exe = find_tool("ffmpeg").expect("FFmpeg for caption integration");
    let keep = std::env::var_os("FLOWCUT_QA_DIR");
    let base = keep
        .clone()
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from);
    let dir = base.join(format!("fc-r3-{}", freecut_core::new_id()));
    std::fs::create_dir(&dir).unwrap();
    let media = dir.join("base.mp4");
    ff(
        &exe,
        &[
            "-f",
            "lavfi",
            "-i",
            "color=c=0x355780:s=160x90:r=60:d=2",
            "-f",
            "lavfi",
            "-i",
            "sine=f=440:r=48000:d=2",
            "-c:v",
            "libx264",
            "-c:a",
            "aac",
            "-shortest",
        ],
        None,
        Some(&media),
    );
    let mut doc = Document {
        name: "Титры R3".into(),
        ..Default::default()
    };
    let mut asset = Asset::new(AssetKind::Video, media.clone());
    asset.duration = 2.0;
    asset.width = 160;
    asset.height = 90;
    asset.has_audio = true;
    let id = asset.id;
    doc.assets.push(asset);
    let mut clip = doc.make_clip(id).unwrap();
    clip.framing.fill = true;
    doc.timeline.tracks[0].clips.push(clip);
    let track = doc.timeline.add_text_track("Титры").unwrap();
    let cue = Cue::new(501, 1067, "Привет, мир!\nСтрока № 2").unwrap();
    let mut next = Cue::new(1067, 1503, "Смена титра").unwrap();
    next.style.color = [240, 210, 35];
    next.style.anchor = TextAnchor::Top;
    let mut overlap = Cue::new(700, 834, "Пересечение").unwrap();
    overlap.style.color = [100, 255, 90];
    overlap.style.anchor = TextAnchor::Top;
    doc.timeline
        .append_cues(track, vec![cue, next, overlap])
        .unwrap();

    let srt = dir.join("Субтитры.srt");
    freecut_core::project::write_text(&srt, &freecut_core::srt::write(doc.timeline.text_cues()))
        .unwrap();
    let reopen = freecut_core::srt::parse(&std::fs::read(&srt).unwrap()).unwrap();
    assert_eq!((reopen[0].start_ms, reopen[0].end_ms), (501, 1067));
    assert_eq!(reopen[0].text, "Привет, мир!\nСтрока № 2");
    assert_eq!(reopen.len(), 3);
    for (canvas, name, fps, dims) in [
        (Canvas::Wide, "wide-30", 30, [1280, 720]),
        (Canvas::Portrait, "portrait-60", 60, [720, 1280]),
        (Canvas::Square, "square-30", 30, [720, 720]),
    ] {
        doc.timeline.canvas = canvas;
        let path = dir.join(format!("{name}.flowcut"));
        freecut_core::project::write_json(&path, &doc).unwrap();
        let restored = freecut_core::project::open(&path).unwrap();
        assert_eq!(restored.timeline.text_cues().len(), 3);
        let settings = ExportSettings {
            height: 720,
            fps,
            ..Default::default()
        };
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
        let info = probe(&result).unwrap();
        assert_eq!([info.width, info.height], dims);
        assert!(info.has_audio && (info.duration - 2.0).abs() < 0.05);
        let frames = ff(
            &exe,
            &[
                "-map",
                "0:v:0",
                "-vf",
                "scale=320:240",
                "-pix_fmt",
                "rgb24",
                "-threads",
                "1",
                "-f",
                "rawvideo",
                "pipe:1",
            ],
            Some(&result),
            None,
        );
        let stride = SAMPLE[0] * SAMPLE[1] * 3;
        assert_eq!(frames.len(), 2 * fps as usize * stride);
        let pixels = |n: usize| &frames[n * stride..(n + 1) * stride];
        let white = |p: &[u8; 3]| p[0] > 175 && p[1] > 175 && p[2] > 175;
        let dark = |p: &[u8; 3]| p[0] < 38 && p[1] < 48 && p[2] < 55;
        let green = |p: &[u8; 3]| p[1] > 175 && p[0] < 155 && p[2] < 155;
        let start = (501 * fps).div_ceil(1000) as usize;
        let end = (1067 * fps).div_ceil(1000) as usize;
        let mid = (730 * fps).div_ceil(1000) as usize;
        assert!(
            !has(pixels(start - 1), white),
            "{name} white before {start}"
        );
        assert!(has(pixels(start), white), "{name} missing white at {start}");
        assert!(has(pixels(start), dark), "{name} missing contrasting box");
        assert!(!has(pixels(start - 1), dark), "{name} box before time");
        assert!(
            has(pixels(mid), white) && has(pixels(mid), green),
            "{name} overlap lost"
        );
        assert!(has(pixels(end - 1), white), "{name} white disappears early");
        assert!(!has(pixels(end), white), "{name} white after end");
        let pcm = ff(
            &exe,
            &[
                "-vn", "-ac", "1", "-ar", "48000", "-t", "0.25", "-f", "s16le", "pipe:1",
            ],
            Some(&result),
            None,
        );
        let (samples, _) = pcm.as_chunks::<2>();
        assert!(samples.iter().any(|a| i16::from_le_bytes(*a).abs() > 100));
    }
    assert!(
        std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(std::result::Result::ok)
            .all(|e| !e
                .file_name()
                .to_string_lossy()
                .starts_with(".flowcut-text-"))
    );
    if keep.is_some() {
        println!("QA R3: {}", dir.display());
    } else {
        // This fixture owns these known files; avoid recursive deletion.
        for file in [
            "base.mp4",
            "Субтитры.srt",
            "wide-30.flowcut",
            "wide-30.mp4",
            "portrait-60.flowcut",
            "portrait-60.mp4",
            "square-30.flowcut",
            "square-30.mp4",
        ] {
            std::fs::remove_file(dir.join(file)).unwrap();
        }
        std::fs::remove_dir(&dir).unwrap();
    }
}
