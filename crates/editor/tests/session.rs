#![forbid(unsafe_code)]
#![cfg(feature = "local-files")]

mod support;

#[cfg(any(windows, target_os = "macos"))]
#[path = "session/native.rs"]
mod native;

use rustide_editor::workspace::{CheckpointState, CloseChoice, FileError, RecoveryWorker};
use std::fs;
use support::{Fixture, run};

#[test]
fn host_refusal_blocks_start_staging_and_late_commit_without_losing_the_draft() {
    use rustide_editor::workspace::FileHost;
    use std::path::{Path, PathBuf};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    struct Host {
        home: PathBuf,
        allowed: Arc<AtomicBool>,
    }
    impl FileHost for Host {
        fn private_home(&self) -> Result<PathBuf, FileError> {
            self.allowed
                .load(Ordering::SeqCst)
                .then(|| self.home.clone())
                .ok_or(FileError::InvalidRecoveryHome)
        }

        fn check_replacement(&self, path: &Path) -> Result<(), FileError> {
            assert!(path.ends_with("file"));
            self.allowed
                .load(Ordering::SeqCst)
                .then_some(())
                .ok_or(FileError::UnsupportedMetadata)
        }
    }
    let dir = Fixture::new();
    let allowed = Arc::new(AtomicBool::new(false));
    let start = || {
        RecoveryWorker::start_with_host(
            &dir.project,
            Host {
                home: dir.home.clone(),
                allowed: allowed.clone(),
            },
        )
    };
    assert!(matches!(start(), Err(FileError::InvalidRecoveryHome)));
    assert!(fs::read_dir(&dir.home).unwrap().next().is_none());
    allowed.store(true, Ordering::SeqCst);
    let mut worker = start().unwrap();
    allowed.store(false, Ordering::SeqCst);
    let id = run(&worker, |s| {
        let id = s.open_disk("file").unwrap();
        s.replace(id, 0..4, "draft").unwrap();
        assert!(matches!(s.save(id), Err(FileError::UnsupportedMetadata)));
        id
    });
    assert_eq!(fs::read_dir(&dir.project).unwrap().count(), 1);
    allowed.store(true, Ordering::SeqCst);
    let pending = run(&worker, move |s| {
        s.file(id).unwrap().prepare_save().unwrap()
    });
    allowed.store(false, Ordering::SeqCst);
    run(&worker, move |s| {
        assert!(matches!(
            s.commit(id, pending),
            Err(FileError::UnsupportedMetadata)
        ));
        assert!(s.file(id).unwrap().document().is_dirty());
        s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery)
            .unwrap();
        let preview = s.inspect(0).unwrap().unwrap();
        let restored = s.restore(&preview, "file").unwrap();
        assert!(matches!(
            s.close(
                s.request_close(restored).unwrap(),
                CloseChoice::SaveAndDiscardRecovery
            ),
            Err(FileError::UnsupportedMetadata)
        ));
        assert_eq!(s.file(restored).unwrap().document().text(), "draft");
        s.close(
            s.request_close(restored).unwrap(),
            CloseChoice::KeepRecovery,
        )
        .unwrap();
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"base");
    assert_eq!(fs::read_dir(&dir.project).unwrap().count(), 1);
}

#[test]
fn full_home_allows_restart_but_never_adds_a_store_that_breaks_preflight() {
    let dir = Fixture::new();
    dir.worker().shutdown().unwrap();
    for index in 0..255 {
        fs::create_dir(dir.home.join(format!("workspace-{index:032x}"))).unwrap();
    }
    let another = dir.root.join("another");
    fs::create_dir(&another).unwrap();
    assert!(matches!(
        RecoveryWorker::start(&another, &dir.home),
        Err(FileError::InvalidRecoveryHome)
    ));
    assert_eq!(fs::read_dir(&dir.home).unwrap().count(), 256);
    dir.worker().shutdown().unwrap();
}

