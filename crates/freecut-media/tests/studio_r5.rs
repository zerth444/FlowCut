//! Self-contained real FFmpeg gates. Only generated sources, no desktop.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use std::f64::consts::TAU;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;

use freecut_core::{Asset, AssetKind, Document, Filters, new_id, project::ExportSettings};
use freecut_media::{export, probe, proxy, snapshot, timing};

fn ff(args: &[&str]) -> Vec<u8> {
    let exe = probe::find_tool("ffmpeg").expect("FFmpeg available");
    let mut cmd = Command::new(exe);
    cmd.args(["-v", "error", "-nostdin", "-filter_threads", "1"])
        .args(args);
    probe::hide_console(&mut cmd);
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{}: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}
fn dir() -> PathBuf {
    let path = std::env::var_os("FLOWCUT_QA_DIR")
        .map_or_else(std::env::temp_dir, PathBuf::from)
        .join(format!("fc-r5-{}", new_id()));
    std::fs::create_dir(&path).unwrap();
    eprintln!("R5 QA: {}", path.display());
    path
}
fn local(p: &Path) -> &str {
    p.to_str().expect("UTF-8 synthetic path")
}
fn fixture(d: &Path) -> PathBuf {
    let v = d.join("метки-vfr.mkv");
    let colors = "nullsrc=s=160x90:r=20:d=2,format=gbrp,geq=r='255*eq(mod(N,3),0)':g='255*eq(mod(N,3),1)':b='255*eq(mod(N,3),2)',settb=1/1000,setpts='100*floor(N/2)+27*mod(N,2)'";
    ff(&[
        "-f",
        "lavfi",
        "-i",
        colors,
        "-frames:v",
        "40",
        "-fps_mode",
        "passthrough",
        "-enc_time_base",
        "1:1000",
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-bf",
        "2",
        "-g",
        "8",
        "-pix_fmt",
        "yuv420p",
        "-threads",
        "2",
        local(&v),
    ]);
    v
}
fn rgb(v: &[u8]) -> usize {
    (0..3).max_by_key(|&c| v[c]).unwrap()
}
fn pix(png: &[u8]) -> [u8; 3] {
    let image = image::load_from_memory(png).unwrap().to_rgb8();
    image.get_pixel(image.width() / 2, image.height() / 2).0
}
fn centers(path: &Path) -> Vec<[u8; 3]> {
    ff(&[
        "-i",
        local(path),
        "-map",
        "0:v:0",
        "-vf",
        "crop=2:2:(iw-2)/2:(ih-2)/2",
        "-fps_mode",
        "passthrough",
        "-pix_fmt",
        "rgb24",
        "-threads",
        "1",
        "-f",
        "rawvideo",
        "pipe:1",
    ])
    .as_chunks::<12>()
    .0
    .iter()
    .map(|x| [x[0], x[1], x[2]])
    .collect()
}
fn asset(doc: &mut Document, file: &Path, kind: AssetKind) -> freecut_core::Id {
    let info = probe::probe(file).unwrap();
    let mut asset = Asset::new(kind, file.to_path_buf());
    asset.width = info.width;
    asset.height = info.height;
    asset.duration = info.duration;
    asset.fps = info.fps;
    asset.has_audio = info.has_audio;
    let id = asset.id;
    doc.assets.push(asset);
    id
}
fn sample_time_tick(n: usize) -> i64 {
    (n as i64 / 2) * 100 + (n as i64 % 2) * 27
}

