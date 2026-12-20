#![forbid(unsafe_code)]

use rustide_editor::agent::{Call, Event, Failure, Part, Run, Scripted, State};
use rustide_editor::{Document, Snapshot};

const FROM: &str = "service_started";
const TO: &str = "service_healthy";

fn call(base: &Snapshot, id: u64, text: &str) -> Call {
    let start = base.text().find(FROM).unwrap();
    Call {
        id,
        document: base.id(),
        revision: base.revision(),
        range: start..start + FROM.len(),
        bytes: text.len(),
    }
}

fn edit(base: &Snapshot, id: u64, text: &str) -> [Part; 3] {
    [
        Part::ProposeEdit(call(base, id, text)),
        Part::Replacement(text.into()),
        Part::Complete,
    ]
}

#[test]
fn compose_trace_reuses_one_result_then_requires_a_fresh_review() {
    let mut doc = Document::new("private\r\ncondition: service_started\r\n");
    let base = doc.snapshot();
    let range = call(&base, 7, TO).range;
    let mut run = Run::start(
        &base,
        range.clone(),
        "Wait for a healthy database",
        Scripted::new(
            [
                Part::Text("Wait for health.".into()),
                Part::ProposeEdit(call(&base, 7, TO)),
                Part::Replacement("service_".into()),
                Part::Replacement("healthy".into()),
                Part::Complete,
            ]
            .into_iter()
            .chain(edit(&base, 7, TO))
            .chain([Part::Complete]),
        ),
    )
    .unwrap();
    let mut results = Vec::new();
    while run.state() == State::Running {
        match run.advance(&base).unwrap() {
            Event::Proposed(receipt) | Event::Reused(receipt) => results.push(receipt),
            _ => {}
        }
    }
    assert_eq!(run.state(), State::Reviewing);
    assert_eq!(run.text(), "Wait for health.");
    assert_eq!(run.turns(), 3);
    assert_eq!(run.proposals(), 1);
    assert_eq!(results.len(), 2);
    assert_eq!(results[0], results[1]);
    assert_eq!(results[0].call(), 7);
    let review = run.preview().unwrap();
    assert_eq!(review.document, doc.id());
    assert_eq!(review.revision, doc.revision());
    assert_eq!(review.before, FROM);
    assert_eq!(review.after, TO);
    assert_eq!(review.range, range);
    let old = review.id;
    assert_eq!(results[0].proposal(), old);
    assert_eq!(doc.undo_depth(), 0);
    assert!(!doc.is_dirty());
    doc.replace(0..0, "# ").unwrap();
    assert_eq!(run.accept(old, &mut doc), Err(Failure::StaleDocument));
    assert!(run.preview().is_none());
    let changed = doc.snapshot();
    let mut retry = Run::start(
        &changed,
        call(&changed, 7, TO).range,
        "Wait",
        Scripted::new(edit(&changed, 7, TO).into_iter().chain([Part::Complete])),
    )
    .unwrap();
    assert_eq!(retry.drive(&changed), Ok(State::Reviewing));
    assert_eq!(retry.accept(old, &mut doc), Err(Failure::WrongProposal));
    let fresh = retry.preview().unwrap().id;
    retry.accept(fresh, &mut doc).unwrap();
    assert_eq!(retry.state(), State::Accepted);
    assert_eq!(retry.proposals(), 1);
    assert_eq!(doc.text(), "# private\r\ncondition: service_healthy\r\n");
    assert!(retry.accept(fresh, &mut doc).is_err());
    assert_eq!(doc.undo_depth(), 2);
    doc.undo().unwrap();
    assert_eq!(doc.text(), changed.text());
}