#[test]
fn rename_cannot_claim_another_open_documents_path() {
    let dir = Fixture::new();
    fs::write(dir.project.join("other"), "other").unwrap();
    let mut worker = dir.worker();
    let (first, second) = run(&worker, |s| {
        let first = s.open_disk("file").unwrap();
        let second = s.open_disk("other").unwrap();
        s.replace(second, 0..5, "unsaved").unwrap();
        (first, second)
    });
    fs::rename(dir.project.join("other"), dir.project.join("moved")).unwrap();
    fs::rename(dir.project.join("file"), dir.project.join("other")).unwrap();
    run(&worker, move |s| {
        assert!(matches!(
            s.follow_rename(first, "other"),
            Err(FileError::AlreadyOpen)
        ));
        assert!(s.file(first).unwrap().path().ends_with("file"));
        assert_eq!(s.file(second).unwrap().document().text(), "unsaved");
        s.follow_rename(second, "moved").unwrap();
        s.follow_rename(first, "other").unwrap();
        for id in [first, second] {
            s.close(
                s.request_close(id).unwrap(),
                CloseChoice::SaveAndDiscardRecovery,
            )
            .unwrap();
        }
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("other")).unwrap(), b"base");
    assert_eq!(fs::read(dir.project.join("moved")).unwrap(), b"unsaved");
}

#[test]
fn keep_close_reopen_and_save_requires_decisions() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_disk("file").unwrap();
        s.replace(id, 0..4, "draft").unwrap();
        let request = s.request_close(id).unwrap();
        assert!(request.is_dirty());
        assert!(!s.close(request, CloseChoice::Cancel).unwrap());
        let stale = s.request_close(id).unwrap();
        s.replace(id, 5..5, "!").unwrap();
        assert!(matches!(
            s.close(stale, CloseChoice::Discard),
            Err(FileError::StaleClose)
        ));
        assert!(matches!(s.status(id).unwrap(), CheckpointState::Pending));
        let keep = s.request_close(id).unwrap();
        assert!(s.close(keep, CloseChoice::KeepRecovery).unwrap());
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"base");
    let mut worker = dir.worker();
    run(&worker, |s| {
        let preview = s.inspect(0).unwrap().unwrap();
        let disk = s.open_disk("file").unwrap();
        assert_eq!(s.file(disk).unwrap().document().text(), "base");
        let keep = s.request_close(disk).unwrap();
        s.close(keep, CloseChoice::KeepRecovery).unwrap();
        let id = s.restore(&preview, "file").unwrap();
        assert_eq!(s.file(id).unwrap().document().text(), "draft!");
        let save = s.request_close(id).unwrap();
        s.close(save, CloseChoice::SaveAndDiscardRecovery).unwrap();
        assert!(s.inspect(0).unwrap().is_none());
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"draft!");
    assert_eq!(fs::read_dir(&dir.project).unwrap().count(), 1);
}

fn wait_for_attempt(worker: &RecoveryWorker, id: rustide_editor::DocumentId) {
    let limit = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while run(worker, move |s| {
        matches!(s.status(id).unwrap(), CheckpointState::Pending)
    }) {
        assert!(
            std::time::Instant::now() < limit,
            "worker did not service a dirty buffer"
        );
        std::thread::park_timeout(std::time::Duration::from_millis(20));
    }
}

