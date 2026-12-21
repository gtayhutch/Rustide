#![forbid(unsafe_code)]
#![cfg(feature = "local-files")]

#[path = "review/restart.rs"]
mod restart;
mod support;
#[path = "review/walkthrough.rs"]
mod walkthrough;

use rustide_editor::DocumentId;
use rustide_editor::agent::{Call, Failure, Limits, Part, Scripted, State};
use rustide_editor::workspace::controls::{
    Action, CommandItem, Disabled, InputContext, Invocation, Key, Menu, PaletteEvent, PaletteKey,
    Platform, Shortcut,
};
use rustide_editor::workspace::{
    CheckpointState, CloseChoice, Command, CommandResult, FileError, ReviewError, ReviewId,
    ReviewPanel, Session, ViewState,
};
use std::fs;
use support::{Fixture, run};

fn propose(s: &mut Session, id: DocumentId, after: &str) -> ReviewId {
    let tab = s.tab(id).unwrap();
    let view = tab.view();
    let call = Call {
        id: 1,
        document: id,
        revision: tab.revision(),
        range: view.cursor.min(view.anchor)..view.cursor.max(view.anchor),
        bytes: after.len(),
    };
    s.start_review(
        &tab,
        "edit selection",
        Scripted::new([
            Part::Text("preview".into()),
            Part::ProposeEdit(call),
            Part::Replacement(after.to_owned()),
            Part::Complete,
            Part::Complete,
        ]),
        Limits::default(),
    )
    .unwrap()
}

fn finish(s: &mut Session, review: ReviewId) -> ReviewPanel {
    for _ in 0..12 {
        let panel = s.review_panel(review).unwrap();
        if panel.state != State::Running {
            return panel;
        }
        s.advance_review(review).unwrap();
    }
    panic!("unexpected provider activity")
}

fn review_item(s: &Session, action: Action) -> CommandItem {
    s.controls(Platform::Windows)
        .unwrap()
        .menu(Menu::Review)
        .find(|row| row.action() == action)
        .unwrap()
        .clone()
}

fn focus(s: &mut Session, review: ReviewId) {
    s.focus_review(s.review_panel(review).unwrap().focus_target())
        .unwrap();
}

#[test]
fn decisions_require_fresh_focus_and_a_separate_confirmation() {
    let dir = Fixture::new();
    fs::write(dir.project.join("other"), "other").unwrap();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        let review = propose(s, id, "new");
        let streaming = s.review_panel(review).unwrap().focus_target();
        let panel = finish(s, review);
        let proposal = panel.diff.as_ref().unwrap().id();
        assert!(s.focus_review(streaming).is_err());
        assert!(
            s.accept_review(&s.tab(id).unwrap(), review, proposal)
                .is_err()
        );
        let disabled = review_item(s, Action::AcceptProposal);
        assert_eq!(disabled.disabled(), Some(Disabled::FocusReview));
        s.focus_review(panel.focus_target()).unwrap();
        assert!(s.invoke(&disabled).is_err());
        let prompt = |s: &mut Session| {
            let row = review_item(s, Action::AcceptProposal);
            let Invocation::Approval(p) = s.invoke(&row).unwrap() else {
                panic!()
            };
            assert!(s.invoke(&row).is_err());
            assert_eq!(p.review(), review);
            assert_eq!(p.proposal(), proposal);
            assert_eq!(s.file(id).unwrap().document().text(), "base");
            p
        };
        let stale = prompt(s);
        s.leave_review();
        focus(s, review);
        assert!(stale.confirm(s).is_err());
        let stale = prompt(s);
        let other = s.open_tab("other").unwrap();
        s.select_tab(id).unwrap();
        focus(s, review);
        assert!(stale.confirm(s).is_err());
        let stale = prompt(s);
        let latest = prompt(s);
        assert!(stale.confirm(s).is_err());
        latest.confirm(s).unwrap();
        assert_eq!(s.file(id).unwrap().document().text(), "newbase");
        assert_eq!(s.file(other).unwrap().document().text(), "other");
        assert!(s.undo(id).unwrap());
        for tab in [id, other] {
            s.close(s.request_close(tab).unwrap(), CloseChoice::Discard)
                .unwrap();
        }
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"base");
}

