use super::*;
use rustide_editor::{
    Edit, Snapshot,
    agent::{Call, Event, Limits, Part, Run, Scripted, State},
    workbench::{Key as Command, SourcePage},
};
use std::time::Duration;

fn page(base: &Snapshot, notice: Option<SourceNotice>) -> SourcePage {
    SourceInput::example(&[("sample", false)], 0, base.clone(), 0..0, notice)
        .unwrap()
        .prepare()
        .unwrap()
}

fn window(base: &Snapshot) -> Workbench<'static> {
    Workbench::from_source(page(base, None), 680, 360).unwrap()
}

fn script(base: &Snapshot) -> Vec<Part> {
    let call = Call {
        id: 1,
        document: base.id(),
        revision: base.revision(),
        range: 0..3,
        bytes: 7,
    };
    let mut parts = Vec::new();
    for _ in 0..2 {
        parts.extend([
            Part::ProposeEdit(call.clone()),
            Part::Replacement("pri".into()),
            Part::Replacement("vate".into()),
            Part::Complete,
        ]);
    }
    parts.push(Part::Complete);
    parts
}

fn run(base: &Snapshot, parts: Vec<Part>) -> Run<Scripted<std::vec::IntoIter<Part>>> {
    Run::start(base, 0..3, "Review", Scripted::new(parts)).unwrap()
}

// Inspect actual outgoing updates. Do not deduplicate at the receiver.
fn expect(model: &mut Model, ui: &Workbench<'_>, text: &mut Text, label: Option<&str>) {
    let tree = model.project(ui, text).unwrap();
    tree.verify();
    assert_ne!(tree.update.focus, STATUS);
    let mut changed = tree.update.nodes.iter().filter(|(id, _)| *id == STATUS);
    let status = changed.next().map(|(_, node)| {
        assert_eq!(node.role(), Role::Status);
        assert_eq!(node.live(), Some(Live::Polite));
        assert!(node.is_live_atomic());
        assert!(!node.supports_action(Action::Click));
        assert!(node.value().is_none());
        node.label().unwrap()
    });
    assert_eq!(status, label);
    assert!(changed.next().is_none());
    assert!(
        tree.capture(ui, text, action(STATUS, Action::Click))
            .is_err()
    );
}

#[test]
fn fragments_and_replayed_receipts_stay_quiet_until_the_host_enters_review() {
    let mut doc = Document::new("old");
    let base = doc.snapshot();
    let mut ui = window(&base);
    let mut text = Text::load().unwrap();
    let mut model = Model::default();
    let mut parts: Vec<_> = (0..600)
        .map(|_| Part::Text("Proposal ready".into()))
        .collect();
    parts.extend(script(&base));
    let mut attempt = run(&base, parts);
    model.announcements.follow(&ui, attempt.status());
    expect(&mut model, &ui, &mut text, Some(""));
    let mut receipts = 0;
    while attempt.state() == State::Running {
        let event = attempt.advance(&base).unwrap();
        let changed = model.announcements.observe(attempt.status());
        let expected = match event {
            Event::Reviewing(_) => Some("Proposal ready"),
            Event::Proposed(_) | Event::Reused(_) => {
                receipts += 1;
                None
            }
            _ => None,
        };
        assert_eq!(changed, expected.is_some());
        expect(&mut model, &ui, &mut text, expected);
    }
    assert_eq!(receipts, 2);
    assert_eq!(doc.text(), "old");
    let ready = attempt.status();
    assert!(!model.announcements.observe(ready));
    ui.set_high_contrast(true);
    expect(&mut model, &ui, &mut text, None);
    let id = attempt.preview().unwrap().id;
    attempt.accept(id, &mut doc).unwrap();
    ui.set_source(page(&doc.snapshot(), None));
    model.announcements.observe(attempt.status());
    expect(&mut model, &ui, &mut text, Some("Proposal accepted"));
    model.announcements.observe(ready);
    expect(&mut model, &ui, &mut text, None);
    assert_eq!(doc.text(), "private");
    assert!(doc.undo().unwrap());
    assert_eq!(doc.text(), "old");
}

