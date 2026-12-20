//! A single test host serializes admission for one validation window.
use super::{
    FileError, RECOVERY_SLOTS, RecoveryWorker, Session, State, overlap, workspace_fixture,
};
use crate::DocumentId;
use crate::workspace::recovery::probe::{Phase, TIMEOUT, arm};
use crate::workspace::{CheckpointState, CloseChoice, MAX_FILE_BYTES, SearchResults};
use std::fs;
use std::sync::mpsc::{Receiver, sync_channel};
use std::time::{Duration, Instant};

const NEEDLE: &str = "unique-tail";
type Admission = Result<Receiver<Result<overlap::Selection, FileError>>, FileError>;

struct Host<'a> {
    worker: &'a mut RecoveryWorker,
    early: Option<overlap::Sender>,
}

impl Host<'_> {
    fn submit<T: Send + 'static>(
        &mut self,
        run: impl FnOnce(&mut Session) -> T + Send + 'static,
    ) -> Result<Receiver<T>, FileError> {
        let reply = self.worker.submit(run)?;
        // Only the first accepted request during validation may go early.
        // Retire the offer even for a callback on an unrelated tab.
        self.early = None;
        Ok(reply)
    }

    fn navigate(&mut self, id: DocumentId, results: SearchResults) -> Admission {
        let mut nav = overlap::Navigation { results, row: 0 };
        if let Some(port) = self.early.take() {
            match port.admit(nav) {
                Ok(reply) => return Ok(reply),
                Err(late) => nav = late,
            }
        }
        self.submit(move |s| nav.run(s, id))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Case {
    Navigate,
    Idle,
    Edit,
    Close,
    Full,
    Late,
}

fn original(slot: usize) -> String {
    if slot == 0 {
        "x".repeat(MAX_FILE_BYTES - NEEDLE.len()) + NEEDLE
    } else {
        "y".repeat(1024 * 1024)
    }
}

fn prime(s: &mut Session) -> ([DocumentId; RECOVERY_SLOTS], SearchResults) {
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
            return (ids, results);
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
    // Avoid multiplying the 16 MiB fixtures when libtest runs in parallel.
    static EXCLUSIVE: std::sync::Mutex<()> = std::sync::Mutex::new(());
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
    let setup = worker
        .submit(move |s| {
            let (ids, results) = prime(s);
            arm(Phase::Validate(1), event, wait);
            let due = expire(s);
            ready.try_send((ids, results, due)).unwrap();
            parallel.then(|| inbox.service(s).unwrap())
        })
        .unwrap();
    let (ids, results, due) = state.recv_timeout(TIMEOUT).unwrap();
    let id = ids[0];
    let paused = events.recv_timeout(TIMEOUT).unwrap();
    let mut host = Host {
        worker: &mut worker,
        early: parallel.then_some(port),
    };
    let mut prior = Vec::new();
    match case {
        Case::Edit => prior.push(
            host.submit(move |s| {
                assert!(matches!(s.status(id).unwrap(), CheckpointState::Protected));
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
    let send = |host: &mut Host<'_>| {
        let submitted = Instant::now();
        let reply = host.navigate(id, results.clone());
        (submitted, reply)
    };
    let pending = (!matches!(case, Case::Idle | Case::Late)).then(|| send(&mut host));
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
        if matches!(case, Case::Edit | Case::Close) {
            assert!(matches!(reply, Err(FileError::StaleSearch)));
            return;
        }
        let selection = reply.unwrap();
        assert_eq!(
            selection.range,
            MAX_FILE_BYTES - NEEDLE.len()..MAX_FILE_BYTES
        );
        assert_eq!(selection.protected, !parallel || case == Case::Late);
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
    if case == Case::Late {
        observe(send(&mut host));
    }
    for reply in prior {
        reply.recv_timeout(TIMEOUT).unwrap();
    }
    assert!([due, paused, resumed, synced].is_sorted());
    if let Some(finished) = finished {
        assert!([resumed, finished, synced].is_sorted());
    }
    if let Some((start, end)) = interval {
        if parallel && case == Case::Navigate {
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
        for id in ids.into_iter().skip(usize::from(case == Case::Close)) {
            let request = s.request_close(id).unwrap();
            assert!(s.close(request, CloseChoice::KeepRecovery).unwrap());
        }
    })
    .unwrap()
    .recv_timeout(TIMEOUT)
    .unwrap();
    worker.shutdown().unwrap();
    let mut reopened = Session::new(&project, &home).unwrap();
    for slot in 0..RECOVERY_SLOTS {
        let preview = reopened.inspect(slot).unwrap().unwrap();
        let base = original(slot);
        let mark = if case == Case::Edit && slot == 0 {
            "4"
        } else {
            "3"
        };
        let path = project.join(slot.to_string());
        assert!(!preview.has_damage());
        assert!(preview.original_path() == path);
        assert!(preview.saved_text() == base);
        assert!(preview.text().strip_prefix(mark) == Some(&base[1..]));
        assert!(fs::read(path).unwrap() == base.as_bytes());
    }
    drop(reopened);
    fs::remove_dir_all(root).unwrap();
    eprintln!(
        "busy case={case:?} parallel={parallel} queue_us={} nav_us={} trip_us={} overlap_us={} sync_us={} all_us={}",
        times[0].as_micros(),
        times[1].as_micros(),
        times[2].as_micros(),
        overlap.as_micros(),
        (synced - due).as_micros(),
        (all - due).as_micros()
    );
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
