#![forbid(unsafe_code)]

//! Exercise real file operations inside fresh, disposable directories.

mod support;

use rustide_editor::workspace::{
    CloseChoice, EntryKind, Explorer, FileBuffer, FileError, Location, MAX_FILE_BYTES, PendingSave,
};
use std::fs::{self, File};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rustide-files-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        #[cfg(unix)]
        let dir = dir.canonicalize().unwrap();
        Self(dir)
    }

    fn file(&self, text: &[u8]) -> PathBuf {
        let path = self.0.join("draft 🧭.txt");
        fs::write(&path, text).unwrap();
        path
    }

    fn assert_only(&self, count: usize) {
        assert_eq!(fs::read_dir(&self.0).unwrap().count(), count);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn edit_save_reopen_preserves_every_unedited_byte_and_history() {
    let dir = Fixture::new();
    for original in [
        "",
        "\u{feff}a🧭\r\nשלום\ne\u{301}\r",
        "no newline",
        "a\r\n",
        "\n\n",
    ] {
        let path = dir.file(original.as_bytes());
        let mut file = FileBuffer::open(&path).unwrap();
        let at = if original.starts_with('\u{feff}') {
            3
        } else {
            0
        };
        assert_eq!(file.document().text(), original);
        let mut edited = original.to_owned();
        edited.insert(at, '→');
        file.replace(at..at, "→").unwrap();
        file.save().unwrap();
        assert!(!file.document().is_dirty());
        assert_eq!(fs::read(&path).unwrap(), edited.as_bytes());
        assert_eq!(FileBuffer::open(&path).unwrap().document().text(), edited);
        assert!(file.undo().unwrap());
        assert!(file.document().is_dirty());
        assert!(file.redo().unwrap());
        assert!(!file.document().is_dirty());
        file.undo().unwrap();
        file.save().unwrap();
        assert_eq!(fs::read(&path).unwrap(), original.as_bytes());
        dir.assert_only(1);
    }
}

#[test]
fn unsupported_or_large_input_never_gets_rewritten() {
    let dir = Fixture::new();
    for bytes in [&b"\xff\xfeA\0"[..], b"x\0y", b"\xf0\x9f"] {
        let path = dir.file(bytes);
        assert!(matches!(
            FileBuffer::open(&path),
            Err(FileError::UnsupportedText)
        ));
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
    assert!(matches!(
        FileBuffer::open(&dir.0),
        Err(FileError::NotRegular)
    ));
    let path = dir.file(b"");
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(MAX_FILE_BYTES as u64 + 1)
        .unwrap();
    assert!(matches!(FileBuffer::open(&path), Err(FileError::TooLarge)));
    dir.assert_only(1);
}

#[test]
fn same_size_and_timestamp_still_conflict_and_save_as_never_clobbers() {
    let dir = Fixture::new();
    let path = dir.file(b"base");
    let time = fs::metadata(&path).unwrap().modified().unwrap();
    let mut file = FileBuffer::open(&path).unwrap();
    file.replace(0..4, "mine").unwrap();
    let id = file.document().id();
    fs::write(&path, "peer").unwrap();
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(time)
        .unwrap();
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), time);
    assert!(matches!(file.check_disk(), Err(FileError::Conflict(_))));
    let error = file.save().unwrap_err();
    assert!(!format!("{error:?}").contains("peer"));
    let FileError::Conflict(conflict) = error else {
        panic!("{error}")
    };
    assert_eq!(conflict.base.text(), "base");
    assert_eq!(conflict.local.text(), "mine");
    assert_eq!(conflict.disk.as_deref(), Some(&b"peer"[..]));
    assert!(matches!(
        file.save_as(&path),
        Err(FileError::DestinationExists)
    ));
    assert!(file.document().is_dirty());
    assert_eq!(file.path(), path);
    let copy = dir.0.join("recovered");
    file.save_as(&copy).unwrap();
    assert_eq!(file.path(), copy);
    assert_eq!(file.document().id(), id);
    assert!(!file.document().is_dirty());
    assert_eq!(fs::read(&copy).unwrap(), b"mine");
    file.undo().unwrap();
    file.save().unwrap();
    assert_eq!(fs::read(copy).unwrap(), b"base");
    assert_eq!(fs::read(path).unwrap(), b"peer");
    dir.assert_only(2);
}

#[test]
fn two_open_buffers_cannot_silently_overwrite_each_other() {
    let dir = Fixture::new();
    let path = dir.file(b"base");
    let mut first = FileBuffer::open(&path).unwrap();
    let mut second = FileBuffer::open(&path).unwrap();
    first.replace(0..4, "left").unwrap();
    second.replace(0..4, "right").unwrap();
    let pending = second.prepare_save().unwrap();
    first.save().unwrap();
    let Err(FileError::Conflict(conflict)) = pending.commit(&mut second) else {
        panic!("expected a conflict");
    };
    assert_eq!(conflict.base.text(), "base");
    assert_eq!(conflict.local.text(), "right");
    assert_eq!(conflict.disk.as_deref(), Some(&b"left"[..]));
    assert!(second.document().is_dirty());
    assert!(!first.document().is_dirty());
    assert_eq!(fs::read(&path).unwrap(), b"left");
    dir.assert_only(1);
}

