//! A test parent kills a host during setup cleanup or on either side of
//! edit approval. Only setup needs a sibling tied to the host's lifetime.
use super::*;
use rustide_editor::workspace::controls::{
    Action, ApprovalPrompt, CommandItem, Disabled, Invocation, Menu, Platform,
};
use rustide_editor::workspace::{CheckpointState, InterruptedPhase, RecoveryWorker};
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::process::{Command, Stdio};

const ROLE: &str = "RUSTIDE_SETUP_LOSS_FIXTURE";
const TEST: &str =
    "http::setup::loss::host_loss_around_card_publication_requires_an_explicit_retry";

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Boundary {
    BeforePublication = b'A',
    Published = b'P',
    Approval = b'C',
    Accepted = b'E',
}

fn accept_command(s: &Session) -> CommandItem {
    s.controls(Platform::Windows)
        .unwrap()
        .menu(Menu::Review)
        .find(|item| item.action() == Action::AcceptProposal)
        .unwrap()
        .clone()
}

fn focused_prompt(s: &mut Session, id: ReviewId) -> ApprovalPrompt {
    let panel = s.review_panel(id).unwrap();
    assert_eq!(panel.state, State::Reviewing);
    let diff = panel.diff.as_ref().unwrap();
    assert_eq!(diff.range(), 8..23);
    assert_eq!(diff.revision(), 0);
    assert_eq!(diff.before(), "service_started");
    assert_eq!(diff.after(), "service_healthy");
    s.focus_review(panel.focus_target()).unwrap();
    let Invocation::Approval(prompt) = s.invoke(&accept_command(s)).unwrap() else {
        panic!("missing approval prompt");
    };
    assert_eq!(prompt.review(), id);
    assert_eq!(prompt.proposal(), diff.id());
    prompt
}

fn unapproved_edit(s: &mut Session, id: ReviewId) -> ApprovalPrompt {
    let proposal = await_proposal(s, id);
    assert_eq!(accept_command(s).disabled(), Some(Disabled::FocusReview));
    assert!(matches!(
        s.accept_review(&current(s), id, proposal),
        Err(ReviewError::Stale)
    ));
    let prompt = focused_prompt(s, id);
    assert_eq!(prompt.proposal(), proposal);
    let doc = s.file(id.document).unwrap().document();
    assert_eq!(doc.text(), TEXT);
    assert_eq!(doc.undo_depth(), 0);
    prompt
}

fn hold_for_kill(mut input: impl Read) {
    // The parent ends the process without unwinding or acknowledgment.
    io::stderr().write_all(b"R").unwrap();
    assert_eq!(input.read(&mut [0]).unwrap(), 0);
}

// Only the original two attempt numbers cross the process boundary.
fn hold_edit(input: impl Read, prior: ReviewId, id: ReviewId) {
    let mut out = io::stdout().lock();
    out.write_all(&[0]).unwrap();
    for review in [prior, id] {
        out.write_all(&review.run.attempt_number().unwrap().to_le_bytes())
            .unwrap();
    }
    out.flush().unwrap();
    drop(out);
    hold_for_kill(input);
}

