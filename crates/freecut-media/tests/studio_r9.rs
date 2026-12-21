//! Real probe and zero writes before a known offline export.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use freecut_core::{Asset, AssetKind, Document, TrackKind, new_id, project::ExportSettings};
use freecut_media::{export, probe, relink};
use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
};

fn scratch() -> PathBuf {
    let d = std::env::var_os("FLOWCUT_QA_DIR")
        .map_or_else(std::env::temp_dir, PathBuf::from)
        .join(format!("r9-media-{}", new_id()));
    std::fs::create_dir(&d).unwrap();
    d
}
fn ff(args: &[&str]) {
    let mut c = Command::new(probe::find_tool("ffmpeg").expect("local FFmpeg"));
    c.args([
        "-nostdin",
        "-v",
        "error",
        "-threads",
        "1",
        "-filter_threads",
        "1",
    ])
    .args(args);
    probe::hide_console(&mut c);
    let out = c.output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
fn text(p: &Path) -> &str {
    p.to_str().unwrap()
}

#[test]
fn folder_animated_gif_retains_still_contract_and_unlinked_export_is_untouched() {
    if probe::find_tool("ffmpeg").is_none() || probe::find_tool("ffprobe").is_none() {
        return;
    }
    let d = scratch();
    let folder = d.join("Новая папка");
    std::fs::create_dir(&folder).unwrap();
    let moved = folder.join("Графика с пробелом.gif");
    ff(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc=size=64x48:rate=10:duration=0.6",
        "-frames:v",
        "5",
        text(&moved),
    ]);
    let no = AtomicBool::new(false);
    let info = probe::probe_for_relink(&moved, &no).unwrap();
    assert!(info.has_video && info.duration > 0.);
    let missing = d.join("Старая папка").join("Графика с пробелом.gif");
    let mut input = Asset::new(AssetKind::Image, missing);
    input.width = info.width;
    input.height = info.height;
    input.fps = info.fps;
    input.duration = 5.;
    let id = input.id;
    let mut doc = Document::new_empty();
    doc.assets.push(input);
    let clip = doc.make_clip(id).unwrap();
    doc.timeline
        .tracks
        .iter_mut()
        .find(|t| t.kind == TrackKind::Video)
        .unwrap()
        .clips
        .push(clip);
    let found = relink::missing_assets(relink::needs(&doc), &no);
    assert_eq!(found.rows.len(), 1);
    assert!(found.rows[0].used);
    let control = d.join("proof.mp4");
    let marker = b"must not be replaced";
    std::fs::write(&control, marker).unwrap();
    let settings = ExportSettings {
        height: 720,
        fps: 30,
        ..Default::default()
    };
    assert!(export::render_named(&doc, &d, "proof", settings, &no, |_| {}).is_err());
    assert_eq!(std::fs::read(&control).unwrap(), marker);
    assert_eq!(
        std::fs::read_dir(&d)
            .unwrap()
            .filter_map(Result::ok)
            .count(),
        2
    );
    let p = relink::folder(&folder, found.rows, &no).unwrap();
    let all = relink::verify(p.rows, &no).unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].id, id);
    assert_eq!(all[0].kind, AssetKind::Image);
    assert_eq!(all[0].path, moved);
    assert_eq!(all[0].duration, 5.);
}