#[test]
fn review_navigation_tracks_aligned_changes_without_moving_the_editor() {
    let dir = Fixture::new();
    fs::write(dir.project.join("file"), "same\nold\nmore\nkeep\nend\n").unwrap();
    let mut worker = dir.worker();
    let panel = run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        let _ = s.dispatch(&s.tab(id).unwrap(), Command::SelectAll).unwrap();
        let review = propose(s, id, "same\nnew\nkeep\nadded\nend\n");
        finish(s, review);
        let controls = s.controls(Platform::Mac).unwrap();
        let show = controls
            .shortcut(
                Shortcut::new(Key::Letter('r')).cmd().shift(),
                InputContext::Editor,
            )
            .unwrap();
        let Invocation::Review(panel) = s.invoke(show).unwrap() else {
            panic!()
        };
        assert_eq!(
            review_item(s, Action::NextChange).disabled(),
            Some(Disabled::FocusReview)
        );
        panel
    });
    let review = panel.id;
    let proposal = panel.diff.as_ref().unwrap().id();
    let target = panel.focus_target();
    run(&worker, move |s| {
        let id = review.document;
        let view = s.tab(id).unwrap().view();
        s.focus_review(target).unwrap();
        let controls = s.controls(Platform::Mac).unwrap();
        let accept = controls
            .shortcut(Shortcut::new(Key::Enter).cmd(), InputContext::Review)
            .unwrap();
        let Invocation::Approval(stale) = s.invoke(accept).unwrap() else {
            panic!()
        };
        for (next, position, rows, wrapped) in [
            (false, 2, 4..5, false),
            (true, 1, 1..3, true),
            (true, 2, 4..5, false),
            (false, 1, 1..3, false),
            (false, 2, 4..5, true),
        ] {
            let controls = s.controls(Platform::Mac).unwrap();
            let key = Shortcut::new(Key::F7);
            let nav = controls
                .shortcut(
                    if next { key } else { key.shift() },
                    InputContext::ReviewRepeat,
                )
                .unwrap();
            let Invocation::Change(change) = s.invoke(nav).unwrap() else {
                panic!()
            };
            assert_eq!((change.review, change.proposal), (review, proposal));
            assert_eq!(
                (change.position, change.total, change.rows, change.wrapped),
                (position, 2, rows, wrapped)
            );
            assert_eq!(s.tab(id).unwrap().view(), view);
            assert!(s.invoke(nav).is_err());
        }
        assert!(stale.confirm(s).is_err());
        assert!(!s.tab(id).unwrap().is_dirty());
        let mut palette = s.controls(Platform::Linux).unwrap().palette();
        palette.set_filter("review accept").unwrap();
        let PaletteEvent::Chosen(row) = palette.handle(PaletteKey::Enter) else {
            panic!()
        };
        let Invocation::Approval(prompt) = s.invoke(&row).unwrap() else {
            panic!()
        };
        assert!(!s.tab(id).unwrap().is_dirty());
        prompt.confirm(s).unwrap();
        assert_eq!(
            s.file(id).unwrap().document().text(),
            "same\nnew\nkeep\nadded\nend\n"
        );
        assert!(s.undo(id).unwrap());
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();
}

#[test]
fn streaming_controls_never_transfer_to_a_ready_proposal_or_later_attempt() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        let first = propose(s, id, "draft");
        focus(s, first);
        let stop = review_item(s, Action::CancelReview);
        assert_eq!(stop.disabled(), None);
        for action in [
            Action::NextChange,
            Action::AcceptProposal,
            Action::RejectProposal,
        ] {
            assert!(matches!(
                s.invoke(&review_item(s, action)),
                Ok(Invocation::Disabled(Disabled::NoProposal))
            ));
        }
        finish(s, first);
        assert!(s.invoke(&stop).is_err());
        assert_eq!(
            review_item(s, Action::AcceptProposal).disabled(),
            Some(Disabled::FocusReview)
        );
        focus(s, first);
        let Invocation::Approval(prompt) =
            s.invoke(&review_item(s, Action::AcceptProposal)).unwrap()
        else {
            panic!()
        };
        let reject = review_item(s, Action::RejectProposal);
        let Invocation::Review(panel) = s.invoke(&reject).unwrap() else {
            panic!()
        };
        assert_eq!(panel.state, State::Rejected);
        assert_eq!(
            review_item(s, Action::CancelReview).disabled(),
            Some(Disabled::ReviewFinished)
        );
        let show = review_item(s, Action::ShowReview);
        let second = propose(s, id, "another");
        assert!(s.invoke(&show).is_err());
        focus(s, second);
        assert!(s.invoke(&reject).is_err());
        assert!(prompt.confirm(s).is_err());
        let Invocation::Review(panel) = s.invoke(&review_item(s, Action::CancelReview)).unwrap()
        else {
            panic!()
        };
        assert_eq!(panel.state, State::Cancelled);
        assert_eq!(s.file(id).unwrap().document().undo_depth(), 0);
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();
}

