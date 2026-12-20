use super::*;
use rustide_editor::agent::{Event, Frame, Provider, Request, TurnId};
use rustide_editor::workspace::{InterruptedPhase, RecoveryWorker};

fn log_path(dir: &Fixture) -> std::path::PathBuf {
    fs::read_dir(&dir.home)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("attempts")
}

#[test]
fn a_late_completion_and_approval_cannot_reach_a_restarted_attempt() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    struct Late {
        old: Option<TurnId>,
        calls: Arc<AtomicUsize>,
        current: Scripted<std::vec::IntoIter<Part>>,
    }
    impl Provider for Late {
        fn begin(&mut self, request: Request<'_>) {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.current.begin(request);
        }
        fn pull(&mut self) -> Option<Frame> {
            if let Some(turn) = self.old.take() {
                Some(Frame {
                    turn,
                    sequence: 0,
                    part: Part::Complete,
                })
            } else {
                self.current.pull()
            }
        }
    }
    let dir = Fixture::new();
    let mut worker = dir.worker();
    let (old, prompt, command) = run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        let review = propose(s, id, "never apply");
        finish(s, review);
        focus(s, review);
        let Invocation::Approval(prompt) =
            s.invoke(&review_item(s, Action::AcceptProposal)).unwrap()
        else {
            panic!()
        };
        let command = review_item(s, Action::AcceptProposal);
        s.interrupt_review(review).unwrap();
        assert_eq!(
            s.review_panel(review).unwrap().state,
            State::Failed(Failure::Interrupted)
        );
        assert!(s.review_panel(review).unwrap().diff.is_none());
        assert!(s.advance_review(review).is_err());
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
        (review, prompt, command)
    });
    worker.shutdown().unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let notices = s.interrupted_reviews().unwrap();
        assert_eq!(notices.len(), 1);
        let id = s.open_tab("file").unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let late = Late {
            old: Some(TurnId {
                run: old.run,
                number: 1,
            }),
            calls: calls.clone(),
            current: Scripted::new(vec![
                Part::ProposeEdit(Call {
                    id: 1,
                    document: id,
                    revision: 0,
                    range: 0..0,
                    bytes: 3,
                }),
                Part::Replacement("new".into()),
                Part::Complete,
                Part::Complete,
            ]),
        };
        let new = s
            .start_review(&s.tab(id).unwrap(), "fresh", late, Limits::default())
            .unwrap();
        assert!(s.advance_review(old).is_err());
        assert!(s.cancel_review(old).is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(matches!(s.advance_review(new), Ok(Event::Requested(_))));
        assert_eq!(s.advance_review(new).unwrap(), Event::Ignored);
        assert_eq!(s.review_panel(new).unwrap().state, State::Running);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(finish(s, new).diff.unwrap().after(), "new");
        focus(s, new);
        assert!(s.invoke(&command).is_err());
        assert!(prompt.confirm(s).is_err());
        assert_eq!(s.file(id).unwrap().document().undo_depth(), 0);
        assert_eq!(s.file(id).unwrap().document().text(), "base");
        s.acknowledge_interruption(&notices[0]).unwrap();
        let Invocation::Approval(fresh) =
            s.invoke(&review_item(s, Action::AcceptProposal)).unwrap()
        else {
            panic!()
        };
        fresh.confirm(s).unwrap();
        assert_eq!(s.file(id).unwrap().document().text(), "newbase");
        assert_eq!(s.file(id).unwrap().document().undo_depth(), 1);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(s.interrupted_reviews().unwrap().is_empty());
        s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery)
            .unwrap();
    });
    worker.shutdown().unwrap();
    let mut worker = dir.worker();
    run(&worker, |s| {
        assert!(s.interrupted_reviews().unwrap().is_empty());
        assert_eq!(s.inspect(0).unwrap().unwrap().text(), "newbase");
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"base");
}