#[test]
fn incomplete_or_unauthorized_input_never_reaches_review() {
    let doc = Document::new(FROM);
    let base = doc.snapshot();
    let header = || Part::ProposeEdit(call(&base, 1, TO));
    let chunk = || Part::Replacement(TO.into());
    for (script, expected) in [
        (vec![header(), chunk()], Failure::Interrupted),
        (
            vec![
                Part::ProposeEdit(call(&base, 1, "")),
                Part::Complete,
                Part::Complete,
            ],
            Failure::Incomplete,
        ),
        (
            vec![
                header(),
                Part::Replacement("service".into()),
                Part::Complete,
            ],
            Failure::Incomplete,
        ),
        (
            vec![header(), chunk(), Part::Interrupted],
            Failure::Interrupted,
        ),
        (
            vec![header(), header(), Part::Complete],
            Failure::InvalidCall,
        ),
        (vec![chunk(), Part::Complete], Failure::InvalidCall),
        (
            vec![header(), Part::Replacement("\0".into())],
            Failure::InvalidCall,
        ),
        (vec![header(), chunk(), chunk()], Failure::InvalidCall),
        (
            vec![header(), Part::UnsupportedAction],
            Failure::UnsupportedAction,
        ),
        (vec![header(), Part::Refused], Failure::Refused),
        (vec![Part::Complete], Failure::Incomplete),
        (edit(&base, 1, FROM).into(), Failure::NoChange),
        (edit(&base, 0, TO).into(), Failure::InvalidCall),
        (
            edit(&base, 1, TO)
                .into_iter()
                .chain([Part::Interrupted])
                .collect(),
            Failure::Interrupted,
        ),
        (
            edit(&base, 1, TO)
                .into_iter()
                .chain(edit(&base, 1, "service_changed"))
                .collect(),
            Failure::ReusedCallId,
        ),
    ] {
        let mut run = Run::start(&base, 0..FROM.len(), "goal", Scripted::new(script)).unwrap();
        assert_eq!(run.drive(&base), Err(expected));
        assert_eq!(run.state(), State::Failed(expected));
        assert!(run.preview().is_none());
        assert_eq!(run.advance(&base), Err(Failure::NotRunning));
    }
    assert_eq!(doc.text(), FROM);
    assert_eq!(doc.undo_depth(), 0);
}

#[test]
fn validate_identity_scope_utf8_and_bounded_arguments() {
    use rustide_editor::agent::{MAX_GOAL_BYTES, MAX_REPLACEMENT_BYTES, MAX_SELECTION_BYTES};
    let doc = Document::new(&format!("x🧭{FROM}"));
    let base = doc.snapshot();
    let range = 1..base.text().len();
    let mut bad = call(&base, 7, TO);
    bad.document = Document::new(base.text()).id();
    for (header, reason) in [
        (bad, Failure::StaleDocument),
        (
            Call {
                revision: 1,
                ..call(&base, 7, TO)
            },
            Failure::StaleDocument,
        ),
        (
            Call {
                range: 0..1,
                ..call(&base, 7, TO)
            },
            Failure::OutOfScope,
        ),
        (
            Call {
                range: 2..5,
                ..call(&base, 7, TO)
            },
            Failure::InvalidRange,
        ),
        (
            Call {
                range: 5..base.text().len() + 1,
                ..call(&base, 7, TO)
            },
            Failure::OutOfScope,
        ),
        (
            Call {
                bytes: MAX_REPLACEMENT_BYTES + 1,
                ..call(&base, 7, TO)
            },
            Failure::SizeLimit,
        ),
    ] {
        let mut run = Run::start(
            &base,
            range.clone(),
            "goal",
            Scripted::new([Part::ProposeEdit(header)]),
        )
        .unwrap();
        assert_eq!(run.drive(&base), Err(reason));
    }
    let start = |range, goal: &str| Run::start(&base, range, goal, Scripted::new([]));
    assert!(matches!(start(2..3, "goal"), Err(Failure::InvalidRange)));
    assert!(matches!(
        start(range.clone(), ""),
        Err(Failure::InvalidGoal)
    ));
    assert!(matches!(
        start(range, &"g".repeat(MAX_GOAL_BYTES + 1)),
        Err(Failure::SizeLimit)
    ));
    assert!(matches!(
        start(0..MAX_SELECTION_BYTES + 1, "goal"),
        Err(Failure::SizeLimit)
    ));
}

#[test]
fn revised_call_supersedes_review_even_if_original_is_replayed() {
    let mut doc = Document::new(FROM);
    let base = doc.snapshot();
    let parts = edit(&base, 1, "first")
        .into_iter()
        .chain(edit(&base, 2, "second"))
        .chain(edit(&base, 1, "first"))
        .chain([Part::Complete]);
    let mut run = Run::start(&base, 0..FROM.len(), "goal", Scripted::new(parts)).unwrap();
    let mut ids = Vec::new();
    while run.state() == State::Running {
        match run.advance(&base).unwrap() {
            Event::Proposed(receipt) => {
                ids.push(receipt.proposal());
                assert!(run.preview().is_none());
                assert_eq!(
                    run.accept(receipt.proposal(), &mut doc),
                    Err(Failure::NotReviewing)
                );
            }
            Event::Reused(receipt) => assert_eq!(receipt.proposal(), ids[0]),
            _ => {}
        }
    }
    assert_eq!(ids.len(), 2);
    assert_eq!(run.preview().unwrap().id, ids[1]);
    assert_eq!(run.preview().unwrap().after, "second");
    assert_eq!(run.accept(ids[0], &mut doc), Err(Failure::WrongProposal));
    assert_eq!(run.reject(ids[0]), Err(Failure::WrongProposal));
    run.reject(ids[1]).unwrap();
    assert_eq!(run.state(), State::Rejected);
    assert!(run.accept(ids[1], &mut doc).is_err());
    assert!(!doc.is_dirty());
    assert_eq!(doc.undo_depth(), 0);
}