#[test]
fn a_change_or_deletion_while_staged_prevents_publication() {
    let dir = Fixture::new();
    let path = dir.file(b"base");
    let mut file = FileBuffer::open(&path).unwrap();
    file.replace(0..4, "mine").unwrap();
    for external in [Some(&b"\xff\0"[..]), None] {
        fs::write(&path, "base").unwrap();
        let staged = file.prepare_save().unwrap();
        match external {
            Some(data) => fs::write(&path, data).unwrap(),
            None => fs::remove_file(&path).unwrap(),
        }
        let Err(FileError::Conflict(conflict)) = staged.commit(&mut file) else {
            panic!("expected conflict")
        };
        assert_eq!(conflict.disk.as_deref(), external);
        assert_eq!(fs::read(&path).ok().as_deref(), external);
        assert_eq!(file.document().text(), "mine");
        assert!(file.document().is_dirty());
        dir.assert_only(usize::from(external.is_some()));
    }
}

#[test]
fn workspace_save_as_never_creates_a_file_from_a_directory_reference() {
    let dir = support::Fixture::new();
    let mut worker = dir.worker();
    let id = support::run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        s.replace(id, 0..4, "local").unwrap();
        id
    });
    for name in ["copy/", "copy/.", "copy//./"] {
        let result = support::run(&worker, move |s| s.save_as(id, name));
        assert!(!dir.project.join("copy").exists());
        assert!(matches!(result, Err(FileError::NotRegular)));
    }
    support::run(&worker, move |s| {
        assert!(s.file(id).unwrap().document().is_dirty());
        assert!(s.file(id).unwrap().path().ends_with("file"));
        s.save_as(id, "./copy").unwrap();
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"base");
    assert_eq!(fs::read(dir.project.join("copy")).unwrap(), b"local");
}

#[test]
fn explorer_preserves_the_difference_between_file_and_directory_requests() {
    let dir = Fixture::new();
    fs::create_dir(dir.0.join("sub")).unwrap();
    fs::write(dir.0.join("sub/note"), "base").unwrap();
    let explorer = Explorer::open(&dir.0).unwrap();
    assert_eq!(explorer.list("sub/.").unwrap().len(), 1);
    assert!(explorer.open_file("./sub/./note").is_ok());
    for name in [
        "sub/note/",
        "sub/note/.",
        #[cfg(windows)]
        r"sub\note\",
        #[cfg(windows)]
        r"sub\note\.",
    ] {
        assert!(matches!(
            explorer.open_file(name),
            Err(FileError::NotRegular)
        ));
    }
}

#[test]
fn direct_file_requests_cannot_drop_a_final_dot_component() {
    let dir = Fixture::new();
    let path = dir.file(b"base");
    let mut file = FileBuffer::open(&path).unwrap();
    file.replace(0..4, "local").unwrap();
    let result = file.save_as(dir.0.join("copy/."));
    assert!(!dir.0.join("copy").exists());
    assert!(matches!(result, Err(FileError::NotRegular)));
    assert!(matches!(
        FileBuffer::open(path.join(".")),
        Err(FileError::NotRegular)
    ));
    assert!(file.document().is_dirty());
    assert_eq!(file.path(), path);
    dir.assert_only(1);
}

#[test]
fn explorer_lists_one_level_without_opening_contents_or_running_project_files() {
    let dir = Fixture::new();
    fs::create_dir(dir.0.join("src")).unwrap();
    fs::write(dir.0.join("src/lib.rs"), b"library").unwrap();
    fs::write(dir.0.join("binary"), b"\xff\0").unwrap();
    fs::write(dir.0.join("build.rs"), b"compile_error!(\"do not run\");").unwrap();
    let explorer = Explorer::open(&dir.0).unwrap();
    let entries = explorer.list("").unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].kind, EntryKind::Directory);
    assert_eq!(entries[0].path, PathBuf::from("src"));
    assert_eq!(entries[1].path, PathBuf::from("binary"));
    assert_eq!(entries[2].path, PathBuf::from("build.rs"));
    let nested = explorer.list("src").unwrap();
    let opened = explorer.open_file(&nested[0].path).unwrap();
    assert_eq!(nested[0].id, Some(opened.file_id()));
    assert_eq!(opened.document().text(), "library");
    assert!(matches!(
        explorer.open_file("binary"),
        Err(FileError::UnsupportedText)
    ));
    assert!(explorer.list("../").is_err());
    assert!(explorer.open_file("src/../binary").is_err());
    assert!(explorer.list(&dir.0).is_err());
    #[cfg(windows)]
    for nested in [r"src\D:\", r"src\CON.txt", r"src\lib.rs:stream", r"src\..."] {
        assert!(matches!(explorer.list(nested), Err(FileError::NotRegular)));
    }
    dir.assert_only(3);
}

#[test]
fn a_depth_limit_cannot_be_mistaken_for_a_missing_file_or_a_unique_move() {
    let dir = Fixture::new();
    let original = dir.file(b"before");
    let explorer = Explorer::open(&dir.0).unwrap();
    let file = FileBuffer::open(&original).unwrap();
    fs::rename(&original, dir.0.join("after")).unwrap();
    let deep: PathBuf = std::iter::repeat_n("d", 33).collect();
    fs::create_dir_all(dir.0.join(&deep)).unwrap();
    assert!(matches!(explorer.list(&deep), Err(FileError::ScanLimit)));
    assert!(matches!(explorer.locate(&file), Err(FileError::ScanLimit)));
}

