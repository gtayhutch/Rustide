//! Force one submission during validation of either bank, encoding or writing.
//! The host confirms queue admission before the worker resumes that phase.
use super::{RecoveryWorker, Session, State, overlap, workspace_fixture};
use crate::workspace::recovery::probe::{PHASES, Phase, TIMEOUT, arm};
use crate::workspace::{CheckpointState, CloseChoice, MAX_FILE_BYTES};
use std::fs;
use std::sync::mpsc::sync_channel;
use std::time::Instant;

#[test]
fn navigation_during_active_checkpoint() {
    for phase in PHASES {
        for size in [1024 * 1024, MAX_FILE_BYTES] {
            measure(phase, size, false, "active-checkpoint");
        }
    }
}

#[test]
fn navigation_during_parallel_validation() {
    for phase in [Phase::Validate(1), Phase::Validate(2)] {
        for parallel in [false, true] {
            measure(phase, MAX_FILE_BYTES, parallel, "parallel-validation");
        }
    }
}

fn measure(phase: Phase, size: usize, parallel: bool, label: &str) {
    const NEEDLE: &str = "tail-hit";
    let (root, project, home) = workspace_fixture(label);
    let base = "x".repeat(size - NEEDLE.len()) + NEEDLE;
    fs::write(project.join("file"), &base).unwrap();
    let mut worker = RecoveryWorker::start(&project, &home).unwrap();
    let (event, events) = sync_channel(3);
    let (resume, wait) = sync_channel(1);
    let (ready, setup_done) = sync_channel(1);
    let (port, inbox) = overlap::channel();
    let setup = worker
        .submit(move |s| {
            let id = s.open_tab("file").unwrap();
            // Populate both banks before measuring generation three.
            for mark in ["1", "2"] {
                s.replace(id, 0..1, mark).unwrap();
                s.service(s.due().unwrap());
                assert!(matches!(s.status(id).unwrap(), CheckpointState::Protected));
            }
            s.replace(id, 0..1, "3").unwrap();
            let ticket = s.search_workspace(NEEDLE).unwrap();
            let until = Instant::now() + TIMEOUT;
            let results = loop {
                if let Some(results) = ticket.try_take().unwrap() {
                    break results;
                }
                assert!(Instant::now() < until);
                std::thread::yield_now();
            };
            assert_eq!(results.page().unwrap().hits.len(), 1);
            assert!(matches!(s.status(id).unwrap(), CheckpointState::Pending));
            // The baseline returns to the ordinary worker loop. The prototype
            // handles this one timer before returning to the command queue.
            arm(phase, event, wait);
            let due = Instant::now();
            s.open[0].state = State::Pending { first: due, due };
            ready.try_send((id, results, due)).unwrap();
            parallel.then(|| inbox.service(s).unwrap())
        })
        .unwrap();
    let (id, results, due) = setup_done.recv_timeout(TIMEOUT).unwrap();
    let paused = events.recv_timeout(TIMEOUT).unwrap();
    let submitted = Instant::now();
    let nav = overlap::Navigation { results, row: 0 };
    let reply = if parallel {
        port.submit(nav).unwrap()
    } else {
        worker.submit(move |s| nav.run(s, id)).unwrap()
    };
    let accepted = Instant::now();
    resume.send(()).unwrap();
    let result = reply.recv_timeout(TIMEOUT).unwrap().unwrap();
    let elapsed = submitted.elapsed();
    assert_eq!(result.range, (size - NEEDLE.len())..size);
    assert_eq!(result.protected, !parallel);
    let (received, start, end) = (result.received, result.start, result.end);
    let finished = setup.recv_timeout(TIMEOUT).unwrap();
    let resumed = events.recv_timeout(TIMEOUT).unwrap();
    let synced = events.recv_timeout(TIMEOUT).unwrap();
    assert!([due, paused, submitted, accepted, resumed, synced].is_sorted());
    assert!([submitted, received, start, end].is_sorted());
    let concurrent = if let Some(finished) = finished {
        assert!([resumed, finished, synced].is_sorted());
        assert!(end <= synced);
        end.min(finished)
            .saturating_duration_since(start.max(resumed))
    } else {
        assert!(synced <= received);
        std::time::Duration::ZERO
    };

    worker
        .submit(move |s| {
            assert!(matches!(s.status(id).unwrap(), CheckpointState::Protected));
            let close = s.request_close(id).unwrap();
            assert!(s.close(close, CloseChoice::KeepRecovery).unwrap());
        })
        .unwrap()
        .recv_timeout(TIMEOUT)
        .unwrap();
    worker.shutdown().unwrap();
    {
        let mut reopened = Session::new(&project, &home).unwrap();
        let preview = reopened.inspect(0).unwrap().unwrap();
        assert!(!preview.has_damage());
        assert!(preview.saved_text() == base);
        assert!(preview.text().strip_prefix('3') == Some(&base[1..]));
    }
    assert!(fs::read(project.join("file")).unwrap() == base.as_bytes());
    fs::remove_dir_all(root).unwrap();
    eprintln!(
        "active_checkpoint bytes={size} phase={phase:?} parallel={parallel} to_pause_us={} gate_us={} remaining_sync_us={} queue_us={} nav_us={} round_trip_us={} overlap_us={} due_sync_us={}",
        (paused - due).as_micros(),
        (resumed - paused).as_micros(),
        (synced - resumed).as_micros(),
        (received - submitted).as_micros(),
        (end - start).as_micros(),
        elapsed.as_micros(),
        concurrent.as_micros(),
        (synced - due).as_micros(),
    );
}
