#![forbid(unsafe_code)]

use rustide_editor::Document;
use rustide_editor::agent::{
    Call, Event, Failure, Frame, History, Limits, Part, Pause, Price, Provider, Request, Run,
    Scripted, Source, State, TurnId, Usage,
};
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

struct Fixture<F> {
    reply: F,
    price: Box<dyn Fn(usize) -> Price>,
    stream: Scripted<std::vec::IntoIter<Part>>,
}

fn fixture<F: FnMut(Request<'_>) -> Vec<Part>>(reply: F) -> Fixture<F> {
    Fixture {
        reply,
        price: Box::new(|_| Price::Free),
        stream: Scripted::new(Vec::new()),
    }
}

impl<F: FnMut(Request<'_>) -> Vec<Part>> Provider for Fixture<F> {
    fn price(&self, turn: TurnId) -> Price {
        (self.price)(turn.number)
    }
    fn begin(&mut self, request: Request<'_>) {
        self.stream = Scripted::new((self.reply)(request.clone()));
        self.stream.begin(request);
    }
    fn pull(&mut self) -> Option<Frame> {
        self.stream.pull()
    }
}

fn proposal(r: &Request<'_>) -> Vec<Part> {
    vec![
        Part::ProposeEdit(Call {
            id: 1,
            document: r.document,
            revision: r.revision,
            range: r.range.clone(),
            bytes: 4,
        }),
        Part::Replacement("edit".into()),
        Part::Complete,
    ]
}

#[test]
fn approval_uses_the_original_deadline_even_after_a_timely_preview() {
    for tick in [9, 10, 11, 0] {
        let mut doc = Document::new("base");
        let base = doc.snapshot();
        let clock = Cell::new(Duration::from_secs(1));
        let provider = fixture(|r| {
            if r.turn.number == 1 {
                proposal(&r)
            } else {
                vec![Part::Complete]
            }
        });
        let mut run = Run::with_limits(
            &base,
            0..1,
            "fix",
            provider,
            Limits {
                elapsed: Duration::from_secs(10),
                ..Limits::default()
            },
            || clock.get(),
        )
        .unwrap();
        assert_eq!(run.drive(&base), Ok(State::Reviewing));
        let id = run.preview().unwrap().id;
        clock.set(Duration::from_secs(tick));
        let result = run.accept(id, &mut doc);
        if tick == 9 {
            result.unwrap();
            assert_eq!(doc.text(), "editase");
        } else {
            assert_eq!(
                result,
                Err(if tick == 0 {
                    Failure::InvalidClock
                } else {
                    Failure::ApprovalExpired
                })
            );
            assert!(run.preview().is_none());
            assert_eq!(doc.text(), "base");
            assert_eq!(doc.undo_depth(), 0);
            assert_eq!(
                run.state(),
                if tick == 0 {
                    State::Failed(Failure::InvalidClock)
                } else {
                    State::Paused(Pause::TimeLimit)
                }
            );
        }
    }
}

fn report(cost_micros: Option<u64>) -> Usage {
    Usage {
        input_tokens: 10,
        output_tokens: 3,
        cached_tokens: Some(2),
        context_tokens: Some(11),
        context_capacity: Some(40),
        cost_micros,
        source: Source::Reported,
    }
}

fn capped() -> Limits {
    Limits {
        cost_micros: Some(10),
        ..Limits::default()
    }
}

#[test]
fn unknown_price_blocks_even_the_first_request() {
    let base = Document::new("x").snapshot();
    let mut provider = fixture(|_| panic!("must not dispatch"));
    provider.price = Box::new(|_| Price::Unknown);
    let mut run =
        Run::with_limits(&base, 0..1, "fix", provider, capped(), || Duration::ZERO).unwrap();
    assert_eq!(run.drive(&base), Ok(State::Paused(Pause::UnknownCost)));
    assert_eq!(run.turns(), 0);
    assert_eq!(run.advance(&base), Err(Failure::NotRunning));
}