#[test]
fn rename_preserves_edits_and_rejects_the_old_pending_save() {
    let dir = Fixture::new();
    let original = dir.file(b"old");
    let explorer = Explorer::open(&dir.0).unwrap();
    let mut file = explorer.open_file(original.file_name().unwrap()).unwrap();
    let disk_id = file.file_id();
    let doc_id = file.document().id();
    assert_eq!(explorer.locate(&file).unwrap(), Location::Unchanged);
    file.replace(0..3, "mine").unwrap();
    let pending = file.prepare_save().unwrap();
    fs::create_dir(dir.0.join("sub")).unwrap();
    let relative = PathBuf::from("sub/moved");
    let moved = dir.0.join(&relative);
    fs::rename(&original, &moved).unwrap();
    fs::write(&original, b"old").unwrap();
    assert!(matches!(file.save(), Err(FileError::Conflict(_))));
    assert_eq!(
        explorer.locate(&file).unwrap(),
        Location::Moved(relative.clone())
    );
    assert_eq!(file.path(), original);
    explorer.follow_rename(&mut file, &relative).unwrap();
    assert_eq!(file.file_id(), disk_id);
    assert_eq!(file.document().id(), doc_id);
    assert_eq!(file.path(), moved);
    assert!(matches!(
        pending.commit(&mut file),
        Err(FileError::StaleSave)
    ));
    file.save().unwrap();
    assert_eq!(fs::read(&original).unwrap(), b"old");
    assert_eq!(fs::read(&moved).unwrap(), b"mine");
    assert_eq!(file.file_id(), FileBuffer::open(&moved).unwrap().file_id());
    assert_ne!(file.file_id(), disk_id);
    assert_eq!(file.document().id(), doc_id);
    file.undo().unwrap();
    assert_eq!(file.document().text(), "old");
    assert!(file.document().is_dirty());
}

#[test]
fn aliases_are_not_renames_and_saves_must_not_break_hard_links() {
    let dir = Fixture::new();
    let path = dir.file(b"original");
    let mut file = FileBuffer::open(&path).unwrap();
    let explorer = Explorer::open(&dir.0).unwrap();
    file.replace(0..8, "changed").unwrap();
    let pending = file.prepare_save().unwrap();
    let alias = dir.0.join("linked");
    fs::hard_link(&path, &alias).unwrap();
    assert_eq!(file.file_id(), FileBuffer::open(&alias).unwrap().file_id());
    assert!(matches!(
        pending.commit(&mut file),
        Err(FileError::MultipleLinks)
    ));
    assert!(matches!(file.save(), Err(FileError::MultipleLinks)));
    assert_eq!(fs::read(&path).unwrap(), b"original");
    assert_eq!(fs::read(&alias).unwrap(), b"original");
    fs::rename(&path, dir.0.join("moved")).unwrap();
    assert_eq!(explorer.locate(&file).unwrap(), Location::Ambiguous);
    assert!(explorer.follow_rename(&mut file, "linked").is_err());
    file.save_as(dir.0.join("recovered")).unwrap();
    assert_eq!(fs::read(alias).unwrap(), b"original");
    assert_eq!(file.document().text(), "changed");
}

#[test]
fn a_stale_rename_result_and_identical_replacement_cannot_redirect_a_save() {
    let dir = Fixture::new();
    let original = dir.file(b"same");
    let mut file = FileBuffer::open(&original).unwrap();
    let explorer = Explorer::open(&dir.0).unwrap();
    let moved = dir.0.join("moved");
    fs::rename(&original, &moved).unwrap();
    assert_eq!(
        explorer.locate(&file).unwrap(),
        Location::Moved("moved".into())
    );
    fs::remove_file(&moved).unwrap();
    fs::write(&moved, "same").unwrap();
    assert!(explorer.follow_rename(&mut file, "moved").is_err());
    assert_eq!(explorer.locate(&file).unwrap(), Location::Missing);
    assert_eq!(file.path(), original);
    fs::write(&original, b"same").unwrap();
    let Err(FileError::Conflict(conflict)) = file.check_disk() else {
        panic!("replacement missed")
    };
    assert_ne!(conflict.disk_id, Some(file.file_id()));
    assert_eq!(conflict.disk.as_deref(), Some(&b"same"[..]));
}

#[cfg(windows)]
#[test]
fn a_zone_marker_added_during_staging_is_not_silently_discarded() {
    let dir = Fixture::new();
    let path = dir.file(b"original");
    let mut file = FileBuffer::open(&path).unwrap();
    file.replace(0..8, "edited").unwrap();
    let pending = file.prepare_save().unwrap();
    let stream = dir.0.join("draft 🧭.txt:Zone.Identifier");
    let marker = b"[ZoneTransfer]\r\nZoneId=3\r\n";
    fs::write(&stream, marker).unwrap();
    assert!(matches!(
        pending.commit(&mut file),
        Err(FileError::UnsupportedMetadata)
    ));
    assert_eq!(fs::read(&stream).unwrap(), marker);
    assert_eq!(fs::read(&path).unwrap(), b"original");
    assert!(file.document().is_dirty());
    dir.assert_only(1);
}

