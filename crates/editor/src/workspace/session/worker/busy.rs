//! Exercise a bounded validation turn with four dirty tabs.
mod admission;
mod blocked;
mod ordinary;
mod profile;
use super::{
    FileError, RECOVERY_SLOTS, RecoveryWorker, Session, State, overlap, workspace_fixture,
};
use crate::DocumentId;
use crate::workspace::recovery::probe::{Phase, TIMEOUT, arm, slow_second_read};
use crate::workspace::{CheckpointState, CloseChoice, MAX_FILE_BYTES, SearchResults, SearchTicket};
use admission::Host;
use std::fs;
use std::path::Path;
use std::sync::mpsc::{Receiver, sync_channel};
use std::time::{Duration, Instant};

const NEEDLE: &str = "unique-tail";
// Avoid multiplying the 16 MiB fixtures when libtest runs in parallel.
static EXCLUSIVE: std::sync::Mutex<()> = std::sync::Mutex::new(());
type Admission = Result<Receiver<Result<overlap::Selection, FileError>>, FileError>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Case {
    Navigate,
    Idle,
    Edit,
    DuringEdit,
    Close,
    Full,
    Late,
    Backlog,
    Stop,
    Slow,
    SlowBacklog,
}

fn original(slot: usize) -> String {
    if slot == 0 {
        "x".repeat(MAX_FILE_BYTES - NEEDLE.len()) + NEEDLE
    } else {
        "y".repeat(1024 * 1024)
    }
}

fn prime(s: &mut Session) -> ([DocumentId; RECOVERY_SLOTS], SearchResults, SearchTicket) {
    let ids = std::array::from_fn(|slot| {
        let id = s.open_tab(slot.to_string()).unwrap();
        for mark in ["1", "2"] {
            s.replace(id, 0..1, mark).unwrap();
            s.service(s.due().unwrap());
            assert!(matches!(s.status(id).unwrap(), CheckpointState::Protected));
        }
        id
    });
    for id in ids {
        s.replace(id, 0..1, "3").unwrap();
    }
    s.select_tab(ids[0]).unwrap();
    let ticket = s.search_workspace(NEEDLE).unwrap();
    let until = Instant::now() + TIMEOUT;
    loop {
        if let Some(results) = ticket.try_take().unwrap() {
            assert_eq!(results.page().unwrap().hits.len(), 1);
            return (ids, results, ticket);
        }
        assert!(Instant::now() < until);
        std::thread::yield_now();
    }
}

fn expire(s: &mut Session) -> Instant {
    let due = Instant::now();
    for item in &mut s.open {
        if matches!(item.state, State::Pending { .. }) {
            item.state = State::Pending { first: due, due };
        }
    }
    due
}

