//! A project read can hold the session after its helper has read both banks.
use super::*;
use crate::workspace::ViewState;
use crate::workspace::recovery::probe::block_project_read;
use std::sync::{Arc, mpsc::TryRecvError};

#[derive(Clone, Copy, Debug)]
enum Hold {
    ThroughDecode,
    Immediate,
    Delayed,
}

#[test]
fn blocked_project_read_cancel_before_commit() {
    exercise(true, Hold::ThroughDecode);
}

#[test]
fn blocked_project_read_stop_alone_preserves_navigation() {
    exercise(false, Hold::ThroughDecode);
}

#[test]
fn project_wait_immediate() {
    exercise(false, Hold::Immediate);
}

#[test]
fn project_wait_delayed() {
    exercise(false, Hold::Delayed);
}

#[test]
fn project_wait_immediate_cancel() {
    exercise(true, Hold::Immediate);
}

#[test]
fn project_wait_delayed_cancel() {
    exercise(true, Hold::Delayed);
}

fn exercise(cancel: bool, hold: Hold) {
    let _exclusive = EXCLUSIVE.lock().unwrap_or_else(|e| e.into_inner());
    let (root, project, home) = workspace_fixture(&format!("blocked-read-{cancel}-{hold:?}"));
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
    let expected = if cancel { before } else { selected };
    let setup = worker
        .submit(move |s| {
            let (ids, results, ticket) = prime(s);
            let id = ids[0];
            s.set_view(&s.tab(id).unwrap(), before).unwrap();
            let epoch = s.command_epoch.clone();
            arm(Phase::Validate(1), event, wait);
            let path = s.file(id).unwrap().path().to_owned();
            block_project_read(path, reading, wait_read, decoded);
            let due = expire(s);
            ready.try_send((ids, results, ticket, due)).unwrap();
            let finished = inbox.service(s).unwrap();
            assert_eq!(Arc::ptr_eq(&epoch, &s.command_epoch), cancel);
            assert_eq!(s.tab(id).unwrap().view(), expected);
            finished
        })
        .unwrap();
    let (ids, results, ticket, due) = state.recv_timeout(TIMEOUT).unwrap();
    let id = ids[0];
    let host = Host::new(&mut worker);
    let paused = events.recv_timeout(TIMEOUT).unwrap();
    host.offer(port);
    let submitted = Instant::now();
    let reply = host.navigate(id, results.clone()).unwrap();
    let prefix = blocked.recv_timeout(TIMEOUT).unwrap();

    // The navigation already owns the session. Stop joins the ordinary
    // queue while the helper is still paused in the first bank.
    let requested = Instant::now();
    let stop = host.stop();
    let observer = host
        .submit(move |s| {
            assert_eq!(s.tabs().len(), RECOVERY_SLOTS);
            assert_eq!(s.active_tab(), Some(id));
            assert_eq!(s.tab(id).unwrap().view(), expected);
            assert!(matches!(s.status(id).unwrap(), CheckpointState::Protected));
        })
        .unwrap();
    let mut cancellation = Duration::ZERO;
    if cancel {
        let start = Instant::now();
        ticket.cancel();
        cancellation = start.elapsed();
        assert!(matches!(results.page(), Err(FileError::StaleSearch)));
    }
    resume.try_send(()).unwrap();
    let resumed = events.recv_timeout(TIMEOUT).unwrap();
    // Preserve the deterministic ordering cases. The timing pair lets the
    // bank reads race the delay instead of always waiting for both banks.
    match hold {
        Hold::ThroughDecode => banks.recv_timeout(TIMEOUT).unwrap(),
        Hold::Immediate => {}
        Hold::Delayed => std::thread::sleep(Duration::from_millis(125)),
    }
    assert!(matches!(reply.try_recv(), Err(TryRecvError::Empty)));
    assert!(matches!(events.try_recv(), Err(TryRecvError::Empty)));
    assert!(matches!(stop.try_recv(), Err(TryRecvError::Empty)));
    assert!(matches!(observer.try_recv(), Err(TryRecvError::Empty)));
    release.try_send(()).unwrap();
    let released = blocked.recv_timeout(TIMEOUT).unwrap();
    let result = reply.recv_timeout(TIMEOUT).unwrap();
    let observed = Instant::now();
    if cancel {
        assert!(matches!(result, Err(FileError::StaleSearch)));
    } else {
        let hit = result.unwrap();
        assert_eq!(hit.range, selected.anchor..selected.cursor);
        assert!(!hit.protected);
    }
    assert!(matches!(
        stop.recv_timeout(TIMEOUT),
        Ok(Err(FileError::FilesOpen))
    ));
    let refused = Instant::now();
    let synced = events.recv_timeout(TIMEOUT).unwrap();
    let finished = setup.recv_timeout(TIMEOUT).unwrap();
    if !matches!(hold, Hold::ThroughDecode) {
        banks.try_recv().unwrap();
    }
    assert!(
        [
            due, paused, submitted, prefix, requested, resumed, released, observed, refused
        ]
        .is_sorted()
    );
    assert!([resumed, finished, synced, refused].is_sorted());
    assert!(released <= synced);
    observer.recv_timeout(TIMEOUT).unwrap();
    let all = settle(&host, ids, false, due);
    let closing = Instant::now();
    worker.shutdown().unwrap();
    let joined = Instant::now();
    assert!([refused, all, closing, joined].is_sorted());
    verify_restart(&project, &home, "3");
    fs::remove_dir_all(root).unwrap();
    eprintln!(
        "project_wait hold={hold:?} cancel={cancel} pause_us={} cancel_ns={} trip_us={} helper_us={} beyond_us={} sync_us={} stop_us={} all_us={} join_us={} total_us={}",
        (released - prefix).as_micros(),
        cancellation.as_nanos(),
        (observed - submitted).as_micros(),
        (finished - resumed).as_micros(),
        released.saturating_duration_since(finished).as_micros(),
        (synced - due).as_micros(),
        (refused - requested).as_micros(),
        (all - due).as_micros(),
        (joined - closing).as_micros(),
        (joined - requested).as_micros(),
    );
}
