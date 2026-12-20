//! Force one submission during validation of either bank, encoding or writing.
//! The host confirms queue admission before the worker resumes that phase.
use super::{RecoveryWorker, Session, State, workspace_fixture};
use crate::workspace::recovery::probe::{PHASES, TIMEOUT, arm};
use crate::workspace::{
    CheckpointState, CloseChoice, CommandResult, MAX_FILE_BYTES, controls::Platform,
};
use std::fs;
use std::sync::mpsc::sync_channel;
use std::time::Instant;

#[test]
fn navigation_during_active_checkpoint() {
    const NEEDLE: &str = "tail-hit";
    for (phase, size) in PHASES
        .into_iter()
        .flat_map(|phase| [1024 * 1024, MAX_FILE_BYTES].map(|size| (phase, size)))
    {
        let (root, project, home) = workspace_fixture("active-checkpoint");
        let base = "x".repeat(size - NEEDLE.len()) + NEEDLE;
        fs::write(project.join("file"), &base).unwrap();
        let mut worker = RecoveryWorker::start(&project, &home).unwrap();
        let (event, events) = sync_channel(3);
        let (resume, wait) = sync_channel(1);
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
                // Expire the timer in setup so the ordinary worker loop runs it.
                arm(phase, event, wait);
                let due = Instant::now();
                s.open[0].state = State::Pending { first: due, due };
                (id, results, due)
            })
            .unwrap();
        let (id, results, due) = setup.recv_timeout(TIMEOUT).unwrap();
        let paused = events.recv_timeout(TIMEOUT).unwrap();
        let submitted = Instant::now();
        let reply = worker
            .submit(move |s| {
                let received = Instant::now();
                assert!(matches!(s.status(id).unwrap(), CheckpointState::Protected));
                let controls = s.controls(Platform::Windows).unwrap();
                let start = Instant::now();
                let hit = s.open_search_result(&controls, &results, 0).unwrap();
                let end = Instant::now();
                assert!(matches!(hit, CommandResult::SearchHit { id: hit, .. } if hit == id));
                let view = s.tab(id).unwrap().view();
                assert_eq!(view.anchor..view.cursor, (size - NEEDLE.len())..size);
                (received, start, end)
            })
            .unwrap();
        let accepted = Instant::now();
        resume.send(()).unwrap();
        let (received, start, end) = reply.recv_timeout(TIMEOUT).unwrap();
        let elapsed = submitted.elapsed();
        let resumed = events.recv_timeout(TIMEOUT).unwrap();
        let synced = events.recv_timeout(TIMEOUT).unwrap();
        assert!(
            [
                due, paused, submitted, accepted, resumed, synced, received, start, end
            ]
            .is_sorted()
        );

        worker
            .submit(move |s| {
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
            "active_checkpoint bytes={size} phase={phase:?} to_pause_us={} gate_us={} remaining_sync_us={} queue_us={} nav_us={} round_trip_us={}",
            (paused - due).as_micros(),
            (resumed - paused).as_micros(),
            (synced - resumed).as_micros(),
            (received - submitted).as_micros(),
            (end - start).as_micros(),
            elapsed.as_micros(),
        );
    }
}
