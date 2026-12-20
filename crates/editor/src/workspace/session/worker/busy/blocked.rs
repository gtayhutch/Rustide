//! A project read can hold the session after its helper has read both banks.
use super::*;
use crate::workspace::ViewState;
use crate::workspace::recovery::probe::{CHUNK, PREFIX, Point, block_project_read, consumed};
use std::sync::{Arc, mpsc::TryRecvError};

#[derive(Clone, Copy, Debug)]
enum Hold {
    ThroughDecode,
    Immediate,
    Delayed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Policy {
    Serial,
    Early,
    Deferred,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Action {
    Select,
    Cancel,
    CancelAfterTwo,
    CancelBeforeCommit,
    ChangeTail,
    ReplaceFile,
}

#[test]
fn read_policy_serial() {
    compare(Policy::Serial);
}

#[test]
fn read_policy_deferred() {
    compare(Policy::Deferred);
}

#[test]
fn serial_cancellation_before_committing_the_view() {
    exercise(Action::CancelBeforeCommit, Hold::Immediate, Policy::Serial);
}

#[test]
fn cancellation_after_two_more_chunks_skips_the_remaining_bytes() {
    exercise(Action::CancelAfterTwo, Hold::Immediate, Policy::Serial);
    exercise(Action::CancelAfterTwo, Hold::Immediate, Policy::Early);
}

#[test]
fn chunked_reads_reject_a_changed_tail_or_identical_replacement() {
    for action in [Action::ChangeTail, Action::ReplaceFile] {
        exercise(action, Hold::Immediate, Policy::Serial);
        exercise(action, Hold::Immediate, Policy::Early);
    }
}

fn compare(policy: Policy) {
    // Same order as the four project_wait_ tests with one test thread.
    for hold in [Hold::Delayed, Hold::Immediate] {
        for action in [Action::Select, Action::Cancel] {
            exercise(action, hold, policy);
        }
    }
}

#[test]
fn blocked_project_read_cancel_before_commit() {
    exercise(Action::Cancel, Hold::ThroughDecode, Policy::Early);
}

#[test]
fn blocked_project_read_stop_alone_preserves_navigation() {
    exercise(Action::Select, Hold::ThroughDecode, Policy::Early);
}

#[test]
fn project_wait_immediate() {
    exercise(Action::Select, Hold::Immediate, Policy::Early);
}

#[test]
fn project_wait_delayed() {
    exercise(Action::Select, Hold::Delayed, Policy::Early);
}

#[test]
fn project_wait_immediate_cancel() {
    exercise(Action::Cancel, Hold::Immediate, Policy::Early);
}

#[test]
fn project_wait_delayed_cancel() {
    exercise(Action::Cancel, Hold::Delayed, Policy::Early);
}

fn exercise(action: Action, hold: Hold, policy: Policy) {
    let _exclusive = EXCLUSIVE.lock().unwrap_or_else(|e| e.into_inner());
    let cancel = matches!(
        action,
        Action::Cancel | Action::CancelAfterTwo | Action::CancelBeforeCommit
    );
    let point = match action {
        Action::CancelAfterTwo => Point::Read(PREFIX + 2 * CHUNK),
        Action::CancelBeforeCommit => Point::BeforeCommit,
        _ => Point::Read(PREFIX),
    };
    let stale = action != Action::Select;
    let label = format!("blocked-read-{action:?}-{hold:?}-{policy:?}");
    let (root, project, home) = workspace_fixture(&label);
    for slot in 0..RECOVERY_SLOTS {
        fs::write(project.join(slot.to_string()), original(slot)).unwrap();
    }
    let mut worker = RecoveryWorker::start(&project, &home).unwrap();
    let (ready, state) = sync_channel(1);
    let (event, events) = sync_channel(3);
    let (resume, wait) = sync_channel(1);
    let (reading, blocked) = sync_channel(2);
    let (release, wait_read) = sync_channel(1);
    let (decoded, banks) = sync_channel(1);
    let (port, inbox) = overlap::channel();
    let early = policy == Policy::Early;
    let before = ViewState {
        anchor: 81,
        cursor: 32,
        top_byte: 8,
        horizontal_columns: 3,
    };
    let selected = ViewState {
        anchor: MAX_FILE_BYTES - NEEDLE.len(),
        cursor: MAX_FILE_BYTES,
        ..before
    };
    let expected = if stale { before } else { selected };
    let setup = worker
        .submit(move |s| {
            let (ids, results, ticket) = prime(s);
            let id = ids[0];
            s.set_view(&s.tab(id).unwrap(), before).unwrap();
            let epoch = s.command_epoch.clone();
            arm(Phase::Validate(1), event, wait);
            let file = s.file(id).unwrap();
            let identity = (file.file_id(), file.document().revision());
            block_project_read(
                file.path().to_owned(),
                reading,
                wait_read,
                Some(decoded),
                point,
            );
            let due = expire(s);
            ready
                .try_send((ids, results, ticket, due, epoch, identity))
                .unwrap();
            // In the serial control, return to the production scheduler
            // with all four deadlines due. No validation helper runs.
            (policy != Policy::Serial).then(|| inbox.service(s).unwrap())
        })
        .unwrap();
    let (ids, results, ticket, due, epoch, identity) = state.recv_timeout(TIMEOUT).unwrap();
    let id = ids[0];
    let host = Host::new(&mut worker);
    let paused = events.recv_timeout(TIMEOUT).unwrap();
    // Change the disk only after search completes, before navigation opens
    // its handle. Keep the displaced file alive to rule out identity reuse.
    let path = project.join("0");
    let mut changed = None;
    match action {
        Action::ChangeTail => {
            let mut bytes = original(0).into_bytes();
            *bytes.last_mut().unwrap() = b'!';
            fs::write(&path, &bytes).unwrap();
            changed = Some(bytes);
        }
        Action::ReplaceFile => {
            fs::rename(&path, root.join("displaced")).unwrap();
            fs::write(&path, original(0)).unwrap();
        }
        _ => {}
    }
    if early {
        host.offer(port);
    }
    let submitted = Instant::now();
    let reply = host.navigate(id, results.clone()).unwrap();
    let resume_validation = || {
        resume.try_send(()).unwrap();
        events.recv_timeout(TIMEOUT).unwrap()
    };
    // The deferred control keeps the validation helper but leaves this
    // large comparison in the ordinary FIFO until the write completes.
    let after_sync = (!early).then(|| {
        let resumed = resume_validation();
        (resumed, events.recv_timeout(TIMEOUT).unwrap())
    });
    let prefix = blocked.recv_timeout(TIMEOUT).unwrap();

    // Stop and cancellation arrive at the selected read or commit boundary.
    let requested = Instant::now();
    let stop = host.stop();
    let observer = host
        .submit(move |s| {
            assert_eq!(s.tabs().len(), RECOVERY_SLOTS);
            assert_eq!(s.active_tab(), Some(id));
            assert_eq!(s.tab(id).unwrap().view(), expected);
            assert_eq!(Arc::ptr_eq(&epoch, &s.command_epoch), stale);
            let file = s.file(id).unwrap();
            assert_eq!((file.file_id(), file.document().revision()), identity);
            assert!(matches!(s.status(id).unwrap(), CheckpointState::Protected));
            consumed()
        })
        .unwrap();
    let mut cancellation = Duration::ZERO;
    if cancel {
        let start = Instant::now();
        ticket.cancel();
        cancellation = start.elapsed();
        assert!(matches!(results.page(), Err(FileError::StaleSearch)));
    }
    let resumed = after_sync
        .map(|(resumed, _)| resumed)
        .unwrap_or_else(resume_validation);
    // Preserve the deterministic ordering cases. The timing pair lets the
    // bank reads race the delay instead of always waiting for both banks.
    match hold {
        Hold::ThroughDecode => banks.recv_timeout(TIMEOUT).unwrap(),
        Hold::Immediate => {}
        Hold::Delayed => std::thread::sleep(Duration::from_millis(125)),
    }
    assert!(matches!(reply.try_recv(), Err(TryRecvError::Empty)));
    if early {
        assert!(matches!(events.try_recv(), Err(TryRecvError::Empty)));
    }
    assert!(matches!(stop.try_recv(), Err(TryRecvError::Empty)));
    assert!(matches!(observer.try_recv(), Err(TryRecvError::Empty)));
    release.try_send(()).unwrap();
    let released = blocked.recv_timeout(TIMEOUT).unwrap();
    let result = reply.recv_timeout(TIMEOUT).unwrap();
    let observed = Instant::now();
    if stale {
        assert!(matches!(result, Err(FileError::StaleSearch)));
        assert!(matches!(results.page(), Err(FileError::StaleSearch)));
    } else {
        let hit = result.unwrap();
        assert_eq!(hit.range, selected.anchor..selected.cursor);
        assert_eq!(hit.protected, !early);
    }
    assert!(matches!(
        stop.recv_timeout(TIMEOUT),
        Ok(Err(FileError::FilesOpen))
    ));
    let refused = Instant::now();
    let synced = after_sync
        .map(|(_, synced)| synced)
        .unwrap_or_else(|| events.recv_timeout(TIMEOUT).unwrap());
    let finished = setup.recv_timeout(TIMEOUT).unwrap();
    if !matches!(hold, Hold::ThroughDecode) {
        banks.try_recv().unwrap();
    }
    assert!(
        [
            due, paused, submitted, prefix, requested, released, observed, refused
        ]
        .is_sorted()
    );
    assert!([submitted, resumed, synced, refused].is_sorted());
    if let Some(finished) = finished {
        assert!([resumed, finished, synced].is_sorted());
    }
    if early {
        assert!([requested, resumed, released, synced].is_sorted());
    } else {
        assert!(synced <= prefix);
    }
    let read = observer.recv_timeout(TIMEOUT).unwrap();
    let all = settle(&host, ids, false, due);
    let closing = Instant::now();
    worker.shutdown().unwrap();
    let joined = Instant::now();
    assert!([refused, all, closing, joined].is_sorted());
    verify_restart(&project, &home, "3", changed.as_deref());
    fs::remove_dir_all(root).unwrap();
    let expected_read = match point {
        Point::Read(offset) if cancel => offset,
        _ => MAX_FILE_BYTES,
    };
    assert_eq!(read, Some(expected_read));
    eprintln!(
        "project_wait policy={policy:?} hold={hold:?} action={action:?} pause_us={} cancel_ns={} trip_us={} helper_us={} beyond_us={} sync_us={} stop_us={} all_us={} join_us={} due_join_us={} total_us={}",
        (released - prefix).as_micros(),
        cancellation.as_nanos(),
        (observed - submitted).as_micros(),
        finished.map_or(0, |end| (end - resumed).as_micros()),
        finished
            .filter(|_| early)
            .map_or(0, |end| released.saturating_duration_since(end).as_micros()),
        (synced - due).as_micros(),
        (refused - requested).as_micros(),
        (all - due).as_micros(),
        (joined - closing).as_micros(),
        (joined - due).as_micros(),
        (joined - requested).as_micros(),
    );
}
