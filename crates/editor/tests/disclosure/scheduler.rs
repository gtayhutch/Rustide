use super::transport::wait_for;
use super::*;
use rustide_editor::agent::{
    Pause, Scripted,
    responses::{
        DeliveryStep, Revocation,
        transport::{CHUNK_BYTES, Ending, QUEUE_CAPACITY, SimulatedBroker, Simulation},
    },
};
use rustide_editor::workspace::controls::{Action, Invocation, Menu, Platform};
use rustide_editor::workspace::{FileError, RECOVERY_SLOTS, ResponseStep};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::sync_channel;
use std::time::Duration;

#[test]
fn losing_file_permission_after_eof_invalidates_focused_approval() {
    let dir = fixture();
    let mut worker = dir.worker();
    run(&worker, |s| {
        open(s);
        let host = Host::default();
        let allowed = Arc::new(AtomicBool::new(true));
        let policy = allowed.clone();
        let options = ResponseOptions::new(
            host.clone(),
            CardContext::Selection,
            Limits::default(),
            move |_| policy.load(Ordering::Acquire),
        );
        let id = s
            .prepare_tab_response(&current(s), "change", &[], options)
            .unwrap()
            .confirm(s, None)
            .unwrap();
        let turn = host.log.lock().unwrap().sent[0].0;
        let Event::Reviewing(proposal) = deliver(s, id, turn).unwrap() else {
            panic!()
        };
        s.focus_review(s.review_panel(id).unwrap().focus_target())
            .unwrap();
        allowed.store(false, Ordering::Release);
        assert!(matches!(
            s.accept_review(&current(s), id, proposal),
            Err(ReviewError::Agent(Failure::PermissionRevoked))
        ));
        allowed.store(true, Ordering::Release);
        assert!(s.accept_review(&current(s), id, proposal).is_err());
        assert_eq!(s.file(id.document).unwrap().document().text(), TEXT);
        assert!(s.review_panel(id).unwrap().diff.is_none());
        assert!(s.interrupted_reviews().unwrap().is_empty());
        assert_eq!(host.log.lock().unwrap().closed, 1);
        close(s);
    });
    worker.shutdown().unwrap();
}

fn four_tabs() -> Fixture {
    let dir = fixture();
    for path in ["second", "third", "fourth"] {
        std::fs::write(dir.project.join(path), TEXT).unwrap();
    }
    dir
}

fn select(s: &mut Session, path: &str) {
    s.open_tab(path).unwrap();
    s.set_view(
        &current(s),
        ViewState {
            anchor: 23,
            cursor: 8,
            ..ViewState::default()
        },
    )
    .unwrap();
}

fn selection<B: Broker>(broker: B) -> ResponseOptions<B> {
    ResponseOptions::new(broker, CardContext::Selection, Limits::default(), |_| true)
        .with_clock(|| Duration::ZERO)
}

fn launch(s: &mut Session, broker: SimulatedBroker) -> (ReviewId, Revocation) {
    let prompt = s
        .prepare_tab_response(&current(s), "change", &[], selection(broker))
        .unwrap();
    let stop = prompt.disclosure().revocation();
    (prompt.confirm(s, None).unwrap(), stop)
}

fn step(s: &mut Session, id: ReviewId) -> Result<ResponseStep, ReviewError> {
    let turn = s.step_responses().unwrap();
    assert_eq!(turn.review, id);
    turn.result
}