#[test]
fn real_past_frame_oracle_for_scrub_proxy_and_speed_export() {
    if probe::find_tool("ffmpeg").is_none() || probe::find_tool("ffprobe").is_none() {
        return;
    }
    let qa = dir();
    let path = fixture(&qa);
    let cancel = AtomicBool::new(false);
    let pts = timing::index(&path, &cancel).unwrap();
    assert_eq!(
        pts.ticks().collect::<Vec<_>>(),
        (0..40).map(sample_time_tick).collect::<Vec<_>>()
    );
    let proxy = std::env::var_os("FLOWCUT_QA_DIR")
        .map(|_| proxy::prepare(&path, &pts, &cancel).expect("exact local test proxy"));
    if let Some(ref p) = proxy {
        assert_eq!(p.index.len(), 40);
        assert!(p.bytes > 0);
    }
    let mut doc = Document::new_empty();
    let id = asset(&mut doc, &path, AssetKind::Video);
    let mut clip = doc.make_clip(id).unwrap();
    clip.track_start = 0.001;
    clip.source_in = 0.056;
    clip.source_duration = 1.62;
    clip.speed = 1.6;
    doc.timeline.tracks[0].clips.push(clip.clone());
    for fps in [30, 60] {
        let output = export::render_named_report(
            &doc,
            &qa,
            &format!("clock-{fps}"),
            ExportSettings {
                height: 720,
                fps,
                ..Default::default()
            },
            &cancel,
            |_| {},
            |p| panic!("must index {}", p.display()),
        )
        .unwrap()
        .unwrap();
        let output = centers(&output);
        assert!(output.first().is_some_and(|p| p.iter().all(|&v| v < 10)));
        let frames = if fps == 60 { 40 } else { 20 };
        assert!(output.len() > frames);
        for (n, pixel) in output.iter().enumerate().take(frames + 1).skip(1) {
            let t = freecut_core::animation::source_time(
                clip.source_in,
                n as f64 / f64::from(fps) - clip.track_start,
                clip.speed,
            );
            let i = (0..40)
                .rfind(|&i| sample_time_tick(i) as f64 <= t * 1000. + 1e-8)
                .unwrap();
            assert_eq!(rgb(pixel), i % 3, "export n={n} @ {fps}; t={t}");
            if fps == 60 {
                let selected = pts.picture(t).unwrap();
                assert_eq!(selected.tick, sample_time_tick(i));
                let png =
                    snapshot::snapshot_exact_filtered(&path, selected, Filters::default(), &cancel)
                        .unwrap();
                assert_eq!(rgb(&pix(&png)), i % 3, "actual original seek n={n}");
                if let Some(p) = &proxy {
                    let pic = p.picture(&pts, selected).unwrap();
                    let png = snapshot::snapshot_exact_filtered(
                        p.path(),
                        pic,
                        Filters::default(),
                        &cancel,
                    )
                    .unwrap();
                    assert_eq!(rgb(&pix(&png)), i % 3, "actual proxy seek n={n}");
                }
            }
        }
    }
    if proxy.is_some() {
        duplicate_proxy_selects_first_decoded_picture(&qa, &cancel);
        std::fs::rename(&path, qa.join("исходник-отключен.mkv")).unwrap();
        let error = export::render(
            &doc,
            &qa,
            ExportSettings {
                height: 720,
                ..Default::default()
            },
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(error.to_string().contains("Файл источника отсутствует"));
    }
}

fn duplicate_proxy_selects_first_decoded_picture(qa: &Path, cancel: &AtomicBool) {
    let source = qa.join("duplicates.mkv");
    let colors = "nullsrc=s=160x90:r=25:d=0.64,format=gbrp,geq=r='255*eq(mod(N,4),0)':g='255*eq(mod(N,2),1)':b='255*eq(mod(N,4),2)',settb=1/1000,setpts='40*floor(N/2)'";
    ff(&[
        "-f",
        "lavfi",
        "-i",
        colors,
        "-frames:v",
        "16",
        "-fps_mode",
        "passthrough",
        "-enc_time_base",
        "1:1000",
        "-c:v",
        "ffv1",
        "-threads",
        "1",
        local(&source),
    ]);
    let original = timing::index(&source, cancel).unwrap();
    let small = proxy::prepare(&source, &original, cancel).unwrap();
    assert_eq!(original.len(), 8);
    for n in 0..8 {
        let time = n as f64 / 25.;
        let key = original.picture(time).unwrap();
        let key = small.picture(&original, key).unwrap();
        let png = snapshot::snapshot_exact_filtered(small.path(), key, Filters::default(), cancel)
            .unwrap();
        assert_eq!(
            rgb(&pix(&png)),
            2 * (n % 2),
            "proxy kept second decoded picture at PTS {time}"
        );
    }
}

fn power(samples: &[f32], frequency: f64) -> f64 {
    let step = frequency * TAU / 48_000.0;
    let (r, i) = samples.iter().enumerate().fold((0., 0.), |(r, i), (n, s)| {
        let a = step * n as f64;
        (r + f64::from(*s) * a.cos(), i + f64::from(*s) * a.sin())
    });
    r.hypot(i)
}

#[test]
fn delayed_video_does_not_seek_away_early_audio_or_overflow_output_pts() {
    if probe::find_tool("ffmpeg").is_none() || probe::find_tool("ffprobe").is_none() {
        return;
    }
    let qa = dir();
    let early = fixture(&qa);
    let source = qa.join("audio-marker-before-video.mp4");
    ff(&[
        "-itsoffset",
        "2",
        "-i",
        local(&early),
        "-f",
        "lavfi",
        "-i",
        "aevalsrc=0.1*sin(2*PI*if(lt(t\\,1.9)\\,440\\,880)*t):s=48000:d=6",
        "-map",
        "0:v",
        "-map",
        "1:a",
        "-c:v",
        "copy",
        "-c:a",
        "aac",
        local(&source),
    ]);
    let cancel = AtomicBool::new(false);
    let pts = timing::index(&source, &cancel).unwrap();
    assert!((pts.first_relative() - 2.).abs() < 1e-6);
    assert!(pts.picture(1.99).is_none());
    let mut doc = Document::new_empty();
    let id = asset(&mut doc, &source, AssetKind::Video);
    let mut clip = doc.make_clip(id).unwrap();
    clip.track_start = 0.351;
    clip.source_in = 1.57;
    clip.source_duration = 1.7;
    clip.speed = 0.5;
    doc.timeline.tracks[0].clips.push(clip);
    let out = export::render(
        &doc,
        &qa,
        ExportSettings {
            height: 720,
            fps: 60,
            ..Default::default()
        },
        &cancel,
        |_| {},
    )
    .unwrap()
    .unwrap();
    let samples = ff(&[
        "-i",
        local(&out),
        "-vn",
        "-ac",
        "1",
        "-ar",
        "48000",
        "-f",
        "f32le",
        "pipe:1",
    ])
    .as_chunks::<4>()
    .0
    .iter()
    .map(|&b| f32::from_le_bytes(b))
    .collect::<Vec<_>>();
    assert!(
        samples.len() > 170_000 && samples.len() < 184_000,
        "wrong audio duration {}",
        samples.len()
    );
    let section = |a: f64, b: f64| &samples[(a * 48_000.) as usize..(b * 48_000.) as usize];
    let first = section(0.48, 0.78);
    let second = section(1.13, 1.43);
    assert!(power(first, 440.) > 100. * power(first, 880.) && power(first, 440.) > 100.);
    assert!(power(second, 880.) > 100. * power(second, 440.) && power(second, 880.) > 100.);
    assert!(section(0., 0.28).iter().all(|v| v.abs() < 0.01));
    let pictures = centers(&out);
    assert!(pictures[..73].iter().all(|p| p.iter().all(|&v| v < 10)));
    assert!(pictures[73][0] > 120);
}