#[test]
fn streaming_never_steals_focus_and_only_the_current_tab_can_accept_once() {
    let dir = Fixture::new();
    fs::write(dir.project.join("second"), "keep").unwrap();
    let mut worker = dir.worker();
    let (id, review, original) = run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        s.replace(id, 0..0, "mine ").unwrap();
        let view = ViewState {
            anchor: 9,
            cursor: 5,
            top_byte: 2,
            horizontal_columns: 7,
        };
        s.set_view(&s.tab(id).unwrap(), view).unwrap();
        let review = propose(s, id, "🧭\r\n");
        s.advance_review(review).unwrap();
        s.advance_review(review).unwrap();
        assert_eq!(s.review_panel(review).unwrap().text, "preview");
        assert_eq!(s.tab(id).unwrap().view(), view);
        (id, review, s.tab(id).unwrap())
    });
    let panel = run(&worker, move |s| {
        let second = s.open_tab("second").unwrap();
        let panel = finish(s, review);
        assert_eq!(s.active_tab(), Some(second));
        assert_eq!(s.tab(id).unwrap().view(), original.view());
        assert_eq!(s.file(second).unwrap().document().text(), "keep");
        assert_eq!(panel.state, State::Reviewing);
        let diff = panel.diff.as_ref().unwrap();
        assert_eq!(diff.before(), "base");
        assert_eq!(diff.after(), "🧭\r\n");
        assert_eq!(diff.range(), 5..9);
        assert_eq!(diff.revision(), original.revision());
        assert_eq!(panel.meter.cost_micros, Some(0));
        assert!(
            s.accept_review(&s.tab(second).unwrap(), review, diff.id())
                .is_err()
        );
        assert!(s.accept_review(&original, review, diff.id()).is_err());
        s.select_tab(id).unwrap();
        assert!(s.accept_review(&original, review, diff.id()).is_err());
        panel
    });
    run(&worker, move |s| {
        let proposal = panel.diff.unwrap().id();
        focus(s, review);
        let tab = s.tab(id).unwrap();
        let prior = s.file(id).unwrap().document().undo_depth();
        s.accept_review(&tab, review, proposal).unwrap();
        assert_eq!(s.review_panel(review).unwrap().state, State::Accepted);
        assert!(
            s.accept_review(&s.tab(id).unwrap(), review, proposal)
                .is_err()
        );
        let doc = s.file(id).unwrap().document();
        assert_eq!(doc.text(), "mine 🧭\r\n");
        assert_eq!(doc.undo_depth(), prior + 1);
        assert!(matches!(s.status(id).unwrap(), CheckpointState::Protected));
        assert_eq!(s.inspect(0).unwrap().unwrap().text(), "mine 🧭\r\n");
        assert!(matches!(
            s.dispatch(&s.tab(id).unwrap(), Command::Undo),
            Ok(CommandResult::History(true))
        ));
        assert_eq!(s.file(id).unwrap().document().text(), "mine base");
        assert!(s.redo(id).unwrap());
        assert_eq!(s.file(id).unwrap().document().text(), "mine 🧭\r\n");
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
        let other = s.active_tab().unwrap();
        s.close(s.request_close(other).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"base");
    assert_eq!(fs::read(dir.project.join("second")).unwrap(), b"keep");
}

#[test]
fn accepted_edits_refresh_one_draft_and_a_return_to_disk_preserves_it_for_review() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        for expected in ["first", "second", "base"] {
            let _ = s.dispatch(&s.tab(id).unwrap(), Command::SelectAll).unwrap();
            let review = propose(s, id, expected);
            let proposal = finish(s, review).diff.unwrap().id();
            focus(s, review);
            s.accept_review(&s.tab(id).unwrap(), review, proposal)
                .unwrap();
            assert_eq!(s.file(id).unwrap().document().text(), expected);
            let draft = s.inspect(0).unwrap().unwrap();
            assert_eq!(draft.saved_text(), "base");
            if expected == "base" {
                assert_eq!(draft.text(), "second");
                assert!(matches!(s.status(id), Ok(CheckpointState::Clean)));
            } else {
                assert_eq!(draft.text(), expected);
                assert!(matches!(s.status(id), Ok(CheckpointState::Protected)));
            }
            assert!(s.inspect(1).unwrap().is_none());
        }
        let close = s.request_close(id).unwrap();
        assert!(!close.is_dirty() && close.has_recovery());
        assert!(s.close(close, CloseChoice::KeepRecovery).unwrap());
    });
    worker.shutdown().unwrap();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let draft = s.inspect(0).unwrap().unwrap();
        assert_eq!(draft.text(), "second");
        s.discard(&draft).unwrap();
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"base");
}