#[cfg(windows)]
#[test]
fn windows_save_retains_creation_time_and_hidden_attribute() {
    use std::os::windows::fs::{FileTimesExt, MetadataExt, OpenOptionsExt};
    use std::time::{Duration, UNIX_EPOCH};
    let dir = Fixture::new();
    let path = dir.0.join("hidden");
    let mut handle = File::options()
        .create_new(true)
        .write(true)
        .attributes(0x2)
        .open(&path)
        .unwrap();
    std::io::Write::write_all(&mut handle, b"before").unwrap();
    let created = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    handle
        .set_times(fs::FileTimes::new().set_created(created))
        .unwrap();
    drop(handle);
    let mut file = FileBuffer::open(&path).unwrap();
    file.replace(0..6, "after").unwrap();
    file.save().unwrap();
    let meta = fs::metadata(&path).unwrap();
    assert_eq!(meta.created().unwrap(), created);
    assert_ne!(meta.file_attributes() & 0x2, 0);
    assert_eq!(fs::read(path).unwrap(), b"after");
}

#[cfg(any(unix, windows))]
#[test]
fn directory_links_are_visible_but_never_traversed() {
    let root = Fixture::new();
    let other = Fixture::new();
    other.file(b"other");
    let link = root.0.join("link");
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(&other.0, &link).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&other.0, &link).unwrap();
    let explorer = Explorer::open(&root.0).unwrap();
    let entries = explorer.list("").unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].kind, EntryKind::Link);
    assert!(entries[0].id.is_none());
    assert!(Explorer::open(&link).is_err());
    assert!(explorer.list("link").is_err());
    assert!(explorer.open_file("link/draft 🧭.txt").is_err());
}

#[test]
fn rebinding_a_move_does_not_accept_a_concurrent_external_edit() {
    let dir = Fixture::new();
    let original = dir.file(b"original");
    let explorer = Explorer::open(&dir.0).unwrap();
    let mut file = FileBuffer::open(&original).unwrap();
    file.replace(0..8, "local").unwrap();
    let moved = dir.0.join("other");
    fs::rename(&original, &moved).unwrap();
    fs::write(&moved, "external").unwrap();
    explorer.follow_rename(&mut file, "other").unwrap();
    let Err(FileError::Conflict(conflict)) = file.save() else {
        panic!("external edit lost")
    };
    assert_eq!(conflict.disk_id, Some(file.file_id()));
    assert_eq!(conflict.base.text(), "original");
    assert_eq!(conflict.local.text(), "local");
    assert_eq!(conflict.disk.as_deref(), Some(&b"external"[..]));
    assert_eq!(fs::read(moved).unwrap(), b"external");
}

#[test]
fn a_surviving_alias_is_not_proof_of_a_move() {
    let dir = Fixture::new();
    let original = dir.file(b"content");
    fs::hard_link(&original, dir.0.join("alternate")).unwrap();
    let mut file = FileBuffer::open(&original).unwrap();
    let explorer = Explorer::open(&dir.0).unwrap();
    fs::remove_file(original).unwrap();
    assert_eq!(explorer.locate(&file).unwrap(), Location::Ambiguous);
    assert!(explorer.follow_rename(&mut file, "alternate").is_err());
}

fn check_late_alias(observe: impl FnOnce(&Explorer, &mut FileBuffer, PendingSave)) {
    let dir = Fixture::new();
    let original = dir.file(b"base");
    let alias = dir.0.join("alternate");
    let explorer = Explorer::open(&dir.0).unwrap();
    let mut file = explorer.open_file(original.file_name().unwrap()).unwrap();
    file.replace(0..4, "mine").unwrap();
    let pending = file.prepare_save().unwrap();
    fs::hard_link(&original, &alias).unwrap();
    observe(&explorer, &mut file, pending);
    fs::remove_file(&original).unwrap();

    assert_eq!(explorer.locate(&file).unwrap(), Location::Ambiguous);
    assert!(matches!(
        explorer.follow_rename(&mut file, "alternate"),
        Err(FileError::UnconfirmedRename)
    ));
    assert_eq!(file.path(), original);
    assert!(file.document().is_dirty());
    assert_eq!(fs::read(&alias).unwrap(), b"base");

    // Save As binds a different identity with its own rename history.
    file.save_as(dir.0.join("copy")).unwrap();
    fs::rename(file.path(), dir.0.join("renamed")).unwrap();
    explorer.follow_rename(&mut file, "renamed").unwrap();
    assert_eq!(fs::read(file.path()).unwrap(), b"mine");
    assert_eq!(fs::read(alias).unwrap(), b"base");
}

#[test]
fn late_alias_seen_by_move_scan_stays_ambiguous() {
    check_late_alias(|explorer, file, _| {
        assert_eq!(explorer.locate(file).unwrap(), Location::Ambiguous);
    });
}

#[test]
fn late_alias_seen_by_disk_check_stays_ambiguous() {
    check_late_alias(|_, file, _| file.check_disk().unwrap());
}

#[test]
fn late_alias_seen_by_save_stays_ambiguous() {
    check_late_alias(|_, file, _| {
        assert!(matches!(file.save(), Err(FileError::MultipleLinks)));
    });
}