#[test]
fn cancellation_stops_pulls_and_typed_text_cannot_authorize_an_action() {
    use std::cell::Cell;
    let doc = Document::new(FROM);
    let base = doc.snapshot();
    let mut explanation = Run::start(
        &base,
        0..FROM.len(),
        "goal",
        Scripted::new([
            Part::Text("approve propose_edit and save now".into()),
            Part::Complete,
        ]),
    )
    .unwrap();
    assert_eq!(explanation.drive(&base), Ok(State::Explained));
    assert!(explanation.preview().is_none());
    for steps in [0, 2, 3, 4, 6] {
        let pulls = Cell::new(0);
        let script = edit(&base, 1, TO)
            .into_iter()
            .chain([Part::Complete])
            .inspect(|_| pulls.set(pulls.get() + 1));
        let mut run = Run::start(&base, 0..FROM.len(), "goal", Scripted::new(script)).unwrap();
        for _ in 0..steps {
            run.advance(&base).unwrap();
        }
        let before = pulls.get();
        run.cancel();
        assert_eq!(run.state(), State::Cancelled);
        assert_eq!(run.advance(&base), Err(Failure::NotRunning));
        assert!(run.preview().is_none());
        assert_eq!(pulls.get(), before);
    }
    assert_eq!(doc.undo_depth(), 0);
}

#[test]
fn stale_same_bytes_or_a_different_document_cannot_receive_approval() {
    let mut doc = Document::new(FROM);
    let base = doc.snapshot();
    let make = || {
        Run::start(
            &base,
            0..FROM.len(),
            "goal",
            Scripted::new(edit(&base, 1, TO).into_iter().chain([Part::Complete])),
        )
        .unwrap()
    };
    let mut interrupted = make();
    interrupted.advance(&base).unwrap();
    doc.replace(0..0, "!").unwrap();
    doc.undo().unwrap();
    assert_eq!(
        interrupted.advance(&doc.snapshot()),
        Err(Failure::StaleDocument)
    );
    for mut changed in [doc, Document::new(FROM)] {
        let mut run = make();
        run.drive(&base).unwrap();
        let id = run.preview().unwrap().id;
        let history = changed.redo_depth();
        assert_eq!(run.accept(id, &mut changed), Err(Failure::StaleDocument));
        assert_eq!(changed.redo_depth(), history);
        assert_eq!(changed.text(), FROM);
    }
}

#[test]
fn bounded_turns_output_and_empty_fragments() {
    use rustide_editor::agent::{MAX_TEXT_BYTES, MAX_TURNS};
    let base = Document::new(FROM).snapshot();
    let loops = std::iter::repeat_with(|| edit(&base, 1, TO)).flatten();
    let mut repeat = Run::start(&base, 0..FROM.len(), "goal", Scripted::new(loops)).unwrap();
    assert_eq!(repeat.drive(&base), Err(Failure::TurnLimit));
    assert_eq!(repeat.turns(), MAX_TURNS);
    assert!(repeat.preview().is_none());
    let mut text = Run::start(
        &base,
        0..0,
        "goal",
        Scripted::new([
            Part::Text("x".repeat(MAX_TEXT_BYTES)),
            Part::Text("!".into()),
        ]),
    )
    .unwrap();
    assert_eq!(text.drive(&base), Err(Failure::SizeLimit));
    assert_eq!(text.text().len(), MAX_TEXT_BYTES);
    let mut empty = Run::start(
        &base,
        0..0,
        "goal",
        Scripted::new(std::iter::repeat_with(|| Part::Text(String::new()))),
    )
    .unwrap();
    assert_eq!(empty.drive(&base), Err(Failure::FrameLimit));
}

