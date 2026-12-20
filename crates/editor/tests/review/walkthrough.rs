//! One offline M2 exit trace across an abrupt exit and a second reopen.
use super::*;
use rustide_editor::agent::{Event, Frame, Price, Provider, Request, Source, TurnId, Usage};
use rustide_editor::workspace::controls::ApprovalPrompt;
use rustide_editor::workspace::{InterruptedPhase, RecoveryWorker};

const ORIGINAL: &str = "\u{feff}# café\r\nservices:\r\n  worker:\r\n    depends_on:\r\n      db:\r\n        condition: service_started";
const BEFORE: &str = "service_started";
const AFTER: &str = "service_healthy";
const INSTRUCTION: &str = "Change only the selected condition.";

// Assert the scope at dispatch, including on the follow-up with a receipt.
struct Compose {
    script: Scripted<std::vec::IntoIter<Part>>,
    late: Option<TurnId>,
}

impl Provider for Compose {
    fn price(&self, _: TurnId) -> Price {
        Price::Free
    }

    fn begin(&mut self, request: Request<'_>) {
        assert_eq!(request.selection, BEFORE);
        assert_eq!(request.instructions, [INSTRUCTION]);
        assert_eq!(
            request.previous.map(|r| r.call()),
            (request.turn.number > 1).then_some(1)
        );
        self.script.begin(request);
    }

    fn pull(&mut self) -> Option<Frame> {
        if let Some(turn) = self.late.take() {
            return Some(Frame {
                turn,
                sequence: 0,
                part: Part::Complete,
            });
        }
        self.script.pull()
    }
}

fn select(s: &mut Session, id: DocumentId) -> ViewState {
    let start = ORIGINAL.find(BEFORE).unwrap();
    let view = ViewState {
        anchor: start,
        cursor: start + BEFORE.len(),
        horizontal_columns: 3,
        ..ViewState::default()
    };
    s.set_view(&s.tab(id).unwrap(), view).unwrap();
    view
}

fn preview(s: &mut Session, id: DocumentId, late: Option<TurnId>) -> ReviewId {
    let view = select(s, id);
    let tab = s.tab(id).unwrap();
    let call = Call {
        id: 1,
        document: id,
        revision: tab.revision(),
        range: view.anchor..view.cursor,
        bytes: AFTER.len(),
    };
    let usage = Usage {
        input_tokens: 8,
        output_tokens: 4,
        cached_tokens: None,
        context_tokens: None,
        context_capacity: None,
        cost_micros: Some(0),
        source: Source::Reported,
    };
    let mut parts = Vec::new();
    for _ in 0..2 {
        parts.extend([
            Part::ProposeEdit(call.clone()),
            Part::Replacement(AFTER.into()),
            Part::Usage(usage),
            Part::Complete,
        ]);
    }
    parts.extend([Part::Usage(usage), Part::Complete]);
    let provider = Compose {
        script: Scripted::new(parts),
        late,
    };
    let limits = Limits {
        turns: 3,
        cost_micros: Some(0),
        ..Limits::default()
    };
    let review = s
        .start_review(&tab, "Wait for a healthy database", provider, limits)
        .unwrap();
    s.instruct_review(review, INSTRUCTION).unwrap();
    let mut step = || s.advance_review(review).unwrap();
    assert!(matches!(step(), Event::Requested(_)));
    if late.is_some() {
        assert_eq!(step(), Event::Ignored);
    }
    let mut receipt = None;
    for _ in 0..2 {
        assert_eq!(step(), Event::Receiving);
        assert_eq!(step(), Event::Receiving);
        assert_eq!(step(), Event::Usage);
        if let Some(first) = receipt {
            assert_eq!(step(), Event::Reused(first));
        } else {
            let Event::Proposed(first) = step() else {
                panic!("missing preview")
            };
            receipt = Some(first);
        }
        assert!(matches!(step(), Event::Requested(_)));
    }
    assert_eq!(step(), Event::Usage);
    assert_eq!(step(), Event::Reviewing(receipt.unwrap().proposal()));
    let panel = s.review_panel(review).unwrap();
    assert_eq!(panel.turns, 3);
    assert_eq!(panel.meter.input_tokens, Some(24));
    assert_eq!(panel.meter.output_tokens, Some(12));
    assert_eq!(panel.meter.cost_micros, Some(0));
    let diff = panel.diff.unwrap();
    assert_eq!((diff.before(), diff.after()), (BEFORE, AFTER));
    assert_eq!(s.tab(id).unwrap().view(), view);
    review
}

fn approval(s: &mut Session, review: ReviewId) -> ApprovalPrompt {
    focus(s, review);
    let Invocation::Approval(prompt) = s.invoke(&review_item(s, Action::AcceptProposal)).unwrap()
    else {
        panic!("missing confirmation")
    };
    prompt
}