#[test]
fn interruptions_are_bounded_and_only_explicit_acknowledgment_reclaims_space() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        for _ in 0..rustide_editor::workspace::RECOVERY_SLOTS {
            let review = s
                .start_review(
                    &s.tab(id).unwrap(),
                    "draft",
                    Scripted::new([Part::Interrupted]),
                    Limits::default(),
                )
                .unwrap();
            s.advance_review(review).unwrap();
            assert!(matches!(
                s.advance_review(review),
                Err(ReviewError::Agent(Failure::Interrupted))
            ));
        }
        let old = s.interrupted_reviews().unwrap();
        assert_eq!(old.len(), rustide_editor::workspace::RECOVERY_SLOTS);
        assert!(matches!(
            s.start_review(
                &s.tab(id).unwrap(),
                "full",
                Scripted::new([]),
                Limits::default()
            ),
            Err(ReviewError::File(FileError::ReviewLogFull))
        ));
        s.acknowledge_interruption(&old[1]).unwrap();
        let next = propose(s, id, "draft");
        assert!(s.acknowledge_interruption(&old[1]).is_err());
        assert_eq!(s.interrupted_reviews().unwrap().len(), old.len() - 1);
        s.replace(id, 0..0, "mine").unwrap();
        assert!(s.advance_review(next).is_err());
        let another = propose(s, id, "drop with tab");
        s.advance_review(another).unwrap();
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
        assert!(s.take_review_cleanup_error().is_none());
        let remaining = s.interrupted_reviews().unwrap();
        assert_eq!(remaining.len(), old.len() - 1);
        for notice in remaining {
            s.acknowledge_interruption(&notice).unwrap();
        }
    });
    worker.shutdown().unwrap();
}

#[test]
fn damaged_review_records_never_block_draft_recovery_or_authorize_a_run() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        let review = propose(s, id, "draft");
        s.interrupt_review(review).unwrap();
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();
    let path = log_path(&dir);
    let mut bytes = fs::read(&path).unwrap();
    bytes[0] ^= 1;
    fs::write(&path, &bytes).unwrap();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let records = s.interrupted_reviews().unwrap();
        assert_eq!(records.len(), 1);
        s.acknowledge_interruption(&records[0]).unwrap();
    });
    worker.shutdown().unwrap();
    let mut bytes = fs::read(&path).unwrap();
    let half = bytes.len() / 2;
    assert_eq!(bytes[..half], bytes[half..]);
    bytes[0] ^= 1;
    bytes[half] ^= 1;
    fs::write(&path, &bytes).unwrap();
    let mut worker = dir.worker();
    run(&worker, |s| {
        assert!(matches!(
            s.interrupted_reviews(),
            Err(FileError::InvalidJournal)
        ));
        let id = s.open_tab("file").unwrap();
        assert!(matches!(
            s.start_review(
                &s.tab(id).unwrap(),
                "refuse",
                Scripted::new([]),
                Limits::default()
            ),
            Err(ReviewError::File(FileError::InvalidJournal))
        ));
        assert_eq!(s.tab_review(id).unwrap(), None);
        s.replace(id, 0..0, "manual ").unwrap();
        s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery)
            .unwrap();
        assert_eq!(s.inspect(0).unwrap().unwrap().text(), "manual base");
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn a_short_second_copy_is_read_only_until_the_next_explicit_decision() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    let number = run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        let review = propose(s, id, "preview");
        finish(s, review);
        s.interrupt_review(review).unwrap();
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
        review.run.attempt_number().unwrap()
    });
    worker.shutdown().unwrap();
    let path = log_path(&dir);
    let full = fs::read(&path).unwrap();
    let half = full.len() / 2;
    for len in [0, half - 1, half, half + 1, full.len() - 1, full.len() + 1] {
        let mut bytes = full.clone();
        bytes.resize(len, 0);
        fs::write(&path, &bytes).unwrap();
        let mut worker = dir.worker();
        let result = run(&worker, |s| s.interrupted_reviews());
        worker.shutdown().unwrap();
        assert_eq!(fs::read(&path).unwrap(), bytes);
        if (half..full.len()).contains(&len) {
            let notices = result.unwrap();
            assert_eq!(notices.len(), 1);
            assert_eq!(notices[0].attempt_number(), number);
            assert_eq!(notices[0].phase(), InterruptedPhase::Reviewing);
        } else {
            assert!(matches!(result, Err(FileError::InvalidJournal)));
        }
    }
    fs::write(&path, &full[..half]).unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let notices = s.interrupted_reviews().unwrap();
        s.acknowledge_interruption(&notices[0]).unwrap();
        let id = s.open_tab("file").unwrap();
        let fresh = propose(s, id, "new");
        assert!(fresh.run.attempt_number().unwrap() > number);
        s.cancel_review(fresh).unwrap();
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();
    let repaired = fs::read(&path).unwrap();
    assert_eq!(repaired.len(), full.len());
    assert_eq!(repaired[..half], repaired[half..]);
}