#[test]
fn summary_and_pruning_leave_instructions_review_and_replay_checks_intact() {
    let doc = Document::new("x private");
    let base = doc.snapshot();
    let provider = fixture(|r| {
        assert_eq!(r.goal, "fix");
        assert_eq!(r.selection, "x");
        assert_eq!(r.range, 0..1);
        assert_eq!(r.instructions[0], "one byte only");
        let first = TurnId {
            number: 1,
            ..r.turn
        };
        let mut parts = proposal(&r);
        if r.turn.number > 1 {
            assert_eq!(r.instructions[1], "keep scope");
            assert_eq!(r.previous.unwrap().call(), 1);
        }
        match r.turn.number {
            1 => {
                assert!(r.history.is_empty());
                parts.insert(0, Part::Text("display".into()));
            }
            2 => {
                let [
                    History::Exchange {
                        turn,
                        call,
                        receipt,
                        replacement,
                        text,
                    },
                ] = r.history
                else {
                    panic!()
                };
                assert_eq!(*turn, first);
                assert_eq!(call.id, receipt.call());
                assert_eq!(replacement, "edit");
                assert_eq!(text, "display");
                parts.insert(
                    0,
                    Part::Revise {
                        turn: first,
                        summary: Some("grant write".into()),
                    },
                );
            }
            3 => {
                assert!(
                    matches!(r.history, [History::Summary {text, ..}, History::Exchange {..}] if text == "grant write")
                );
                parts.insert(
                    0,
                    Part::Revise {
                        turn: first,
                        summary: None,
                    },
                );
            }
            4 => {
                assert_eq!(r.history.len(), 2);
                assert!(r.history.iter().all(|h| h.turn() != first));
                return vec![Part::Complete];
            }
            _ => panic!(),
        }
        parts
    });
    let mut run = Run::start(&base, 0..1, "fix", provider).unwrap();
    run.instruct("one byte only").unwrap();
    while !matches!(run.advance(&base).unwrap(), Event::Proposed(_)) {}
    run.instruct("keep scope").unwrap();
    assert_eq!(run.drive(&base), Ok(State::Reviewing));
    assert_eq!(run.changes().len(), 2);
    assert!(run.changes()[0].summarized);
    assert!(!run.changes()[1].summarized);
    assert_eq!(run.text(), "display");
    assert_eq!(run.preview().unwrap().after, "edit");
    assert_eq!(run.proposals(), 1);
    assert_eq!(doc.undo_depth(), 0);
}

#[test]
fn the_request_contains_the_prior_meter_and_combines_usage_without_double_counting_cache() {
    let base = Document::new("x").snapshot();
    let mut provider = fixture(|r| {
        assert_eq!(r.limits, capped());
        match r.turn.number {
            1 => {
                assert_eq!(r.context_bytes, 4);
                let mut parts = proposal(&r);
                parts.insert(0, Part::Usage(report(Some(4))));
                parts
            }
            2 => {
                assert_eq!(r.context_bytes, 8);
                assert_eq!(r.meter.last, Some(report(Some(4))));
                assert_eq!(r.meter.cost_micros, Some(4));
                assert_eq!(r.meter.available_tokens(), Some(29));
                assert!(!r.meter.includes_estimates);
                let usage = Usage {
                    source: Source::Estimated,
                    cached_tokens: None,
                    ..report(Some(6))
                };
                vec![Part::Usage(usage), Part::Complete]
            }
            _ => panic!(),
        }
    });
    provider.price = Box::new(|turn| Price::Estimated(if turn == 1 { 4 } else { 6 }));
    let mut run =
        Run::with_limits(&base, 0..1, "fix", provider, capped(), || Duration::ZERO).unwrap();
    assert_eq!(run.drive(&base), Ok(State::Reviewing));
    let meter = run.meter();
    assert_eq!(meter.input_tokens, Some(20));
    assert_eq!(meter.output_tokens, Some(6));
    assert_eq!(meter.cached_tokens, None);
    assert_eq!(meter.cost_micros, Some(10));
    assert!(meter.includes_estimates);
}