#[test]
fn four_tabs_share_rounds_across_silence_expiry_pressure_and_a_retry() {
    let dir = four_tabs();
    let mut worker = dir.worker();
    let records = envelopes::records();
    let bytes = envelopes::wire(&records).replace("\r\n", "\n");
    let (a, stalled) = Simulation::spawn(&[], 1, Ending::Stall).unwrap();
    let (c, busy) = Simulation::spawn(bytes.as_bytes(), 1, Ending::Clean).unwrap();
    let (d, fast) = Simulation::spawn(bytes.as_bytes(), CHUNK_BYTES, Ending::Clean).unwrap();
    let expire = Arc::new(AtomicBool::new(false));
    let clock = expire.clone();
    let (a, b, c, d) = run(&worker, move |s| {
        open(s);
        let (a, _) = launch(s, a);
        select(s, "second");
        let host = Host::default();
        let options = selection(host.clone()).with_clock(move || {
            if clock.load(Ordering::Acquire) {
                Limits::default().elapsed
            } else {
                Duration::ZERO
            }
        });
        let b = s
            .prepare_tab_response(&current(s), "change", &[], options)
            .unwrap()
            .confirm(s, None)
            .unwrap();
        let turn = host.log.lock().unwrap().sent[0].0;
        assert!(matches!(deliver(s, b, turn), Ok(Event::Reviewing(_))));
        select(s, "third");
        let (c, _) = launch(s, c);
        select(s, "fourth");
        let (d, _) = launch(s, d);
        (a, b, c, d)
    });
    wait_for(|| busy.backpressured() && fast.is_finished());
    let count = records.len();
    run(&worker, move |s| {
        for _ in 0..count {
            assert_eq!(
                step(s, a).unwrap(),
                ResponseStep::Delivery(DeliveryStep::Waiting)
            );
            assert_eq!(step(s, b).unwrap(), ResponseStep::Timer(State::Reviewing));
            assert!(matches!(
                step(s, c),
                Ok(ResponseStep::Delivery(
                    DeliveryStep::Waiting | DeliveryStep::Event(Event::Receiving)
                ))
            ));
            assert!(matches!(
                step(s, d),
                Ok(ResponseStep::Delivery(DeliveryStep::Event(
                    Event::Receiving | Event::Ignored
                )))
            ));
            assert_eq!(s.active_tab(), Some(d.document));
        }
        assert!(s.review_panel(d).unwrap().diff.is_none());
        assert_eq!(
            step(s, a).unwrap(),
            ResponseStep::Delivery(DeliveryStep::Waiting)
        );
        // Replace a not-yet-served slot. It cannot jump the queue.
        s.cancel_review(c).unwrap();
        s.select_tab(c.document).unwrap();
        let retry = s
            .prepare_tab_response(&current(s), "retry", &[], selection(Host::default()))
            .unwrap()
            .confirm(s, None)
            .unwrap();
        expire.store(true, Ordering::Release);
        assert_eq!(
            step(s, b).unwrap(),
            ResponseStep::Timer(State::Paused(Pause::TimeLimit))
        );
        assert!(s.review_panel(b).unwrap().diff.is_none());
        assert!(matches!(
            step(s, d),
            Ok(ResponseStep::Delivery(DeliveryStep::Event(
                Event::Reviewing(_)
            )))
        ));
        assert_eq!(s.active_tab(), Some(c.document));
        assert_eq!(
            s.review_panel(d).unwrap().diff.unwrap().after(),
            "service_healthy"
        );
        assert_eq!(
            step(s, a).unwrap(),
            ResponseStep::Delivery(DeliveryStep::Waiting)
        );
        assert_eq!(step(s, retry).unwrap(), ResponseStep::Timer(State::Running));
        assert!(s.poll_response(c).is_err());
        assert_eq!(step(s, d).unwrap(), ResponseStep::Timer(State::Reviewing));
        assert_eq!(s.shutdown_responses(), 3);
        assert!(s.step_responses().is_none());
        assert!(s.interrupted_reviews().unwrap().is_empty());
        close(s);
    });
    for control in [stalled, busy, fast] {
        wait_for(|| control.is_finished());
        control.join().unwrap();
    }
    worker.shutdown().unwrap();
}

#[test]
fn revoke_bypasses_full_queues_and_the_next_turn_survives_the_error() {
    let dir = four_tabs();
    let mut worker = dir.worker();
    let (broker, control) = Simulation::spawn(b"blocked", 1, Ending::Stall).unwrap();
    let (id, stop, next) = run(&worker, move |s| {
        open(s);
        let (id, stop) = launch(s, broker);
        select(s, "second");
        let next = s
            .prepare_tab_response(&current(s), "other", &[], selection(Host::default()))
            .unwrap()
            .confirm(s, None)
            .unwrap();
        (id, stop, next)
    });
    wait_for(|| control.backpressured());
    let (entered, ready) = sync_channel(1);
    let (release, gate) = sync_channel(1);
    let limit = Duration::from_secs(10);
    let held = worker
        .submit(move |_| {
            entered.send(()).unwrap();
            gate.recv_timeout(limit).unwrap();
        })
        .unwrap();
    ready.recv_timeout(limit).unwrap();
    let replies: Vec<_> = (0..RECOVERY_SLOTS)
        .map(|_| worker.submit(Session::step_responses).unwrap())
        .collect();
    assert!(matches!(
        worker.submit(Session::step_responses),
        Err(FileError::QueueFull)
    ));
    assert!(stop.revoke());
    assert!(!stop.revoke());
    wait_for(|| control.is_finished());
    assert_eq!(control.chunks_sent(), QUEUE_CAPACITY);
    control.join().unwrap();
    release.send(()).unwrap();
    held.recv_timeout(limit).unwrap();
    for (i, reply) in replies.into_iter().enumerate() {
        let turn = reply.recv_timeout(limit).unwrap().unwrap();
        if i == 0 {
            assert_eq!(turn.review, id);
            assert!(matches!(
                turn.result,
                Err(ReviewError::Agent(Failure::PermissionRevoked))
            ));
        } else {
            assert_eq!(turn.review, next);
            assert_eq!(turn.result.unwrap(), ResponseStep::Timer(State::Running));
        }
    }
    run(&worker, move |s| {
        assert_eq!(
            s.review_panel(id).unwrap().state,
            State::Failed(Failure::PermissionRevoked)
        );
        assert!(s.interrupted_reviews().unwrap().is_empty());
        assert_eq!(s.shutdown_responses(), 1);
        close(s);
    });
    worker.shutdown().unwrap();
}

