use super::*;
use rustide_editor::agent::responses::{
    DeliveryStep,
    transport::{CHUNK_BYTES, Ending, IDLE_LIMIT, QUEUE_CAPACITY, SimulatedBroker, Simulation},
};
use rustide_editor::workspace::{FileError, RecoveryWorker};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::sync_channel;
use std::time::{Duration, Instant};

pub(super) fn wait_for(mut ready: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(10);
    while !ready() {
        assert!(Instant::now() < until);
        std::thread::yield_now();
    }
}

#[test]
fn full_transport_does_not_block_the_editor_and_resumes_without_dropping_bytes() {
    let dir = fixture();
    std::fs::write(dir.project.join("other"), "editing").unwrap();
    let mut worker = dir.worker();
    let bytes = envelopes::wire(&envelopes::records());
    let (broker, control) = Simulation::spawn(bytes.as_bytes(), 11, Ending::Clean).unwrap();
    let id = run(&worker, move |s| {
        open(s);
        let options =
            ResponseOptions::new(broker, CardContext::Selection, Limits::default(), |_| true);
        s.prepare_tab_response(&current(s), "change", &[], options)
            .unwrap()
            .confirm(s, None)
            .unwrap()
    });
    wait_for(|| control.backpressured());
    assert_eq!(control.chunks_sent(), QUEUE_CAPACITY);
    run(&worker, move |s| {
        let other = s.open_tab("other").unwrap();
        s.replace(other, 0..0, "keep ").unwrap();
        assert_eq!(s.file(other).unwrap().document().text(), "keep editing");
        assert!(s.review_panel(id).unwrap().diff.is_none());
    });
    let mut proposal = None;
    wait_for(
        || match run(&worker, move |s| s.poll_response(id).unwrap()) {
            DeliveryStep::Waiting | DeliveryStep::Event(Event::Receiving | Event::Ignored) => false,
            DeliveryStep::Event(Event::Reviewing(p)) => {
                proposal = Some(p);
                true
            }
            _ => panic!(),
        },
    );
    assert_eq!(control.chunks_sent(), bytes.len().div_ceil(11));
    assert_eq!(control.dispatched().unwrap().0.run, id.run);
    control.join().unwrap();
    run(&worker, move |s| {
        let panel = s.review_panel(id).unwrap();
        assert_eq!(panel.diff.unwrap().after(), "service_healthy");
        assert_ne!(s.active_tab(), Some(id.document));
        s.reject_review(id, proposal.unwrap()).unwrap();
        close(s);
    });
    worker.shutdown().unwrap();
}

fn start(
    s: &mut Session,
    broker: SimulatedBroker,
    clock: impl Fn() -> Duration + Send + 'static,
) -> ReviewId {
    let options = ResponseOptions::new(broker, CardContext::Selection, Limits::default(), |_| true)
        .with_clock(clock);
    s.prepare_tab_response(&current(s), "change", &[], options)
        .unwrap()
        .confirm(s, None)
        .unwrap()
}

#[test]
fn a_cancel_during_the_clock_check_wins_over_the_resulting_disconnect() {
    let dir = fixture();
    let mut worker = dir.worker();
    run(&worker, open);
    for by_timer in [false, true] {
        let (broker, control) = Simulation::spawn(&[], 1, Ending::Stall).unwrap();
        let control = Arc::new(control);
        let during_check = control.clone();
        run(&worker, move |s| {
            let arm = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let armed = arm.clone();
            let id = start(s, broker, move || {
                if armed.swap(false, Ordering::AcqRel) {
                    assert!(during_check.cancel());
                    wait_for(|| during_check.is_finished());
                    if by_timer {
                        return IDLE_LIMIT;
                    }
                }
                Duration::ZERO
            });
            arm.store(true, Ordering::Release);
            if by_timer {
                assert_eq!(s.tick_response(id).unwrap(), State::Cancelled);
            } else {
                assert_eq!(s.poll_response(id).unwrap(), DeliveryStep::Cancelled);
            }
            assert_eq!(s.review_panel(id).unwrap().state, State::Cancelled);
            assert!(s.interrupted_reviews().unwrap().is_empty());
        });
        assert!(control.is_finished());
    }
    run(&worker, close);
    worker.shutdown().unwrap();
}

fn launch(
    worker: &RecoveryWorker,
    data: &[u8],
    size: usize,
    ending: Ending,
) -> (ReviewId, Simulation) {
    let (broker, control) = Simulation::spawn(data, size, ending).unwrap();
    let id = run(worker, move |s| start(s, broker, || Duration::ZERO));
    (id, control)
}