fn host() {
    let mut input = io::stdin();
    let mut signal = [0];
    input.read_exact(&mut signal).unwrap();
    let boundary = match signal[0] {
        b'A' => Boundary::BeforePublication,
        b'P' => Boundary::Published,
        b'C' => Boundary::Approval,
        b'E' => Boundary::Accepted,
        _ => panic!("unknown host loss boundary"),
    };

    // A stray environment flag must never attach to an existing workspace.
    let root = std::env::current_dir().unwrap();
    let project = root.join("project");
    let home = root.join("private");
    fs::create_dir(&project).unwrap();
    fs::create_dir(&home).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
    }
    fs::File::create_new(project.join("file"))
        .unwrap()
        .write_all(TEXT.as_bytes())
        .unwrap();
    let worker = RecoveryWorker::start(&project, &home).unwrap();
    let mut client = Client::new(Ok(()));
    let options = client.options();
    let (task, prior, id) = run(&worker, move |s| {
        open(s);
        let mut plan = s.plan().unwrap();
        let task = plan.create("local task", "change").unwrap();
        s.save_plan(&mut plan).unwrap();
        // Give this card real saved history that must survive the crash.
        let mut first = Client::new(Ok(()));
        let focus = plan.focus_card(task).unwrap();
        let prior = s
            .prepare_card_response(&plan, focus, &current(s), first.options())
            .unwrap()
            .confirm(s, Some(&plan))
            .unwrap();
        let _pending = first.sent.try_recv().unwrap();
        s.cancel_review(prior).unwrap();
        first.closed.try_recv().unwrap();
        s.save_plan(&mut plan).unwrap();
        let focus = plan.focus_card(task).unwrap();
        let id = s
            .prepare_card_response(&plan, focus, &current(s), options)
            .unwrap()
            .confirm(s, Some(&plan))
            .unwrap();
        (task, prior, id)
    });

    if matches!(boundary, Boundary::Approval | Boundary::Accepted) {
        deliver_edit(client.sent.try_recv().unwrap());
        client.closed.try_recv().unwrap();
        let pending = run(&worker, move |s| {
            let prompt = unapproved_edit(s, id);
            assert_eq!(s.review_panel(id).unwrap().task, Some(task));
            let plan = s.plan().unwrap();
            let reviews = s.card_reviews(&plan, task).unwrap();
            assert_eq!(reviews.len(), 1);
            assert_eq!(reviews[0].state, State::Reviewing);
            assert!(!reviews[0].published);
            assert_eq!(plan.task(task).unwrap().attempts().len(), 1);
            assert!(s.interrupted_reviews().unwrap().is_empty());
            prompt
        });
        if boundary == Boundary::Approval {
            hold_edit(input, prior, id);
            assert_eq!(pending.review(), id);
            return;
        }
        run(&worker, move |s| {
            pending.confirm(s).unwrap();
            let doc = s.file(id.document).unwrap().document();
            assert_eq!(doc.text(), "private service_healthy other");
            assert!(doc.is_dirty());
            assert_eq!(doc.undo_depth(), 1);
            assert!(matches!(
                s.status(id.document),
                Ok(CheckpointState::Protected)
            ));
            assert!(s.take_review_cleanup_error().is_none());
            assert!(s.interrupted_reviews().unwrap().is_empty());
            let plan = s.plan().unwrap();
            let reviews = s.card_reviews(&plan, task).unwrap();
            assert_eq!(reviews.len(), 1);
            assert_eq!(reviews[0].id, id);
            assert_eq!(reviews[0].state, State::Accepted);
            assert!(!reviews[0].published);
            assert_eq!(plan.task(task).unwrap().attempts().len(), 1);
            // Test-only crash barrier inside this command. No timer, plan
            // publication or orderly shutdown can rescue missing records.
            hold_edit(input, prior, id);
        });
        return;
    }

    let mut pool = Supervisor::default();
    let ticket = pool.enqueue(client.sent.try_recv().unwrap()).unwrap();
    assert!(pool.start_next().unwrap() == ticket);
    // Arm the single worker only after admission. The test parent relays
    // its readiness byte and retains both process handles.
    io::stdout().write_all(&[0]).unwrap();
    io::stdout().flush().unwrap();
    input.read_exact(&mut signal).unwrap();
    assert_eq!(signal, *b"R");
    assert!(pool.ready(&ticket));
    pool.shutdown();
    client.closed.try_recv().unwrap();
    assert_eq!(pool.status(&ticket), Some(Status::Stopping));
    assert_eq!(pool.running(), 1);
    run(&worker, move |s| {
        assert!(matches!(
            s.poll_response(id),
            Err(ReviewError::Agent(Failure::Interrupted))
        ));
        let mut plan = s.plan().unwrap();
        let reviews = s.card_reviews(&plan, task).unwrap();
        assert_eq!(reviews.len(), 1);
        assert_eq!(reviews[0].state, State::Failed(Failure::Interrupted));
        assert!(!reviews[0].published);
        assert_eq!(plan.task(task).unwrap().attempts().len(), 1);
        if boundary == Boundary::Published {
            s.save_plan(&mut plan).unwrap();
            assert_eq!(plan.task(task).unwrap().attempts().len(), 2);
            assert!(s.card_reviews(&plan, task).unwrap()[0].published);
        }
        let notices = s.interrupted_reviews().unwrap();
        assert_eq!(notices.len(), 1);
        assert_eq!(Some(notices[0].attempt_number()), id.run.attempt_number());
    });

    // Deliberately hold both the journal lock and the worker slot.
    hold_for_kill(input);
}

