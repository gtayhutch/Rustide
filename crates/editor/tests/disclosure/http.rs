#[path = "http/setup.rs"]
mod setup;

use super::*;
use rustide_editor::agent::responses::{
    DeliveryStep, ENDPOINT, Error,
    credentials::{Account, CredentialBroker, CredentialHost, Permit},
    http::{End, Flow, Head, Protocol, Rejection, Response, Settings},
    transport::QUEUE_CAPACITY,
};
use rustide_editor::workspace::{FileError, RECOVERY_SLOTS, ResponseStep};
use std::sync::mpsc::{Receiver, sync_channel};
use std::time::Duration;

const LIMIT: Duration = Duration::from_secs(10);

struct Client {
    host: CredentialHost,
    sent: Receiver<Response>,
    closed: Receiver<()>,
}

impl Client {
    fn new(result: Result<(), Access>) -> Self {
        Self::with_host(CredentialHost::with_clock(|| Duration::ZERO), result)
    }

    fn with_host(mut host: CredentialHost, result: Result<(), Access>) -> Self {
        let (tx, sent) = sync_channel(1);
        let (stop, closed) = sync_channel(1);
        host.select(
            Account::new("user", "org", "project", "host").unwrap(),
            Duration::from_secs(60),
            move |_| {
                let tx = tx.clone();
                let stop = stop.clone();
                Permit::http(
                    Settings::STRICT,
                    move || stop.try_send(()).unwrap(),
                    move |request, input| {
                        assert_eq!(request.remaining(), LIMIT);
                        assert!(
                            request.body().contains("service_started")
                                && !request.body().contains("private")
                        );
                        tx.try_send(input).unwrap();
                        result
                    },
                )
            },
        )
        .unwrap();
        Self { host, sent, closed }
    }

    fn options(&mut self) -> ResponseOptions<CredentialBroker> {
        let limits = Limits {
            elapsed: LIMIT,
            ..Limits::default()
        };
        ResponseOptions::new(
            self.host.broker().unwrap(),
            CardContext::Selection,
            limits,
            |_| true,
        )
        .with_clock(|| Duration::ZERO)
    }
}

fn head(status: u16) -> Head<'static> {
    Head {
        endpoint: ENDPOINT,
        verified_tls: true,
        redirects: 0,
        protocol: Protocol::Http2,
        status,
        fields: &[("content-type", "text/event-stream")],
    }
}

fn deliver_edit(response: Response) {
    let mut body = response.begin(head(200)).unwrap();
    let bytes = envelopes::wire(&envelopes::records());
    assert_eq!(body.write(bytes.as_bytes()), Ok(Flow::Ready));
    body.finish(End::Complete).unwrap();
}

fn await_proposal(s: &mut Session, id: ReviewId) -> rustide_editor::agent::ProposalId {
    (0..32)
        .find_map(|_| {
            let turn = s.step_responses().unwrap();
            assert_eq!(turn.review, id);
            match turn.result.unwrap() {
                ResponseStep::Delivery(DeliveryStep::Event(Event::Reviewing(p))) => Some(p),
                ResponseStep::Delivery(DeliveryStep::Event(Event::Receiving | Event::Ignored)) => {
                    None
                }
                _ => panic!(),
            }
        })
        .unwrap()
}

fn approve_and_undo(s: &mut Session, id: ReviewId) {
    let proposal = await_proposal(s, id);
    assert!(s.accept_review(&current(s), id, proposal).is_err());
    s.focus_review(s.review_panel(id).unwrap().focus_target())
        .unwrap();
    s.accept_review(&current(s), id, proposal).unwrap();
    assert_eq!(
        s.file(id.document).unwrap().document().text(),
        "private service_healthy other"
    );
    assert!(s.undo(id.document).unwrap());
}

#[test]
fn a_redirect_retires_the_attempt_and_only_a_fresh_card_can_apply_the_edit() {
    let dir = fixture();
    let mut worker = dir.worker();
    run(&worker, |s| {
        open(s);
        let mut client = Client::new(Ok(()));
        let prompt = s
            .prepare_tab_response(&current(s), "change", &[], client.options())
            .unwrap();
        assert!(client.sent.try_recv().is_err());
        let stale = prompt.confirm(s, None).unwrap();
        let denied = Failure::Http(Rejection::Redirect);
        assert_eq!(
            client.sent.try_recv().unwrap().begin(head(307)).err(),
            Some(denied)
        );
        assert!(matches!(s.poll_response(stale),Err(ReviewError::Agent(reason)) if reason==denied));
        assert!(s.interrupted_reviews().unwrap().is_empty());
        assert!(client.sent.try_recv().is_err());
        client.closed.try_recv().unwrap();

        let mut plan = s.plan().unwrap();
        let task = plan.create("local task", "change").unwrap();
        s.save_plan(&mut plan).unwrap();
        let focus = plan.focus_card(task).unwrap();
        let prompt = s
            .prepare_card_response(&plan, focus, &current(s), client.options())
            .unwrap();
        assert!(client.sent.try_recv().is_err());
        let id = prompt.confirm(s, Some(&plan)).unwrap();
        assert!(s.cancel_review(stale).is_err());
        deliver_edit(client.sent.try_recv().unwrap());
        client.closed.try_recv().unwrap();
        approve_and_undo(s, id);
        s.save_plan(&mut plan).unwrap();
        assert_eq!(
            plan.task(task).unwrap().attempts()[0].outcome(),
            Outcome::Accepted
        );
        assert!(client.closed.try_recv().is_err());
        close(s);
    });
    worker.shutdown().unwrap();
}