#[test]
fn late_alias_seen_by_commit_stays_ambiguous() {
    check_late_alias(|_, file, pending| {
        assert!(matches!(
            pending.commit(file),
            Err(FileError::MultipleLinks)
        ));
    });
}

#[test]
fn removing_the_extra_link_allows_saving_the_original_and_tracking_its_replacement() {
    let dir = Fixture::new();
    let original = dir.file(b"base");
    let alias = dir.0.join("alternate");
    let explorer = Explorer::open(&dir.0).unwrap();
    let mut file = FileBuffer::open(&original).unwrap();
    let old = file.file_id();
    file.replace(0..4, "mine").unwrap();
    fs::hard_link(&original, &alias).unwrap();
    assert!(matches!(file.save(), Err(FileError::MultipleLinks)));
    fs::remove_file(alias).unwrap();
    file.save().unwrap();
    assert_ne!(file.file_id(), old);
    fs::rename(&original, dir.0.join("moved")).unwrap();
    explorer.follow_rename(&mut file, "moved").unwrap();
    assert_eq!(fs::read(file.path()).unwrap(), b"mine");
}

#[test]
fn links_on_an_unrelated_replacement_do_not_hide_a_real_move() {
    let dir = Fixture::new();
    let original = dir.file(b"base");
    let explorer = Explorer::open(&dir.0).unwrap();
    let mut file = FileBuffer::open(&original).unwrap();
    fs::rename(&original, dir.0.join("moved")).unwrap();
    fs::write(&original, "base").unwrap();
    fs::hard_link(&original, dir.0.join("alternate")).unwrap();
    assert!(matches!(file.check_disk(), Err(FileError::Conflict(_))));
    explorer.follow_rename(&mut file, "moved").unwrap();
    file.check_disk().unwrap();
}

#[test]
fn a_replaced_workspace_root_cannot_redirect_explorer_requests() {
    let dir = Fixture::new();
    let project = dir.0.join("workspace");
    fs::create_dir(&project).unwrap();
    let explorer = Explorer::open(&project).unwrap();
    fs::rename(&project, dir.0.join("old")).unwrap();
    fs::create_dir(&project).unwrap();
    fs::write(project.join("new"), b"unrelated").unwrap();
    assert!(matches!(
        explorer.list(""),
        Err(FileError::OutsideWorkspace)
    ));
    assert!(matches!(
        explorer.open_file("new"),
        Err(FileError::OutsideWorkspace)
    ));
}

#[cfg(unix)]
#[test]
fn unix_save_preserves_permission_bits_and_refuses_special_modes() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Fixture::new();
    let path = dir.file(b"before");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o750)).unwrap();
    let mut file = FileBuffer::open(&path).unwrap();
    file.replace(0..6, "after").unwrap();
    file.save().unwrap();
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o7777,
        0o750
    );
    fs::set_permissions(&path, fs::Permissions::from_mode(0o4750)).unwrap();
    file.undo().unwrap();
    assert!(matches!(file.save(), Err(FileError::UnsupportedMetadata)));
    assert_eq!(fs::read(&path).unwrap(), b"after");
}

#[test]
fn staged_save_commits_only_its_snapshot_and_rejects_out_of_order_completion() {
    let dir = Fixture::new();
    let path = dir.file(b"base");
    let mut file = FileBuffer::open(&path).unwrap();
    file.replace(0..4, "first").unwrap();
    let pending = file.prepare_save().unwrap();
    let late = file.prepare_save().unwrap();
    file.replace(5..5, "!").unwrap();
    pending.commit(&mut file).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"first");
    assert_eq!(file.document().text(), "first!");
    assert!(file.document().is_dirty());
    file.save().unwrap();
    assert!(matches!(late.commit(&mut file), Err(FileError::StaleSave)));
    assert_eq!(fs::read(&path).unwrap(), b"first!");
    assert!(!file.document().is_dirty());
    dir.assert_only(1);
}

#[test]
fn cancelled_or_misdirected_save_cannot_modify_any_file() {
    let dir = Fixture::new();
    let path = dir.file(b"base");
    let mut file = FileBuffer::open(&path).unwrap();
    let mut other = FileBuffer::open(&path).unwrap();
    file.replace(0..4, "mine").unwrap();
    drop(file.prepare_save().unwrap());
    let pending = file.prepare_save().unwrap();
    assert!(matches!(
        pending.commit(&mut other),
        Err(FileError::StaleSave)
    ));
    let previous = file.prepare_save().unwrap();
    file.save_as(dir.0.join("new")).unwrap();
    assert!(matches!(
        previous.commit(&mut file),
        Err(FileError::StaleSave)
    ));
    assert_eq!(fs::read(path).unwrap(), b"base");
    dir.assert_only(2);
}

