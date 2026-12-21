//! Cancellation on the ordinary queue, without the experimental helper.
use super::*;
use crate::workspace::SearchSource;
use crate::workspace::controls::Platform;
use crate::workspace::recovery::probe::{
    CHUNK, PREFIX, Point, arm_slow_write, block_project_read, consumed,
};
use std::sync::Arc;
use std::sync::mpsc::TryRecvError;

#[test]
fn cancelled_queued_navigation_never_opens_the_project_file() {
    cancel_queued(false);
}

#[test]
fn queued_cancellation_returns_during_stalled_write_and_waits_for_sync_to_dispatch() {
    cancel_queued(true);
}

fn cancel_queued(slow_write: bool) {
    let _exclusive = EXCLUSIVE.lock().unwrap_or_else(|e| e.into_inner());
    let (root, project, home) = workspace_fixture("queued-cancel");
    for slot in 0..RECOVERY_SLOTS {
        fs::write(project.join(slot.to_string()), original(slot)).unwrap();
    }
    let mut worker = RecoveryWorker::start(&project, &home).unwrap();
    let (event, events) = sync_channel(5);
    let (resume, wait) = sync_channel(1);
    let (ids, results, ticket, due) = worker
        .submit(move |s| {
            let (ids, results, ticket) = prime(s);
            if slow_write {
                arm_slow_write(event, wait);
            } else {
                arm(Phase::Validate(1), event, wait);
            }
            (ids, results, ticket, expire(s))
        })
        .unwrap()
        .recv_timeout(TIMEOUT)
        .unwrap();
    let host = Host::new(&mut worker);
    let paused = events.recv_timeout(TIMEOUT).unwrap();
    let queued = host
        .submit(move |s| {
            let id = ids[0];
            let before = s.tab(id).unwrap().view();
            let epoch = s.command_epoch.clone();
            let controls = s.controls(Platform::Windows).unwrap();
            assert!(matches!(s.status(id).unwrap(), CheckpointState::Protected));
            assert!(matches!(
                s.open_search_result(&controls, &results, 0),
                Err(FileError::StaleSearch)
            ));
            assert_eq!(s.active_tab(), Some(id));
            assert_eq!(s.tab(id).unwrap().view(), before);
            assert!(Arc::ptr_eq(&s.command_epoch, &epoch));
            assert_eq!(consumed(), None);
            Instant::now()
        })
        .unwrap();
    let start = Instant::now();
    ticket.cancel();
    let cancelled = Instant::now();
    assert_eq!(queued.try_recv(), Err(TryRecvError::Empty));
    if slow_write {
        // Replay the hosted Windows delays at a partial write and before
        // sync. Ordering comes from the rendezvous, never a timing guess.
        std::thread::sleep(Duration::from_millis(143));
    }
    resume.try_send(()).unwrap();
    let resumed = events.recv_timeout(TIMEOUT).unwrap();
    let released = if slow_write {
        let syncing = events.recv_timeout(TIMEOUT).unwrap();
        std::thread::sleep(Duration::from_millis(78));
        assert_eq!(queued.try_recv(), Err(TryRecvError::Empty));
        resume.try_send(()).unwrap();
        let released = events.recv_timeout(TIMEOUT).unwrap();
        assert!([resumed, syncing, released].is_sorted());
        released
    } else {
        resumed
    };
    let synced = events.recv_timeout(TIMEOUT).unwrap();
    let refused = queued.recv_timeout(TIMEOUT).unwrap();
    assert!(
        [
            due, paused, start, cancelled, resumed, released, synced, refused
        ]
        .is_sorted()
    );
    if slow_write {
        eprintln!(
            "stalled_write cancel_ns={} refusal_us={}",
            (cancelled - start).as_nanos(),
            (refused - start).as_micros()
        );
    }
    settle(&host, ids, false, due);
    worker.shutdown().unwrap();
    verify_restart(&project, &home, "3", None);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn cancelling_a_disk_hit_cannot_attach_a_partial_or_late_tab() {
    let (root, project, home) = workspace_fixture("cancel-before-attach");
    fs::write(project.join("active"), "base").unwrap();
    let path = project.join("disk");
    let text = "a".repeat(3 * CHUNK) + NEEDLE;
    fs::write(&path, &text).unwrap();
    let mut s = Session::new(&project, &home).unwrap();
    let id = s.open_tab("active").unwrap();
    let before = s.tab(id).unwrap().view();
    for point in [Point::Read(PREFIX + CHUNK), Point::BeforeCommit] {
        let ticket = s.search_workspace(NEEDLE).unwrap();
        let until = Instant::now() + TIMEOUT;
        let results = loop {
            if let Some(page) = ticket.try_take().unwrap() {
                break page;
            }
            assert!(Instant::now() < until);
            std::thread::yield_now();
        };
        assert!(matches!(
            results.page().unwrap().hits[0].source,
            SearchSource::Disk(_)
        ));
        let controls = s.controls(Platform::Windows).unwrap();
        let epoch = s.command_epoch.clone();
        let (edges, reached) = sync_channel(2);
        let (resume, wait) = sync_channel(1);
        block_project_read(path.clone(), edges, wait, None, point);
        std::thread::scope(|scope| {
            scope.spawn(move || {
                reached.recv_timeout(TIMEOUT).unwrap();
                ticket.cancel();
                resume.try_send(()).unwrap();
                reached.recv_timeout(TIMEOUT).unwrap();
            });
            let navigation = s.open_search_result(&controls, &results, 0);
            assert!(matches!(navigation, Err(FileError::StaleSearch)));
        });
        assert_eq!(s.tabs().len(), 1);
        assert_eq!(s.active_tab(), Some(id));
        assert_eq!(s.tab(id).unwrap().view(), before);
        assert!(Arc::ptr_eq(&s.command_epoch, &epoch));
        assert_eq!(
            consumed(),
            Some(match point {
                Point::Read(offset) => offset,
                Point::BeforeCommit => text.len(),
            })
        );
    }
    assert!(fs::read(&path).unwrap() == text.as_bytes());
    drop(s);
    fs::remove_dir_all(root).unwrap();
}