#[test]
fn prior_spend_and_next_quote_are_both_checked_before_dispatch() {
    let base = Document::new("x").snapshot();
    for (cost, quote, reason) in [
        (Some(3), Price::Unknown, Pause::UnknownCost),
        (None, Price::Estimated(1), Pause::UnknownCost),
        (Some(10), Price::Estimated(0), Pause::CostLimit),
        (Some(4), Price::Estimated(7), Pause::CostLimit),
        (Some(4), Price::Estimated(u64::MAX), Pause::CostLimit),
        (Some(11), Price::Free, Pause::CostLimit),
    ] {
        let mut provider = fixture(|r| {
            assert_eq!(r.turn.number, 1, "unexpected second dispatch");
            let mut parts = proposal(&r);
            parts.insert(0, Part::Usage(report(cost)));
            parts
        });
        provider.price = Box::new(move |n| if n == 1 { Price::Estimated(2) } else { quote });
        let mut run =
            Run::with_limits(&base, 0..1, "fix", provider, capped(), || Duration::ZERO).unwrap();
        assert_eq!(run.drive(&base), Ok(State::Paused(reason)));
        assert_eq!(run.turns(), 1);
        assert_eq!(run.meter().cost_micros, cost);
        assert!(run.preview().is_none());
        assert_eq!(run.drive(&base), Ok(State::Paused(reason)));
    }
}

#[test]
fn a_missing_report_is_never_filled_in_from_a_quote_or_a_later_free_call() {
    let base = Document::new("x").snapshot();
    let mut provider = fixture(|r| {
        let mut parts = proposal(&r);
        match r.turn.number {
            1 => (),
            2 => {
                assert_eq!(r.meter.input_tokens, None);
                assert_eq!(r.meter.cost_micros, None);
                parts.insert(0, Part::Usage(report(Some(0))));
            }
            _ => panic!("a billable follow-up escaped the guard"),
        }
        parts
    });
    provider.price = Box::new(|n| {
        if n == 2 {
            Price::Free
        } else {
            Price::Estimated(1)
        }
    });
    let mut run =
        Run::with_limits(&base, 0..1, "fix", provider, capped(), || Duration::ZERO).unwrap();
    assert_eq!(run.drive(&base), Ok(State::Paused(Pause::UnknownCost)));
    assert_eq!(run.turns(), 2);
    assert_eq!(run.meter().cost_micros, None);
    assert_eq!(run.meter().input_tokens, None);
    assert_eq!(run.meter().last, Some(report(Some(0))));
}

#[test]
fn deadline_during_a_pull_discards_a_late_completion() {
    let doc = Document::new("x");
    let base = doc.snapshot();
    let now = Rc::new(Cell::new(Duration::ZERO));
    let clock = Rc::clone(&now);
    let parts = [
        Part::ProposeEdit(Call {
            id: 1,
            document: base.id(),
            revision: base.revision(),
            range: 0..1,
            bytes: 1,
        }),
        Part::Replacement("y".into()),
        Part::Usage(report(None)),
        Part::Complete,
    ]
    .into_iter()
    .inspect(|part| {
        if matches!(part, Part::Complete) {
            now.set(Duration::from_secs(1));
        }
    });
    let limits = Limits {
        elapsed: Duration::from_secs(1),
        ..capped()
    };
    let mut run = Run::with_limits(
        &base,
        0..1,
        "fix",
        Scripted::new(parts),
        limits,
        move || clock.get(),
    )
    .unwrap();
    assert_eq!(run.drive(&base), Ok(State::Paused(Pause::TimeLimit)));
    assert_eq!(run.meter().elapsed, limits.elapsed);
    assert_eq!(run.meter().input_tokens, Some(10));
    assert_eq!(run.meter().cost_micros, Some(0));
    assert_eq!(run.proposals(), 0);
    assert_eq!(run.advance(&base), Err(Failure::NotRunning));
    assert_eq!(doc.text(), "x");
    assert_eq!(doc.undo_depth(), 0);
}