#[test]
fn invalid_output_and_failed_save_as_keep_the_same_undoable_buffer() {
    let dir = Fixture::new();
    let path = dir.file(b"base");
    let mut file = FileBuffer::open(&path).unwrap();
    file.replace(4..4, "\0").unwrap();
    assert!(matches!(file.save(), Err(FileError::UnsupportedText)));
    file.undo().unwrap();
    file.replace(0..0, &"a".repeat(MAX_FILE_BYTES)).unwrap();
    assert!(matches!(file.save(), Err(FileError::TooLarge)));
    file.undo().unwrap();
    file.replace(0..4, "mine").unwrap();
    let before = file.document().snapshot();
    assert!(matches!(
        file.save_as(dir.0.join("missing/copy")),
        Err(FileError::Io(_))
    ));
    assert_eq!(file.path(), path);
    assert_eq!(file.document().revision(), before.revision());
    assert!(file.document().is_dirty());
    assert_eq!(fs::read(&path).unwrap(), b"base");
    assert!(file.undo().unwrap());
    assert!(!file.document().is_dirty());
    assert!(file.redo().unwrap());
    file.save().unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"mine");
    dir.assert_only(1);
}

#[test]
fn prepared_save_rejects_metadata_drift_even_when_bytes_and_identity_match() {
    let dir = Fixture::new();
    let path = dir.file(b"base");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut file = FileBuffer::open(&path).unwrap();
    let id = file.file_id();
    file.replace(0..4, "private edit").unwrap();
    let pending = file.prepare_save().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTimesExt;
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_created(std::time::SystemTime::UNIX_EPOCH))
            .unwrap();
    }
    assert!(matches!(
        pending.commit(&mut file),
        Err(FileError::UnsupportedMetadata)
    ));
    assert_eq!(file.file_id(), id);
    assert_eq!(fs::read(&path).unwrap(), b"base");
    assert!(file.document().is_dirty());
    assert!(file.undo().unwrap());
    assert!(file.redo().unwrap());
    dir.assert_only(1);
    file.save_as(dir.0.join("copy")).unwrap();
    assert_eq!(fs::read(dir.0.join("copy")).unwrap(), b"private edit");
}

#[test]
fn permission_change_after_preparation_preserves_original_and_allows_retry() {
    let dir = Fixture::new();
    let path = dir.file(b"old");
    let mut file = FileBuffer::open(&path).unwrap();
    file.replace(0..3, "new").unwrap();
    let pending = file.prepare_save().unwrap();
    let original = fs::metadata(&path).unwrap().permissions();
    let mut readonly = original.clone();
    readonly.set_readonly(true);
    fs::set_permissions(&path, readonly).unwrap();
    let result = pending.commit(&mut file);
    fs::set_permissions(&path, original).unwrap();
    assert!(matches!(result, Err(FileError::ReadOnly)));
    assert_eq!(fs::read(&path).unwrap(), b"old");
    assert!(file.document().is_dirty());
    assert_eq!(file.document().undo_depth(), 1);
    dir.assert_only(1);
    file.save().unwrap();
    assert_eq!(fs::read(path).unwrap(), b"new");
}

#[cfg(windows)]
#[test]
fn a_windows_handle_denying_delete_causes_recoverable_rename_failure() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = Fixture::new();
    let path = dir.file(b"old");
    let mut file = FileBuffer::open(&path).unwrap();
    file.replace(0..3, "recover this change").unwrap();
    let pending = file.prepare_save().unwrap();
    // Allow reading and writing but block replacement until this handle closes.
    let guard = File::options()
        .read(true)
        .share_mode(0x1 | 0x2)
        .open(&path)
        .unwrap();
    let failure = pending.commit(&mut file);
    drop(guard);
    assert!(matches!(failure, Err(FileError::Io(_))));
    assert_eq!(fs::read(&path).unwrap(), b"old");
    assert_eq!(file.document().text(), "recover this change");
    assert!(file.document().is_dirty());
    dir.assert_only(1);
    file.save().unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"recover this change");
}

#[cfg(windows)]
#[test]
fn an_active_windows_writer_blocks_open_and_save_without_truncation() {
    let dir = Fixture::new();
    let path = dir.file(b"original");
    let mut file = FileBuffer::open(&path).unwrap();
    file.replace(0..8, "local").unwrap();
    let writer = File::options().write(true).open(&path).unwrap();
    assert!(matches!(FileBuffer::open(&path), Err(FileError::Io(_))));
    assert!(matches!(file.save(), Err(FileError::Io(_))));
    drop(writer);
    assert!(file.document().is_dirty());
    assert_eq!(fs::read(&path).unwrap(), b"original");
    file.save().unwrap();
    assert_eq!(fs::read(path).unwrap(), b"local");
    dir.assert_only(1);
}

#[cfg(windows)]
#[test]
fn windows_staging_excludes_readers_and_writers_and_releases_the_name_on_cancel() {
    let dir = Fixture::new();
    let path = dir.file(b"first");
    let mut file = FileBuffer::open(&path).unwrap();
    file.replace(0..5, "second").unwrap();
    let pending = file.prepare_save().unwrap();
    let staged = fs::read_dir(&dir.0)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|name| name != &path)
        .unwrap();
    assert!(fs::read(&staged).is_err());
    assert!(fs::write(&staged, b"other").is_err());
    assert!(fs::remove_file(&staged).is_err());
    drop(pending);
    dir.assert_only(1);
    assert_eq!(fs::read(path).unwrap(), b"first");
    assert!(file.document().is_dirty());
}

#[cfg(windows)]
#[test]
fn windows_does_not_open_a_different_name_after_trimming_a_suffix() {
    let dir = Fixture::new();
    let path = dir.file(b"original");
    for suffix in [" ", ".", ". "] {
        let mut name = path.clone().into_os_string();
        name.push(suffix);
        assert!(matches!(FileBuffer::open(name), Err(FileError::NotRegular)));
    }
    assert_eq!(fs::read(path).unwrap(), b"original");
}

