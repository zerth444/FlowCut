use super::*;
use freecut_core::{AssetKind, TrackKind, new_id};
use std::{io, path::PathBuf};

#[test]
#[ignore = "local alternating I/O benchmark, run alone"]
fn paired_r9_scan_enqueue_and_clean_tick() -> io::Result<()> {
    let root = std::env::var_os("FLOWCUT_QA_DIR")
        .map_or_else(std::env::temp_dir, PathBuf::from)
        .join(format!("r9-scan-{}", new_id()));
    std::fs::create_dir(&root)?;
    let ctx = Context::default();
    let mut st = UiState::new();
    st.project.data = root.clone();
    let mut clips = Vec::new();
    for n in 0..100 {
        let path = root.join(format!("Источник {n}.mp4"));
        if n % 4 != 0 {
            std::fs::write(&path, b"metadata-only synthetic")?;
        }
        let mut a = Asset::new(AssetKind::Video, path);
        a.duration = 4.;
        let id = a.id;
        st.doc.assets.push(a);
        for i in 0..10 {
            let Some(mut c) = st.doc.make_clip(id) else {
                return Err(io::Error::other("Нет ассета"));
            };
            c.track_start = (n * 10 + i) as f64 * 5.;
            clips.push(c);
        }
    }
    let Some(row) = st
        .doc
        .timeline
        .tracks
        .iter_mut()
        .find(|t| t.kind == TrackKind::Video)
    else {
        return Err(io::Error::other("Нет дорожки"));
    };
    row.clips = clips;
    let mut clean = Vec::new();
    let mut queued = Vec::new();
    let mut worker = Vec::new();
    for pair in 0..22 {
        for scan in if pair % 2 == 0 {
            [false, true]
        } else {
            [true, false]
        } {
            st.project.relink.scanned = Some(st.edit_revision);
            st.project.relink.stamped = if scan { None } else { Some(Instant::now()) };
            let t = Instant::now();
            pulse(&mut st, &ctx);
            let ms = t.elapsed().as_secs_f64() * 1000.;
            if scan {
                assert!(st.project.relink.scan.is_some());
                while st.project.relink.scan.is_some() {
                    pulse(&mut st, &ctx);
                    assert!(t.elapsed() < Duration::from_secs(4));
                    std::thread::sleep(Duration::from_millis(2));
                }
                assert_eq!(st.project.relink.missing.checked, 100);
                assert_eq!(st.project.relink.missing.rows.len(), 25);
                if pair >= 2 {
                    queued.push(ms);
                    worker.push(t.elapsed().as_secs_f64() * 1000.);
                }
            } else {
                assert!(st.project.relink.scan.is_none());
                if pair >= 2 {
                    clean.push(ms);
                }
            }
        }
    }
    let p95 = |arr: &mut [f64]| {
        arr.sort_by(f64::total_cmp);
        arr[18]
    };
    eprintln!(
        "r9 app scan 20 alternating 100 assets/1000 clips: clean tick p95 {:.4} ms; collect+enqueue p95 {:.4} ms; worker+poll p95 {:.4} ms",
        p95(&mut clean),
        p95(&mut queued),
        p95(&mut worker)
    );
    Ok(())
}
