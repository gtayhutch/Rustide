//! Use the same planning, diagram, file and approval steps as the scripted
//! exit. Only the provider and the way its output reaches review change.
use super::*;
use crate::envelopes;
use rustide_editor::agent::responses::{
    DeliveryStep, ENDPOINT, MODEL,
    credentials::{Account, CredentialHost, Permit},
    http::{Body, End, Flow, Head, Protocol, Response, Settings},
};
use rustide_editor::workspace::{ResponseOptions, ResponseStep};
use std::path::Path;
use std::sync::mpsc::{Receiver, sync_channel};
use std::time::Duration;

const TYPE: (&str, &str) = ("Content-Type", "text/event-stream; charset=utf-8");

struct Replay {
    host: CredentialHost,
    issued: Arc<AtomicUsize>,
    sent: Receiver<(TurnId, String, Response)>,
    closed: Receiver<()>,
}

impl Replay {
    fn new() -> Self {
        let mut host = CredentialHost::with_clock(|| Duration::ZERO);
        let issued = Arc::new(AtomicUsize::new(0));
        let count = issued.clone();
        let (submit, sent) = sync_channel(1);
        let (stop, closed) = sync_channel(1);
        host.select(
            Account::new("reviewer", "org", "demo", "offline").unwrap(),
            Duration::from_secs(90),
            move |_| {
                count.fetch_add(1, Ordering::Relaxed);
                let submit = submit.clone();
                let stop = stop.clone();
                Permit::http(
                    Settings::STRICT,
                    move || stop.try_send(()).unwrap(),
                    move |request, response| {
                        assert_eq!(request.endpoint(), ENDPOINT);
                        assert_eq!(request.model(), MODEL);
                        assert_eq!(request.remaining(), Duration::from_secs(90));
                        submit
                            .try_send((request.turn(), request.body().to_owned(), response))
                            .unwrap();
                        Ok(())
                    },
                )
            },
        )
        .unwrap();
        Self {
            host,
            issued,
            sent,
            closed,
        }
    }