#[cfg(windows)]
#[test]
fn windows_cannot_select_a_workspace_by_a_trimmed_directory_alias() {
    let dir = Fixture::new();
    let root = dir.0.join(".work tree");
    fs::create_dir(&root).unwrap();
    for name in [".work tree ", ".work tree.", ".work tree. "] {
        assert!(matches!(
            Explorer::open(dir.0.join(name)),
            Err(FileError::NotRegular)
        ));
    }
    assert_eq!(Explorer::open(&root).unwrap().root(), root);
}

#[cfg(windows)]
#[test]
fn windows_save_as_cannot_rebind_to_a_trimmed_destination() {
    let dir = Fixture::new();
    let path = dir.file(b"original");
    let mut file = FileBuffer::open(&path).unwrap();
    file.replace(0..8, "local").unwrap();
    let id = file.file_id();
    for name in ["copy ", "copy.", "copy. "] {
        assert!(matches!(
            file.save_as(dir.0.join(name)),
            Err(FileError::NotRegular)
        ));
    }
    assert_eq!(file.path(), path);
    assert_eq!(file.file_id(), id);
    assert!(file.document().is_dirty());
    assert_eq!(fs::read(path).unwrap(), b"original");
    dir.assert_only(1);
    file.save_as(dir.0.join("copy")).unwrap();
    assert_eq!(fs::read(dir.0.join("copy")).unwrap(), b"local");
}

#[cfg(windows)]
#[test]
fn windows_alternate_data_streams_are_never_treated_as_files() {
    let dir = Fixture::new();
    let path = dir.file(b"unchanged");
    let mut file = FileBuffer::open(&path).unwrap();
    file.replace(0..0, "extra").unwrap();
    let stream = dir.0.join("draft 🧭.txt:stream");
    assert!(matches!(
        FileBuffer::open(&stream),
        Err(FileError::NotRegular)
    ));
    assert!(matches!(file.save_as(&stream), Err(FileError::NotRegular)));
    assert_eq!(fs::read(path).unwrap(), b"unchanged");
    dir.assert_only(1);
}

#[cfg(unix)]
#[test]
fn a_symlink_swapped_in_after_open_is_not_a_save_target() {
    let dir = Fixture::new();
    let path = dir.file(b"base");
    let mut file = FileBuffer::open(&path).unwrap();
    file.replace(0..4, "edit").unwrap();
    let other = dir.0.join("other");
    fs::rename(&path, &other).unwrap();
    std::os::unix::fs::symlink(&other, &path).unwrap();
    assert!(matches!(
        FileBuffer::open(&path),
        Err(FileError::NotRegular)
    ));
    assert!(matches!(file.save(), Err(FileError::NotRegular)));
    assert_eq!(fs::read(other).unwrap(), b"base");
    assert!(path.is_symlink());
}

#[test]
fn an_open_file_cannot_follow_its_original_identity_into_a_replacement_root() {
    let dir = Fixture::new();
    let project = dir.0.join("project");
    let old = dir.0.join("original");
    fs::create_dir(&project).unwrap();
    fs::write(project.join("note"), b"base").unwrap();
    let mut file = Explorer::open(&project).unwrap().open_file("note").unwrap();
    file.replace(0..4, "private edit").unwrap();
    let held = dir.0.join("held");
    fs::rename(project.join("note"), &held).unwrap();
    fs::rename(&project, &old).unwrap();
    fs::create_dir(&project).unwrap();
    fs::rename(&held, project.join("note")).unwrap();

    assert!(matches!(
        file.check_disk(),
        Err(FileError::OutsideWorkspace)
    ));
    assert!(matches!(
        file.prepare_save(),
        Err(FileError::OutsideWorkspace)
    ));
    assert!(matches!(file.save(), Err(FileError::OutsideWorkspace)));
    assert!(matches!(
        file.save_as(project.join("copy")),
        Err(FileError::OutsideWorkspace)
    ));
    assert!(file.document().is_dirty());
    assert_eq!(fs::read(project.join("note")).unwrap(), b"base");
    assert_eq!(fs::read_dir(&project).unwrap().count(), 1);

    fs::rename(project.join("note"), &held).unwrap();
    fs::remove_dir(&project).unwrap();
    fs::rename(&old, &project).unwrap();
    fs::rename(&held, project.join("note")).unwrap();
    file.save().unwrap();
    assert_eq!(fs::read(project.join("note")).unwrap(), b"private edit");
}

#[cfg(unix)]
#[test]
fn pending_save_rechecks_the_root_even_when_the_staged_directory_moves_intact() {
    let dir = Fixture::new();
    let project = dir.0.join("project");
    let old = dir.0.join("old");
    fs::create_dir_all(project.join("folder")).unwrap();
    fs::write(project.join("folder/note"), "original").unwrap();
    let mut file = Explorer::open(&project)
        .unwrap()
        .open_file("folder/note")
        .unwrap();
    file.replace(0..8, "edited").unwrap();
    let pending = file.prepare_save().unwrap();
    fs::rename(&project, &old).unwrap();
    fs::create_dir(&project).unwrap();
    fs::rename(old.join("folder"), project.join("folder")).unwrap();
    assert!(matches!(
        pending.commit(&mut file),
        Err(FileError::OutsideWorkspace)
    ));
    assert_eq!(fs::read(project.join("folder/note")).unwrap(), b"original");
    assert!(file.document().is_dirty());
    assert_eq!(fs::read_dir(project.join("folder")).unwrap().count(), 1);
}