#[test]
fn automatic_checkpoint_survives_process_exit_after_a_late_save() {
    const CHILD: &str = "RUSTIDE_TEST_AUTO_RECOVERY";
    if std::env::var_os(CHILD).is_some() {
        let root = std::env::current_dir().unwrap();
        // Even with a stray environment flag, never edit an existing file.
        use std::io::Write;
        fs::File::create_new(root.join("project").join("file"))
            .unwrap()
            .write_all(b"base")
            .unwrap();
        let worker = RecoveryWorker::start(root.join("project"), root.join("private")).unwrap();
        let id = run(&worker, |s| {
            let id = s.open_disk("file").unwrap();
            s.replace(id, 0..4, "first").unwrap();
            let save = s.file(id).unwrap().prepare_save().unwrap();
            s.replace(id, 5..5, " and newer").unwrap();
            s.commit(id, save).unwrap();
            assert!(s.file(id).unwrap().document().is_dirty());
            id
        });
        wait_for_attempt(&worker, id);
        run(&worker, move |s| {
            assert!(matches!(s.status(id).unwrap(), CheckpointState::Protected))
        });
        // No manual checkpoint, close, worker shutdown or Drop.
        std::process::exit(27);
    }
    let dir = Fixture::new();
    fs::remove_file(dir.project.join("file")).unwrap();
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .current_dir(&dir.root)
        .args([
            "--exact",
            "automatic_checkpoint_survives_process_exit_after_a_late_save",
        ])
        .env(CHILD, "1")
        .output()
        .unwrap();
    assert_eq!(child.status.code(), Some(27));
    let mut worker = dir.worker();
    run(&worker, |s| {
        let preview = s.inspect(0).unwrap().unwrap();
        assert_eq!(preview.saved_text(), "first");
        assert_eq!(preview.text(), "first and newer");
        assert!(s.inspect(1).unwrap().is_none());
        assert!(matches!(
            s.restore(&preview, "../file"),
            Err(FileError::OutsideWorkspace)
        ));
        let id = s.restore(&preview, "file").unwrap();
        assert!(matches!(s.discard(&preview), Err(FileError::AlreadyOpen)));
        let close = s.request_close(id).unwrap();
        assert!(close.has_recovery());
        s.close(close, CloseChoice::Discard).unwrap();
        assert!(s.inspect(0).unwrap().is_none());
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"first");
}

#[test]
fn failed_close_keeps_edits_and_requires_a_new_decision() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    let id = run(&worker, |s| {
        let id = s.open_disk("file").unwrap();
        s.replace(id, 0..0, "edit").unwrap();
        id
    });
    assert!(matches!(worker.shutdown(), Err(FileError::FilesOpen)));
    fs::write(dir.project.join("file"), "external").unwrap();
    run(&worker, move |s| {
        let close = s.request_close(id).unwrap();
        assert!(matches!(
            s.close(close, CloseChoice::SaveAndDiscardRecovery),
            Err(FileError::Conflict(_))
        ));
        assert_eq!(s.file(id).unwrap().document().text(), "editbase");
        let stale = s.request_close(id).unwrap();
        s.save_as(id, "rescue").unwrap();
        assert!(matches!(
            s.close(stale, CloseChoice::Discard),
            Err(FileError::StaleClose)
        ));
        let close = s.request_close(id).unwrap();
        assert!(!close.is_dirty());
        s.close(close, CloseChoice::Discard).unwrap();
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"external");
    assert_eq!(fs::read(dir.project.join("rescue")).unwrap(), b"editbase");
}

#[test]
fn undo_cancels_pending_edits_and_stale_edits_do_not_reschedule() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_disk("file").unwrap();
        let base = s.file(id).unwrap().document().snapshot();
        let changes = [rustide_editor::Edit::new(0..4, "draft")];
        s.apply(&base, &changes).unwrap();
        s.undo(id).unwrap();
        assert!(matches!(s.apply(&base, &changes), Err(FileError::Edit(_))));
        assert!(matches!(s.status(id).unwrap(), CheckpointState::Clean));
        s.redo(id).unwrap();
        assert!(matches!(s.status(id).unwrap(), CheckpointState::Pending));
        s.save(id).unwrap();
        assert!(matches!(s.status(id).unwrap(), CheckpointState::Clean));
        let req = s.request_close(id).unwrap();
        s.close(req, CloseChoice::KeepRecovery).unwrap();
        assert!(s.inspect(0).unwrap().is_none());
    });
    worker.shutdown().unwrap();
}

#[cfg(unix)]
#[test]
fn a_changed_private_home_blocks_checkpoint_until_the_original_is_restored() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Fixture::new();
    let mut worker = dir.worker();
    let id = run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        s.replace(id, 0..4, "private draft").unwrap();
        id
    });
    let refused = || {
        run(&worker, move |s| {
            assert!(matches!(s.inspect(0), Err(FileError::InvalidJournal)));
            assert!(matches!(
                s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery),
                Err(FileError::InvalidJournal)
            ));
            assert_eq!(s.file(id).unwrap().document().text(), "private draft");
        })
    };
    fs::set_permissions(&dir.home, fs::Permissions::from_mode(0o755)).unwrap();
    refused();
    fs::set_permissions(&dir.home, fs::Permissions::from_mode(0o700)).unwrap();
    let name = fs::read_dir(&dir.home)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .file_name();
    let old = dir.root.join("old");
    fs::rename(&dir.home, &old).unwrap();
    fs::create_dir(&dir.home).unwrap();
    fs::set_permissions(&dir.home, fs::Permissions::from_mode(0o700)).unwrap();
    fs::rename(old.join(&name), dir.home.join(&name)).unwrap();
    refused();
    fs::rename(dir.home.join(&name), old.join(&name)).unwrap();
    fs::remove_dir(&dir.home).unwrap();
    fs::rename(&old, &dir.home).unwrap();
    run(&worker, move |s| {
        s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery)
            .unwrap();
        assert_eq!(s.inspect(0).unwrap().unwrap().text(), "private draft");
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"base");
}