#[test]
fn cancel_and_reject_retire_only_the_exact_attempt() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        let tab = s.tab(id).unwrap();
        let first = propose(s, id, "first");
        assert_eq!(s.tab_review(id).unwrap(), Some(first));
        assert!(matches!(
            s.start_review(&tab, "again", Scripted::new([]), Limits::default()),
            Err(ReviewError::Active)
        ));
        for _ in 0..4 {
            s.advance_review(first).unwrap();
        }
        s.cancel_review(first).unwrap();
        assert!(matches!(
            s.advance_review(first),
            Err(ReviewError::Agent(Failure::NotRunning))
        ));
        let cancelled = s.review_panel(first).unwrap();
        assert_eq!(cancelled.state, State::Cancelled);
        assert!(cancelled.diff.is_none());
        let second = propose(s, id, "second");
        let old = finish(s, second).diff.unwrap().id();
        s.reject_review(second, old).unwrap();
        assert_eq!(s.review_panel(second).unwrap().state, State::Rejected);
        let third = propose(s, id, "third");
        let current = finish(s, third).diff.unwrap().id();
        assert!(matches!(s.cancel_review(second), Err(ReviewError::Stale)));
        assert!(matches!(
            s.accept_review(&tab, third, old),
            Err(ReviewError::Agent(Failure::WrongProposal))
        ));
        assert!(s.reject_review(third, old).is_err());
        assert_eq!(s.review_panel(third).unwrap().diff.unwrap().id(), current);
        s.cancel_review(third).unwrap();
        assert!(s.accept_review(&tab, third, current).is_err());
        assert_eq!(s.file(id).unwrap().document().undo_depth(), 0);
        assert!(matches!(s.status(id).unwrap(), CheckpointState::Clean));
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"base");
}

