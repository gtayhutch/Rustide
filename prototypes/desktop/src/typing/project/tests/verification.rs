//! The host must fail closed, including on a reopened private tree.
use super::*;

const STORE: &str = "workspace-00000000000000000000000000000000";

#[test]
fn stream_appearing_at_commit_blocks_publication_and_preserves_retry() {
    let fixture = Fixture::new();
    let mut worker = start(&fixture.0).unwrap();
    let (id, pending) = worker
        .submit(|s| {
            let id = s.open_disk(NAME).unwrap();
            s.replace(id, 0..0, "kept ").unwrap();
            (id, s.file(id).unwrap().prepare_save().unwrap())
        })
        .unwrap()
        .recv()
        .unwrap();
    let stream = fixture.0.join("practice.txt:late");
    fs::write(&stream, b"separate").unwrap();
    worker
        .submit(move |s| {
            assert!(matches!(
                s.commit(id, pending),
                Err(FileError::UnsupportedMetadata)
            ));
            assert!(s.file(id).unwrap().document().is_dirty());
        })
        .unwrap()
        .recv()
        .unwrap();
    let original = fixture.0.join(NAME);
    assert_eq!(fs::read(&original).unwrap(), BEFORE.as_bytes());
    assert_eq!(fs::read(&stream).unwrap(), b"separate");
    fs::remove_file(stream).unwrap();
    worker
        .submit(move |s| {
            s.close(
                s.request_close(id).unwrap(),
                rustide_editor::workspace::CloseChoice::SaveAndDiscardRecovery,
            )
            .unwrap();
        })
        .unwrap()
        .recv()
        .unwrap();
    worker.shutdown().unwrap();
    assert_eq!(
        fs::read_to_string(original).unwrap(),
        format!("kept {BEFORE}")
    );
    assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 1);
}

#[test]
fn existing_private_tree_requires_only_expected_plain_entries() {
    let fixture = Fixture::new();
    let host = storage::Storage::open(&fixture.0).unwrap();
    let home = host.private_home().unwrap();
    let dir = home.join(STORE);
    fs::create_dir(&dir).unwrap();
    let file = dir.join("journal");
    fs::write(&file, b"original").unwrap();
    assert_eq!(host.private_home().unwrap(), home);

    let stream = dir.join("journal:metadata");
    fs::write(&stream, "extra").unwrap();
    assert!(host.private_home().is_err());
    assert_eq!(fs::read(&stream).unwrap(), b"extra");
    fs::remove_file(stream).unwrap();

    let alias = fixture.0.join("alias");
    fs::hard_link(&file, &alias).unwrap();
    assert!(host.private_home().is_err());
    fs::remove_file(alias).unwrap();
    for unknown in [dir.join("other"), home.join("workspace-invalid")] {
        fs::write(&unknown, "keep").unwrap();
        assert!(host.private_home().is_err());
        assert_eq!(fs::read(&unknown).unwrap(), b"keep");
        fs::remove_file(unknown).unwrap();
    }
    assert_eq!(fs::read(file).unwrap(), b"original");
    assert_eq!(host.private_home().unwrap(), home);
}

#[test]
fn check_replacement_is_observational_and_rejects_linked_files() {
    let fixture = Fixture::new();
    let host = storage::Storage::open(&fixture.0).unwrap();
    let path = fixture.0.join(NAME);
    host.check_replacement(&path).unwrap();
    let alias = fixture.0.join("alias");
    fs::hard_link(&path, &alias).unwrap();
    assert!(host.check_replacement(&path).is_err());
    fs::remove_file(alias).unwrap();
    host.check_replacement(&path).unwrap();
    assert_eq!(fs::read(&path).unwrap(), BEFORE.as_bytes());
    assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 1);
}