    fn start(&mut self, s: &mut Session, plan: &mut Plan, task: TaskId) -> (ReviewId, Response) {
        let prior = self.issued.load(Ordering::Relaxed);
        let mut options = ResponseOptions::new(
            self.host.broker().unwrap(),
            CardContext::Selection,
            Limits::default(),
            |path| path == Path::new(FILE),
        )
        .with_clock(|| Duration::ZERO);
        options.include_check(0).unwrap();
        let current = tab(s);
        let focus = plan.focus_card(task).unwrap();
        let prompt = s
            .prepare_card_response(plan, focus, &current, options)
            .unwrap();
        assert_eq!(prompt.task(), Some(task));
        assert_eq!(prompt.title(), Some(TITLE));
        assert_eq!(prompt.path(), Path::new(FILE));
        let show = prompt.disclosure();
        assert_eq!(show.recipients().unwrap().service(), "offline");
        assert_eq!(show.account(), "reviewer");
        assert_eq!(show.range(), current.view().anchor..current.view().cursor);
        assert_eq!(show.selection(), BEFORE);
        assert_eq!(show.goal(), format!("{GOAL}\n\nAcceptance check\n{CHECK}"));
        assert_eq!(show.instructions().len(), 1);
        assert_eq!(show.limits().turns, 1);
        let disclosed = show.body().to_owned();
        let messages = format!(
            r#"{{"role":"user","content":"{GOAL}\n\nAcceptance check\n{CHECK}"}},{{"role":"user","content":"{BEFORE}"}}]"#
        );
        assert!(disclosed.contains(&messages));
        assert_eq!(disclosed.matches(r#""role":"#).count(), 3);
        for private in [
            FILE,
            TITLE,
            "Preserve the declared",
            "private_probe",
            "Startup race",
            "developer note",
            "café",
        ] {
            assert!(!disclosed.contains(private));
        }
        assert_eq!(self.issued.load(Ordering::Relaxed), prior);
        assert!(self.sent.try_recv().is_err());
        let id = prompt.confirm(s, Some(plan)).unwrap();
        assert_eq!(self.issued.load(Ordering::Relaxed), prior + 1);
        let (turn, body, response) = self.sent.try_recv().unwrap();
        assert_eq!(
            turn,
            TurnId {
                run: id.run,
                number: 1
            }
        );
        assert!(body == disclosed);
        assert!(self.sent.try_recv().is_err());
        assert!(self.closed.try_recv().is_err());
        (id, response)
    }

    fn propose(
        &mut self,
        s: &mut Session,
        plan: &mut Plan,
        task: TaskId,
    ) -> (ReviewId, ProposalId) {
        let (id, input) = self.start(s, plan, task);
        let bytes = wire(id);
        let length = bytes.len().to_string();
        let fixed = [TYPE, ("Content-Length", length.as_str())];
        let chunked = [TYPE, ("Transfer-Encoding", "chunked")];
        let head = match self.issued.load(Ordering::Relaxed) {
            1 => Head {
                protocol: Protocol::Http11,
                fields: &fixed,
                ..ok()
            },
            2 => Head {
                protocol: Protocol::Http11,
                fields: &chunked,
                ..ok()
            },
            3 => ok(),
            _ => panic!("unexpected dispatch"),
        };
        let mut body = input.begin(head).unwrap();
        stream(s, id, &mut body, &bytes);
        let pending = s.request_comparison(&tab(s)).unwrap();
        assert!(self.closed.try_recv().is_err());
        body.finish(End::Complete).unwrap();
        self.closed.try_recv().unwrap();
        let DeliveryStep::Event(Event::Reviewing(proposal)) = step(s, id) else {
            panic!()
        };
        assert!(s.finish_comparison(pending.analyze()).is_err());
        let linked = s.card_reviews(plan, task).unwrap();
        let live = linked.iter().find(|r| r.id == id).unwrap();
        assert!(live.attached && !live.published);
        assert_eq!(live.state, State::Reviewing);
        assert_eq!(live.turns, 1);
        assert!(self.closed.try_recv().is_err());
        (id, proposal)
    }
}

fn wire(id: ReviewId) -> String {
    let n = id.run.attempt_number().unwrap();
    envelopes::wire(&envelopes::records())
        .replace("resp_fixture", &format!("resp_{n}"))
        .replace("msg_fixture", &format!("msg_{n}"))
}

fn ok() -> Head<'static> {
    Head {
        endpoint: ENDPOINT,
        verified_tls: true,
        redirects: 0,
        protocol: Protocol::Http2,
        status: 200,
        fields: &[TYPE],
    }
}

fn step(s: &mut Session, id: ReviewId) -> DeliveryStep {
    let turn = s.step_responses().unwrap();
    assert_eq!(turn.review, id);
    let ResponseStep::Delivery(step) = turn.result.unwrap() else {
        panic!()
    };
    step
}

// Retain a chunk across queue pressure. The final model event is deliberately
// consumed before the HTTP end signal, so the intermediate state is observable.
fn stream(s: &mut Session, id: ReviewId, body: &mut Body, bytes: &str) {
    let mut pressure = false;
    let mut steps = 0;
    let mut advance = |s: &mut Session| {
        steps += 1;
        assert!(steps < 128);
        match step(s, id) {
            DeliveryStep::Event(Event::Receiving | Event::Ignored) => true,
            DeliveryStep::Waiting => false,
            _ => panic!("unexpected review before end of response"),
        }
    };
    for chunk in bytes.as_bytes().chunks(83) {
        let mut flow = body.write(chunk).unwrap();
        while flow == Flow::Backpressured {
            pressure = true;
            assert!(advance(s));
            flow = body.flush().unwrap();
        }
    }
    assert!(pressure);
    while advance(s) {}
    let panel = s.review_panel(id).unwrap();
    assert_eq!(panel.state, State::Running);
    assert!(panel.diff.is_none());
    assert_eq!(panel.meter.input_tokens, Some(50));
    assert_eq!(panel.meter.cached_tokens, Some(4));
    assert_eq!(panel.meter.output_tokens, Some(12));
    assert_eq!(panel.meter.cost_micros, None);
    assert!(compare(s).proposed().is_none());
}

#[test]
fn http_exit() {
    walkthrough(|s, work| {
        let mut replay = Replay::new();
        let (mut input, mut cached, mut output) = (0, 0, 0);
        decide(s, work, |s, p, task| {
            let result = replay.propose(s, p, task);
            let meter = s.review_panel(result.0).unwrap().meter;
            input += meter.input_tokens.unwrap();
            cached += meter.cached_tokens.unwrap();
            output += meter.output_tokens.unwrap();
            assert_eq!(meter.cost_micros, None);
            result
        });
        let requests = replay.issued.load(Ordering::Relaxed);
        assert_eq!((requests, input, cached, output), (3, 150, 12, 36));
        assert!(replay.sent.try_recv().is_err());
        assert!(replay.closed.try_recv().is_err());
        assert!(s.step_responses().is_none());
        println!(
            "HTTP replay · {requests} synthetic requests, {input} input tokens including {cached} cached, {output} output, cost unknown"
        );
    });
}

#[test]
fn an_interrupted_card_cannot_publish_a_graph_or_restart_a_request() {
    let dir = Fixture::new();
    fs::write(dir.project.join(FILE), SOURCE).unwrap();
    let mut worker = dir.worker();
    let (work, id) = run(&worker, |s| {
        let work = seed(s);
        open(s);
        let mut p = s.plan().unwrap();
        let mut replay = Replay::new();
        select_condition(s, &p);
        let (id, input) = replay.start(s, &mut p, work.task);
        let bytes = wire(id);
        let expected = (bytes.len() + 1).to_string();
        let fields = [TYPE, ("content-length", expected.as_str())];
        let mut body = input
            .begin(Head {
                fields: &fields,
                ..ok()
            })
            .unwrap();
        stream(s, id, &mut body, &bytes);
        let before = s.request_comparison(&tab(s)).unwrap();
        assert_eq!(body.finish(End::Complete), Err(Failure::Interrupted));
        replay.closed.try_recv().unwrap();
        let turn = s.step_responses().unwrap();
        assert_eq!(turn.review, id);
        assert!(matches!(
            turn.result,
            Err(ReviewError::Agent(Failure::Interrupted))
        ));
        assert!(s.finish_comparison(before.analyze()).is_err());
        assert!(compare(s).proposed().is_none());
        assert!(!tab(s).is_dirty());
        assert_eq!(s.file(id.document).unwrap().document().undo_depth(), 0);
        assert_eq!(replay.issued.load(Ordering::Relaxed), 1);
        s.save_plan(&mut p).unwrap();
        assert!(matches!(
            s.close_tab(id.document).unwrap(),
            TabClose::Closed
        ));
        (work, id)
    });
    worker.shutdown().unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let notices = s.interrupted_reviews().unwrap();
        let [notice] = &notices[..] else { panic!() };
        assert_eq!(Some(notice.attempt_number()), id.run.attempt_number());
        let plan = s.plan().unwrap();
        check_links(&plan, work);
        let task = plan.task(work.task).unwrap();
        let [attempt] = task.attempts() else { panic!() };
        assert_eq!(attempt.number(), notice.attempt_number());
        assert_eq!(attempt.outcome(), Outcome::Interrupted);
        assert_eq!(task.stage(), Stage::InProgress);
        assert!(
            task.checks()
                .iter()
                .all(|c| c.state() == &CheckState::Pending)
        );
        assert!(s.card_reviews(&plan, work.task).unwrap().is_empty());
        assert!(s.step_responses().is_none());
        s.acknowledge_interruption(notice).unwrap();
        open(s);
        verify_facts(
            graph(s, &plan).analysis().unwrap(),
            Condition::ServiceStarted,
        );
        assert!(compare(s).proposed().is_none());
        assert!(s.poll_response(id).is_err());
        assert!(matches!(
            s.close_tab(tab(s).id()).unwrap(),
            TabClose::Closed
        ));
    });
    worker.shutdown().unwrap();
    assert!(fs::read(dir.project.join(FILE)).unwrap() == SOURCE.as_bytes());
}