#[test]
fn clean_save_keeps_the_review_but_identical_bytes_at_a_new_identity_block_approval() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    let (review, proposal) = run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        let review = propose(s, id, "new");
        let proposal = finish(s, review).diff.unwrap().id();
        s.save(id).unwrap();
        assert_eq!(s.review_panel(review).unwrap().state, State::Reviewing);
        focus(s, review);
        (review, proposal)
    });
    let path = dir.project.join("file");
    fs::rename(&path, dir.project.join("old")).unwrap();
    fs::write(&path, "base").unwrap();
    run(&worker, move |s| {
        let id = review.document;
        assert!(matches!(
            s.accept_review(&s.tab(id).unwrap(), review, proposal),
            Err(ReviewError::File(FileError::Conflict(_)))
        ));
        assert!(s.review_panel(review).unwrap().diff.is_none());
        assert_eq!(s.file(id).unwrap().document().undo_depth(), 0);
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"base");
}

#[test]
fn moving_the_caret_does_not_redirect_a_selected_edit() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        s.set_view(
            &s.tab(id).unwrap(),
            ViewState {
                anchor: 1,
                cursor: 3,
                ..ViewState::default()
            },
        )
        .unwrap();
        let review = propose(s, id, "X");
        let proposal = finish(s, review).diff.unwrap().id();
        let stale = s.tab(id).unwrap();
        s.set_view(
            &stale,
            ViewState {
                anchor: 4,
                cursor: 4,
                horizontal_columns: 9,
                ..ViewState::default()
            },
        )
        .unwrap();
        assert!(matches!(
            s.accept_review(&stale, review, proposal),
            Err(ReviewError::File(FileError::StaleView))
        ));
        focus(s, review);
        s.accept_review(&s.tab(id).unwrap(), review, proposal)
            .unwrap();
        assert_eq!(s.file(id).unwrap().document().text(), "bXe");
        let view = s.tab(id).unwrap().view();
        assert_eq!(
            (view.anchor, view.cursor, view.horizontal_columns),
            (3, 3, 9)
        );
        s.close(
            s.request_close(id).unwrap(),
            CloseChoice::SaveAndDiscardRecovery,
        )
        .unwrap();
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"bXe");
}

#[test]
fn side_by_side_rows_align_internal_matches_and_keep_exact_line_endings() {
    use rustide_editor::workspace::DiffKind::*;
    let dir = Fixture::new();
    let before = "a\r\nold\rkeep\nlast";
    let after = "a\r\nnew\radded\nkeep\nlast\n";
    fs::write(dir.project.join("file"), before).unwrap();
    let mut worker = dir.worker();
    let panel = run(&worker, move |s| {
        let id = s.open_tab("file").unwrap();
        let _ = s.dispatch(&s.tab(id).unwrap(), Command::SelectAll).unwrap();
        let review = propose(s, id, after);
        let panel = finish(s, review);
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
        panel
    });
    worker.shutdown().unwrap();
    let diff = panel.diff.unwrap();
    let rows = diff.rows();
    assert_eq!(
        rows.iter().map(|row| row.kind).collect::<Vec<_>>(),
        [Equal, Changed, Inserted, Equal, Changed]
    );
    assert!(rows[2].before.is_none());
    assert_eq!(rows[3].before.unwrap().number, 3);
    assert_eq!(rows[3].after.unwrap().number, 4);
    assert_eq!(
        rows.iter()
            .filter_map(|row| row.before.map(|l| l.text))
            .collect::<String>(),
        before
    );
    assert_eq!(
        rows.iter()
            .filter_map(|row| row.after.map(|l| l.text))
            .collect::<String>(),
        after
    );
}

