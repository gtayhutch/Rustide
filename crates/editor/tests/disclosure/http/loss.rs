//! A test parent can reap both siblings after forcibly terminating the host.
//! A private pipe ties the synthetic setup worker's lifetime to that host.
use super::*;
use rustide_editor::workspace::{InterruptedPhase, RecoveryWorker};
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::process::{Command, Stdio};

const ROLE: &str = "RUSTIDE_SETUP_LOSS_FIXTURE";
const TEST: &str =
    "http::setup::loss::host_loss_around_card_publication_requires_an_explicit_retry";

fn host() {
    let mut input = io::stdin().lock();
    let mut signal = [0];
    input.read_exact(&mut signal).unwrap();
    let publish = match signal[0] {
        b'A' => false,
        b'P' => true,
        _ => panic!("unknown publication boundary"),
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
    let (task, id) = run(&worker, move |s| {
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
        (task, id)
    });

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
        if publish {
            s.save_plan(&mut plan).unwrap();
            assert_eq!(plan.task(task).unwrap().attempts().len(), 2);
            assert!(s.card_reviews(&plan, task).unwrap()[0].published);
        }
        let notices = s.interrupted_reviews().unwrap();
        assert_eq!(notices.len(), 1);
        assert_eq!(Some(notices[0].attempt_number()), id.run.attempt_number());
    });

    // Deliberately hold both the journal lock and the worker slot. Only
    // the test parent ends the process, without unwinding or acknowledgment.
    io::stderr().write_all(b"R").unwrap();
    assert_eq!(input.read(&mut [0]).unwrap(), 0);
}

fn lose_host(root: &Path, publish: bool) {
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
    let mut setup = Helper::watch(
        child("worker")
            .current_dir(exe.parent().unwrap())
            .stdin(lifetime)
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    signal.write_all(if publish { b"P" } else { b"A" }).unwrap();
    assert!(setup.ready());
    signal.write_all(b"R").unwrap();
    assert!(host.ready() && host.running() && setup.running());
    assert!(!host.finish(true));
    // No release from the parent. Losing the host writer must produce
    // EOF and a clean setup exit, with no duplicate protocol bytes.
    assert!(setup.finish(false));
}

#[test]
fn host_loss_around_card_publication_requires_an_explicit_retry() {
    match std::env::var(ROLE).as_deref() {
        Ok("host") => return host(),
        Ok("worker") => {
            // Ignore a bounded test-harness banner before the NUL marker.
            let mut lifetime = io::stdin().lock().take(4096);
            let mut banner = Vec::new();
            lifetime.read_until(0, &mut banner).unwrap();
            assert_eq!(banner.last(), Some(&0));
            assert!(lifetime.limit() > 0);
            io::stderr().write_all(b"R").unwrap();
            assert_eq!(lifetime.read(&mut [0]).unwrap(), 0);
            return;
        }
        _ => {}
    }
    verify_recovery(false);
    verify_recovery(true);
}

fn verify_recovery(publish: bool) {
    let dir = Fixture::new();
    let root = dir.root.join("loss");
    fs::create_dir(&root).unwrap();
    lose_host(&root, publish);
    let project = root.join("project");
    let file = project.join("file");
    let home = root.join("private");
    assert_eq!(fs::read(&file).unwrap(), TEXT.as_bytes());
    let mut worker = RecoveryWorker::start(&project, &home).unwrap();
    let (old, prior) = run(&worker, move |s| {
        assert!(s.active_tab().is_none() && s.step_responses().is_none());
        let mut records = s.interrupted_reviews().unwrap();
        assert_eq!(records.len(), 1);
        let notice = records.pop().unwrap();
        assert_eq!(notice.phase(), InterruptedPhase::Running);
        assert_eq!(notice.revision(), 0);
        let plan = s.plan().unwrap();
        assert_eq!(plan.tasks().len(), 1);
        let task = &plan.tasks()[0];
        assert!(s.card_reviews(&plan, task.id()).unwrap().is_empty());
        assert_eq!(task.attempts().len(), 1 + usize::from(publish));
        if publish {
            assert_eq!(task.attempts()[1].outcome(), Outcome::Interrupted);
            assert_eq!(task.attempts()[1].number(), notice.attempt_number());
        }
        assert_eq!(task.attempts()[0].outcome(), Outcome::Cancelled);
        assert!(task.attempts()[0].number() < notice.attempt_number());
        (notice, task.attempts()[0].number())
    });
    // Inspecting the notice does not consume it.
    let interrupted = old.attempt_number();
    worker.shutdown().unwrap();
    let mut worker = RecoveryWorker::start(&project, &home).unwrap();
    let accepted = run(&worker, move |s| {
        assert!(s.active_tab().is_none() && s.step_responses().is_none());
        assert!(matches!(
            s.acknowledge_interruption(&old),
            Err(FileError::StaleRecovery)
        ));
        let records = s.interrupted_reviews().unwrap();
        assert_eq!(records.len(), 1);
        let notice = &records[0];
        assert_eq!(notice.attempt_number(), old.attempt_number());
        open(s);
        let doc = current(s).id();
        assert!(notice.matches_file(s.file(doc).unwrap().file_id()));
        assert!(s.tab_review(doc).unwrap().is_none());
        assert_eq!(s.file(doc).unwrap().document().undo_depth(), 0);
        s.acknowledge_interruption(notice).unwrap();
        assert!(s.acknowledge_interruption(notice).is_err());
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
        assert!(retry.run.attempt_number().unwrap() > notice.attempt_number());
        deliver_edit(fresh.sent.try_recv().unwrap());
        fresh.closed.try_recv().unwrap();
        approve_and_undo(s, retry);
        assert!(fresh.sent.try_recv().is_err() && fresh.closed.try_recv().is_err());
        s.save_plan(&mut plan).unwrap();
        close(s);
        retry.run.attempt_number().unwrap()
    });
    worker.shutdown().unwrap();
    let mut worker = RecoveryWorker::start(&project, &home).unwrap();
    run(&worker, move |s| {
        assert!(s.interrupted_reviews().unwrap().is_empty() && s.step_responses().is_none());
        let plan = s.plan().unwrap();
        let attempts = plan.tasks()[0].attempts();
        assert_eq!(attempts.len(), 2 + usize::from(publish));
        assert_eq!(attempts[0].number(), prior);
        assert_eq!(attempts[0].outcome(), Outcome::Cancelled);
        if publish {
            assert_eq!(attempts[1].outcome(), Outcome::Interrupted);
            assert_eq!(attempts[1].number(), interrupted);
        }
        let last = attempts.last().unwrap();
        assert_eq!(last.number(), accepted);
        assert_eq!(last.outcome(), Outcome::Accepted);
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(&file).unwrap(), TEXT.as_bytes());
}