#[test]
fn an_open_approval_cannot_outrun_revocation_or_revoke_a_later_edit() {
    let dir = fixture();
    let mut worker = dir.worker();
    run(&worker, |s| {
        open(s);
        for revoke in [true, false] {
            let host = Host::default();
            let armed = Arc::new(Mutex::new(None::<Revocation>));
            let clock = armed.clone();
            let opts = options(&host).with_clock(move || {
                if let Some(signal) = clock.lock().unwrap().take() {
                    assert!(signal.revoke());
                }
                Duration::ZERO
            });
            let prompt = s
                .prepare_tab_response(&current(s), "edit", &[], opts)
                .unwrap();
            let stop = prompt.disclosure().revocation();
            let id = prompt.confirm(s, None).unwrap();
            let turn = host.log.lock().unwrap().sent[0].0;
            assert!(matches!(deliver(s, id, turn), Ok(Event::Reviewing(_))));
            s.focus_review(s.review_panel(id).unwrap().focus_target())
                .unwrap();
            let controls = s.controls(Platform::Windows).unwrap();
            let action = controls
                .menu(Menu::Review)
                .find(|row| row.action() == Action::AcceptProposal)
                .unwrap();
            let Invocation::Approval(approval) = s.invoke(action).unwrap() else {
                panic!()
            };
            if revoke {
                *armed.lock().unwrap() = Some(stop.clone());
                assert!(matches!(
                    approval.confirm(s),
                    Err(ReviewError::Agent(Failure::PermissionRevoked))
                ));
                assert_eq!(s.file(id.document).unwrap().document().undo_depth(), 0);
            } else {
                approval.confirm(s).unwrap();
                assert_eq!(s.file(id.document).unwrap().document().undo_depth(), 1);
                assert!(s.undo(id.document).unwrap());
            }
            assert!(!stop.revoke());
            assert_eq!(s.file(id.document).unwrap().document().text(), TEXT);
            assert!(s.interrupted_reviews().unwrap().is_empty());
        }
        close(s);
    });
    worker.shutdown().unwrap();
}