fn lose_host(root: &Path, boundary: Boundary) -> Option<(u64, u64)> {
    let exe = std::env::current_exe().unwrap();
    let child = |role: &str| {
        let mut cmd = Command::new(&exe);
        cmd.env_clear()
            .env(ROLE, role)
            .args(["--exact", TEST, "--nocapture"])
            .stderr(Stdio::piped());
        cmd
    };
    let mut process = child("host")
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut signal = process.stdin.take().unwrap();
    let lifetime = process.stdout.take().unwrap();
    let mut host = Helper::watch(process);
    if matches!(boundary, Boundary::Approval | Boundary::Accepted) {
        signal.write_all(&[boundary as u8]).unwrap();
        assert!(host.ready() && host.running());
        assert!(!host.finish(true));
        let mut output = after_banner(io::BufReader::new(lifetime));
        let mut prior = [0; 8];
        let mut current = [0; 8];
        output.read_exact(&mut prior).unwrap();
        output.read_exact(&mut current).unwrap();
        assert_eq!(output.read(&mut [0]).unwrap(), 0);
        return Some((u64::from_le_bytes(prior), u64::from_le_bytes(current)));
    }
    let mut setup = Helper::watch(
        child("worker")
            .current_dir(exe.parent().unwrap())
            .stdin(lifetime)
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    signal.write_all(&[boundary as u8]).unwrap();
    assert!(setup.ready());
    signal.write_all(b"R").unwrap();
    assert!(host.ready() && host.running() && setup.running());
    assert!(!host.finish(true));
    // No release from the parent. Losing the host writer must produce
    // EOF and a clean setup exit, with no duplicate protocol bytes.
    assert!(setup.finish(false));
    None
}

// Ignore a bounded test-harness banner before the NUL marker.
fn after_banner(mut pipe: impl BufRead) -> impl Read {
    let mut banner = Vec::new();
    pipe.by_ref().take(4096).read_until(0, &mut banner).unwrap();
    assert_eq!(banner.last(), Some(&0));
    pipe
}

#[test]
fn host_loss_around_card_publication_requires_an_explicit_retry() {
    match std::env::var(ROLE).as_deref() {
        Ok("host") => return host(),
        Ok("worker") => {
            let mut lifetime = after_banner(io::stdin().lock());
            io::stderr().write_all(b"R").unwrap();
            assert_eq!(lifetime.read(&mut [0]).unwrap(), 0);
            return;
        }
        _ => {}
    }
    verify_recovery(Boundary::BeforePublication);
    verify_recovery(Boundary::Published);
}

#[test]
fn host_loss_with_a_focused_edit_approval_never_restores_the_decision() {
    verify_recovery(Boundary::Approval);
}

#[test]
fn host_loss_after_acceptance_preserves_the_draft_and_unpublished_outcome_separately() {
    verify_recovery(Boundary::Accepted);
}

fn verify_recovery(boundary: Boundary) {
    let dir = Fixture::new();
    let root = dir.root.join("loss");
    fs::create_dir(&root).unwrap();
    let expected_attempts = lose_host(&root, boundary);
    let published = boundary == Boundary::Published;
    let pending = match boundary {
        Boundary::BeforePublication => Some(Outcome::Interrupted),
        Boundary::Accepted => Some(Outcome::Accepted),
        Boundary::Published | Boundary::Approval => None,
    };
    let phase = match boundary {
        Boundary::BeforePublication | Boundary::Published => Some(InterruptedPhase::Running),
        Boundary::Approval => Some(InterruptedPhase::Reviewing),
        Boundary::Accepted => None,
    };
    let project = root.join("project");
    let file = project.join("file");
    let home = root.join("private");
    assert_eq!(fs::read(&file).unwrap(), TEXT.as_bytes());
    let store = fs::read_dir(&home).unwrap().next().unwrap().unwrap().path();
    let log = fs::read(store.join("attempts")).unwrap();
    assert!(log.len() <= 1024);
    let outcomes = match fs::read(store.join("outcomes")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound && pending.is_none() => Vec::new(),
        result => result.unwrap(),
    };
    assert!(outcomes.len() <= 6600);
    for record in [log, outcomes] {
        for text in ["service_started", "service_healthy", "local task"] {
            assert!(
                !record
                    .windows(text.len())
                    .any(|part| part == text.as_bytes())
            );
        }
    }
    let mut worker = RecoveryWorker::start(&project, &home).unwrap();
    let (old, old_outcome, prior, lost) = run(&worker, move |s| {
        assert!(s.active_tab().is_none() && s.step_responses().is_none());
        let draft = usize::from(boundary == Boundary::Accepted);
        if draft == 1 {
            let preview = s.inspect(0).unwrap().unwrap();
            assert_eq!(preview.saved_text(), TEXT);
            assert_eq!(preview.text(), "private service_healthy other");
            assert!(!preview.has_damage());
        }
        for slot in draft..RECOVERY_SLOTS {
            assert!(s.inspect(slot).unwrap().is_none());
        }
        let mut records = s.interrupted_reviews().unwrap();
        // Confirmed acceptance retires the notice only after protection.
        assert_eq!(records.len(), usize::from(phase.is_some()));
        let notice = records.pop();
        assert_eq!(notice.as_ref().map(|n| n.phase()), phase);
        let plan = s.plan().unwrap();
        assert_eq!(plan.tasks().len(), 1);
        let task = &plan.tasks()[0];
        assert!(s.card_reviews(&plan, task.id()).unwrap().is_empty());
        assert_eq!(task.attempts().len(), 1 + usize::from(published));
        let prior = task.attempts()[0].number();
        let lost = if let Some((first, number)) = expected_attempts {
            assert_eq!(prior, first);
            number
        } else {
            notice.as_ref().unwrap().attempt_number()
        };
        if let Some(n) = &notice {
            assert_eq!(n.revision(), 0);
            assert_eq!(n.attempt_number(), lost);
        }
        if published {
            assert_eq!(task.attempts()[1].outcome(), Outcome::Interrupted);
            assert_eq!(task.attempts()[1].number(), lost);
        }
        assert_eq!(task.attempts()[0].outcome(), Outcome::Cancelled);
        assert!(prior < lost);
        let mut outcomes = s.recovered_outcomes().unwrap();
        assert_eq!(outcomes.len(), usize::from(pending.is_some()));
        let preview = outcomes.pop();
        if let Some(row) = &preview {
            assert_eq!(row.task(), task.id());
            assert_eq!(row.number(), lost);
            assert_eq!(row.revision(), 0);
            assert_eq!(Some(row.outcome()), pending);
        }
        (notice, preview, prior, lost)
    });
    // Inspection consumes neither the notice nor the unpublished outcome.
    worker.shutdown().unwrap();
    let mut worker = RecoveryWorker::start(&project, &home).unwrap();
    let accepted = run(&worker, move |s| {
        assert!(s.active_tab().is_none() && s.step_responses().is_none());
        if let Some(n) = &old {
            assert!(matches!(
                s.acknowledge_interruption(n),
                Err(FileError::StaleRecovery)
            ));
        }
        if let Some(stale) = &old_outcome {
            let mut working = s.plan().unwrap();
            let task = working.tasks()[0].id();
            assert!(s.publish_recovered_outcome(&working, stale).is_err());
            assert!(s.discard_recovered_outcome(stale).is_err());
            let mut rows = s.recovered_outcomes().unwrap();
            assert_eq!(rows.len(), 1);
            let row = rows.pop().unwrap();
            assert_eq!(row.task(), task);
            assert_eq!(row.number(), lost);
            assert_eq!(Some(row.outcome()), pending);
            assert_eq!(s.plan().unwrap().task(task).unwrap().attempts().len(), 1);
            // Recover only the chosen outcome, preserving unrelated working edits.
            working
                .task_mut(task)
                .unwrap()
                .rename("unsaved rename")
                .unwrap();
            s.publish_recovered_outcome(&working, &row).unwrap();
            assert_eq!(working.task(task).unwrap().title(), "unsaved rename");
            let saved = s.plan().unwrap();
            let card = saved.task(task).unwrap();
            assert_eq!(card.title(), "local task");
            assert_eq!(card.attempts().len(), 2);
            assert_eq!(card.attempts()[1].number(), lost);
            assert_eq!(card.attempts()[1].revision(), 0);
            assert_eq!(Some(card.attempts()[1].outcome()), pending);
            assert!(s.publish_recovered_outcome(&saved, &row).is_err());
            assert!(s.discard_recovered_outcome(&row).is_err());
            assert!(s.save_plan(&mut working).is_err());
            assert!(s.active_tab().is_none() && s.step_responses().is_none());
            assert!(s.card_reviews(&saved, task).unwrap().is_empty());
        }
        assert!(s.recovered_outcomes().unwrap().is_empty());
        let records = s.interrupted_reviews().unwrap();
        assert_eq!(records.len(), usize::from(old.is_some()));
        if boundary == Boundary::Accepted {
            let draft = s.inspect(0).unwrap().unwrap();
            let restored = s.restore(&draft, "file").unwrap();
            let document = s.file(restored).unwrap().document();
            assert_eq!(document.text(), "private service_healthy other");
            assert!(document.is_dirty());
            assert_eq!(document.undo_depth(), 1);
            assert!(matches!(s.status(restored), Ok(CheckpointState::Protected)));
            assert!(s.tab_review(restored).unwrap().is_none());
            assert_eq!(accept_command(s).disabled(), Some(Disabled::NoReview));
            assert!(s.undo(restored).unwrap());
            assert_eq!(s.file(restored).unwrap().document().text(), TEXT);
            assert!(s.request_close(restored).unwrap().has_recovery());
            close(s);
            assert!(s.inspect(0).unwrap().is_none());
        }
        open(s);
        let doc = current(s).id();
        assert!(s.tab_review(doc).unwrap().is_none());
        assert_eq!(accept_command(s).disabled(), Some(Disabled::NoReview));
        assert_eq!(s.file(doc).unwrap().document().text(), TEXT);
        assert_eq!(s.file(doc).unwrap().document().undo_depth(), 0);
        assert!(matches!(s.status(doc), Ok(CheckpointState::Clean)));
        if let Some(notice) = records.first() {
            assert_eq!(notice.attempt_number(), lost);
            assert_eq!(Some(notice.phase()), phase);
            assert_eq!(notice.revision(), 0);
            assert!(notice.matches_file(s.file(doc).unwrap().file_id()));
            s.acknowledge_interruption(notice).unwrap();
            assert!(s.acknowledge_interruption(notice).is_err());
        }
        assert!(s.interrupted_reviews().unwrap().is_empty() && s.step_responses().is_none());

        let mut fresh = Client::new(Ok(()));
        let mut plan = s.plan().unwrap();
        let task = plan.tasks()[0].id();
        let focus = plan.focus_card(task).unwrap();
        let prompt = s
            .prepare_card_response(&plan, focus, &current(s), fresh.options())
            .unwrap();
        assert!(fresh.sent.try_recv().is_err());
        let retry = prompt.confirm(s, Some(&plan)).unwrap();
        assert!(retry.run.attempt_number().unwrap() > lost);
        deliver_edit(fresh.sent.try_recv().unwrap());
        fresh.closed.try_recv().unwrap();
        let stale = unapproved_edit(s, retry);
        s.leave_review();
        let approval = focused_prompt(s, retry);
        assert!(matches!(
            stale.confirm(s),
            Err(ReviewError::File(FileError::StaleView))
        ));
        assert_eq!(s.review_panel(retry).unwrap().state, State::Reviewing);
        assert_eq!(s.file(doc).unwrap().document().text(), TEXT);
        assert_eq!(s.file(doc).unwrap().document().undo_depth(), 0);
        let proposal = approval.proposal();
        approval.confirm(s).unwrap();
        assert!(s.accept_review(&current(s), retry, proposal).is_err());
        assert_eq!(
            s.file(doc).unwrap().document().text(),
            "private service_healthy other"
        );
        assert_eq!(s.file(doc).unwrap().document().undo_depth(), 1);
        assert!(s.undo(doc).unwrap());
        assert_eq!(s.file(doc).unwrap().document().text(), TEXT);
        assert!(fresh.sent.try_recv().is_err() && fresh.closed.try_recv().is_err());
        s.save_plan(&mut plan).unwrap();
        close(s);
        retry.run.attempt_number().unwrap()
    });
    worker.shutdown().unwrap();
    let mut worker = RecoveryWorker::start(&project, &home).unwrap();
    run(&worker, move |s| {
        assert!(s.active_tab().is_none() && s.recovered_outcomes().unwrap().is_empty());
        assert!(s.interrupted_reviews().unwrap().is_empty() && s.step_responses().is_none());
        let plan = s.plan().unwrap();
        assert_eq!(plan.tasks()[0].title(), "local task");
        assert!(
            s.card_reviews(&plan, plan.tasks()[0].id())
                .unwrap()
                .is_empty()
        );
        let attempts = plan.tasks()[0].attempts();
        let recovered = pending.or(published.then_some(Outcome::Interrupted));
        assert_eq!(attempts.len(), 2 + usize::from(recovered.is_some()));
        assert_eq!(attempts[0].number(), prior);
        assert_eq!(attempts[0].outcome(), Outcome::Cancelled);
        if let Some(expected) = recovered {
            assert_eq!(attempts[1].outcome(), expected);
            assert_eq!(attempts[1].number(), lost);
        }
        let last = attempts.last().unwrap();
        assert_eq!(last.number(), accepted);
        assert_eq!(last.outcome(), Outcome::Accepted);
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(&file).unwrap(), TEXT.as_bytes());
}
