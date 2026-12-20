//! A project read can hold the session after its helper has read both banks.
use super::*;
use crate::workspace::ViewState;
use crate::workspace::recovery::probe::block_project_read;
use std::sync::{Arc, mpsc::TryRecvError};

#[test]
fn blocked_project_read_cancel_before_commit() {
    exercise(true);
}

#[test]
fn blocked_project_read_stop_alone_preserves_navigation() {
    exercise(false);
}

fn exercise(cancel: bool) {
    let _exclusive = EXCLUSIVE.lock().unwrap_or_else(|e| e.into_inner());
    let (root, project, home) = workspace_fixture(&format!("blocked-read-{cancel}"));
    for slot in 0..RECOVERY_SLOTS {
        fs::write(project.join(slot.to_string()), original(slot)).unwrap();
    }
    let mut worker = RecoveryWorker::start(&project, &home).unwrap();
    let (ready, state) = sync_channel(1);
    let (event, events) = sync_channel(3);
    let (resume, wait) = sync_channel(1);
    let (reading, blocked) = sync_channel(1);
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
    let reply = host.navigate(id, results.clone()).unwrap();
    blocked.recv_timeout(TIMEOUT).unwrap();

    // The navigation already owns the session. Stop joins the ordinary
    // queue while the helper is still paused in the first bank.
    let stop = host.stop();
    let observer = host
        .submit(move |s| {
            assert_eq!(s.tabs().len(), RECOVERY_SLOTS);
            assert_eq!(s.active_tab(), Some(id));
            assert_eq!(s.tab(id).unwrap().view(), expected);
            assert!(matches!(s.status(id).unwrap(), CheckpointState::Protected));
        })
        .unwrap();
    if cancel {
        ticket.cancel();
        assert!(matches!(results.page(), Err(FileError::StaleSearch)));
    }
    resume.try_send(()).unwrap();
    let resumed = events.recv_timeout(TIMEOUT).unwrap();
    banks.recv_timeout(TIMEOUT).unwrap();
    // Neither cancellation nor finishing both bank reads interrupts an
    // outstanding project read or lets the helper publish independently.
    assert!(matches!(reply.try_recv(), Err(TryRecvError::Empty)));
    assert!(matches!(events.try_recv(), Err(TryRecvError::Empty)));
    assert!(matches!(stop.try_recv(), Err(TryRecvError::Empty)));
    assert!(matches!(observer.try_recv(), Err(TryRecvError::Empty)));
    release.try_send(()).unwrap();
    let result = reply.recv_timeout(TIMEOUT).unwrap();
    if cancel {
        assert!(matches!(result, Err(FileError::StaleSearch)));
    } else {
        let hit = result.unwrap();
        assert_eq!(hit.range, selected.anchor..selected.cursor);
        assert!(!hit.protected);
    }
    let synced = events.recv_timeout(TIMEOUT).unwrap();
    let finished = setup.recv_timeout(TIMEOUT).unwrap();
    assert!([due, paused, resumed, finished, synced].is_sorted());
    assert!(matches!(
        stop.recv_timeout(TIMEOUT),
        Ok(Err(FileError::FilesOpen))
    ));
    observer.recv_timeout(TIMEOUT).unwrap();
    settle(&host, ids, false, due);
    worker.shutdown().unwrap();
    verify_restart(&project, &home, "3");
    fs::remove_dir_all(root).unwrap();
}
