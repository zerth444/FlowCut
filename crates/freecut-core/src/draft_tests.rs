use crate::{Document, drafts::Journal, new_id, project};
use std::{fs, io, path::PathBuf};
fn make() -> io::Result<PathBuf> {
    let root = std::env::var_os("FLOWCUT_QA_DIR")
        .map_or_else(std::env::temp_dir, PathBuf::from)
        .join(format!("r9-draft-test-{}", new_id()));
    fs::create_dir(&root)?;
    Ok(root)
}
#[test]
fn retired_session_never_resurrects_and_preserves_other_revisions() -> io::Result<()> {
    let root = make()?;
    let journal = Journal::new(&root);
    let mut first = journal.begin()?;
    let id = first.id();
    let mut second = journal.begin()?;
    let two = second.id();
    let first_name = Document {
        name: "Первый проект".into(),
        ..Default::default()
    };
    let two_name = Document {
        name: "Второй проект".into(),
        ..Default::default()
    };
    first.checkpoint(1, None, &first_name)?;
    second.checkpoint(2, None, &two_name)?;
    assert!(
        journal.scan()?.entries.is_empty(),
        "live session is not offered for deletion"
    );
    assert_eq!(
        journal.discard(two).err().map(|e| e.kind()),
        Some(io::ErrorKind::WouldBlock)
    );
    first.retire()?;
    assert_eq!(
        journal.writer(id).err().map(|e| e.kind()),
        Some(io::ErrorKind::PermissionDenied)
    );
    drop(second);
    let catalog = journal.scan()?;
    assert_eq!(catalog.entries.len(), 1);
    assert_eq!(catalog.entries[0].id, two);
    assert_eq!(journal.read(two)?.0.document.name, "Второй проект");
    Ok(())
}
#[test]
fn two_generations_fall_back_on_corrupt_latest_and_copy_is_no_replace() -> io::Result<()> {
    let root = make()?;
    let path = root.join("исходный проект.flowcut");
    let baseline = Document {
        name: "Saved disk".into(),
        ..Default::default()
    };
    project::write_json(&path, &baseline)?;
    let bytes = fs::read(&path)?;
    let journal = Journal::new(&root);
    let mut writer = journal.begin()?;
    let id = writer.id();
    let mut doc = Document {
        name: "Первая правка".into(),
        ..Default::default()
    };
    assert_eq!(writer.checkpoint(2, Some(&path), &doc)?, 1);
    doc.name = "Вторая правка".into();
    assert_eq!(writer.checkpoint(4, Some(&path), &doc)?, 2);
    drop(writer);
    assert_eq!(journal.read(id)?.0.revision, 4);
    assert_eq!(fs::read(&path)?, bytes);
    fs::write(journal.root().join(format!("{id}.0.json")), b"{\"invalid\"")?;
    let (snapshot, warning) = journal.read(id)?;
    assert!(warning);
    assert_eq!(snapshot.document.name, "Первая правка");
    assert!(project::write_new(&path, &snapshot.document).is_err());
    assert_eq!(fs::read(&path)?, bytes);
    let root_copy = root.join("копия.flowcut");
    project::write_new(&root_copy, &snapshot.document)?;
    assert_eq!(project::open(&root_copy)?.name, "Первая правка");
    let alias = root.join("hardlink.flowcut");
    fs::hard_link(&path, &alias)?;
    assert!(project::write_new(&alias, &snapshot.document).is_err());
    assert_eq!(fs::read(&path)?, bytes);
    assert_eq!(journal.scan()?.entries.len(), 1);
    Ok(())
}