fn retry(s: &mut Session) {
    assert!(s.active_tab().is_none());
    let notices = s.interrupted_reviews().unwrap();
    assert_eq!(notices.len(), 1);
    let notice = &notices[0];
    assert_eq!(notice.phase(), InterruptedPhase::Reviewing);
    assert!(s.inspect(0).unwrap().is_none());
    let id = s.open_tab("compose.yaml").unwrap();
    assert!(notice.matches_file(s.file(id).unwrap().file_id()));
    assert_eq!(s.tab_review(id).unwrap(), None);
    assert_eq!(
        review_item(s, Action::AcceptProposal).disabled(),
        Some(Disabled::NoReview)
    );
    s.acknowledge_interruption(notice).unwrap();

    // Reach the documented revisions through actual editor transactions.
    for _ in 0..8 {
        s.replace(id, ORIGINAL.len()..ORIGINAL.len(), " ").unwrap();
        assert!(s.undo(id).unwrap());
    }
    s.replace(id, ORIGINAL.len()..ORIGINAL.len(), " # note")
        .unwrap();
    assert_eq!(s.tab(id).unwrap().revision(), 17);
    let first = preview(s, id, None);
    assert!(first.run.attempt_number().unwrap() > notice.attempt_number());
    let stale = approval(s, first);
    assert_eq!(s.file(id).unwrap().document().undo_depth(), 1);
    assert!(s.undo(id).unwrap());
    assert_eq!(s.tab(id).unwrap().revision(), 18);
    assert!(stale.confirm(s).is_err());
    assert_eq!(
        s.review_panel(first).unwrap().state,
        State::Failed(Failure::StaleDocument)
    );

    select(s, id);
    let rejected = propose(s, id, AFTER);
    let proposal = finish(s, rejected).diff.unwrap().id();
    focus(s, rejected);
    s.reject_review(rejected, proposal).unwrap();
    assert_eq!(s.review_panel(rejected).unwrap().state, State::Rejected);
    let cancelled = propose(s, id, AFTER);
    let Event::Requested(turn) = s.advance_review(cancelled).unwrap() else {
        panic!()
    };
    s.cancel_review(cancelled).unwrap();
    assert_eq!(s.review_panel(cancelled).unwrap().state, State::Cancelled);

    let fresh = preview(s, id, Some(turn));
    let file = s.file(id).unwrap();
    assert_eq!(file.document().text(), ORIGINAL);
    assert_eq!(file.document().undo_depth(), 0);
    assert_eq!(fs::read(file.path()).unwrap(), ORIGINAL.as_bytes());
    let prompt = approval(s, fresh);
    let proposal = prompt.proposal();
    prompt.confirm(s).unwrap();
    assert!(
        s.accept_review(&s.tab(id).unwrap(), fresh, proposal)
            .is_err()
    );
    assert_eq!(s.review_panel(fresh).unwrap().state, State::Accepted);
    assert_eq!(s.file(id).unwrap().document().undo_depth(), 1);
    assert_eq!(
        s.file(id).unwrap().document().text(),
        ORIGINAL.replace(BEFORE, AFTER)
    );
    assert!(s.undo(id).unwrap());
    assert_eq!(s.file(id).unwrap().document().text(), ORIGINAL);
    assert!(!s.file(id).unwrap().document().is_dirty());
    assert!(s.redo(id).unwrap());
    assert!(s.interrupted_reviews().unwrap().is_empty());
    s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery)
        .unwrap();
}

#[test]
fn offline_exit() {
    const CHILD: &str = "RUSTIDE_M2_EXIT_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let worker = restart::start_child(&[("compose.yaml", ORIGINAL)]);
        let _pending = run(&worker, |s| {
            let id = s.open_tab("compose.yaml").unwrap();
            select(s, id);
            let review = propose(s, id, "unapproved");
            finish(s, review);
            approval(s, review)
        });
        std::process::exit(29);
    }
    let dir = Fixture::new();
    let root = restart::exit_fixture(&dir, CHILD, "walkthrough::offline_exit");
    let project = root.join("project");
    let path = project.join("compose.yaml");
    let reopen = || RecoveryWorker::start(&project, root.join("private")).unwrap();
    let mut worker = reopen();
    run(&worker, retry);
    worker.shutdown().unwrap();
    assert_eq!(fs::read(&path).unwrap(), ORIGINAL.as_bytes());

    let mut worker = reopen();
    run(&worker, |s| {
        assert!(s.active_tab().is_none());
        assert!(s.interrupted_reviews().unwrap().is_empty());
        let draft = s.inspect(0).unwrap().unwrap();
        assert_eq!(draft.saved_text(), ORIGINAL);
        assert_eq!(draft.text(), ORIGINAL.replace(BEFORE, AFTER));
        let id = s.restore(&draft, "compose.yaml").unwrap();
        assert_eq!(s.tab_review(id).unwrap(), None);
        assert!(s.undo(id).unwrap());
        assert_eq!(s.file(id).unwrap().document().text(), ORIGINAL);
        assert!(s.redo(id).unwrap());
        assert_eq!(
            fs::read(s.file(id).unwrap().path()).unwrap(),
            ORIGINAL.as_bytes()
        );
        s.save(id).unwrap();
        assert!(!s.file(id).unwrap().document().is_dirty());
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
        assert!(s.inspect(0).unwrap().is_none());
    });
    worker.shutdown().unwrap();
    assert_eq!(
        fs::read(path).unwrap(),
        ORIGINAL.replace(BEFORE, AFTER).as_bytes()
    );
}