#[test]
fn deletion_empty_insertion_and_large_diff_are_lossless() {
    use rustide_editor::workspace::DiffKind::*;
    let dir = Fixture::new();
    let before = "x\n".repeat(32768);
    fs::write(dir.project.join("file"), &before).unwrap();
    let mut worker = dir.worker();
    let (large, deleted, inserted) = run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        let _ = s.dispatch(&s.tab(id).unwrap(), Command::SelectAll).unwrap();
        let review = propose(s, id, &"y\r".repeat(32768));
        let large = finish(s, review).diff.unwrap();
        s.reject_review(review, large.id()).unwrap();
        let review = propose(s, id, "");
        let deleted = finish(s, review).diff.unwrap();
        focus(s, review);
        s.accept_review(&s.tab(id).unwrap(), review, deleted.id())
            .unwrap();
        assert_eq!(s.file(id).unwrap().document().text(), "");
        let review = propose(s, id, "z");
        let inserted = finish(s, review).diff.unwrap();
        s.cancel_review(review).unwrap();
        assert!(s.undo(id).unwrap());
        assert!(!s.tab(id).unwrap().is_dirty());
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
        (large, deleted, inserted)
    });
    worker.shutdown().unwrap();
    let rows = large.rows();
    assert_eq!(rows.len(), 32768);
    assert!(
        rows.iter()
            .all(|r| r.kind == Changed && r.after.unwrap().text == "y\r")
    );
    assert_eq!(
        rows.iter()
            .map(|r| r.before.unwrap().text)
            .collect::<String>(),
        before
    );
    assert!(
        deleted
            .rows()
            .iter()
            .all(|r| r.kind == Deleted && r.after.is_none())
    );
    assert_eq!(inserted.rows()[0].kind, Inserted);
    assert_eq!(
        fs::read(dir.project.join("file")).unwrap(),
        before.as_bytes()
    );
}

#[test]
fn independent_tab_attempts_keep_their_own_limits_and_steering() {
    use rustide_editor::agent::{Frame, Pause, Provider, Request};
    struct Unknown;
    impl Provider for Unknown {
        fn begin(&mut self, _: Request<'_>) {
            panic!("unpriced request");
        }
        fn pull(&mut self) -> Option<Frame> {
            panic!("no request");
        }
    }
    let dir = Fixture::new();
    fs::write(dir.project.join("other"), "second").unwrap();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        let stale = s.tab(id).unwrap();
        let first = propose(s, id, "one");
        s.instruct_review(first, "only this caret").unwrap();
        let other = s.open_tab("other").unwrap();
        assert!(matches!(
            s.start_review(&stale, "changed", Unknown, Limits::default()),
            Err(ReviewError::File(FileError::StaleView))
        ));
        let limited = s
            .start_review(
                &s.tab(other).unwrap(),
                "other",
                Unknown,
                Limits {
                    cost_micros: Some(1),
                    ..Limits::default()
                },
            )
            .unwrap();
        let paused = finish(s, limited);
        assert_eq!(paused.state, State::Paused(Pause::UnknownCost));
        assert_eq!(paused.turns, 0);
        assert!(paused.diff.is_none());
        assert_eq!(s.tab_review(id).unwrap(), Some(first));
        let ready = finish(s, first);
        assert_eq!(ready.state, State::Reviewing);
        assert_eq!(
            ready.context_bytes,
            "edit selection".len() + "only this caret".len() + "one".len() + "preview".len()
        );
        assert_eq!(s.active_tab(), Some(other));
        s.cancel_review(first).unwrap();
        for tab in [other, id] {
            s.close(s.request_close(tab).unwrap(), CloseChoice::Discard)
                .unwrap();
        }
    });
    worker.shutdown().unwrap();
}

#[test]
fn edit_undo_save_as_and_reopen_cannot_revive_a_review() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        let first = propose(s, id, "draft");
        let old = finish(s, first).diff.unwrap().id();
        focus(s, first);
        let Invocation::Approval(prompt) =
            s.invoke(&review_item(s, Action::AcceptProposal)).unwrap()
        else {
            panic!()
        };
        s.replace(id, 0..1, "B").unwrap();
        assert!(s.undo(id).unwrap());
        assert!(prompt.confirm(s).is_err());
        assert_eq!(s.file(id).unwrap().document().text(), "base");
        let panel = s.review_panel(first).unwrap();
        assert_eq!(panel.state, State::Failed(Failure::StaleDocument));
        assert!(panel.diff.is_none());
        assert!(s.accept_review(&s.tab(id).unwrap(), first, old).is_err());
        let second = propose(s, id, "again");
        s.advance_review(second).unwrap();
        s.save_as(id, "new").unwrap();
        assert!(s.advance_review(second).is_err());
        assert_eq!(
            s.review_panel(second).unwrap().state,
            State::Failed(Failure::StaleDocument)
        );
        let third = propose(s, id, "last");
        let pending = finish(s, third).diff.unwrap().id();
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
        let new_id = s.open_tab("new").unwrap();
        assert_ne!(new_id, id);
        assert_eq!(s.tab_review(new_id).unwrap(), None);
        assert!(
            s.accept_review(&s.tab(new_id).unwrap(), third, pending)
                .is_err()
        );
        assert_eq!(s.file(new_id).unwrap().document().text(), "base");
        s.close(s.request_close(new_id).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();
}

