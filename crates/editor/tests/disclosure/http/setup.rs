//! The test thread owns the process handles. The session worker never waits
//! for a child, the stop signal, an exit notification or a thread join.
#[path = "../../support/setup_child.rs"]
mod fixture_process;
use super::*;
use fixture_process::Helper;
use rustide_editor::agent::responses::http::setup::{Exit, Status, Supervisor, Ticket};

struct Setup {
    ticket: Ticket,
    helper: Helper,
}

impl Setup {
    fn launch(pool: &mut Supervisor, test: &'static str, mode: &'static str) -> Option<Self> {
        let ticket = pool.start_next().unwrap();
        let Ok(helper) = Helper::spawn(test, mode) else {
            assert!(pool.reaped(&ticket, Exit::Failed).is_none());
            return None;
        };
        Some(Self { ticket, helper })
    }

    fn reap(self, pool: &mut Supervisor, kill: bool) -> Option<Response> {
        let exit = if self.helper.finish(kill) {
            Exit::Clean
        } else {
            Exit::Failed
        };
        pool.reaped(&self.ticket, exit)
    }
}

#[test]
fn refused_spawn_missing_readiness_bad_framing_exit_and_shutdown_fail_closed() {
    const TEST: &str =
        "http::setup::refused_spawn_missing_readiness_bad_framing_exit_and_shutdown_fail_closed";
    if Helper::serve() {
        return;
    }

    let dir = fixture();
    let mut worker = dir.worker();
    run(&worker, open);
    for mode in ["refuse", "silent", "duplicate", "abort", "shutdown"] {
        let mut client = Client::new(Ok(()));
        let options = client.options();
        let id = run(&worker, move |s| {
            s.prepare_tab_response(&current(s), "change", &[], options)
                .unwrap()
                .confirm(s, None)
                .unwrap()
        });
        let mut pool = Supervisor::default();
        let ticket = pool.enqueue(client.sent.try_recv().unwrap()).unwrap();
        let child_mode = match mode {
            "abort" | "shutdown" => "ready",
            _ => mode,
        };
        let setup = Setup::launch(&mut pool, TEST, child_mode);
        assert_eq!(setup.is_none(), mode == "refuse");
        if let Some(mut setup) = setup {
            assert!(setup.ticket == ticket);
            let state = if setup.helper.ready() {
                assert_ne!(mode, "silent");
                assert!(pool.ready(&ticket));
                Status::Ready
            } else {
                assert_eq!(mode, "silent");
                Status::Starting
            };
            assert_eq!(pool.status(&ticket), Some(state));
            if mode == "shutdown" {
                pool.shutdown();
                assert_eq!(pool.status(&ticket), Some(Status::Stopping));
                assert!(setup.helper.running());
            }
            assert_eq!(pool.running(), 1);
            assert!(setup.reap(&mut pool, mode == "abort").is_none());
        }
        assert_eq!(pool.running(), 0);
        assert!(pool.reaped(&ticket, Exit::Clean).is_none());
        assert!(pool.start_next().is_none());
        client.closed.try_recv().unwrap();
        run(&worker, move |s| {
            assert!(matches!(
                s.poll_response(id),
                Err(ReviewError::Agent(Failure::Interrupted))
            ));
            let notices = s.interrupted_reviews().unwrap();
            assert_eq!(notices.len(), 1);
            s.acknowledge_interruption(&notices[0]).unwrap();
            assert!(s.review_panel(id).unwrap().diff.is_none());
            assert_eq!(s.file(id.document).unwrap().document().undo_depth(), 0);
        });
        assert!(client.closed.try_recv().is_err());
        assert!(client.sent.try_recv().is_err());
    }
    run(&worker, close);
    worker.shutdown().unwrap();
}

