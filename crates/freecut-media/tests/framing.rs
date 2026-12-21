//! Verify actual encoded pixels, tone and timing, not just FFmpeg argument strings.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use freecut_core::{Asset, AssetKind, Canvas, Document, Framing, project::ExportSettings};
use freecut_media::probe::{find_tool, probe};
use std::process::Command;
use std::sync::atomic::AtomicBool;

#[test]
fn exported_canvas_and_anchor_match_color_grid_and_audio() {
    let (Some(ff), Some(_)) = (find_tool("ffmpeg"), find_tool("ffprobe")) else {
        eprintln!("FFmpeg is missing; integration test skipped");
        return;
    };
    let keep = std::env::var_os("FLOWCUT_QA_DIR");
    let dir = keep
        .as_ref()
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(format!("fc-grid-{}", freecut_core::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("grid-with-tone.mp4");
    let made=Command::new(&ff).args(["-v","error","-f","lavfi","-i","color=c=red:s=640x360:r=30,drawbox=x=213:y=0:w=213:h=360:c=lime:t=fill,drawbox=x=426:y=0:w=214:h=360:c=blue:t=fill","-f","lavfi","-i","sine=frequency=440:sample_rate=48000","-t","1","-c:v","mpeg4","-pix_fmt","yuv420p","-c:a","aac"]).arg(&src).output().unwrap();
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let mut doc = Document::new_empty();
    let mut a = Asset::new(AssetKind::Video, src);
    a.duration = 1.;
    a.width = 640;
    a.height = 360;
    a.has_audio = true;
    let id = a.id;
    doc.assets.push(a);
    let c = doc.make_clip(id).unwrap();
    doc.timeline.tracks[0].clips.push(c);
    // expected central pixel: index 0 red, 1 green, 2 blue.
    for (name, shape, fill, x, center, bar) in [
        ("wide-fit", Canvas::Wide, false, 0, 1, false),
        ("square-fit", Canvas::Square, false, 0, 1, true),
        ("portrait-left", Canvas::Portrait, true, -100, 0, false),
        ("portrait-center", Canvas::Portrait, true, 0, 1, false),
        ("portrait-right", Canvas::Portrait, true, 100, 2, false),
    ] {
        doc.timeline.canvas = shape;
        doc.timeline.tracks[0].clips[0].framing = Framing { fill, x, y: 0 };
        freecut_core::project::write_json(&dir.join(format!("{name}.flowcut")), &doc).unwrap();
        let out = freecut_media::export::render_named(
            &doc,
            &dir,
            name,
            ExportSettings {
                fps: 30,
                ..Default::default()
            },
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap()
        .unwrap();
        let info = probe(&out).unwrap();
        assert_eq!([info.width, info.height], shape.dimensions(1080));
        assert!(info.has_audio && (info.duration - 1.).abs() < 0.075);
        let decoded = Command::new(&ff)
            .args(["-v", "error", "-ss", "0.3", "-i"])
            .arg(&out)
            .args([
                "-frames:v",
                "1",
                "-an",
                "-vf",
                "scale=32:32",
                "-pix_fmt",
                "rgb24",
                "-f",
                "rawvideo",
                "pipe:1",
            ])
            .output()
            .unwrap();
        assert!(decoded.status.success());
        let b = decoded.stdout;
        assert_eq!(b.len(), 32 * 32 * 3);
        let pix = |x: usize, y: usize| &b[(32 * y + x) * 3..(32 * y + x) * 3 + 3];
        let strong = |a: &[u8], c: usize| a[c] > 175 && a[(c + 1) % 3] < 80 && a[(c + 2) % 3] < 80;
        assert!(
            strong(pix(16, 16), center),
            "wrong crop in {name}: {:?}",
            pix(16, 16)
        );
        if bar {
            assert!(pix(16, 1).iter().all(|v| *v < 24));
        } else {
            assert!(strong(pix(16, 1), center));
        }
        if !fill {
            assert!(strong(pix(2, 16), 0) && strong(pix(29, 16), 2));
        }
        let pcm = Command::new(&ff)
            .args(["-v", "error", "-ss", "0.2", "-i"])
            .arg(&out)
            .args([
                "-vn", "-t", "0.25", "-ac", "1", "-ar", "48000", "-f", "s16le", "pipe:1",
            ])
            .output()
            .unwrap();
        assert!(pcm.status.success());
        let samples: Vec<_> = pcm
            .stdout
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| i16::from_le_bytes(*p))
            .collect();
        let cycles = samples.windows(2).filter(|s| s[0] <= 0 && s[1] > 0).count();
        assert!(
            (105..=115).contains(&cycles),
            "tone cycles {cycles} in {name}"
        );
    }
    if keep.is_none() {
        std::fs::remove_dir_all(&dir).unwrap();
    } else {
        println!("QA fixtures: {}", dir.display());
    }
}