#[test]
fn review_rejects_a_previous_attempt_on_the_same_snapshot() {
    let base = Document::new("old").snapshot();
    let ui = window(&base);
    let mut model = Model::default();
    let prepare = |model: &mut Model| {
        let mut attempt = run(&base, script(&base));
        model.announcements.follow(&ui, attempt.status());
        while attempt.state() == State::Running {
            attempt.advance(&base).unwrap();
        }
        assert!(model.announcements.observe(attempt.status()));
        attempt
    };
    let first = prepare(&mut model);
    let previous = first.preview().unwrap();
    let old_focus = model.review(&ui, &previous).unwrap().tree().focus;
    let current = prepare(&mut model);
    assert!(matches!(model.review(&ui, &previous), Err(Error::Stale)));
    let preview = current.preview().unwrap();
    let mut panel = model.review(&ui, &preview).unwrap();
    assert_ne!(panel.tree().focus, old_focus);
    assert!(matches!(panel.ask(previous.id), Err(Error::Stale)));
    assert_eq!(panel.decision(Command::Enter, false), None);
    panel.ask(preview.id).unwrap();
    assert_eq!(panel.decision(Command::Enter, false), Some(false));
    assert_eq!(panel.decision(Command::Enter, false), None);
}

#[test]
fn identical_cancellations_are_distinct_only_for_new_foreground_attempts() {
    let base = Document::new("old").snapshot();
    let ui = window(&base);
    let mut text = Text::load().unwrap();
    let mut model = Model::default();
    let other = Document::new("old").snapshot();
    for _ in 0..2 {
        let mut current = run(&base, vec![Part::Text("private".into()), Part::Complete]);
        model.announcements.follow(&ui, current.status());
        let mut background = run(&other, script(&other));
        model.announcements.follow(&ui, background.status());
        background.drive(&other).unwrap();
        assert!(!model.announcements.observe(background.status()));
        current.advance(&base).unwrap();
        assert_eq!(current.advance(&base).unwrap(), Event::Text);
        let streaming = current.status();
        assert!(!model.announcements.observe(streaming));
        current.cancel();
        assert!(model.announcements.observe(current.status()));
        assert!(!model.announcements.observe(streaming));
        expect(&mut model, &ui, &mut text, Some("Run cancelled"));
        assert!(!model.announcements.observe(current.status()));
        expect(&mut model, &ui, &mut text, None);
    }
}

#[test]
fn cancellation_supersedes_unpublished_review_and_late_events_cannot_revive_it() {
    let base = Document::new("old").snapshot();
    let ui = window(&base);
    let mut text = Text::load().unwrap();
    let mut model = Model::default();
    let mut old = run(&base, script(&base));
    let starting = old.status();
    model.announcements.follow(&ui, starting);
    old.drive(&base).unwrap();
    let ready = old.status();
    model.announcements.observe(ready);
    old.cancel();
    model.announcements.observe(old.status());
    model.announcements.observe(ready);
    expect(&mut model, &ui, &mut text, Some("Run cancelled"));
    model.announcements.observe(starting);
    model.announcements.observe(ready);
    expect(&mut model, &ui, &mut text, None);
    let mut next = run(&base, script(&base));
    model.announcements.follow(&ui, next.status());
    model.announcements.observe(ready);
    expect(&mut model, &ui, &mut text, Some(""));
    next.drive(&base).unwrap();
    model.announcements.observe(next.status());
    model.announcements.observe(old.status());
    expect(&mut model, &ui, &mut text, Some("Proposal ready"));
    next.reject(next.preview().unwrap().id).unwrap();
    model.announcements.observe(next.status());
    expect(&mut model, &ui, &mut text, Some("Proposal rejected"));
}

#[test]
fn save_errors_defer_only_the_latest_outcome_and_a_later_save_is_reported() {
    let base = Document::new("old").snapshot();
    let mut ui = window(&base);
    let mut text = Text::load().unwrap();
    let mut model = Model::default();
    let mut attempt = run(&base, script(&base));
    model.announcements.follow(&ui, attempt.status());
    attempt.drive(&base).unwrap();
    model.announcements.observe(attempt.status());
    ui.set_source(page(
        &base,
        Some(SourceNotice::Conflict {
            tab: 1,
            missing: false,
        }),
    ));
    expect(&mut model, &ui, &mut text, Some("Save conflict"));
    attempt.cancel();
    model.announcements.observe(attempt.status());
    expect(&mut model, &ui, &mut text, None);
    ui.set_source(page(&base, Some(SourceNotice::Failed)));
    expect(&mut model, &ui, &mut text, Some("Save failed"));
    ui.set_source(page(&base, None));
    expect(&mut model, &ui, &mut text, Some("Run cancelled"));
    ui.set_source(page(&base, Some(SourceNotice::Saved)));
    expect(&mut model, &ui, &mut text, Some("Saved"));
    expect(&mut model, &ui, &mut text, None);
    let mut retry = run(&base, script(&base));
    model.announcements.follow(&ui, retry.status());
    retry.drive(&base).unwrap();
    model.announcements.observe(retry.status());
    expect(&mut model, &ui, &mut text, Some("Proposal ready"));
    expect(&mut model, &ui, &mut text, None);
    ui.dispatch(ui.capture(Input::Key(Command::ShowPalette)).unwrap())
        .unwrap();
    expect(&mut model, &ui, &mut text, Some(""));
    ui.dispatch(ui.capture(Input::Key(Command::Escape)).unwrap())
        .unwrap();
    expect(&mut model, &ui, &mut text, None);
}