fn run(case: Case, parallel: bool) {
    let _exclusive = EXCLUSIVE.lock().unwrap_or_else(|e| e.into_inner());
    let (root, project, home) = workspace_fixture(&format!("busy-{case:?}-{parallel}"));
    for slot in 0..RECOVERY_SLOTS {
        fs::write(project.join(slot.to_string()), original(slot)).unwrap();
    }
    let mut worker = RecoveryWorker::start(&project, &home).unwrap();
    let (ready, state) = sync_channel(1);
    let (event, events) = sync_channel(3);
    let (resume, wait) = sync_channel(1);
    let (port, inbox) = overlap::channel();
    let (begin, go) = sync_channel(1);
    let (began, deadline) = sync_channel(1);
    let slow = matches!(case, Case::Slow | Case::SlowBacklog);
    let (delay, delayed) = sync_channel(1);
    let setup = worker
        .submit(move |s| {
            let (ids, results, _) = prime(s);
            ready.try_send((ids, results)).unwrap();
            go.recv_timeout(TIMEOUT).unwrap();
            arm(Phase::Validate(1), event, wait);
            if slow {
                slow_second_read(delay);
            }
            let due = expire(s);
            began.try_send(due).unwrap();
            parallel.then(|| inbox.service(s).unwrap())
        })
        .unwrap();
    let (ids, results) = state.recv_timeout(TIMEOUT).unwrap();
    let id = ids[0];
    let host = Host::new(&mut worker);
    let mut prior = Vec::new();
    if matches!(case, Case::Backlog | Case::SlowBacklog) {
        prior = host.backlog(id, case == Case::Backlog);
    }
    let stop = (case == Case::Stop).then(|| host.stop());
    begin.try_send(()).unwrap();
    let due = deadline.recv_timeout(TIMEOUT).unwrap();
    let paused = events.recv_timeout(TIMEOUT).unwrap();
    if parallel {
        host.offer(port);
    }
    let (editing, started) = sync_channel(1);
    let (complete, finish) = sync_channel(1);
    match case {
        Case::Edit | Case::DuringEdit => prior.push(
            host.submit(move |s| {
                assert!(matches!(s.status(id).unwrap(), CheckpointState::Protected));
                if case == Case::DuringEdit {
                    editing.try_send(s.tab(id).unwrap().view()).unwrap();
                    finish.recv_timeout(TIMEOUT).unwrap();
                }
                s.replace(id, 0..1, "4").unwrap();
                // Expire the replacement without waiting for another idle period.
                let now = Instant::now();
                s.open[0].state = State::Pending {
                    first: now,
                    due: now,
                };
            })
            .unwrap(),
        ),
        Case::Close => prior.push(
            host.submit(move |s| {
                assert!(matches!(s.status(id).unwrap(), CheckpointState::Protected));
                let request = s.request_close(id).unwrap();
                assert!(s.close(request, CloseChoice::KeepRecovery).unwrap());
            })
            .unwrap(),
        ),
        Case::Full => {
            for _ in 0..RECOVERY_SLOTS {
                prior.push(host.submit(|_| ()).unwrap());
            }
        }
        _ => {}
    }
    let send = || {
        let submitted = Instant::now();
        let reply = host.navigate(id, results.clone());
        (submitted, reply)
    };
    let pending = (!matches!(case, Case::Idle | Case::Late | Case::DuringEdit)).then(send);
    resume.try_send(()).unwrap();
    let mut times = [Duration::ZERO; 3];
    let mut interval = None;
    let mut observe = |(submitted, result): (Instant, Admission)| {
        if case == Case::Full {
            assert!(matches!(result, Err(FileError::QueueFull)));
            return;
        }
        let reply = result.unwrap().recv_timeout(TIMEOUT).unwrap();
        let elapsed = submitted.elapsed();
        if matches!(
            case,
            Case::Edit | Case::DuringEdit | Case::Close | Case::Backlog
        ) {
            assert!(matches!(reply, Err(FileError::StaleSearch)));
            return;
        }
        let selection = reply.unwrap();
        assert_eq!(
            selection.range,
            MAX_FILE_BYTES - NEEDLE.len()..MAX_FILE_BYTES
        );
        assert_eq!(
            selection.protected,
            !parallel || !matches!(case, Case::Navigate | Case::Slow)
        );
        times = [
            selection.received - submitted,
            selection.end - selection.start,
            elapsed,
        ];
        interval = Some((selection.start, selection.end));
    };
    if let Some(request) = pending {
        observe(request);
    }
    let resumed = events.recv_timeout(TIMEOUT).unwrap();
    let synced = events.recv_timeout(TIMEOUT).unwrap();
    let finished = setup.recv_timeout(TIMEOUT).unwrap();
    let stall = if slow {
        let (start, end) = delayed.recv_timeout(TIMEOUT).unwrap();
        assert!([resumed, start, end, synced].is_sorted());
        end - start
    } else {
        Duration::ZERO
    };
    if case == Case::Late {
        observe(send());
    }
    if case == Case::DuringEdit {
        // The earlier command has left the queue, but it still owns the
        // session. The hit is valid on submission and stale on execution.
        let view = started.recv_timeout(TIMEOUT).unwrap();
        assert!(results.page().is_ok());
        let request = send();
        assert!(matches!(
            request.1.as_ref().unwrap().try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        complete.try_send(()).unwrap();
        observe(request);
        assert!(matches!(results.page(), Err(FileError::StaleSearch)));
        let after = host.submit(move |s| s.tab(id).unwrap().view()).unwrap();
        assert_eq!(after.recv_timeout(TIMEOUT).unwrap(), view);
    }
    if let Some(reply) = stop {
        assert!(matches!(
            reply.recv_timeout(TIMEOUT),
            Ok(Err(FileError::FilesOpen))
        ));
    }
    for reply in prior {
        reply.recv_timeout(TIMEOUT).unwrap();
    }
    assert!([due, paused, resumed, synced].is_sorted());
    if let Some(finished) = finished {
        assert!([resumed, finished, synced].is_sorted());
    }
    if let Some((start, end)) = interval {
        if parallel && matches!(case, Case::Navigate | Case::Slow) {
            assert!([paused, start, end, synced].is_sorted());
        } else {
            assert!([synced, start, end].is_sorted());
        }
    }
    let overlap = match (interval, finished) {
        (Some((start, end)), Some(finished)) => end
            .min(finished)
            .saturating_duration_since(start.max(resumed)),
        _ => Duration::ZERO,
    };
    let all = settle(&host, ids, case == Case::Close, due);
    worker.shutdown().unwrap();
    let first_mark = match case {
        Case::Backlog => "6",
        Case::Edit | Case::DuringEdit => "4",
        _ => "3",
    };
    verify_restart(&project, &home, first_mark, None);
    fs::remove_dir_all(root).unwrap();
    eprintln!(
        "busy case={case:?} parallel={parallel} queue_us={} nav_us={} trip_us={} overlap_us={} sync_us={} all_us={} stall_us={}",
        times[0].as_micros(),
        times[1].as_micros(),
        times[2].as_micros(),
        overlap.as_micros(),
        (synced - due).as_micros(),
        (all - due).as_micros(),
        stall.as_micros()
    );
}

fn settle(
    host: &Host<'_>,
    ids: [DocumentId; RECOVERY_SLOTS],
    closed: bool,
    due: Instant,
) -> Instant {
    // Observe through the ordinary queue only after the first sync.
    let all = loop {
        let protected = host
            .submit(|s| {
                s.open
                    .iter()
                    .all(|item| matches!(item.state, State::Protected))
                    .then(Instant::now)
            })
            .unwrap()
            .recv_timeout(TIMEOUT)
            .unwrap();
        if let Some(all) = protected {
            break all;
        }
        assert!(due.elapsed() < TIMEOUT);
    };
    host.submit(move |s| {
        for id in ids.into_iter().skip(usize::from(closed)) {
            let request = s.request_close(id).unwrap();
            assert!(s.close(request, CloseChoice::KeepRecovery).unwrap());
        }
    })
    .unwrap()
    .recv_timeout(TIMEOUT)
    .unwrap();
    all
}

fn verify_restart(project: &Path, home: &Path, first_mark: &str, mut changed: Option<&[u8]>) {
    let mut reopened = Session::new(project, home).unwrap();
    for slot in 0..RECOVERY_SLOTS {
        let preview = reopened.inspect(slot).unwrap().unwrap();
        let base = original(slot);
        let mark = if slot == 0 { first_mark } else { "3" };
        let path = project.join(slot.to_string());
        assert!(!preview.has_damage());
        assert!(preview.original_path() == path);
        assert!(preview.saved_text() == base);
        assert!(preview.text().strip_prefix(mark) == Some(&base[1..]));
        assert!(fs::read(path).unwrap() == changed.take().unwrap_or(base.as_bytes()));
    }
}

#[test]
fn four_busy_tabs_serial() {
    run(Case::Navigate, false);
}

#[test]
fn four_busy_tabs_parallel() {
    run(Case::Navigate, true);
}

#[test]
fn four_busy_tabs_idle_serial() {
    run(Case::Idle, false);
}

#[test]
fn four_busy_tabs_idle_parallel() {
    run(Case::Idle, true);
}

#[test]
fn validation_respects_earlier_edits_and_closes_and_late_admission() {
    for case in [Case::Edit, Case::Close, Case::Full, Case::Late] {
        run(case, true);
    }
}

#[test]
fn preexisting_producers_and_shutdown_precede_navigation() {
    run(Case::Backlog, true);
    run(Case::Stop, true);
}

#[test]
fn navigation_arriving_during_an_earlier_callback_observes_its_edit() {
    run(Case::DuringEdit, true);
}

#[test]
fn slow_bank_serial() {
    run(Case::Slow, false);
}

#[test]
fn slow_bank_parallel() {
    run(Case::Slow, true);
}

#[test]
fn slow_bank_backlog() {
    run(Case::SlowBacklog, true);
}