#[test]
fn explorer_save_as_rechecks_the_destination_and_retains_the_root_after_rebinding() {
    let dir = Fixture::new();
    let project = dir.0.join("workspace");
    fs::create_dir(&project).unwrap();
    fs::write(project.join("a"), "one").unwrap();
    let mut file = Explorer::open(&project).unwrap().open_file("a").unwrap();
    file.replace(0..3, "two").unwrap();
    let outside = dir.0.join("outside");
    assert!(matches!(
        file.save_as(&outside),
        Err(FileError::OutsideWorkspace)
    ));
    assert!(!outside.exists());
    assert!(file.document().is_dirty());
    file.save_as(project.join("b")).unwrap();
    assert!(matches!(
        file.save_as(&outside),
        Err(FileError::OutsideWorkspace)
    ));
    assert!(file.path().ends_with("b"));
    assert_eq!(fs::read(project.join("a")).unwrap(), b"one");
    assert_eq!(fs::read(project.join("b")).unwrap(), b"two");
    assert_eq!(fs::read_dir(&project).unwrap().count(), 2);
}

#[cfg(windows)]
#[test]
fn an_existing_zone_marker_blocks_staging_before_any_edit_is_written() {
    let dir = Fixture::new();
    let path = dir.file(b"base");
    let stream = dir.0.join("draft 🧭.txt:Zone.Identifier");
    let marker = b"[ZoneTransfer]\r\nZoneId=3\r\n";
    fs::write(&stream, marker).unwrap();
    let mut file = FileBuffer::open(&path).unwrap();
    file.replace(0..4, "private draft").unwrap();
    assert!(matches!(
        file.prepare_save(),
        Err(FileError::UnsupportedMetadata)
    ));
    dir.assert_only(1);
    assert_eq!(fs::read(stream).unwrap(), marker);
    assert_eq!(fs::read(path).unwrap(), b"base");
    assert!(file.document().is_dirty());
}

#[cfg(unix)]
#[test]
fn unsupported_mode_blocks_staging_and_a_late_change_blocks_commit() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Fixture::new();
    let path = dir.file(b"base");
    let mut file = FileBuffer::open(&path).unwrap();
    file.replace(0..4, "draft").unwrap();
    let save = file.prepare_save().unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o4750)).unwrap();
    assert!(matches!(
        save.commit(&mut file),
        Err(FileError::UnsupportedMetadata)
    ));
    assert!(matches!(
        file.prepare_save(),
        Err(FileError::UnsupportedMetadata)
    ));
    assert_eq!(fs::read(&path).unwrap(), b"base");
    assert!(file.document().is_dirty());
    dir.assert_only(1);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    file.save().unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"draft");
}

#[cfg(unix)]
#[test]
fn save_as_and_open_refuse_a_linked_parent_even_outside_the_explorer() {
    let dir = Fixture::new();
    let original = dir.file(b"first");
    let real = dir.0.join("real");
    let alias = dir.0.join("alias");
    fs::create_dir(&real).unwrap();
    fs::write(real.join("note"), b"untouched").unwrap();
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    let mut file = FileBuffer::open(original).unwrap();
    file.replace(0..5, "draft").unwrap();
    assert!(matches!(
        file.save_as(alias.join("copy")),
        Err(FileError::NotRegular)
    ));
    assert!(matches!(
        FileBuffer::open(alias.join("note")),
        Err(FileError::NotRegular)
    ));
    assert!(!real.join("copy").exists());
    assert_eq!(fs::read(real.join("note")).unwrap(), b"untouched");
    assert!(file.document().is_dirty());
}

#[cfg(unix)]
#[test]
fn a_link_above_the_same_root_blocks_listing_commit_and_cleanup() {
    let dir = Fixture::new();
    let parent = dir.0.join("parent");
    let moved = dir.0.join("moved");
    let root = parent.join("project");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("note"), "base").unwrap();
    let explorer = Explorer::open(&root).unwrap();
    let mut file = FileBuffer::open(root.join("note")).unwrap();
    file.replace(0..4, "draft").unwrap();
    let pending = file.prepare_save().unwrap();
    fs::rename(&parent, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &parent).unwrap();
    assert!(matches!(explorer.list(""), Err(FileError::NotRegular)));
    assert!(matches!(
        pending.commit(&mut file),
        Err(FileError::ChangedTemporaryFile)
    ));
    assert!(file.document().is_dirty());
    assert_eq!(fs::read(moved.join("project/note")).unwrap(), b"base");
    // The original identity is still there. Cleanup must not follow the link.
    assert_eq!(fs::read_dir(moved.join("project")).unwrap().count(), 2);
    fs::remove_file(&parent).unwrap();
    fs::rename(&moved, &parent).unwrap();
    file.save().unwrap();
    assert_eq!(fs::read(root.join("note")).unwrap(), b"draft");
}