#[test]
fn restart_selects_the_newer_copy_but_rejects_a_replaced_log() {
    let dir = Fixture::new();
    let leave_notice = || {
        let mut worker = dir.worker();
        run(&worker, |s| {
            let id = s.open_tab("file").unwrap();
            let review = propose(s, id, "draft");
            s.interrupt_review(review).unwrap();
            s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
                .unwrap();
        });
        worker.shutdown().unwrap();
        fs::read(log_path(&dir)).unwrap()
    };
    let previous = leave_notice();
    let current = leave_notice();
    let path = log_path(&dir);
    let half = current.len() / 2;
    for (first, last) in [(&current, &previous), (&previous, &current)] {
        fs::write(&path, [&first[..half], &last[half..]].concat()).unwrap();
        let mut worker = dir.worker();
        run(&worker, |s| {
            assert_eq!(s.interrupted_reviews().unwrap().len(), 2)
        });
        worker.shutdown().unwrap();
    }
    fs::rename(&path, path.with_extension("original")).unwrap();
    fs::write(&path, &current).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut worker = dir.worker();
    run(&worker, |s| {
        assert!(matches!(
            s.interrupted_reviews(),
            Err(FileError::InvalidJournal)
        ))
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(path).unwrap(), current);
}

#[cfg(unix)]
#[test]
fn a_missing_private_binding_stops_the_followup_before_it_is_sent() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Fixture::new();
    let mut worker = dir.worker();
    let review = run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        let review = propose(s, id, "draft");
        for _ in 0..4 {
            s.advance_review(review).unwrap();
        }
        assert!(matches!(s.advance_review(review), Ok(Event::Proposed(_))));
        review
    });
    let path = log_path(&dir);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    run(&worker, move |s| {
        assert!(matches!(
            s.advance_review(review),
            Err(ReviewError::File(FileError::InvalidJournal))
        ));
        let panel = s.review_panel(review).unwrap();
        assert_eq!(panel.turns, 1);
        assert_eq!(panel.state, State::Failed(Failure::Interrupted));
        assert!(panel.diff.is_none());
    });
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    run(&worker, move |s| {
        assert_eq!(s.interrupted_reviews().unwrap().len(), 1);
        assert!(s.advance_review(review).is_err());
        s.close(
            s.request_close(review.document).unwrap(),
            CloseChoice::Discard,
        )
        .unwrap();
    });
    worker.shutdown().unwrap();
}