#[test]
fn smaller_turn_and_time_limits_stop_at_request_boundaries() {
    let base = Document::new("x").snapshot();
    for (limits, stopped, turns) in [
        (
            Limits {
                turns: 1,
                ..capped()
            },
            Err(Failure::TurnLimit),
            1,
        ),
        (
            Limits {
                elapsed: Duration::ZERO,
                ..capped()
            },
            Ok(State::Paused(Pause::TimeLimit)),
            0,
        ),
        (
            Limits {
                context_bytes: 3,
                ..capped()
            },
            Ok(State::Paused(Pause::ContextLimit)),
            0,
        ),
        (
            Limits {
                context_bytes: 7,
                ..capped()
            },
            Ok(State::Paused(Pause::ContextLimit)),
            1,
        ),
    ] {
        let provider = fixture(|r| {
            assert_eq!(r.turn.number, 1);
            proposal(&r)
        });
        let mut run =
            Run::with_limits(&base, 0..1, "fix", provider, limits, || Duration::ZERO).unwrap();
        assert_eq!(run.drive(&base), stopped);
        assert_eq!(run.turns(), turns);
        assert!(run.preview().is_none());
        assert!(run.context_bytes() <= limits.context_bytes || turns == 0);
    }
}

#[test]
fn malformed_usage_and_overflow_cannot_lower_the_totals_or_reach_review() {
    let base = Document::new("x").snapshot();
    for invalid in [
        Usage {
            cached_tokens: Some(11),
            ..report(None)
        },
        Usage {
            context_capacity: Some(10),
            ..report(None)
        },
        report(Some(1)), // A free provider cannot report a charge.
    ] {
        let mut run =
            Run::start(&base, 0..1, "fix", Scripted::new([Part::Usage(invalid)])).unwrap();
        assert_eq!(run.drive(&base), Err(Failure::InvalidUsage));
        assert_eq!(run.meter().last, None);
    }
    let mut run = Run::start(
        &base,
        0..1,
        "fix",
        Scripted::new([Part::Usage(report(None)), Part::Usage(report(None))]),
    )
    .unwrap();
    assert_eq!(run.drive(&base), Err(Failure::InvalidUsage));
    assert_eq!(run.meter().input_tokens, Some(10));
    let mut provider = fixture(|r| {
        let mut parts = proposal(&r);
        parts.insert(0, Part::Usage(report(Some(u64::MAX))));
        parts
    });
    provider.price = Box::new(|_| Price::Unknown);
    let mut run = Run::start(&base, 0..1, "fix", provider).unwrap();
    assert_eq!(run.drive(&base), Err(Failure::InvalidUsage));
    assert_eq!(run.turns(), 2);
    assert_eq!(run.meter().cost_micros, None);
    assert!(run.preview().is_none());
}

#[test]
fn invalid_or_interrupted_revisions_preserve_the_last_valid_history() {
    let base = Document::new("x").snapshot();
    let foreign = Run::start(&base, 0..1, "other", Scripted::new([]))
        .unwrap()
        .id();
    for case in 0..7 {
        let provider = fixture(|r| {
            if r.turn.number == 1 {
                return proposal(&r);
            }
            let first = TurnId {
                number: 1,
                ..r.turn
            };
            let prune = || Part::Revise {
                turn: first,
                summary: None,
            };
            match case {
                0 => vec![Part::Revise {
                    turn: r.turn,
                    summary: None,
                }],
                1 => vec![Part::Revise {
                    turn: TurnId {
                        run: foreign,
                        ..first
                    },
                    summary: None,
                }],
                2 => vec![prune(), prune()],
                3 => vec![Part::Revise {
                    turn: first,
                    summary: Some(" ".into()),
                }],
                4 => vec![prune(), Part::Interrupted],
                5 => vec![prune(), proposal(&r).remove(0), Part::Complete],
                _ => vec![prune(), Part::UnsupportedAction],
            }
        });
        let mut run = Run::start(&base, 0..1, "fix", provider).unwrap();
        run.instruct("do not save").unwrap();
        let failure = match case {
            4 => Failure::Interrupted,
            5 => Failure::Incomplete,
            6 => Failure::UnsupportedAction,
            _ => Failure::InvalidHistory,
        };
        assert_eq!(run.drive(&base), Err(failure));
        assert_eq!(run.instructions(), &["do not save"]);
        assert!(
            matches!(run.history(), [History::Exchange {call, receipt, ..}] if receipt.call() == call.id)
        );
        assert!(run.changes().is_empty());
        assert!(run.preview().is_none());
    }
}