#[test]
fn interrupted_setup_holds_its_slot_while_a_peer_card_completes_without_replay() {
    const TEST: &str =
        "http::setup::interrupted_setup_holds_its_slot_while_a_peer_card_completes_without_replay";
    if Helper::serve() {
        return;
    }

    let dir = fixture();
    std::fs::write(dir.project.join("peer"), TEXT).unwrap();
    let mut worker = dir.worker();
    let mut stalled = Client::new(Ok(()));
    let mut peer = Client::new(Ok(()));
    let a = stalled.options();
    let b = peer.options();
    let (failed, accepted, first, second) = run(&worker, move |s| {
        open(s);
        let mut plan = s.plan().unwrap();
        let first = plan.create("first", "change").unwrap();
        let second = plan.create("second", "change").unwrap();
        s.save_plan(&mut plan).unwrap();
        let focus = plan.focus_card(first).unwrap();
        let failed = s
            .prepare_card_response(&plan, focus, &current(s), a)
            .unwrap()
            .confirm(s, Some(&plan))
            .unwrap();
        let view = current(s).view();
        s.open_tab("peer").unwrap();
        s.set_view(&current(s), view).unwrap();
        let focus = plan.focus_card(second).unwrap();
        let accepted = s
            .prepare_card_response(&plan, focus, &current(s), b)
            .unwrap()
            .confirm(s, Some(&plan))
            .unwrap();
        (failed, accepted, first, second)
    });
    let mut pool = Supervisor::default();
    let left = pool.enqueue(stalled.sent.try_recv().unwrap()).unwrap();
    let right = pool.enqueue(peer.sent.try_recv().unwrap()).unwrap();
    let mut blocked = Setup::launch(&mut pool, TEST, "ready").unwrap();
    let live = Setup::launch(&mut pool, TEST, "ready").unwrap();
    assert!(blocked.ticket == left && live.ticket == right);
    assert_eq!(pool.running(), 2);
    // Both children are owned before the first readiness wait. The first
    // notification misses its turn, so interrupt it and delay cleanup.
    assert_eq!(pool.status(&left), Some(Status::Starting));
    assert!(live.helper.ready());
    assert!(pool.ready(&right));
    pool.interrupt(&left);
    stalled.closed.try_recv().unwrap();
    assert!(peer.closed.try_recv().is_err());
    assert_eq!(pool.status(&left), Some(Status::Stopping));
    assert!(blocked.helper.running());
    assert!(blocked.helper.ready());
    assert!(!pool.ready(&left));
    let mut body = live
        .reap(&mut pool, false)
        .unwrap()
        .begin(head(200))
        .unwrap();
    assert_eq!(pool.running(), 1);
    let bytes = envelopes::wire(&envelopes::records());
    assert_eq!(body.write(bytes.as_bytes()), Ok(Flow::Ready));
    body.finish(End::Complete).unwrap();
    peer.closed.try_recv().unwrap();
    run(&worker, move |s| {
        assert!(matches!(
            s.poll_response(failed),
            Err(ReviewError::Agent(Failure::Interrupted))
        ));
        assert!(s.review_panel(failed).unwrap().diff.is_none());
        let proposal = (0..32)
            .find_map(|_| {
                let step = s.step_responses().unwrap();
                assert_eq!(step.review, accepted);
                match step.result.unwrap() {
                    ResponseStep::Delivery(DeliveryStep::Event(Event::Reviewing(p))) => Some(p),
                    ResponseStep::Delivery(DeliveryStep::Event(
                        Event::Receiving | Event::Ignored,
                    )) => None,
                    _ => panic!(),
                }
            })
            .unwrap();
        assert!(s.accept_review(&current(s), accepted, proposal).is_err());
        s.focus_review(s.review_panel(accepted).unwrap().focus_target())
            .unwrap();
        s.accept_review(&current(s), accepted, proposal).unwrap();
        assert_eq!(
            s.file(accepted.document).unwrap().document().text(),
            "private service_healthy other"
        );
        assert!(s.undo(accepted.document).unwrap());
        assert_eq!(s.file(failed.document).unwrap().document().undo_depth(), 0);
        let mut plan = s.plan().unwrap();
        s.save_plan(&mut plan).unwrap();
        close(s);
    });
    assert!(blocked.helper.running());
    pool.shutdown();
    assert_eq!(pool.running(), 1);
    assert!(blocked.reap(&mut pool, true).is_none());
    assert_eq!(pool.running(), 0);
    assert!(pool.reaped(&left, Exit::Clean).is_none());
    worker.shutdown().unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        assert!(s.active_tab().is_none());
        assert!(s.step_responses().is_none());
        assert!(s.poll_response(failed).is_err());
        assert!(s.poll_response(accepted).is_err());
        let notices = s.interrupted_reviews().unwrap();
        assert_eq!(notices.len(), 1);
        assert_eq!(
            Some(notices[0].attempt_number()),
            failed.run.attempt_number()
        );
        let plan = s.plan().unwrap();
        for (task, outcome) in [(first, Outcome::Interrupted), (second, Outcome::Accepted)] {
            let attempts = plan.task(task).unwrap().attempts();
            assert_eq!(attempts.len(), 1);
            assert_eq!(attempts[0].outcome(), outcome);
        }
        s.acknowledge_interruption(&notices[0]).unwrap();
        assert!(s.step_responses().is_none());
    });
    worker.shutdown().unwrap();
    for client in [&stalled, &peer] {
        assert!(client.sent.try_recv().is_err());
        assert!(client.closed.try_recv().is_err());
    }
    for name in ["file", "peer"] {
        assert_eq!(
            std::fs::read(dir.project.join(name)).unwrap(),
            TEXT.as_bytes()
        );
    }
}