#[cfg(unix)]
#[test]
fn keep_recovery_rejects_a_valid_but_older_generation() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    let id = run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        s.replace(id, 0..4, "first").unwrap();
        id
    });
    wait_for_attempt(&worker, id);
    run(&worker, move |s| s.replace(id, 0..5, "later").unwrap());
    wait_for_attempt(&worker, id);
    let store = fs::read_dir(&dir.home)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(store.join("0b"), b"torn").unwrap();
    run(&worker, move |s| {
        let fallback = s.inspect(0).unwrap().unwrap();
        assert!(fallback.has_damage());
        assert_eq!(fallback.text(), "first");
        assert!(matches!(
            s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery),
            Err(FileError::InvalidJournal)
        ));
        assert_eq!(s.active_tab(), Some(id));
        assert!(s.undo(id).unwrap());
        assert_eq!(s.file(id).unwrap().document().text(), "first");
        assert!(s.redo(id).unwrap());
        assert!(
            s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery)
                .unwrap()
        );
    });
    worker.shutdown().unwrap();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let repaired = s.inspect(0).unwrap().unwrap();
        assert!(!repaired.has_damage());
        assert_eq!(repaired.text(), "later");
    });
    worker.shutdown().unwrap();
}

#[test]
fn full_store_does_not_evict_or_close_and_can_retry_after_review() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    let id = run(&worker, |s| {
        for _ in 0..rustide_editor::workspace::RECOVERY_SLOTS {
            let id = s.open_disk("file").unwrap();
            s.replace(id, 0..0, "previous").unwrap();
            let keep = s.request_close(id).unwrap();
            s.close(keep, CloseChoice::KeepRecovery).unwrap();
        }
        let id = s.open_disk("file").unwrap();
        s.replace(id, 0..4, "new").unwrap();
        id
    });
    wait_for_attempt(&worker, id);
    run(&worker, move |s| {
        assert!(matches!(
            s.status(id).unwrap(),
            CheckpointState::Failed(FileError::JournalFull)
        ));
        let keep = s.request_close(id).unwrap();
        assert!(matches!(
            s.close(keep, CloseChoice::KeepRecovery),
            Err(FileError::JournalFull)
        ));
        assert_eq!(s.file(id).unwrap().document().text(), "new");
        let detached = s.inspect(1).unwrap().unwrap();
        assert_eq!(detached.text(), "previousbase");
        s.discard(&detached).unwrap();
        s.retry(id).unwrap();
    });
    wait_for_attempt(&worker, id);
    run(&worker, move |s| {
        assert_eq!(s.inspect(1).unwrap().unwrap().text(), "new");
        let close = s.request_close(id).unwrap();
        s.close(close, CloseChoice::Discard).unwrap();
        assert_eq!(s.inspect(0).unwrap().unwrap().text(), "previousbase");
    });
    worker.shutdown().unwrap();
}

#[test]
fn bounded_queue_rejects_excess_work_without_running_it() {
    use std::sync::mpsc;
    let dir = Fixture::new();
    let mut worker = dir.worker();
    let (entered, ready) = mpsc::sync_channel(1);
    let (release, wait) = mpsc::sync_channel(1);
    let running = worker
        .submit(move |_| {
            entered.send(()).unwrap();
            wait.recv().unwrap();
        })
        .unwrap();
    ready.recv().unwrap();
    let mut queued = Vec::new();
    for i in 0..rustide_editor::workspace::RECOVERY_SLOTS {
        queued.push(worker.submit(move |_| i).unwrap());
    }
    assert!(matches!(
        worker.submit(|_| panic!("rejected")),
        Err(FileError::QueueFull)
    ));
    release.send(()).unwrap();
    running.recv().unwrap();
    for (i, reply) in queued.into_iter().enumerate() {
        assert_eq!(i, reply.recv().unwrap());
    }
    worker.shutdown().unwrap();
    assert!(matches!(
        worker.submit(|_| ()),
        Err(FileError::WorkerStopped)
    ));
}