#[test]
fn shutdown_cancels_live_card_and_producer_but_preserves_drafts_and_interruptions() {
    let dir = four_tabs();
    let mut worker = dir.worker();
    let (broker, busy) = Simulation::spawn(b"blocked", 1, Ending::Stall).unwrap();
    let (pending, asleep) = Simulation::spawn(&[], 1, Ending::Stall).unwrap();
    let (task, card, active, interrupted, prompt) = run(&worker, move |s| {
        open(s);
        let mut plan = s.plan().unwrap();
        let task = plan.create("local", "change").unwrap();
        s.save_plan(&mut plan).unwrap();
        let focus = plan.focus_card(task).unwrap();
        let host = Host::default();
        let card = s
            .prepare_card_response(&plan, focus, &current(s), options(&host))
            .unwrap()
            .confirm(s, Some(&plan))
            .unwrap();
        let turn = host.log.lock().unwrap().sent[0].0;
        assert!(matches!(deliver(s, card, turn), Ok(Event::Reviewing(_))));
        select(s, "second");
        let (active, _) = launch(s, broker);
        select(s, "third");
        let interrupted = s
            .prepare_tab_response(&current(s), "other", &[], selection(Host::default()))
            .unwrap()
            .confirm(s, None)
            .unwrap();
        s.interrupt_review(interrupted).unwrap();
        select(s, "fourth");
        s.replace(current(s).id(), 0..0, "draft ").unwrap();
        let opts = selection(pending);
        let prompt = s
            .prepare_tab_response(&current(s), "change", &[], opts)
            .unwrap();
        (task, card, active, interrupted, prompt)
    });
    wait_for(|| busy.backpressured());
    assert!(matches!(worker.shutdown(), Err(FileError::FilesOpen)));
    run(&worker, move |s| {
        assert_eq!(s.review_panel(card).unwrap().state, State::Reviewing);
        assert_eq!(s.review_panel(active).unwrap().state, State::Running);
        assert_eq!(s.shutdown_responses(), 2);
        assert_eq!(s.shutdown_responses(), 0);
        assert!(s.step_responses().is_none());
        for id in [card, active] {
            let panel = s.review_panel(id).unwrap();
            assert_eq!(panel.state, State::Cancelled);
            assert!(panel.diff.is_none());
            assert!(s.poll_response(id).is_err());
        }
        assert!(
            s.file(current(s).id())
                .unwrap()
                .document()
                .text()
                .starts_with("draft ")
        );
        assert!(s.take_review_cleanup_error().is_none());
    });
    wait_for(|| busy.is_finished() && asleep.is_finished());
    assert!(asleep.dispatched().is_none());
    busy.join().unwrap();
    asleep.join().unwrap();
    run(&worker, move |s| {
        assert!(matches!(
            prompt.confirm(s, None),
            Err(ReviewError::ResponsesClosed)
        ));
        assert!(matches!(
            s.prepare_tab_response(&current(s), "other", &[], options(&Host::default())),
            Err(ReviewError::ResponsesClosed)
        ));
        let mut plan = s.plan().unwrap();
        let focus = plan.focus_card(task).unwrap();
        assert!(matches!(
            s.prepare_card_response(&plan, focus, &current(s), options(&Host::default())),
            Err(ReviewError::ResponsesClosed)
        ));
        let local = s
            .start_review(&current(s), "local", Scripted::new([]), Limits::default())
            .unwrap();
        assert!(s.step_responses().is_none());
        s.cancel_review(local).unwrap();
        close(s);
    });
    assert!(matches!(worker.shutdown(), Err(FileError::UnsavedAttempts)));
    run(&worker, move |s| {
        let mut plan = s.plan().unwrap();
        s.save_plan(&mut plan).unwrap();
        assert_eq!(
            plan.task(task).unwrap().attempts()[0].outcome(),
            Outcome::Cancelled
        );
    });
    worker.shutdown().unwrap();

    let mut worker = dir.worker();
    run(&worker, move |s| {
        let notices = s.interrupted_reviews().unwrap();
        assert_eq!(notices.len(), 1);
        assert_eq!(
            Some(notices[0].attempt_number()),
            interrupted.run.attempt_number()
        );
        s.acknowledge_interruption(&notices[0]).unwrap();
        assert_eq!(
            s.plan().unwrap().task(task).unwrap().attempts()[0].outcome(),
            Outcome::Cancelled
        );
        open(s);
        let id = tab_prompt(s, &Host::default()).confirm(s, None).unwrap();
        s.cancel_review(id).unwrap();
        close(s);
    });
    worker.shutdown().unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.project.join("fourth")).unwrap(),
        TEXT
    );
}

struct SwitchingHost {
    changed: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
}

impl Broker for SwitchingHost {
    fn account(&self) -> &str {
        if self.changed.load(Ordering::Acquire) {
            "other"
        } else {
            "local"
        }
    }
    fn authorize(&mut self) -> Result<(), Access> {
        Ok(())
    }
    fn start(self, _: Dispatch<'_>) -> Result<Delivery, Access> {
        assert_eq!(self.account(), "local");
        Ok(Delivery::direct(move || {
            self.closed.store(true, Ordering::Release)
        }))
    }
}

#[test]
fn final_policy_check_cannot_redirect_the_send_and_close_can_withdraw_permission() {
    let dir = fixture();
    let mut worker = dir.worker();
    run(&worker, |s| {
        open(s);
        for switch in [false, true] {
            let changed = Arc::new(AtomicBool::new(false));
            let closed = Arc::new(AtomicBool::new(false));
            let broker = SwitchingHost {
                changed: changed.clone(),
                closed: closed.clone(),
            };
            let calls = std::cell::Cell::new(0);
            let opts = ResponseOptions::new(
                broker,
                CardContext::Selection,
                Limits::default(),
                move |_| {
                    calls.set(calls.get() + 1);
                    if switch && calls.get() == 4 {
                        changed.store(true, Ordering::Release);
                    }
                    !closed.load(Ordering::Acquire)
                },
            );
            let prompt = s
                .prepare_tab_response(&current(s), "change", &[], opts)
                .unwrap();
            let result = prompt.confirm(s, None);
            if switch {
                assert!(matches!(
                    result,
                    Err(ReviewError::Response(
                        rustide_editor::agent::responses::Error::Account
                    ))
                ));
            } else {
                let id = result.unwrap();
                let turn = TurnId {
                    run: id.run,
                    number: 1,
                };
                assert!(matches!(
                    deliver(s, id, turn),
                    Err(ReviewError::Agent(Failure::PermissionRevoked))
                ));
                assert!(s.review_panel(id).unwrap().diff.is_none());
            }
            assert!(s.interrupted_reviews().unwrap().is_empty());
        }
        close(s);
    });
    worker.shutdown().unwrap();
}