#[test]
fn cancellation_bypasses_both_full_queues_and_a_retry_owns_fresh_input() {
    let dir = fixture();
    let mut worker = dir.worker();
    run(&worker, open);
    let data = envelopes::wire(&envelopes::records());
    let (id, control) = launch(&worker, data.as_bytes(), 1, Ending::Clean);
    wait_for(|| control.backpressured());
    let (entered, ready) = sync_channel(1);
    let (resume, gate) = sync_channel(1);
    let held = worker
        .submit(move |_| {
            entered.try_send(()).unwrap();
            gate.recv_timeout(Duration::from_secs(10)).unwrap();
        })
        .unwrap();
    ready.recv_timeout(Duration::from_secs(10)).unwrap();
    let queued = worker.submit(move |s| s.poll_response(id)).unwrap();
    let mut replies = Vec::new();
    for _ in 1..rustide_editor::workspace::RECOVERY_SLOTS {
        replies.push(worker.submit(move |s| s.tick_response(id)).unwrap());
    }
    assert!(matches!(
        worker.submit(move |s| s.poll_response(id)),
        Err(FileError::QueueFull)
    ));
    assert!(control.cancel());
    wait_for(|| control.is_finished());
    assert_eq!(control.chunks_sent(), QUEUE_CAPACITY);
    control.join().unwrap();
    resume.send(()).unwrap();
    held.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(
        queued
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap(),
        DeliveryStep::Cancelled
    );
    for reply in replies {
        assert_eq!(
            reply
                .recv_timeout(Duration::from_secs(10))
                .unwrap()
                .unwrap(),
            State::Cancelled
        );
    }
    let (fresh, control) = launch(&worker, data.as_bytes(), CHUNK_BYTES, Ending::Clean);
    wait_for(|| control.is_finished());
    run(&worker, move |s| {
        assert!(s.poll_response(id).is_err());
        assert!(s.tick_response(id).is_err());
        assert!(s.cancel_review(id).is_err());
        assert_ne!(fresh.run, id.run);
        assert_eq!(s.review_panel(fresh).unwrap().state, State::Running);
        for _ in 0..16 {
            if let DeliveryStep::Event(Event::Reviewing(p)) = s.poll_response(fresh).unwrap() {
                s.reject_review(fresh, p).unwrap();
                break;
            }
        }
        assert_eq!(s.review_panel(fresh).unwrap().state, State::Rejected);
        assert!(s.interrupted_reviews().unwrap().is_empty());
        close(s);
    });
    control.join().unwrap();
    worker.shutdown().unwrap();
}

#[test]
fn a_lost_connection_after_completion_is_an_interruption_even_on_restart() {
    let dir = fixture();
    let mut worker = dir.worker();
    run(&worker, open);
    let data = envelopes::wire(&envelopes::records());
    let (id, control) = launch(&worker, data.as_bytes(), CHUNK_BYTES, Ending::Disconnect);
    wait_for(|| control.is_finished());
    run(&worker, move |s| {
        for _ in 0..16 {
            match s.poll_response(id) {
                Ok(DeliveryStep::Event(Event::Ignored | Event::Receiving)) => (),
                Err(ReviewError::Agent(Failure::Interrupted)) => break,
                _ => panic!(),
            }
        }
        let panel = s.review_panel(id).unwrap();
        assert_eq!(panel.meter.output_tokens, Some(12));
        assert_eq!(panel.state, State::Failed(Failure::Interrupted));
        assert!(panel.diff.is_none());
        assert_eq!(s.file(id.document).unwrap().document().undo_depth(), 0);
        assert!(s.poll_response(id).is_err());
        assert_eq!(s.interrupted_reviews().unwrap().len(), 1);
        close(s);
    });
    control.join().unwrap();
    worker.shutdown().unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let notices = s.interrupted_reviews().unwrap();
        assert_eq!(notices.len(), 1);
        assert_eq!(Some(notices[0].attempt_number()), id.run.attempt_number());
        assert!(s.active_tab().is_none());
        s.acknowledge_interruption(&notices[0]).unwrap();
    });
    worker.shutdown().unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.project.join("file")).unwrap(),
        TEXT
    );
}

#[test]
fn a_silent_producer_times_out_from_a_timer_without_input() {
    let dir = fixture();
    let mut worker = dir.worker();
    let (broker, control) = Simulation::spawn(&[], 1, Ending::Stall).unwrap();
    run(&worker, move |s| {
        open(s);
        let clock = Arc::new(AtomicU64::new(0));
        let seconds = clock.clone();
        let id = start(s, broker, move || {
            Duration::from_secs(seconds.load(Ordering::Acquire))
        });
        assert_eq!(s.poll_response(id).unwrap(), DeliveryStep::Waiting);
        clock.store(IDLE_LIMIT.as_secs(), Ordering::Release);
        assert!(matches!(
            s.tick_response(id),
            Err(ReviewError::Agent(Failure::Interrupted))
        ));
        assert_eq!(
            s.tick_response(id).unwrap(),
            State::Failed(Failure::Interrupted)
        );
        let notices = s.interrupted_reviews().unwrap();
        assert_eq!(notices.len(), 1);
        s.acknowledge_interruption(&notices[0]).unwrap();
        close(s);
    });
    wait_for(|| control.is_finished());
    control.join().unwrap();
    worker.shutdown().unwrap();
}

#[test]
fn a_manual_edit_and_abandoned_host_both_release_blocked_input() {
    for abandon in [false, true] {
        let dir = fixture();
        let mut worker = dir.worker();
        run(&worker, open);
        let (id, control) = launch(&worker, &[b'x'; 32], 1, Ending::Stall);
        wait_for(|| control.backpressured());
        if abandon {
            drop(worker);
        } else {
            run(&worker, move |s| {
                s.replace(id.document, 0..0, "mine").unwrap();
                assert_eq!(
                    s.review_panel(id).unwrap().state,
                    State::Failed(Failure::StaleDocument)
                );
                assert!(s.poll_response(id).is_err());
                assert!(
                    s.file(id.document)
                        .unwrap()
                        .document()
                        .text()
                        .starts_with("mine")
                );
                close(s);
            });
            worker.shutdown().unwrap();
        }
        wait_for(|| control.is_finished());
        control.join().unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.project.join("file")).unwrap(),
            TEXT
        );
    }
}