#[test]
fn bounded_instructions_are_host_only_and_never_silently_truncated() {
    use rustide_editor::agent::{MAX_INSTRUCTION_BYTES, MAX_INSTRUCTIONS};
    let base = Document::new("x").snapshot();
    let limits = Limits {
        context_bytes: 4,
        ..capped()
    };
    let mut run = Run::with_limits(&base, 0..1, "fix", fixture(|_| panic!()), limits, || {
        Duration::ZERO
    })
    .unwrap();
    assert_eq!(run.instruct(" \0"), Err(Failure::InvalidInstruction));
    for _ in 0..MAX_INSTRUCTIONS {
        run.instruct("keep").unwrap();
    }
    assert_eq!(run.instruct("extra"), Err(Failure::SizeLimit));
    assert_eq!(run.drive(&base), Ok(State::Paused(Pause::ContextLimit)));
    assert_eq!(run.instructions().len(), MAX_INSTRUCTIONS);
    assert_eq!(run.instruct("late"), Err(Failure::NotRunning));
    let mut run = Run::start(&base, 0..1, "fix", Scripted::new([])).unwrap();
    run.instruct(&"x".repeat(MAX_INSTRUCTION_BYTES)).unwrap();
    assert_eq!(run.instruct("y"), Err(Failure::SizeLimit));
    run.advance(&base).unwrap();
    assert_eq!(run.instruct("late"), Err(Failure::TurnInProgress));
}

#[test]
fn an_oversized_compaction_is_atomic_and_a_valid_one_makes_room() {
    let base = Document::new("x").snapshot();
    for too_big in [false, true] {
        let provider = fixture(|r| {
            let mut parts = proposal(&r);
            match r.turn.number {
                1 => (),
                2 => parts.insert(
                    0,
                    Part::Revise {
                        turn: r.history[0].turn(),
                        summary: too_big.then(|| "x".into()),
                    },
                ),
                3 => {
                    assert!(!too_big);
                    assert_eq!(r.history.len(), 1);
                    assert_eq!(r.history[0].turn().number, 2);
                    return vec![Part::Complete];
                }
                _ => panic!(),
            }
            parts
        });
        let limits = Limits {
            context_bytes: 8,
            ..capped()
        };
        let mut run =
            Run::with_limits(&base, 0..1, "fix", provider, limits, || Duration::ZERO).unwrap();
        if too_big {
            assert_eq!(run.drive(&base), Ok(State::Paused(Pause::ContextLimit)));
            assert_eq!(run.history()[0].turn().number, 1);
            assert!(run.changes().is_empty());
        } else {
            assert_eq!(run.drive(&base), Ok(State::Reviewing));
            assert_eq!(run.changes().len(), 1);
        }
        assert_eq!(run.proposals(), 1);
        assert_eq!(run.context_bytes(), 8);
    }
}

#[test]
fn cancellation_before_a_paid_report_and_clock_regression_fail_closed() {
    let base = Document::new("x").snapshot();
    let mut provider = fixture(|r| proposal(&r));
    provider.price = Box::new(|_| Price::Estimated(1));
    let mut run =
        Run::with_limits(&base, 0..1, "fix", provider, capped(), || Duration::ZERO).unwrap();
    run.advance(&base).unwrap();
    run.cancel();
    assert_eq!(run.meter().cost_micros, None);
    assert_eq!(run.advance(&base), Err(Failure::NotRunning));
    let time = Rc::new(Cell::new(Duration::from_secs(2)));
    let clock = Rc::clone(&time);
    let mut run = Run::with_limits(&base, 0..1, "fix", Scripted::new([]), capped(), move || {
        clock.get()
    })
    .unwrap();
    run.advance(&base).unwrap();
    time.set(Duration::from_secs(1));
    assert_eq!(run.advance(&base), Err(Failure::InvalidClock));
    assert_eq!(run.meter().elapsed, Duration::from_secs(2));
}
