//! R7 regression: FFmpeg rebases MPEG-TS audio independently without copyts.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use freecut_core::{
    Asset, AssetKind, Document, TrackKind, captions::Cue, new_id, project::ExportSettings,
};
use freecut_media::{audio, export, probe};
use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
};

fn ff(args: &[&str]) -> Vec<u8> {
    let mut c = Command::new(probe::find_tool("ffmpeg").expect("local FFmpeg"));
    c.args(["-nostdin", "-v", "error", "-filter_complex_threads", "1"]);
    c.args(args);
    probe::hide_console(&mut c);
    let out = c.output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}
fn s(path: &Path) -> &str {
    path.to_str().unwrap()
}
fn render(d: &Document, path: &Path, name: &str, cancel: &AtomicBool) -> PathBuf {
    export::render_named(
        d,
        path,
        name,
        ExportSettings {
            height: 720,
            fps: 30,
            ..Default::default()
        },
        cancel,
        |_| {},
    )
    .unwrap()
    .unwrap()
}
#[test]
fn signed_and_offset_transport_audio_preserves_true_gap_on_a_still_and_title() {
    if probe::find_tool("ffmpeg").is_none() || probe::find_tool("ffprobe").is_none() {
        return;
    }
    let dir = std::env::var_os("FLOWCUT_QA_DIR")
        .map_or_else(std::env::temp_dir, PathBuf::from)
        .join(format!("r7-signed-{}", new_id()));
    std::fs::create_dir(&dir).unwrap();
    let negative = dir.join("negative.ts");
    let positive = dir.join("positive.ts");
    let still = dir.join("still.png");
    ff(&[
        "-f",
        "lavfi",
        "-i",
        "color=red:size=128x96:rate=25:duration=2.2",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=565:sample_rate=48000:duration=2.1",
        "-filter_complex",
        "[0:v]setpts=PTS-1.2/TB[v];[1:a]asetpts=PTS-0.9/TB[a]",
        "-map",
        "[v]",
        "-map",
        "[a]",
        "-fps_mode",
        "passthrough",
        "-c:v",
        "libx264",
        "-threads",
        "1",
        "-bf",
        "0",
        "-c:a",
        "aac",
        "-mpegts_copyts",
        "1",
        "-muxdelay",
        "0",
        "-avoid_negative_ts",
        "disabled",
        s(&negative),
    ]);
    ff(&[
        "-copyts",
        "-itsoffset",
        "3.0",
        "-i",
        s(&negative),
        "-map",
        "0:v:0",
        "-map",
        "0:a:0",
        "-c",
        "copy",
        "-mpegts_copyts",
        "1",
        "-muxdelay",
        "0",
        "-avoid_negative_ts",
        "disabled",
        s(&positive),
    ]);
    ff(&[
        "-f",
        "lavfi",
        "-i",
        "color=color=0x315ab4:size=320x180",
        "-frames:v",
        "1",
        "-threads",
        "1",
        s(&still),
    ]);
    let no = AtomicBool::new(false);
    for (i, (path, origin)) in [(&negative, -1.2), (&positive, 1.8)]
        .into_iter()
        .enumerate()
    {
        let m = audio::metadata(path, &no).unwrap();
        assert!((m.origin - origin).abs() < 1e-8);
        let mut d = Document::new_empty();
        let mut a = Asset::new(AssetKind::Audio, path.clone());
        a.duration = 2.412;
        a.has_audio = true;
        let id = a.id;
        d.assets.push(a);
        let mut c = d.make_clip(id).unwrap();
        c.source_in = 0.10;
        c.source_duration = 0.90;
        c.track_start = 0.07;
        d.timeline
            .tracks
            .iter_mut()
            .find(|t| t.kind == TrackKind::Audio)
            .unwrap()
            .clips
            .push(c);
        let mut v = Asset::new(AssetKind::Image, still.clone());
        v.width = 320;
        v.height = 180;
        v.duration = 1.0;
        let vid = v.id;
        d.assets.push(v);
        let mut vc = d.make_clip(vid).unwrap();
        vc.source_duration = 0.97;
        d.timeline
            .tracks
            .iter_mut()
            .find(|t| t.kind == TrackKind::Video)
            .unwrap()
            .clips
            .push(vc);
        let lane = d.timeline.add_text_track("Синтетика R7").unwrap();
        d.timeline
            .append_cues(lane, vec![Cue::new(250, 620, "Звуковая шкала").unwrap()])
            .unwrap();
        let raw = audio::export_pcm(&d, true, true, &no).unwrap();
        let auto = audio::export_pcm(&d, false, true, &no).unwrap();
        assert_eq!(raw, auto);
        assert_eq!(raw.len(), 46_560);
        assert!(raw[3200..11_000].iter().all(|p| p == &[0.0; 2]));
        assert!(
            raw[16_000..23_000]
                .iter()
                .any(|p| p[0].abs() > 0.05 && p[1].abs() > 0.05)
        );
        let mixed = render(&d, &dir, &format!("mix-{i}"), &no);
        d.timeline
            .tracks
            .iter_mut()
            .filter(|t| t.kind == TrackKind::Audio)
            .for_each(|t| t.muted = true);
        let muted = render(&d, &dir, &format!("mute-{i}"), &no);
        let hash = |p: &Path| ff(&["-i", s(p), "-map", "0:v:0", "-f", "framemd5", "-"]);
        assert_eq!(hash(&mixed), hash(&muted));
        let pcm = ff(&[
            "-i",
            s(&mixed),
            "-map",
            "0:a:0",
            "-c:a",
            "pcm_f32le",
            "-f",
            "f32le",
            "-",
        ]);
        let left: Vec<f32> = pcm
            .as_chunks::<8>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(b[..4].try_into().unwrap()))
            .collect();
        assert!(
            left[3000..11_000].iter().all(|x| x.abs() < 0.001),
            "AAC started early"
        );
        assert!(
            left[16_000..23_000].iter().any(|x| x.abs() > 0.05),
            "AAC cut after actual delay was silent"
        );
    }
}