#[test]
fn failed_projection_does_not_consume_feedback_or_replay_a_cancelled_proposal() {
    let base = Document::new(&format!("{}\n", "a".repeat(1024)).repeat(280)).snapshot();
    let mut ui = Workbench::from_source(
        SourceInput::caret_example(&[("sample", false)], 0, base.clone()).unwrap(),
        680,
        360,
    )
    .unwrap();
    let mut model = Model::default();
    let mut text = Text::load().unwrap();
    let mut attempt = run(&base, script(&base));
    model.announcements.follow(&ui, attempt.status());
    expect(&mut model, &ui, &mut text, Some(""));
    attempt.drive(&base).unwrap();
    model.announcements.observe(attempt.status());
    ui.resize(680, 9000).unwrap();
    assert!(matches!(
        model.project(&ui, &mut text),
        Err(Error::SourceLimit)
    ));
    attempt.cancel();
    model.announcements.observe(attempt.status());
    ui.set_active(false);
    assert!(model.project(&ui, &mut text).is_err());
    ui.resize(680, 360).unwrap();
    ui.set_active(true);
    expect(&mut model, &ui, &mut text, Some("Run cancelled"));
    expect(&mut model, &ui, &mut text, None);
}

#[test]
fn an_overlay_defers_review_and_a_replaced_document_or_revision_retires_it() {
    let mut doc = Document::new("old");
    let base = doc.snapshot();
    let mut text = Text::load().unwrap();
    doc.apply(&base, &[Edit::new(0..1, "O")]).unwrap();
    for replacement in [doc.snapshot(), Document::new("old").snapshot()] {
        let mut model = Model::default();
        let mut ui = window(&base);
        let mut attempt = run(&base, script(&base));
        model.announcements.follow(&ui, attempt.status());
        ui.dispatch(ui.capture(Input::Key(Command::ShowPalette)).unwrap())
            .unwrap();
        attempt.drive(&base).unwrap();
        model.announcements.observe(attempt.status());
        expect(&mut model, &ui, &mut text, Some(""));
        ui.dispatch(ui.capture(Input::Key(Command::Escape)).unwrap())
            .unwrap();
        expect(&mut model, &ui, &mut text, Some("Proposal ready"));
        attempt.cancel();
        model.announcements.observe(attempt.status());
        ui.set_source(page(&replacement, None));
        expect(&mut model, &ui, &mut text, Some(""));
        model.announcements.observe(attempt.status());
        ui.set_source(page(&base, None));
        expect(&mut model, &ui, &mut text, None);
    }
}

#[test]
fn paused_interrupted_failed_and_explained_runs_emit_fixed_feedback_once() {
    let base = Document::new("old").snapshot();
    let ui = window(&base);
    let mut text = Text::load().unwrap();
    let mut model = Model::default();
    for (part, expired, message) in [
        (Part::Interrupted, false, "Run interrupted"),
        (Part::Refused, false, "Run failed"),
        (Part::Complete, false, "Response complete"),
        (Part::Complete, true, "Run paused"),
    ] {
        let mut attempt = Run::with_limits(
            &base,
            0..3,
            "Review",
            Scripted::new([Part::Text("private".into()), part]),
            Limits::default(),
            move || {
                if expired {
                    Duration::from_secs(400)
                } else {
                    Duration::ZERO
                }
            },
        )
        .unwrap();
        model.announcements.follow(&ui, attempt.status());
        let _ = attempt.drive(&base);
        model.announcements.observe(attempt.status());
        expect(&mut model, &ui, &mut text, Some(message));
        model.announcements.observe(attempt.status());
        expect(&mut model, &ui, &mut text, None);
    }
}