#[test]
fn store_must_be_separate_and_is_scoped_to_workspace_identity() {
    let dir = Fixture::new();
    let nested = dir.project.join("nested");
    fs::create_dir(&nested).unwrap();
    for path in [&dir.project, &nested, &dir.root] {
        assert!(matches!(
            RecoveryWorker::start(&dir.project, path),
            Err(FileError::InvalidRecoveryHome)
        ));
    }
    assert!(fs::read_dir(nested).unwrap().next().is_none());
    let mut first = dir.worker();
    assert!(RecoveryWorker::start(&dir.project, &dir.home).is_err());
    run(&first, |s| {
        let id = s.open_disk("file").unwrap();
        s.replace(id, 0..0, "private").unwrap();
        let close = s.request_close(id).unwrap();
        s.close(close, CloseChoice::KeepRecovery).unwrap();
    });
    first.shutdown().unwrap();
    let other = dir.root.join("other");
    fs::create_dir(&other).unwrap();
    let mut second = RecoveryWorker::start(other, &dir.home).unwrap();
    run(&second, |s| assert!(s.inspect(0).unwrap().is_none()));
    second.shutdown().unwrap();
    assert_eq!(fs::read_dir(&dir.home).unwrap().count(), 2);
}

#[test]
fn session_limits_and_rename_keep_recovery_with_the_document() {
    let dir = Fixture::new();
    for n in 0..4 {
        fs::write(dir.project.join(n.to_string()), "other").unwrap();
    }
    let mut worker = dir.worker();
    let id = run(&worker, |s| {
        let id = s.open_disk("file").unwrap();
        assert!(matches!(s.open_disk("file"), Err(FileError::AlreadyOpen)));
        let others = ["0", "1", "2"].map(|name| s.open_disk(name).unwrap());
        assert!(matches!(s.open_disk("3"), Err(FileError::SessionFull)));
        for other in others {
            s.close(s.request_close(other).unwrap(), CloseChoice::Discard)
                .unwrap();
        }
        s.replace(id, 0..4, "local").unwrap();
        id
    });
    fs::rename(dir.project.join("file"), dir.project.join("moved")).unwrap();
    run(&worker, move |s| {
        let request = s.request_close(id).unwrap();
        s.follow_rename(id, "moved").unwrap();
        assert!(matches!(
            s.close(request, CloseChoice::Discard),
            Err(FileError::StaleClose)
        ));
        s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery)
            .unwrap();
        let preview = s.inspect(0).unwrap().unwrap();
        assert!(preview.original_path().ends_with("moved"));
        assert_eq!(preview.text(), "local");
    });
    worker.shutdown().unwrap();
}

#[test]
fn interrupted_discard_cannot_resurrect_the_older_version() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    let id = run(&worker, |s| {
        let id = s.open_disk("file").unwrap();
        s.replace(id, 0..4, "old").unwrap();
        id
    });
    wait_for_attempt(&worker, id);
    run(&worker, move |s| {
        s.replace(id, 0..3, "new").unwrap();
        s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery)
            .unwrap();
    });
    worker.shutdown().unwrap();
    let store = fs::read_dir(&dir.home)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    // Simulate exit between clearing the older bank and clearing the newest.
    let empty = fs::read(store.join("1a")).unwrap();
    fs::write(store.join("0a"), empty).unwrap();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let preview = s.inspect(0).unwrap().unwrap();
        assert_eq!(preview.text(), "new");
        s.discard(&preview).unwrap();
        assert!(s.inspect(0).unwrap().is_none());
    });
    worker.shutdown().unwrap();
}