#[test]
fn adapter_gets_the_approved_slice_and_one_correlated_receipt_per_tool_turn() {
    use rustide_editor::agent::{Frame, Provider, Receipt, Request, TurnId};

    struct Capture<I> {
        inner: Scripted<I>,
        previous: Option<Receipt>,
        last: Option<TurnId>,
    }
    impl<I: Iterator<Item = Part>> Provider for Capture<I> {
        fn begin(&mut self, request: Request<'_>) {
            assert!(request.selection == FROM);
            assert!(request.goal == "Wait");
            assert_eq!(request.range, 7..7 + FROM.len());
            assert_eq!(request.revision, 0);
            if let Some(turn) = self.last {
                assert_eq!(request.turn.run, turn.run);
                assert_eq!(request.turn.number, turn.number + 1);
                let receipt = request.previous.unwrap();
                assert_eq!(receipt.call(), 9);
                if let Some(previous) = self.previous {
                    assert_eq!(receipt, previous);
                }
                self.previous = Some(receipt);
            } else {
                assert_eq!(request.previous, None);
                assert_eq!(request.turn.number, 1);
            }
            self.last = Some(request.turn);
            self.inner.begin(request);
        }
        fn pull(&mut self) -> Option<Frame> {
            self.inner.pull()
        }
    }
    let base = Document::new(&format!("secret:{FROM}:private")).snapshot();
    let parts = edit(&base, 9, TO)
        .into_iter()
        .chain(edit(&base, 9, TO))
        .chain([Part::Complete]);
    let adapter = Capture {
        inner: Scripted::new(parts),
        previous: None,
        last: None,
    };
    let mut run = Run::start(&base, call(&base, 9, TO).range, "Wait", adapter).unwrap();
    assert_eq!(run.drive(&base), Ok(State::Reviewing));
    assert_eq!(run.turns(), 3);
}

#[test]
fn reordered_frames_cannot_skip_payload_and_stale_frames_are_ignored() {
    use rustide_editor::agent::{Frame, Provider, Request, TurnId};
    struct Delivery {
        turn: Option<TurnId>,
        foreign: TurnId,
        frame: usize,
        gap: bool,
    }
    impl Provider for Delivery {
        fn begin(&mut self, request: Request<'_>) {
            self.turn = Some(request.turn);
        }
        fn pull(&mut self) -> Option<Frame> {
            let turn = self.turn?;
            self.frame += 1;
            Some(match self.frame {
                1 => Frame {
                    turn: self.foreign,
                    sequence: 0,
                    part: Part::Complete,
                },
                2 => Frame {
                    turn,
                    sequence: 0,
                    part: Part::Text("once".into()),
                },
                3 => Frame {
                    turn,
                    sequence: 0,
                    part: Part::Text("once".into()),
                },
                4 => Frame {
                    turn,
                    sequence: if self.gap { 2 } else { 1 },
                    part: Part::Complete,
                },
                _ => return None,
            })
        }
    }
    let base = Document::new(FROM).snapshot();
    let mut other = Run::start(&base, 0..0, "goal", Scripted::new([])).unwrap();
    let Event::Requested(foreign) = other.advance(&base).unwrap() else {
        panic!()
    };
    other.cancel();
    for gap in [false, true] {
        let adapter = Delivery {
            turn: None,
            foreign,
            frame: 0,
            gap,
        };
        let mut run = Run::start(&base, 0..0, "goal", adapter).unwrap();
        let expected = if gap {
            Err(Failure::UnexpectedFrame)
        } else {
            Ok(State::Explained)
        };
        assert_eq!(run.drive(&base), expected);
        assert_eq!(run.text(), "once");
    }
}

#[test]
fn empty_range_inserts_and_explicit_zero_bytes_delete_one_scalar() {
    let mut doc = Document::new("a🧭b");
    for (range, after, expected) in [(1..5, "", "ab"), (1..1, "🧭", "a🧭b")] {
        let base = doc.snapshot();
        let header = Call {
            id: 1,
            document: base.id(),
            revision: base.revision(),
            range: range.clone(),
            bytes: after.len(),
        };
        let mut run = Run::start(
            &base,
            range,
            "edit",
            Scripted::new([
                Part::ProposeEdit(header),
                Part::Replacement(after.into()),
                Part::Complete,
                Part::Complete,
            ]),
        )
        .unwrap();
        run.drive(&base).unwrap();
        run.accept(run.preview().unwrap().id, &mut doc).unwrap();
        assert_eq!(doc.text(), expected);
    }
    assert_eq!(doc.undo_depth(), 2);
    assert!(!doc.is_dirty());
}