#[cfg(unix)]
#[test]
fn losing_privacy_blocks_approval_and_surfaces_failed_cleanup() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Fixture::new();
    let mut worker = dir.worker();
    let (id, review, prompt) = run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        let review = propose(s, id, "draft");
        finish(s, review);
        focus(s, review);
        let Invocation::Approval(p) = s.invoke(&review_item(s, Action::AcceptProposal)).unwrap()
        else {
            panic!()
        };
        (id, review, p)
    });
    let path = log_path(&dir);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    run(&worker, move |s| {
        assert!(matches!(
            prompt.confirm(s),
            Err(ReviewError::File(FileError::InvalidJournal))
        ));
        s.cancel_review(review).unwrap();
        assert!(matches!(
            s.take_review_cleanup_error(),
            Some(FileError::InvalidJournal)
        ));
        assert_eq!(s.file(id).unwrap().document().undo_depth(), 0);
    });
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    run(&worker, move |s| {
        let notices = s.interrupted_reviews().unwrap();
        assert_eq!(notices.len(), 1);
        s.acknowledge_interruption(&notices[0]).unwrap();
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();
}

pub(super) fn start_child(files: &[(&str, &str)]) -> RecoveryWorker {
    let root = std::env::current_dir().unwrap();
    // A stray flag must never run against existing files or a real home.
    fs::create_dir(root.join("project")).unwrap();
    fs::create_dir(root.join("private")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(root.join("private"), fs::Permissions::from_mode(0o700)).unwrap();
    }
    for &(name, text) in files {
        use std::io::Write;
        fs::File::create_new(root.join("project").join(name))
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }
    RecoveryWorker::start(root.join("project"), root.join("private")).unwrap()
}

pub(super) fn exit_fixture(dir: &Fixture, flag: &str, test: &str) -> std::path::PathBuf {
    let root = dir.root.join("crash");
    fs::create_dir(&root).unwrap();
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .current_dir(&root)
        .args(["--exact", test])
        .env(flag, "1")
        .output()
        .unwrap();
    assert_eq!(child.status.code(), Some(29));
    root
}

#[test]
fn process_exit_leaves_only_inert_review_metadata() {
    const CHILD: &str = "RUSTIDE_REVIEW_EXIT_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let worker = start_child(&[("file", "private original"), ("stream", "private original")]);
        let _prompt = run(&worker, |s| {
            let other = s.open_tab("stream").unwrap();
            let running = propose(s, other, "partial replacement");
            for _ in 0..4 {
                s.advance_review(running).unwrap();
            }
            let id = s.open_tab("file").unwrap();
            let ready = propose(s, id, "sensitive replacement");
            finish(s, ready);
            focus(s, ready);
            assert!(s.interrupted_reviews().unwrap().is_empty());
            let Invocation::Approval(p) =
                s.invoke(&review_item(s, Action::AcceptProposal)).unwrap()
            else {
                panic!()
            };
            p
        });
        std::process::exit(29);
    }
    let dir = Fixture::new();
    let root = exit_fixture(
        &dir,
        CHILD,
        "restart::process_exit_leaves_only_inert_review_metadata",
    );
    let project = root.join("project");
    let home = root.join("private");
    let path = fs::read_dir(&home)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("attempts");
    let bytes = fs::read(&path).unwrap();
    assert!(bytes.len() <= 1024);
    for text in [
        "private original",
        "sensitive replacement",
        "partial replacement",
        "edit selection",
        "preview",
        "stream",
    ] {
        assert!(!bytes.windows(text.len()).any(|b| b == text.as_bytes()));
    }
    let mut worker = RecoveryWorker::start(&project, &home).unwrap();
    let old = run(&worker, |s| {
        assert!(s.active_tab().is_none());
        let mut records = s.interrupted_reviews().unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].phase(), InterruptedPhase::Running);
        let ready = records.pop().unwrap();
        assert_eq!(ready.phase(), InterruptedPhase::Reviewing);
        let id = s.open_tab("file").unwrap();
        assert!(ready.matches_file(s.file(id).unwrap().file_id()));
        assert_eq!(ready.revision(), 0);
        assert_eq!(s.tab_review(id).unwrap(), None);
        assert_eq!(s.file(id).unwrap().document().undo_depth(), 0);
        assert_eq!(
            review_item(s, Action::AcceptProposal).disabled(),
            Some(Disabled::NoReview)
        );
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
        s.acknowledge_interruption(&records[0]).unwrap();
        assert!(s.acknowledge_interruption(&records[0]).is_err());
        ready
    });
    worker.shutdown().unwrap();
    let mut worker = RecoveryWorker::start(&project, &home).unwrap();
    run(&worker, move |s| {
        assert!(s.acknowledge_interruption(&old).is_err());
        let records = s.interrupted_reviews().unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].attempt_number(), old.attempt_number());
        let id = s.open_tab("file").unwrap();
        let next = propose(s, id, "a separate request");
        assert!(next.run.attempt_number().unwrap() > old.attempt_number());
        s.acknowledge_interruption(&records[0]).unwrap();
        assert_eq!(s.tab_review(id).unwrap(), Some(next));
        s.cancel_review(next).unwrap();
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(project.join("file")).unwrap(), b"private original");
    assert_eq!(
        fs::read(project.join("stream")).unwrap(),
        b"private original"
    );
    assert_eq!(fs::read(path).unwrap().len(), bytes.len());
}
