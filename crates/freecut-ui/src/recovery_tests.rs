use super::*;
use freecut_core::{Asset, AssetKind, TrackKind};
fn scratch() -> io::Result<PathBuf> {
    let path = std::env::var_os("FLOWCUT_QA_DIR")
        .map_or_else(std::env::temp_dir, PathBuf::from)
        .join(format!("r9-queue-{}", new_id()));
    std::fs::create_dir(&path)?;
    Ok(path)
}
fn due(state: &mut State, revision: u64) {
    let past = Instant::now() - Duration::from_secs(12);
    state.caught = Some((revision, past, past));
}
fn settle(state: &mut State, ctx: &Context, until: impl Fn(&State) -> bool) {
    let limit = Instant::now() + Duration::from_secs(8);
    while !until(state) {
        state.poll_worker(ctx);
        assert!(Instant::now() < limit, "checkpoint/retire not acknowledged");
        std::thread::sleep(Duration::from_millis(2));
    }
}
#[test]
fn coalesced_worker_keeps_only_committed_and_cannot_resurrect_after_retire() -> io::Result<()> {
    let dir = scratch()?;
    let ctx = Context::default();
    let mut state = State::default();
    let id = state.session;
    let mut d = Document {
        name: "Коммит".into(),
        ..Default::default()
    };
    state.pulse_write(
        &dir,
        &ctx,
        Edit {
            document: &d,
            path: None,
            revision: 1,
            active: false,
            editing: false,
        },
    );
    assert!(state.worker.is_none());
    due(&mut state, 1);
    state.pulse_write(
        &dir,
        &ctx,
        Edit {
            document: &d,
            path: None,
            revision: 1,
            active: true,
            editing: true,
        },
    );
    assert!(state.worker.is_none(), "unfinished gesture never submitted");
    state.pulse_write(
        &dir,
        &ctx,
        Edit {
            document: &d,
            path: None,
            revision: 1,
            active: true,
            editing: false,
        },
    );
    settle(&mut state, &ctx, |s| s.acked == Some(1));
    let j = Journal::new(&dir);
    assert!(j.scan()?.entries.is_empty(), "active lease");
    // Submit a final write, then immediately discard that own session. Whether
    // the native thread picks it up first or not, retirement must win.
    d.name = "Почти одновременно".into();
    due(&mut state, 2);
    state.pulse_write(
        &dir,
        &ctx,
        Edit {
            document: &d,
            path: None,
            revision: 2,
            active: true,
            editing: false,
        },
    );
    state.rotate(&dir, false, &ctx);
    settle(&mut state, &ctx, |s| !s.close_pending());
    assert!(j.scan()?.entries.is_empty());
    assert!(j.writer(id).is_err());
    assert_ne!(state.session, id);
    assert_eq!(utc(0), "1970-01-01 00:00:00 UTC");
    Ok(())
}

#[test]
#[ignore = "explicit paired timing: run alone on idle local SSD"]
fn paired_r9_actual_snapshot_enqueue_one_thousand_clips() -> io::Result<()> {
    let dir = scratch()?;
    let ctx = Context::default();
    let mut state = State::default();
    let mut d = Document::new_empty();
    let mut clips = Vec::new();
    for i in 0..100 {
        let mut asset = Asset::new(AssetKind::Video, dir.join(format!("Источник {i}.mp4")));
        asset.duration = 4.;
        let id = asset.id;
        d.assets.push(asset);
        for n in 0..10 {
            let Some(mut c) = d.make_clip(id) else {
                return Err(io::Error::other("Нет тестового ассета"));
            };
            c.track_start = (i * 10 + n) as f64 * 5.;
            clips.push(c);
        }
    }
    let Some(row) = d
        .timeline
        .tracks
        .iter_mut()
        .find(|t| t.kind == TrackKind::Video)
    else {
        return Err(io::Error::other("Нет видеодорожки"));
    };
    row.clips = clips;
    let mut clean = Vec::new();
    let mut enqueue = Vec::new();
    let mut worker = Vec::new();
    for rev in 1..=22 {
        d.name = format!("Повтор {rev}");
        due(&mut state, rev);
        for dirty in if rev % 2 == 0 {
            [false, true]
        } else {
            [true, false]
        } {
            let t = Instant::now();
            state.pulse_write(
                &dir,
                &ctx,
                Edit {
                    document: &d,
                    path: None,
                    revision: rev,
                    active: dirty,
                    editing: false,
                },
            );
            let ms = t.elapsed().as_secs_f64() * 1000.;
            if dirty {
                settle(&mut state, &ctx, |s| s.acked == Some(rev));
                if rev >= 3 {
                    enqueue.push(ms);
                    worker.push(t.elapsed().as_secs_f64() * 1000.);
                }
            } else if rev >= 3 {
                clean.push(ms);
            }
        }
    }
    let p95 = |x: &mut Vec<f64>| {
        x.sort_by(f64::total_cmp);
        x[18]
    };
    let q0 = p95(&mut clean);
    let q1 = p95(&mut enqueue);
    let q2 = p95(&mut worker);
    eprintln!(
        "r9 app code 20 alternating groups; 100 imported asset references, 1000 clips; clean checkpoint tick p95 {q0:.4} ms; clone + enqueue p95 {q1:.4} ms; worker ACK p95 {q2:.4} ms (includes 2ms polling)"
    );
    assert!(q1 < 8.0, "snapshot enqueue p95 >8 ms: {q1}");
    Ok(())
}
