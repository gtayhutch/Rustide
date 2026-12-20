#![forbid(unsafe_code)]
#![cfg(feature = "local-files")]

use rustide_editor::workspace::{FileBuffer, FileError, RECOVERY_SLOTS, RecoveryJournal};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "rustide-recovery-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        // The child uses its current directory, which can resolve /var to
        // /private/var on macOS. Keep the selected path identical.
        #[cfg(unix)]
        let root = root.canonicalize().unwrap();
        Self(root)
    }

    fn path(&self) -> PathBuf {
        self.0.join("draft 🧭.txt")
    }

    fn journal(&self) -> PathBuf {
        self.0.join("private")
    }

    fn edited(&self) -> FileBuffer {
        fs::write(self.path(), "base").unwrap();
        let mut file = FileBuffer::open(self.path()).unwrap();
        file.replace(0..4, "local").unwrap();
        file
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn restore_and_rescue_require_an_explicit_file_name() {
    let dir = Fixture::new();
    let mut journal = RecoveryJournal::create(dir.journal()).unwrap();
    let slot = journal.checkpoint(&dir.edited()).unwrap();
    drop(journal);
    let mut journal = RecoveryJournal::open(dir.journal()).unwrap();
    let preview = journal.inspect(slot).unwrap().unwrap();
    let copy = dir.0.join("rescue");
    assert!(matches!(
        preview.save_as(copy.join(".")),
        Err(FileError::NotRegular)
    ));
    assert!(!copy.exists());
    assert!(matches!(
        journal.restore(&preview, dir.path().join(".")),
        Err(FileError::NotRegular)
    ));
    let restored = journal.restore(&preview, dir.path()).unwrap();
    assert_eq!(restored.document().text(), "local");
    assert_eq!(fs::read(dir.path()).unwrap(), b"base");
}

#[test]
fn restart_requires_review_and_keeps_external_edits() {
    let dir = Fixture::new();
    let slot = {
        let mut journal = RecoveryJournal::create(dir.journal()).unwrap();
        journal.checkpoint(&dir.edited()).unwrap()
    };
    fs::write(dir.path(), b"external").unwrap();
    let mut journal = RecoveryJournal::open(dir.journal()).unwrap();
    let preview = journal.inspect(slot).unwrap().unwrap();
    assert_eq!(preview.original_path(), dir.path());
    assert_eq!(preview.saved_text(), "base");
    assert_eq!(preview.text(), "local");
    assert!(matches!(
        journal.restore(&preview, dir.path()),
        Err(FileError::RecoveryMismatch)
    ));
    assert!(matches!(
        preview.save_as(dir.path()),
        Err(FileError::DestinationExists)
    ));
    let copy = dir.0.join("rescue");
    preview.save_as(&copy).unwrap();
    assert_eq!(fs::read(copy).unwrap(), b"local");
    assert_eq!(fs::read(dir.path()).unwrap(), b"external");
    assert!(journal.inspect(slot).unwrap().is_some());
    journal.discard(&preview).unwrap();
    drop(journal);
    assert!(
        RecoveryJournal::open(dir.journal())
            .unwrap()
            .inspect(slot)
            .unwrap()
            .is_none()
    );
}

#[test]
fn slots_are_bounded_and_never_evict_another_document() {
    let dir = Fixture::new();
    let mut journal = RecoveryJournal::create(dir.journal()).unwrap();
    let mut first = dir.edited();
    let slot = journal.checkpoint(&first).unwrap();
    for _ in 1..RECOVERY_SLOTS {
        journal.checkpoint(&dir.edited()).unwrap();
    }
    assert!(matches!(
        journal.checkpoint(&dir.edited()),
        Err(FileError::JournalFull)
    ));
    let previous = journal.inspect(slot).unwrap().unwrap();
    first.replace(0..0, "+").unwrap();
    assert_eq!(journal.checkpoint(&first).unwrap(), slot);
    assert!(matches!(
        journal.discard(&previous),
        Err(FileError::StaleRecovery)
    ));
    assert_eq!(journal.inspect(slot).unwrap().unwrap().text(), "+local");
}

#[test]
fn process_exit_recovers_only_the_last_checkpoint() {
    // Only the parent owns cleanup. The child exits with both the original
    // and the journal open, without running any Rust destructors.
    const CHILD: &str = "RUSTIDE_RECOVERY_CHILD";
    const BASE: &str = "\u{feff}שלום\r\n🧭\n";
    if std::env::var_os(CHILD).is_some() {
        let mut file = FileBuffer::open("draft 🧭.txt").unwrap();
        let mut journal = RecoveryJournal::create("private").unwrap();
        file.replace(3..3, "edit\r").unwrap();
        journal.checkpoint(&file).unwrap();
        file.replace(3..3, "later").unwrap();
        std::process::exit(23);
    }
    let dir = Fixture::new();
    fs::write(dir.path(), BASE).unwrap();
    let outcome = std::process::Command::new(std::env::current_exe().unwrap())
        .current_dir(&dir.0)
        .args(["--exact", "process_exit_recovers_only_the_last_checkpoint"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    assert_eq!(outcome.status.code(), Some(23));
    let mut journal = RecoveryJournal::open(dir.journal()).unwrap();
    let preview = journal.inspect(0).unwrap().unwrap();
    assert!(!preview.has_damage());
    let mut file = journal.restore(&preview, dir.path()).unwrap();
    assert!(file.document().is_dirty());
    assert_eq!(file.document().text(), "\u{feff}edit\rשלום\r\n🧭\n");
    assert_eq!(fs::read(dir.path()).unwrap(), BASE.as_bytes());
    assert!(file.undo().unwrap());
    assert!(!file.document().is_dirty());
    assert!(file.redo().unwrap());
    assert_eq!(journal.checkpoint(&file).unwrap(), 0);
    assert!(matches!(
        journal.restore(&preview, dir.path()),
        Err(FileError::StaleRecovery)
    ));
    let current = journal.inspect(0).unwrap().unwrap();
    file.save().unwrap();
    assert_eq!(fs::read(dir.path()).unwrap(), current.text().as_bytes());
    assert!(matches!(
        journal.restore(&current, dir.path()),
        Err(FileError::RecoveryMismatch)
    ));
    journal.discard(&current).unwrap();
}

#[test]
fn corrupt_or_interrupted_write_falls_back_and_can_be_repaired() {
    for damage in ["short", "bit", "append", "huge"] {
        let dir = Fixture::new();
        let mut journal = RecoveryJournal::create(dir.journal()).unwrap();
        let mut file = dir.edited();
        let slot = journal.checkpoint(&file).unwrap();
        file.replace(0..0, "newer").unwrap();
        journal.checkpoint(&file).unwrap();
        drop(journal);
        let latest = dir.journal().join("0b");
        let mut bytes = fs::read(&latest).unwrap();
        match damage {
            "short" => bytes.truncate(13),
            "bit" => bytes[20] ^= 1,
            "append" => bytes.push(0),
            "huge" => bytes.clear(),
            _ => unreachable!(),
        }
        fs::write(&latest, bytes).unwrap();
        if damage == "huge" {
            fs::File::options()
                .write(true)
                .open(latest)
                .unwrap()
                .set_len(34 * 1024 * 1024)
                .unwrap();
        }
        let mut journal = RecoveryJournal::open(dir.journal()).unwrap();
        let prev = journal.inspect(slot).unwrap().unwrap();
        assert!(prev.has_damage());
        assert_eq!(prev.text(), "local");
        let mut restored = journal.restore(&prev, dir.path()).unwrap();
        restored.replace(0..0, "retry").unwrap();
        journal.checkpoint(&restored).unwrap();
        let repaired = journal.inspect(slot).unwrap().unwrap();
        assert_eq!(repaired.text(), "retrylocal");
        assert!(!repaired.has_damage());
    }
}

#[test]
fn isolation_lock_version_and_replaced_files_fail_closed() {
    let dir = Fixture::new();
    let mut journal = RecoveryJournal::create(dir.journal()).unwrap();
    assert!(RecoveryJournal::create(dir.journal()).is_err());
    assert!(RecoveryJournal::open(dir.journal()).is_err());
    journal.checkpoint(&dir.edited()).unwrap();
    let preview = journal.inspect(0).unwrap().unwrap();
    drop(journal);
    let mut reopened = RecoveryJournal::open(dir.journal()).unwrap();
    assert!(matches!(
        reopened.discard(&preview),
        Err(FileError::StaleRecovery)
    ));
    drop(reopened);
    let header = dir.journal().join("journal");
    let original = fs::read(&header).unwrap();
    fs::write(&header, "unknown format").unwrap();
    assert!(matches!(
        RecoveryJournal::open(dir.journal()),
        Err(FileError::InvalidJournal)
    ));
    assert_eq!(fs::read(&header).unwrap(), b"unknown format");
    fs::write(&header, original).unwrap();
    let bank = dir.journal().join("0b");
    fs::rename(&bank, dir.0.join("kept")).unwrap();
    fs::hard_link(dir.path(), &bank).unwrap();
    assert!(RecoveryJournal::open(dir.journal()).is_err());
    fs::remove_file(&bank).unwrap();
    fs::write(&bank, "foreign").unwrap();
    assert!(RecoveryJournal::open(dir.journal()).is_err());
    assert_eq!(fs::read(&bank).unwrap(), b"foreign");
    assert_eq!(fs::read(dir.path()).unwrap(), b"base");
}

#[test]
fn identical_replacement_wrong_selection_and_deleted_original_require_a_copy() {
    let dir = Fixture::new();
    let mut journal = RecoveryJournal::create(dir.journal()).unwrap();
    let file = dir.edited();
    journal.checkpoint(&file).unwrap();
    let preview = journal.inspect(0).unwrap().unwrap();
    let moved = dir.0.join("moved");
    fs::rename(dir.path(), &moved).unwrap();
    assert!(matches!(
        journal.restore(&preview, &moved),
        Err(FileError::RecoveryMismatch)
    ));
    assert!(journal.restore(&preview, dir.path()).is_err());
    assert!(!dir.path().exists());
    fs::write(dir.path(), b"base").unwrap();
    assert!(matches!(
        journal.restore(&preview, dir.path()),
        Err(FileError::RecoveryMismatch)
    ));
    preview.save_as(dir.0.join("copy")).unwrap();
    assert_eq!(fs::read(dir.path()).unwrap(), b"base");
    assert_eq!(fs::read(moved).unwrap(), b"base");
    assert_eq!(fs::read(dir.0.join("copy")).unwrap(), b"local");
}

#[test]
fn malformed_pair_is_isolated_and_does_not_become_a_free_slot() {
    let dir = Fixture::new();
    let mut journal = RecoveryJournal::create(dir.journal()).unwrap();
    journal.checkpoint(&dir.edited()).unwrap();
    journal.checkpoint(&dir.edited()).unwrap();
    drop(journal);
    for name in ["0a", "0b"] {
        fs::write(dir.journal().join(name), b"broken").unwrap();
    }
    let mut journal = RecoveryJournal::open(dir.journal()).unwrap();
    assert!(matches!(journal.inspect(0), Err(FileError::InvalidJournal)));
    assert!(matches!(
        journal.inspect(usize::MAX),
        Err(FileError::InvalidJournal)
    ));
    assert_eq!(journal.inspect(1).unwrap().unwrap().text(), "local");
    assert_eq!(journal.checkpoint(&dir.edited()).unwrap(), 2);
    drop(journal);
    assert_eq!(fs::read(dir.journal().join("0a")).unwrap(), b"broken");
}

#[test]
fn invalid_edits_cannot_displace_the_previous_record() {
    let dir = Fixture::new();
    let mut journal = RecoveryJournal::create(dir.journal()).unwrap();
    let mut file = dir.edited();
    journal.checkpoint(&file).unwrap();
    file.replace(0..0, "\0").unwrap();
    assert!(matches!(
        journal.checkpoint(&file),
        Err(FileError::UnsupportedText)
    ));
    file.undo().unwrap();
    file.undo().unwrap();
    assert!(matches!(
        journal.checkpoint(&file),
        Err(FileError::CleanDocument)
    ));
    file.replace(0..4, "").unwrap();
    assert_eq!(journal.inspect(0).unwrap().unwrap().text(), "local");
    for _ in 0..12 {
        journal.checkpoint(&file).unwrap();
    }
    let preview = journal.inspect(0).unwrap().unwrap();
    assert_eq!(
        journal
            .restore(&preview, dir.path())
            .unwrap()
            .document()
            .text(),
        ""
    );
    assert_eq!(
        fs::read_dir(dir.journal()).unwrap().count(),
        1 + 2 * RECOVERY_SLOTS
    );
}

#[test]
fn at_the_file_limit_an_oversize_edit_keeps_the_last_savable_snapshot() {
    use rustide_editor::workspace::MAX_FILE_BYTES;
    let dir = Fixture::new();
    fs::write(dir.path(), vec![b'a'; MAX_FILE_BYTES]).unwrap();
    let mut file = FileBuffer::open(dir.path()).unwrap();
    let mut journal = RecoveryJournal::create(dir.journal()).unwrap();
    file.replace(0..1, "b").unwrap();
    journal.checkpoint(&file).unwrap();
    file.replace(0..0, "x").unwrap();
    assert!(matches!(
        journal.checkpoint(&file),
        Err(FileError::TooLarge)
    ));
    drop(file);
    drop(journal);
    let mut journal = RecoveryJournal::open(dir.journal()).unwrap();
    let preview = journal.inspect(0).unwrap().unwrap();
    let mut restored = journal.restore(&preview, dir.path()).unwrap();
    assert_eq!(restored.document().text().len(), MAX_FILE_BYTES);
    assert!(restored.document().text().starts_with("ba"));
    assert!(restored.document().is_dirty());
    assert!(restored.undo().unwrap());
    assert!(!restored.document().is_dirty());
    restored.check_disk().unwrap();
}

#[test]
fn interrupted_save_does_not_publish_a_checkpoint_or_replay_a_write() {
    let dir = Fixture::new();
    let mut file = dir.edited();
    let mut journal = RecoveryJournal::create(dir.journal()).unwrap();
    journal.checkpoint(&file).unwrap();
    let staged = file.prepare_save().unwrap();
    fs::write(dir.path(), [0xff, 0x00]).unwrap();
    assert!(matches!(
        staged.commit(&mut file),
        Err(FileError::Conflict(_))
    ));
    drop(journal);
    drop(file);
    let mut journal = RecoveryJournal::open(dir.journal()).unwrap();
    let preview = journal.inspect(0).unwrap().unwrap();
    assert!(matches!(
        journal.restore(&preview, dir.path()),
        Err(FileError::UnsupportedText)
    ));
    fs::remove_file(dir.path()).unwrap();
    let copy = dir.0.join("copy");
    preview.save_as(&copy).unwrap();
    assert!(!dir.path().exists());
    assert_eq!(fs::read(copy).unwrap(), b"local");
}

#[cfg(unix)]
#[test]
fn private_directory_and_native_filename_support() {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;
    let dir = Fixture::new();
    let raw = dir.0.join(std::ffi::OsStr::from_bytes(b"draft-\xff"));
    let path = match fs::write(&raw, b"") {
        Ok(()) => raw,
        // Darwin EILSEQ. The volume rejected this spelling before Open.
        // Keep the full checkpoint, restore and permissions test on this host.
        #[cfg(target_os = "macos")]
        Err(e) if e.raw_os_error() == Some(92) => {
            assert!(FileBuffer::open(&raw).is_err());
            assert!(fs::read_dir(&dir.0).unwrap().next().is_none());
            let unicode = dir.path();
            fs::write(&unicode, b"").unwrap();
            unicode
        }
        Err(e) => panic!("Creating the native filename fixture failed. {e}"),
    };
    let mut file = FileBuffer::open(&path).unwrap();
    let mut journal = RecoveryJournal::create(dir.journal()).unwrap();
    file.replace(0..0, "draft").unwrap();
    journal.checkpoint(&file).unwrap();
    drop(journal);
    let mut journal = RecoveryJournal::open(dir.journal()).unwrap();
    let preview = journal.inspect(0).unwrap().unwrap();
    assert_eq!(preview.original_path().as_os_str(), path.as_os_str());
    assert_eq!(
        journal.restore(&preview, &path).unwrap().document().text(),
        "draft"
    );
    drop(journal);
    fs::set_permissions(dir.journal(), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(
        RecoveryJournal::open(dir.journal()),
        Err(FileError::InvalidJournal)
    ));
}

#[test]
fn recovery_trims_only_whole_characters_at_both_ends() {
    // Matching prefixes and suffixes can include just one byte of an emoji.
    for (saved, local) in [("óXé", "ôYĩ"), ("🧭", "🧫"), ("", "α"), ("aaa", "aaaa")] {
        let dir = Fixture::new();
        fs::write(dir.path(), saved).unwrap();
        let mut file = FileBuffer::open(dir.path()).unwrap();
        file.replace(0..saved.len(), local).unwrap();
        let mut journal = RecoveryJournal::create(dir.journal()).unwrap();
        journal.checkpoint(&file).unwrap();
        let preview = journal.inspect(0).unwrap().unwrap();
        let mut restored = journal.restore(&preview, dir.path()).unwrap();
        assert_eq!(restored.document().text(), local);
        assert!(restored.undo().unwrap());
        assert_eq!(restored.document().text(), saved);
    }
}

#[test]
fn recovery_larger_than_one_undo_group_still_restores_dirty() {
    let dir = Fixture::new();
    let len = rustide_editor::workspace::MAX_FILE_BYTES / 2 + 1;
    fs::write(dir.path(), vec![b'a'; len]).unwrap();
    let mut file = FileBuffer::open(dir.path()).unwrap();
    file.replace(0..1, "x").unwrap();
    file.replace(len - 1..len, "y").unwrap();
    let mut journal = RecoveryJournal::create(dir.journal()).unwrap();
    journal.checkpoint(&file).unwrap();
    let preview = journal.inspect(0).unwrap().unwrap();
    let restored = journal.restore(&preview, dir.path()).unwrap();
    assert!(restored.document().is_dirty());
    assert!(restored.document().text() == file.document().text());
    assert_eq!(restored.document().undo_depth(), 0);
    restored.check_disk().unwrap();
}

#[cfg(unix)]
#[test]
fn redirected_bank_never_receives_a_draft() {
    let dir = Fixture::new();
    let file = dir.edited();
    let mut journal = RecoveryJournal::create(dir.journal()).unwrap();
    let bank = dir.journal().join("0a");
    let moved = dir.0.join("moved");
    fs::rename(&bank, &moved).unwrap();
    fs::write(&bank, b"vacant01").unwrap();
    assert!(matches!(
        journal.checkpoint(&file),
        Err(FileError::InvalidJournal)
    ));
    assert_eq!(fs::read(&moved).unwrap(), b"vacant01");
    fs::remove_file(&bank).unwrap();
    fs::rename(&moved, &bank).unwrap();
    assert_eq!(journal.checkpoint(&file).unwrap(), 0);
}

#[cfg(unix)]
#[test]
fn redirected_directory_or_lock_blocks_access_even_with_the_same_banks() {
    let dir = Fixture::new();
    let file = dir.edited();
    let root = dir.journal();
    let mut journal = RecoveryJournal::create(&root).unwrap();
    journal.checkpoint(&file).unwrap();
    let review = journal.inspect(0).unwrap().unwrap();
    for name in [root.join("journal"), root.clone()] {
        let moved = dir.0.join("aside");
        fs::rename(&name, &moved).unwrap();
        if name == root {
            std::os::unix::fs::symlink(&moved, &root).unwrap();
        }
        assert!(matches!(journal.inspect(0), Err(FileError::InvalidJournal)));
        assert!(matches!(
            journal.discard(&review),
            Err(FileError::InvalidJournal)
        ));
        assert!(matches!(
            journal.checkpoint(&file),
            Err(FileError::InvalidJournal)
        ));
        if name == root {
            fs::remove_file(&root).unwrap();
        }
        fs::rename(moved, name).unwrap();
    }
    assert_eq!(journal.inspect(0).unwrap().unwrap().text(), "local");
    journal.discard(&review).unwrap();
}

#[cfg(unix)]
#[test]
fn checkpoint_requires_restart_access_to_every_bank_and_an_intact_header() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Fixture::new();
    let file = dir.edited();
    let root = dir.journal();
    let mut journal = RecoveryJournal::create(&root).unwrap();
    let unused = root.join("3b");
    for mode in [0o400, 0o200, 0o644] {
        fs::set_permissions(&unused, fs::Permissions::from_mode(mode)).unwrap();
        assert!(matches!(
            journal.checkpoint(&file),
            Err(FileError::InvalidJournal)
        ));
        fs::set_permissions(&unused, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let lock = root.join("journal");
    let header = fs::read(&lock).unwrap();
    fs::write(&lock, b"bad").unwrap();
    assert!(matches!(
        journal.checkpoint(&file),
        Err(FileError::InvalidJournal)
    ));
    assert_eq!(fs::read(root.join("0a")).unwrap(), b"vacant01");
    fs::write(lock, header).unwrap();
    journal.checkpoint(&file).unwrap();
    drop(journal);
    assert_eq!(
        RecoveryJournal::open(root)
            .unwrap()
            .inspect(0)
            .unwrap()
            .unwrap()
            .text(),
        "local"
    );
}

#[cfg(windows)]
#[test]
fn live_store_sharing_blocks_ordinary_bank_and_header_replacement() {
    let dir = Fixture::new();
    let root = dir.journal();
    let mut journal = RecoveryJournal::create(&root).unwrap();
    journal.checkpoint(&dir.edited()).unwrap();
    for name in ["journal", "0a", "3b"] {
        let path = root.join(name);
        assert!(fs::rename(&path, dir.0.join("moved")).is_err());
        assert!(fs::write(path, b"vacant01").is_err());
    }
    drop(journal);
    assert_eq!(
        RecoveryJournal::open(root)
            .unwrap()
            .inspect(0)
            .unwrap()
            .unwrap()
            .text(),
        "local"
    );
}