#[test]
fn a_manual_edit_before_the_http_end_stops_delivery_and_keeps_the_retry_separate() {
    let dir = Fixture::new();
    fs::write(dir.project.join(FILE), SOURCE).unwrap();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let work = seed(s);
        open(s);
        let mut p = s.plan().unwrap();
        let mut replay = Replay::new();
        select_condition(s, &p);
        let (old, input) = replay.start(s, &mut p, work.task);
        let mut body = input.begin(ok()).unwrap();
        stream(s, old, &mut body, &wire(old));
        let bom = '\u{feff}'.len_utf8();
        s.replace(old.document, bom..bom, MANUAL).unwrap();
        replay.closed.try_recv().unwrap();
        assert_eq!(
            s.review_panel(old).unwrap().state,
            State::Failed(Failure::StaleDocument)
        );
        assert!(compare(s).proposed().is_none());
        assert!(graph(s, &p).is_stale());
        s.save_plan(&mut p).unwrap();
        analyze(s);
        select_condition(s, &p);
        let (fresh, input) = replay.start(s, &mut p, work.task);
        assert_ne!(old.run, fresh.run);
        assert_eq!(body.finish(End::Complete), Err(Failure::NotRunning));
        assert!(s.poll_response(old).is_err());
        assert!(replay.closed.try_recv().is_err());
        assert_eq!(step(s, fresh), DeliveryStep::Waiting);
        let mut retry = input.begin(ok()).unwrap();
        stream(s, fresh, &mut retry, &wire(fresh));
        retry.finish(End::Complete).unwrap();
        replay.closed.try_recv().unwrap();
        let DeliveryStep::Event(Event::Reviewing(proposal)) = step(s, fresh) else {
            panic!()
        };
        let comparison = compare(s);
        assert_eq!(
            comparison.proposed().unwrap().unwrap().source().proposal(),
            Some(proposal)
        );
        s.reject_review(fresh, proposal).unwrap();
        s.save_plan(&mut p).unwrap();
        let [first, second] = p.task(work.task).unwrap().attempts() else {
            panic!()
        };
        assert_eq!(
            (first.outcome(), second.outcome()),
            (Outcome::Failed, Outcome::Rejected)
        );
        assert!(s.undo(fresh.document).unwrap());
        assert!(!tab(s).is_dirty());
        assert!(s.interrupted_reviews().unwrap().is_empty());
        assert!(matches!(
            s.close_tab(fresh.document).unwrap(),
            TabClose::Closed
        ));
    });
    worker.shutdown().unwrap();
    assert!(fs::read(dir.project.join(FILE)).unwrap() == SOURCE.as_bytes());
}

