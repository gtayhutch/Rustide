//! The test thread owns the process handles. The session worker never waits
//! for a child, the stop signal, an exit notification or a thread join.
#[path = "../../support/setup_child.rs"]
mod fixture_process;
#[path = "loss.rs"]
mod loss;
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
    deliver_edit(live.reap(&mut pool, false).unwrap());
    assert_eq!(pool.running(), 1);
    peer.closed.try_recv().unwrap();
    run(&worker, move |s| {
        assert!(matches!(
            s.poll_response(failed),
            Err(ReviewError::Agent(Failure::Interrupted))
        ));
        assert!(s.review_panel(failed).unwrap().diff.is_none());
        approve_and_undo(s, accepted);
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

#[test]
fn expiry_while_draining_requires_a_fresh_card_decision_after_restart() {
    use std::sync::atomic::{AtomicU64, Ordering};

    const TEST: &str =
        "http::setup::expiry_while_draining_requires_a_fresh_card_decision_after_restart";
    if Helper::serve() {
        return;
    }
    let dir = fixture();
    std::fs::write(dir.project.join("peer"), TEXT).unwrap();
    let mut worker = dir.worker();
    let seconds = Arc::new(AtomicU64::new(0));
    let clock = seconds.clone();
    let host =
        CredentialHost::with_clock(move || Duration::from_secs(clock.load(Ordering::Acquire)));
    let mut client = Client::with_host(host, Ok(()));
    let mut peer = Client::new(Ok(()));
    let old_selection = client.options();
    let (a, b) = (client.options(), peer.options());
    let (task, card, other) = run(&worker, move |s| {
        open(s);
        let mut plan = s.plan().unwrap();
        let task = plan.create("local task", "change").unwrap();
        s.save_plan(&mut plan).unwrap();
        let focus = plan.focus_card(task).unwrap();
        let card = s
            .prepare_card_response(&plan, focus, &current(s), a)
            .unwrap()
            .confirm(s, Some(&plan))
            .unwrap();
        let view = current(s).view();
        s.open_tab("peer").unwrap();
        s.set_view(&current(s), view).unwrap();
        let other = s
            .prepare_tab_response(&current(s), "change", &[], b)
            .unwrap()
            .confirm(s, None)
            .unwrap();
        (task, card, other)
    });

    let mut pool = Supervisor::default();
    let expired = pool.enqueue(client.sent.try_recv().unwrap()).unwrap();
    let stopped = pool.enqueue(peer.sent.try_recv().unwrap()).unwrap();
    let live = Setup::launch(&mut pool, TEST, "ready").unwrap();
    let mut delayed = Setup::launch(&mut pool, TEST, "ready").unwrap();
    assert!(live.ticket == expired && delayed.ticket == stopped);
    assert!(live.helper.ready() && pool.ready(&expired));
    pool.interrupt(&stopped);
    peer.closed.try_recv().unwrap();
    // The peer's exit is still outstanding. Only the trusted setup clock
    // advances, so expiry cannot be masked by the editor's own timer.
    seconds.store(LIMIT.as_secs() - 1, Ordering::Release);
    pool.tick();
    assert_eq!(pool.status(&expired), Some(Status::Ready));
    assert!(client.closed.try_recv().is_err());
    seconds.store(LIMIT.as_secs(), Ordering::Release);
    pool.tick();
    client.closed.try_recv().unwrap();
    for ticket in [&expired, &stopped] {
        assert_eq!(pool.status(ticket), Some(Status::Stopping));
    }

    // A separate HTTP fixture is past its headers, waiting for body bytes.
    // Session shutdown must close it independently of the two children.
    let mut delivery = Client::new(Ok(()));
    let options = delivery.options();
    let pending = client.options();
    let (in_flight, stale_prompt) = run(&worker, move |s| {
        for id in [other, card] {
            assert!(matches!(
                s.poll_response(id),
                Err(ReviewError::Agent(Failure::Interrupted))
            ));
            assert!(s.review_panel(id).unwrap().diff.is_none());
        }
        let mut plan = s.plan().unwrap();
        s.save_plan(&mut plan).unwrap();
        let in_flight = s
            .prepare_tab_response(&current(s), "change", &[], options)
            .unwrap()
            .confirm(s, None)
            .unwrap();
        s.select_tab(card.document).unwrap();
        let focus = plan.focus_card(task).unwrap();
        let stale = s
            .prepare_card_response(&plan, focus, &current(s), pending)
            .unwrap();
        (in_flight, stale)
    });
    let mut old_body = delivery.sent.try_recv().unwrap().begin(head(200)).unwrap();
    run(&worker, move |s| {
        assert_eq!(s.shutdown_responses(), 1);
        assert_eq!(s.shutdown_responses(), 0);
        assert_eq!(s.review_panel(in_flight).unwrap().state, State::Cancelled);
        assert!(s.step_responses().is_none());
        close(s);
    });
    delivery.closed.try_recv().unwrap();
    pool.shutdown();
    worker.shutdown().unwrap();
    assert_eq!(pool.running(), 2);
    assert!(delayed.helper.running() && delayed.helper.ready());
    assert!(!pool.ready(&stopped));
    assert!(delayed.reap(&mut pool, false).is_none());
    assert_eq!(pool.running(), 1);
    assert!(live.reap(&mut pool, false).is_none());
    assert_eq!(pool.running(), 0);

    // Reselect the exact same recipients on the same host, before login
    // expiry, so the old broker would still work if selection leaked.
    let mut fresh = Client::with_host(client.host, Ok(()));
    let options = fresh.options();
    let mut worker = dir.worker();
    let (plan, prompt) = run(&worker, move |s| {
        assert!(s.active_tab().is_none() && s.step_responses().is_none());
        let notices = s.interrupted_reviews().unwrap();
        assert_eq!(notices.len(), 2);
        for id in [other, card] {
            let notice = notices
                .iter()
                .find(|n| Some(n.attempt_number()) == id.run.attempt_number())
                .unwrap();
            s.acknowledge_interruption(notice).unwrap();
        }
        open(s);
        let mut plan = s.plan().unwrap();
        assert_eq!(
            plan.task(task).unwrap().attempts()[0].outcome(),
            Outcome::Interrupted
        );
        assert!(matches!(
            stale_prompt.confirm(s, Some(&plan)),
            Err(ReviewError::File(FileError::NotOpen))
        ));
        let focus = plan.focus_card(task).unwrap();
        let stale = s
            .prepare_card_response(&plan, focus, &current(s), old_selection)
            .unwrap();
        assert!(matches!(
            stale.confirm(s, Some(&plan)),
            Err(ReviewError::Response(Error::Agent(
                Failure::PermissionRevoked
            )))
        ));
        let focus = plan.focus_card(task).unwrap();
        let prompt = s
            .prepare_card_response(&plan, focus, &current(s), options)
            .unwrap();
        (plan, prompt)
    });
    assert!(client.sent.try_recv().is_err() && fresh.sent.try_recv().is_err());
    let retry = run(&worker, move |s| prompt.confirm(s, Some(&plan)).unwrap());
    assert_ne!(retry.run.attempt_number(), card.run.attempt_number());
    let mut next = Supervisor::default();
    let ticket = next.enqueue(fresh.sent.try_recv().unwrap()).unwrap();
    let setup = Setup::launch(&mut next, TEST, "ready").unwrap();
    for stale in [&expired, &stopped] {
        assert!(!next.ready(stale));
        next.interrupt(stale);
        assert!(next.reaped(stale, Exit::Clean).is_none());
    }
    assert_eq!(next.status(&ticket), Some(Status::Starting));
    let late = envelopes::wire(&envelopes::records());
    assert_eq!(old_body.write(late.as_bytes()), Err(Failure::NotRunning));
    assert_eq!(old_body.finish(End::Complete), Err(Failure::NotRunning));
    assert!(setup.helper.ready() && next.ready(&ticket));
    deliver_edit(setup.reap(&mut next, false).unwrap());
    fresh.closed.try_recv().unwrap();
    run(&worker, move |s| {
        for stale in [card, other, in_flight] {
            assert!(s.poll_response(stale).is_err());
        }
        approve_and_undo(s, retry);
        assert!(s.interrupted_reviews().unwrap().is_empty());
        let mut plan = s.plan().unwrap();
        s.save_plan(&mut plan).unwrap();
        let attempts = plan.task(task).unwrap().attempts();
        assert_eq!(attempts.len(), 2);
        assert_eq!(attempts[0].outcome(), Outcome::Interrupted);
        assert_eq!(attempts[1].outcome(), Outcome::Accepted);
        close(s);
    });
    worker.shutdown().unwrap();
    for c in [&peer, &delivery, &fresh] {
        assert!(c.sent.try_recv().is_err() && c.closed.try_recv().is_err());
    }
    assert!(client.sent.try_recv().is_err() && client.closed.try_recv().is_err());
    for name in ["file", "peer"] {
        assert_eq!(
            std::fs::read(dir.project.join(name)).unwrap(),
            TEXT.as_bytes()
        );
    }
}