#[test]
fn sign_out_wakes_the_host_even_when_both_queues_are_full() {
    let dir = fixture();
    let mut worker = dir.worker();
    let mut client = Client::new(Ok(()));
    let options = client.options();
    let id = run(&worker, move |s| {
        open(s);
        s.prepare_tab_response(&current(s), "change", &[], options)
            .unwrap()
            .confirm(s, None)
            .unwrap()
    });
    let mut body = client.sent.try_recv().unwrap().begin(head(200)).unwrap();
    for _ in 1..QUEUE_CAPACITY {
        assert_eq!(body.write(b":"), Ok(Flow::Ready));
    }
    assert_eq!(body.write(b":"), Ok(Flow::Backpressured));
    let (entered, ready) = sync_channel(1);
    let (release, gate) = sync_channel(1);
    let held = worker
        .submit(move |_| {
            entered.send(()).unwrap();
            gate.recv_timeout(LIMIT).unwrap();
        })
        .unwrap();
    ready.recv_timeout(LIMIT).unwrap();
    let replies: Vec<_> = (0..RECOVERY_SLOTS)
        .map(|_| worker.submit(Session::step_responses).unwrap())
        .collect();
    assert!(matches!(
        worker.submit(Session::step_responses),
        Err(FileError::QueueFull)
    ));
    client.host.sign_out();
    client.closed.try_recv().unwrap();
    assert_eq!(body.flush(), Err(Failure::NotRunning));
    assert_eq!(body.write(b"late"), Err(Failure::NotRunning));
    assert_eq!(body.finish(End::Complete), Err(Failure::NotRunning));
    release.send(()).unwrap();
    held.recv_timeout(LIMIT).unwrap();
    let mut replies = replies.into_iter();
    let first = replies
        .next()
        .unwrap()
        .recv_timeout(LIMIT)
        .unwrap()
        .unwrap();
    assert_eq!(first.review, id);
    assert!(matches!(
        first.result,
        Err(ReviewError::Agent(Failure::PermissionRevoked))
    ));
    for reply in replies {
        assert!(reply.recv_timeout(LIMIT).unwrap().is_none());
    }
    run(&worker, move |s| {
        assert!(s.review_panel(id).unwrap().diff.is_none());
        assert!(s.interrupted_reviews().unwrap().is_empty());
        close(s);
    });
    worker.shutdown().unwrap();
    assert!(client.closed.try_recv().is_err());
}

#[test]
fn a_truncated_success_or_uncertain_send_only_leaves_a_restart_notice() {
    for uncertain in [true, false] {
        let dir = fixture();
        let mut worker = dir.worker();
        run(&worker, move |s| {
            open(s);
            let mut client = Client::new(if uncertain {
                Err(Access::Uncertain)
            } else {
                Ok(())
            });
            let result = s
                .prepare_tab_response(&current(s), "change", &[], client.options())
                .unwrap()
                .confirm(s, None);
            let input = client.sent.try_recv().unwrap();
            if uncertain {
                assert!(matches!(
                    result,
                    Err(ReviewError::Response(Error::Access(Access::Uncertain)))
                ));
                assert_eq!(input.begin(head(200)).err(), Some(Failure::NotRunning));
            } else {
                let id = result.unwrap();
                let bytes = envelopes::wire(&envelopes::records());
                let length = (bytes.len() + 1).to_string();
                let fields = [
                    ("Content-Type", "text/event-stream"),
                    ("Content-Length", &length),
                ];
                let mut body = input
                    .begin(Head {
                        fields: &fields,
                        ..head(200)
                    })
                    .unwrap();
                assert_eq!(body.write(bytes.as_bytes()), Ok(Flow::Ready));
                assert_eq!(body.finish(End::Complete), Err(Failure::Interrupted));
                for _ in 0..32 {
                    match s.poll_response(id) {
                        Ok(DeliveryStep::Event(Event::Receiving | Event::Ignored)) => (),
                        Err(ReviewError::Agent(Failure::Interrupted)) => break,
                        _ => panic!(),
                    }
                }
                let panel = s.review_panel(id).unwrap();
                assert_eq!(panel.state, State::Failed(Failure::Interrupted));
                assert_eq!(panel.meter.output_tokens, Some(12));
                assert!(panel.diff.is_none());
            }
            client.closed.try_recv().unwrap();
            assert!(client.sent.try_recv().is_err());
            assert_eq!(s.interrupted_reviews().unwrap().len(), 1);
            assert_eq!(s.file(current(s).id()).unwrap().document().undo_depth(), 0);
            close(s);
        });
        worker.shutdown().unwrap();
        let mut worker = dir.worker();
        run(&worker, |s| {
            let notices = s.interrupted_reviews().unwrap();
            assert_eq!(notices.len(), 1);
            assert!(s.step_responses().is_none());
            s.acknowledge_interruption(&notices[0]).unwrap();
        });
        worker.shutdown().unwrap();
    }
}

#[test]
fn cancellation_and_shutdown_close_before_headers_and_block_late_delivery() {
    let dir = fixture();
    let mut worker = dir.worker();
    run(&worker, |s| {
        open(s);
        let mut client = Client::new(Ok(()));
        for shutdown in [false, true] {
            let id = s
                .prepare_tab_response(&current(s), "change", &[], client.options())
                .unwrap()
                .confirm(s, None)
                .unwrap();
            let input = client.sent.try_recv().unwrap();
            if shutdown {
                assert_eq!(s.shutdown_responses(), 1);
            } else {
                s.cancel_review(id).unwrap();
            }
            client.closed.try_recv().unwrap();
            assert_eq!(input.begin(head(200)).err(), Some(Failure::NotRunning));
            assert!(client.closed.try_recv().is_err());
            assert!(s.poll_response(id).is_err());
        }
        assert!(s.interrupted_reviews().unwrap().is_empty());
        close(s);
    });
    worker.shutdown().unwrap();
}
