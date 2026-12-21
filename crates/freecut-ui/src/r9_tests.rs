//! Tests exercise live app transitions without opening a dialog or device.
#![allow(clippy::unwrap_used)]
use crate::{app::UiState, project_ui::ProjectUi, recovery_ui};
use freecut_core::{Asset, AssetKind, Document, TrackKind, drafts::Journal, new_id, project};
use std::{
    fs, io,
    path::PathBuf,
    time::{Duration, Instant},
};
fn scratch() -> io::Result<PathBuf> {
    let root = std::env::var_os("FLOWCUT_QA_DIR")
        .map_or_else(std::env::temp_dir, PathBuf::from)
        .join(format!("r9-app-test-{}", new_id()));
    fs::create_dir(&root)?;
    Ok(root)
}

#[test]
fn cold_later_leaves_abandoned_restore_save_new_retires_only_after_ack() -> io::Result<()> {
    let root = scratch()?;
    let disk = root.join("Исходная редакция.flowcut");
    let base = Document {
        name: "Исходная версия".into(),
        ..Default::default()
    };
    project::write_json(&disk, &base)?;
    let raw = fs::read(&disk)?;
    let journal = Journal::new(&root);
    let mut first = journal.begin()?;
    let id = first.id();
    let mut second = journal.begin()?;
    let unrelated = second.id();
    let doc = Document {
        name: "Правки после аварии".into(),
        ..Default::default()
    };
    first.checkpoint(15, Some(&disk), &doc)?;
    second.checkpoint(1, None, &base)?;
    drop(first);
    drop(second);
    let ctx = egui::Context::default();
    let mut st = UiState::new();
    st.project.data.clone_from(&root);
    ProjectUi::restore(&mut st, &ctx);
    let wait = Instant::now() + Duration::from_secs(4);
    while st.project.recovery.loading {
        ProjectUi::tick(&mut st, &ctx);
        assert!(Instant::now() < wait);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(st.project.recovery.open);
    assert!(st.doc.name.is_empty() && !st.dirty);
    st.project.recovery.open = false; // "Позже" closes UI only, not a filesystem action.
    assert!(journal.scan()?.entries.iter().any(|d| d.id == id));
    let (snapshot, damage) = journal.read(id)?;
    recovery_ui::restore_copy(&mut st, &ctx, snapshot, damage);
    assert!(st.dirty && st.project.path.is_none());
    assert_eq!(st.doc.name, "Правки после аварии");
    assert!(!ProjectUi::save_target(&mut st, &ctx, disk.clone(), false));
    assert!(st.dirty && journal.read(id).is_ok());
    assert_eq!(fs::read(&disk)?, raw);
    let copy = root.join("Новая копия.flowcut");
    assert!(ProjectUi::save_target(&mut st, &ctx, copy.clone(), false));
    assert!(!st.dirty);
    let wait = Instant::now() + Duration::from_secs(4);
    while st.project.recovery.close_pending() {
        ProjectUi::tick(&mut st, &ctx);
        assert!(Instant::now() < wait);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(project::open(&copy)?.name, "Правки после аварии");
    assert_eq!(fs::read(&disk)?, raw);
    let catalog = journal.scan()?;
    assert_eq!(catalog.entries.len(), 1);
    assert_eq!(catalog.entries[0].id, unrelated);
    Ok(())
}

#[test]
fn relink_batch_undo_redo_preserves_intervals_and_rejects_stale_revision() {
    let mut st = UiState::new();
    let v = st
        .doc
        .timeline
        .tracks
        .iter()
        .find(|t| t.kind == TrackKind::Video)
        .unwrap()
        .id;
    let mut one = Asset::new(AssetKind::Video, "А/камера.mp4".into());
    let mut two = Asset::new(AssetKind::Video, "А/крупный план.mp4".into());
    one.duration = 5.;
    two.duration = 4.;
    let one_id = one.id;
    let two_id = two.id;
    st.doc.assets.push(one.clone());
    st.doc.assets.push(two.clone());
    let c1 = st.insert_clip(one_id, v, 0.).unwrap();
    let c2 = st.insert_clip(two_id, v, 6.).unwrap();
    let span1 = st.doc.timeline.find_clip(c1).unwrap().clone();
    let span2 = st.doc.timeline.find_clip(c2).unwrap().clone();
    let old = st.edit_revision;
    st.changed();
    one.path = "Б/камера.mp4".into();
    two.path = "Б/крупный план.mp4".into();
    assert!(!st.apply_relinked_media(old, vec![one.clone(), two.clone()]));
    assert!(st.apply_relinked_media(st.edit_revision, vec![one, two]));
    assert_eq!(
        st.doc.asset(one_id).unwrap().path,
        PathBuf::from("Б/камера.mp4")
    );
    assert_eq!(
        st.doc.asset(two_id).unwrap().path,
        PathBuf::from("Б/крупный план.mp4")
    );
    for (id, old) in [(c1, span1), (c2, span2)] {
        let c = st.doc.timeline.find_clip(id).unwrap();
        assert_eq!(c.track_start, old.track_start);
        assert_eq!(c.source_duration, old.source_duration);
        assert_eq!(c.speed, old.speed);
        assert_eq!(c.asset_id, old.asset_id);
    }
    st.undo();
    assert_eq!(
        st.doc.asset(one_id).unwrap().path,
        PathBuf::from("А/камера.mp4")
    );
    assert_eq!(
        st.doc.asset(two_id).unwrap().path,
        PathBuf::from("А/крупный план.mp4")
    );
    st.redo();
    assert_eq!(
        st.doc.asset(one_id).unwrap().path,
        PathBuf::from("Б/камера.mp4")
    );
    assert_eq!(
        st.doc.asset(two_id).unwrap().path,
        PathBuf::from("Б/крупный план.mp4")
    );
}