#[cfg(unix)]
#[test]
fn recovery_requires_exact_private_modes_even_after_startup() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Fixture::new();
    fs::set_permissions(&dir.home, fs::Permissions::from_mode(0o1700)).unwrap();
    assert!(matches!(
        RecoveryWorker::start(&dir.project, &dir.home),
        Err(FileError::InvalidRecoveryHome)
    ));
    fs::set_permissions(&dir.home, fs::Permissions::from_mode(0o700)).unwrap();
    let mut worker = dir.worker();
    let store = fs::read_dir(&dir.home)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let bank = store.join("0a");
    fs::set_permissions(&bank, fs::Permissions::from_mode(0o700)).unwrap();
    let id = run(&worker, |s| {
        let id = s.open_disk("file").unwrap();
        s.replace(id, 0..4, "draft").unwrap();
        assert!(matches!(
            s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery),
            Err(FileError::InvalidJournal)
        ));
        assert!(s.file(id).unwrap().document().is_dirty());
        id
    });
    fs::set_permissions(&bank, fs::Permissions::from_mode(0o600)).unwrap();
    run(&worker, move |s| {
        s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery)
            .unwrap();
        assert_eq!(s.inspect(0).unwrap().unwrap().text(), "draft");
    });
    worker.shutdown().unwrap();
}

#[cfg(unix)]
#[test]
fn reject_public_home_and_symlink_ancestor() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let dir = Fixture::new();
    let alias = dir.root.join("alias");
    symlink(&dir.home, &alias).unwrap();
    assert!(RecoveryWorker::start(&dir.project, alias).is_err());
    fs::set_permissions(&dir.home, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(
        RecoveryWorker::start(&dir.project, &dir.home),
        Err(FileError::InvalidRecoveryHome)
    ));
    assert!(fs::read_dir(&dir.home).unwrap().next().is_none());
}

#[test]
fn replacing_the_root_blocks_save_on_close_but_keeps_recovery_available() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    let id = run(&worker, |s| {
        let id = s.open_disk("file").unwrap();
        s.replace(id, 0..4, "unsaved").unwrap();
        s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery)
            .unwrap();
        let preview = s.inspect(0).unwrap().unwrap();
        s.restore(&preview, "file").unwrap()
    });
    let old = dir.root.join("original");
    let held = dir.root.join("held");
    fs::rename(dir.project.join("file"), &held).unwrap();
    fs::rename(&dir.project, &old).unwrap();
    fs::create_dir(&dir.project).unwrap();
    fs::rename(&held, dir.project.join("file")).unwrap();
    run(&worker, move |s| {
        let save = s.request_close(id).unwrap();
        assert!(matches!(
            s.close(save, CloseChoice::SaveAndDiscardRecovery),
            Err(FileError::OutsideWorkspace)
        ));
        assert_eq!(s.active_tab(), Some(id));
        assert!(s.file(id).unwrap().document().is_dirty());
        s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery)
            .unwrap();
        assert_eq!(s.inspect(0).unwrap().unwrap().text(), "unsaved");
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"base");
}

#[cfg(unix)]
#[test]
fn redirected_or_lost_checkpoint_cannot_close_a_protected_draft() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        s.replace(id, 0..4, "draft").unwrap();
        s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery)
            .unwrap();
    });
    worker.shutdown().unwrap();
    let mut worker = dir.worker();
    let id = run(&worker, |s| {
        let preview = s.inspect(0).unwrap().unwrap();
        s.restore(&preview, "file").unwrap()
    });
    let bank = fs::read_dir(&dir.home)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("0a");
    let bytes = fs::read(&bank).unwrap();
    fs::write(&bank, b"vacant01").unwrap();
    run(&worker, move |s| {
        assert!(matches!(s.status(id).unwrap(), CheckpointState::Protected));
        assert!(matches!(
            s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery),
            Err(FileError::InvalidJournal)
        ));
        assert_eq!(s.file(id).unwrap().document().text(), "draft");
        assert!(matches!(s.status(id).unwrap(), CheckpointState::Failed(_)));
    });
    fs::write(bank, bytes).unwrap();
    run(&worker, move |s| {
        assert!(
            s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery)
                .unwrap()
        );
        assert_eq!(s.inspect(0).unwrap().unwrap().text(), "draft");
    });
    worker.shutdown().unwrap();
}