#[test]
fn sign_out_withdraws_the_comparison_and_an_open_approval() {
    let dir = Fixture::new();
    fs::write(dir.project.join(FILE), SOURCE).unwrap();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let work = seed(s);
        open(s);
        let mut p = s.plan().unwrap();
        let mut replay = Replay::new();
        let id = review(s, &mut p, work, &mut |s, p, t| replay.propose(s, p, t));
        let prompt = approval(s, id);
        assert!(s.comparison(&tab(s)).unwrap().proposed().is_some());
        replay.host.sign_out();
        assert!(s.comparison(&tab(s)).is_err());
        assert!(s.review_panel(id).unwrap().diff.is_none());
        assert!(matches!(
            prompt.confirm(s),
            Err(ReviewError::Agent(Failure::PermissionRevoked))
        ));
        assert!(compare(s).proposed().is_none());
        assert_eq!(s.file(id.document).unwrap().document().undo_depth(), 0);
        assert!(s.interrupted_reviews().unwrap().is_empty());
        s.save_plan(&mut p).unwrap();
        assert_eq!(
            p.task(work.task).unwrap().attempts()[0].outcome(),
            Outcome::Failed
        );
        assert!(matches!(
            s.close_tab(id.document).unwrap(),
            TabClose::Closed
        ));
    });
    worker.shutdown().unwrap();
    assert!(fs::read(dir.project.join(FILE)).unwrap() == SOURCE.as_bytes());
}