#[test]
fn disk_conflicts_before_preview_and_before_approval_retain_all_versions() {
    for during_stream in [true, false] {
        let dir = Fixture::new();
        let path = dir.project.join("file");
        let mut worker = dir.worker();
        let (id, review, proposal) = run(&worker, move |s| {
            let id = s.open_tab("file").unwrap();
            s.replace(id, 0..0, "mine ").unwrap();
            let review = propose(s, id, "draft");
            let proposal = if during_stream {
                // All but the final completion.
                for _ in 0..6 {
                    s.advance_review(review).unwrap();
                }
                None
            } else {
                finish(s, review);
                focus(s, review);
                let Invocation::Approval(prompt) =
                    s.invoke(&review_item(s, Action::AcceptProposal)).unwrap()
                else {
                    panic!()
                };
                Some(prompt)
            };
            (id, review, proposal)
        });
        fs::write(&path, "external").unwrap();
        run(&worker, move |s| {
            let result = match proposal {
                Some(prompt) => prompt.confirm(s),
                None => s.advance_review(review).map(drop),
            };
            let Err(ReviewError::File(FileError::Conflict(c))) = result else {
                panic!()
            };
            assert_eq!(c.base.text(), "base");
            assert_eq!(c.local.text(), "mine base");
            assert_eq!(c.disk.unwrap(), b"external");
            let panel = s.review_panel(review).unwrap();
            assert!(panel.diff.is_none());
            assert_eq!(panel.state, State::Failed(Failure::StaleDocument));
            assert_eq!(s.file(id).unwrap().document().undo_depth(), 1);
            s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery)
                .unwrap();
            assert_eq!(s.inspect(0).unwrap().unwrap().text(), "mine base");
        });
        worker.shutdown().unwrap();
        assert_eq!(fs::read(path).unwrap(), b"external");
    }
}

#[test]
fn accepted_insertion_remaps_views_retires_pending_find_and_can_be_recovered() {
    use rustide_editor::FindQuery;
    use rustide_editor::workspace::FindAction;
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        let cmd = s
            .prepare_find(
                &s.tab(id).unwrap(),
                FindAction::Start(FindQuery::new("base").unwrap()),
            )
            .unwrap();
        let review = propose(s, id, "🧭");
        let diff = finish(s, review).diff.unwrap();
        assert_eq!(diff.before(), "");
        focus(s, review);
        let stale_close = s.request_close(id).unwrap();
        s.accept_review(&s.tab(id).unwrap(), review, diff.id())
            .unwrap();
        let view = s.tab(id).unwrap().view();
        assert_eq!((view.cursor, view.anchor, view.top_byte), (4, 4, 0));
        assert!(matches!(
            s.finish_find(cmd.run().unwrap()),
            Err(FileError::StaleView)
        ));
        assert!(matches!(
            s.close(stale_close, CloseChoice::Discard),
            Err(FileError::StaleClose)
        ));
        s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery)
            .unwrap();
    });
    worker.shutdown().unwrap();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let preview = s.inspect(0).unwrap().unwrap();
        let id = s.restore(&preview, "file").unwrap();
        assert_eq!(s.file(id).unwrap().document().text(), "🧭base");
        assert!(s.tab_review(id).unwrap().is_none());
        assert!(s.undo(id).unwrap());
        assert_eq!(s.file(id).unwrap().document().text(), "base");
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"base");
}
