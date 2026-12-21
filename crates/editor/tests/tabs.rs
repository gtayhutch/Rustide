#![forbid(unsafe_code)]
#![cfg(feature = "local-files")]

#[path = "tabs/copy.rs"]
mod copy;
#[path = "tabs/palette.rs"]
mod palette;
#[path = "tabs/recovery.rs"]
mod recovery;
#[path = "tabs/source.rs"]
mod source;
#[path = "tabs/strip.rs"]
mod strip;
mod support;

use rustide_editor::workspace::{CloseChoice, FileError, TabClose, ViewState};
use std::fs;
use support::{Fixture, run};

#[test]
fn switching_and_reopening_preserves_independent_views_and_order() {
    let dir = Fixture::new();
    fs::write(dir.project.join("next"), "a🧭b\r\nend").unwrap();
    let mut worker = dir.worker();
    run(&worker, |s| {
        assert_eq!(s.active_tab(), None);
        let first = s.open_tab("file").unwrap();
        let view = ViewState {
            anchor: 4,
            cursor: 1,
            top_byte: 0,
            horizontal_columns: 7,
        };
        s.set_view(&s.tab(first).unwrap(), view).unwrap();
        let next = s.open_tab("next").unwrap();
        let second_view = ViewState {
            anchor: 8,
            cursor: 11,
            top_byte: 8,
            horizontal_columns: 2,
        };
        s.set_view(&s.tab(next).unwrap(), second_view).unwrap();
        assert_eq!(s.open_tab("./file").unwrap(), first);
        assert_eq!(s.active_tab(), Some(first));
        assert_eq!(s.tab(first).unwrap().view(), view);
        assert_eq!(
            s.tabs().map(|tab| tab.id()).collect::<Vec<_>>(),
            [first, next]
        );
        s.select_tab(next).unwrap();
        assert_eq!(s.tab(next).unwrap().view(), second_view);
        assert!(matches!(s.close_tab(first), Ok(TabClose::Closed)));
        assert_eq!(s.active_tab(), Some(next));
        assert!(matches!(s.close_tab(next), Ok(TabClose::Closed)));
        assert_eq!(s.active_tab(), None);
    });
    worker.shutdown().unwrap();
}

#[test]
fn dirty_close_is_bound_to_the_reviewed_tab_even_after_selection_changes() {
    let dir = Fixture::new();
    fs::write(dir.project.join("next"), "safe").unwrap();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let first = s.open_tab("file").unwrap();
        s.replace_selection(&s.tab(first).unwrap(), "🧭").unwrap();
        let TabClose::NeedsDecision(cancel) = s.close_tab(first).unwrap() else {
            panic!()
        };
        assert!(cancel.is_dirty());
        assert!(!s.close(cancel, CloseChoice::Cancel).unwrap());
        let TabClose::NeedsDecision(stale) = s.close_tab(first).unwrap() else {
            panic!()
        };
        s.replace_selection(&s.tab(first).unwrap(), "!").unwrap();
        assert!(matches!(
            s.close(stale, CloseChoice::Discard),
            Err(FileError::StaleClose)
        ));
        let TabClose::NeedsDecision(save) = s.close_tab(first).unwrap() else {
            panic!()
        };
        assert_eq!(save.id(), first);
        let next = s.open_tab("next").unwrap();
        assert!(s.close(save, CloseChoice::SaveAndDiscardRecovery).unwrap());
        assert_eq!(s.active_tab(), Some(next));
        assert_eq!(s.tabs().count(), 1);
        assert!(matches!(s.select_tab(first), Err(FileError::NotOpen)));
        assert!(matches!(s.close_tab(next), Ok(TabClose::Closed)));
    });
    worker.shutdown().unwrap();
    assert_eq!(
        fs::read_to_string(dir.project.join("file")).unwrap(),
        "🧭!base"
    );
    assert_eq!(fs::read(dir.project.join("next")).unwrap(), b"safe");
}

#[test]
fn closing_the_active_tab_uses_the_right_neighbor_then_the_left() {
    let dir = Fixture::new();
    for name in ["b", "c", "d", "e"] {
        fs::write(dir.project.join(name), "text").unwrap();
    }
    let mut worker = dir.worker();
    run(&worker, |s| {
        let [a, b, c, d] = ["file", "b", "c", "d"].map(|name| s.open_tab(name).unwrap());
        assert!(matches!(s.open_tab("e"), Err(FileError::SessionFull)));
        assert_eq!(s.active_tab(), Some(d));
        assert_eq!(s.open_tab("b").unwrap(), b);
        assert!(matches!(s.close_tab(b), Ok(TabClose::Closed)));
        assert_eq!(s.active_tab(), Some(c));
        assert_eq!(s.tabs().map(|tab| tab.id()).collect::<Vec<_>>(), [a, c, d]);
        assert!(matches!(s.close_tab(a), Ok(TabClose::Closed)));
        assert_eq!(s.active_tab(), Some(c));
        s.select_tab(d).unwrap();
        assert!(matches!(s.close_tab(d), Ok(TabClose::Closed)));
        assert_eq!(s.active_tab(), Some(c));
        assert!(matches!(s.close_tab(c), Ok(TabClose::Closed)));
        assert_eq!(s.active_tab(), None);
    });
    worker.shutdown().unwrap();
}

#[test]
fn invalid_or_delayed_input_cannot_edit_a_different_selection() {
    let dir = Fixture::new();
    fs::write(dir.project.join("unicode"), "a🧭b\r\n").unwrap();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_tab("unicode").unwrap();
        let initial = s.tab(id).unwrap();
        let empty = ViewState::default();
        for bad in [
            ViewState { anchor: 2, ..empty },
            ViewState { cursor: 4, ..empty },
            ViewState {
                top_byte: 3,
                ..empty
            },
            ViewState {
                cursor: usize::MAX,
                ..empty
            },
        ] {
            assert!(matches!(
                s.set_view(&initial, bad),
                Err(FileError::Edit(rustide_editor::EditError::InvalidRange))
            ));
        }
        let reversed = ViewState {
            anchor: 5,
            cursor: 1,
            ..empty
        };
        s.set_view(&initial, reversed).unwrap();
        assert!(matches!(
            s.replace_selection(&initial, "x"),
            Err(FileError::StaleView)
        ));
        let selected = s.tab(id).unwrap();
        let other = s.open_tab("file").unwrap();
        assert!(matches!(
            s.replace_selection(&selected, "x"),
            Err(FileError::StaleView)
        ));
        assert!(matches!(
            s.set_view(&selected, empty),
            Err(FileError::StaleView)
        ));
        assert_eq!(s.file(other).unwrap().document().text(), "base");
        s.select_tab(id).unwrap();
        s.replace_selection(&selected, "é").unwrap();
        let edited = s.tab(id).unwrap();
        assert_eq!(
            edited.view(),
            ViewState {
                anchor: 3,
                cursor: 3,
                ..empty
            }
        );
        assert_eq!(edited.revision(), 1);
        assert!(edited.is_dirty());
        assert_eq!(s.file(id).unwrap().document().text(), "aéb\r\n");
        assert!(s.undo(id).unwrap());
        assert_eq!(s.tab(id).unwrap().view().cursor, 5);
        assert!(!s.tab(id).unwrap().is_dirty());
        s.set_view(&s.tab(id).unwrap(), reversed).unwrap();
        assert!(matches!(
            s.replace_selection(&selected, "stale"),
            Err(FileError::StaleView)
        ));
        assert!(s.redo(id).unwrap());
        assert_eq!(s.tab(id).unwrap().view().cursor, 3);
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
        let reopened = s.open_tab("unicode").unwrap();
        assert_ne!(id, reopened);
        assert_eq!(s.tab(reopened).unwrap().view(), empty);
        assert!(matches!(
            s.replace_selection(&edited, "x"),
            Err(FileError::NotOpen)
        ));
        assert!(matches!(s.close_tab(reopened), Ok(TabClose::Closed)));
        assert!(matches!(s.close_tab(other), Ok(TabClose::Closed)));
    });
    worker.shutdown().unwrap();
}

#[test]
fn background_grouped_edits_rebase_utf8_selection_and_scroll_in_both_directions() {
    use rustide_editor::Edit;
    let dir = Fixture::new();
    fs::write(dir.project.join("lines"), "a\nb\ncd\nef").unwrap();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_tab("lines").unwrap();
        let base = s.file(id).unwrap().document().snapshot();
        let old = ViewState {
            anchor: 8,
            cursor: 5,
            top_byte: 4,
            horizontal_columns: 12,
        };
        s.set_view(&s.tab(id).unwrap(), old).unwrap();
        let other = s.open_tab("file").unwrap();
        let edits = [
            Edit::new(4..4, "🧭"),
            Edit::new(0..1, "é"),
            Edit::new(4..4, "z"),
        ];
        s.apply(&base, &edits).unwrap();
        let new = ViewState {
            anchor: 14,
            cursor: 11,
            top_byte: 5,
            ..old
        };
        assert_eq!(s.tab(id).unwrap().view(), new);
        assert!(s.apply(&base, &edits).is_err());
        assert_eq!(s.tab(id).unwrap().view(), new);
        assert!(s.undo(id).unwrap());
        assert_eq!(s.tab(id).unwrap().view(), old);
        assert!(s.redo(id).unwrap());
        assert_eq!(s.tab(id).unwrap().view(), new);
        s.replace(id, 0..15, "").unwrap();
        assert_eq!(
            s.tab(id).unwrap().view(),
            ViewState {
                horizontal_columns: 12,
                ..ViewState::default()
            }
        );
        assert_eq!(s.active_tab(), Some(other));
        assert_eq!(s.tab(other).unwrap().view(), ViewState::default());
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
        assert!(matches!(s.close_tab(other), Ok(TabClose::Closed)));
    });
    worker.shutdown().unwrap();
}

#[test]
fn conflict_keeps_focus_view_and_text_until_a_copy_is_saved() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    let (id, request) = run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        s.replace_selection(&s.tab(id).unwrap(), "local ").unwrap();
        let TabClose::NeedsDecision(request) = s.close_tab(id).unwrap() else {
            panic!()
        };
        (id, request)
    });
    fs::write(dir.project.join("file"), "external").unwrap();
    run(&worker, move |s| {
        let before = s.tab(id).unwrap();
        assert!(matches!(
            s.close(request, CloseChoice::SaveAndDiscardRecovery),
            Err(FileError::Conflict(_))
        ));
        assert_eq!(s.active_tab(), Some(id));
        assert_eq!(s.open_tab("file").unwrap(), id);
        assert_eq!(s.file(id).unwrap().document().text(), "local base");
        assert_eq!(s.tab(id).unwrap().view(), before.view());
        s.save_as(id, "copy").unwrap();
        let copy = s.tab(id).unwrap();
        assert!(copy.path().ends_with("copy"));
        assert!(!copy.is_dirty());
        assert_eq!(copy.view(), before.view());
        assert!(matches!(
            s.set_view(&before, ViewState::default()),
            Err(FileError::StaleView)
        ));
        if let TabClose::NeedsDecision(request) = s.close_tab(id).unwrap() {
            // The timer may have protected the dirty revision while the
            // external change was made. Retire it explicitly after Save As.
            assert!(!request.is_dirty() && request.has_recovery());
            assert!(s.close(request, CloseChoice::Discard).unwrap());
        }
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"external");
    assert_eq!(fs::read(dir.project.join("copy")).unwrap(), b"local base");
}

#[test]
fn restoring_creates_a_fresh_tab_and_clean_undo_does_not_silently_clear_recovery() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        s.replace_selection(&s.tab(id).unwrap(), "keep ").unwrap();
        let TabClose::NeedsDecision(keep) = s.close_tab(id).unwrap() else {
            panic!()
        };
        s.close(keep, CloseChoice::KeepRecovery).unwrap();
        assert_eq!(s.active_tab(), None);
        let recovery = s.inspect(0).unwrap().unwrap();
        let restored = s.restore(&recovery, "file").unwrap();
        assert_ne!(id, restored);
        assert_eq!(s.active_tab(), Some(restored));
        assert!(s.tab(restored).unwrap().is_dirty());
        assert_eq!(s.tab(restored).unwrap().view(), ViewState::default());
        assert!(s.undo(restored).unwrap());
        let TabClose::NeedsDecision(clean) = s.close_tab(restored).unwrap() else {
            panic!()
        };
        assert!(!clean.is_dirty());
        assert!(clean.has_recovery());
        assert!(s.close(clean, CloseChoice::Discard).unwrap());
        assert!(s.inspect(0).unwrap().is_none());
        assert_eq!(s.tabs().count(), 0);
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"base");
}

#[test]
fn move_and_late_save_preserve_the_view_without_stealing_focus() {
    let dir = Fixture::new();
    fs::write(dir.project.join("other"), "other").unwrap();
    let mut worker = dir.worker();
    let (first, other, before) = run(&worker, |s| {
        let first = s.open_tab("file").unwrap();
        s.replace_selection(&s.tab(first).unwrap(), "A").unwrap();
        let before = s.tab(first).unwrap();
        let other = s.open_tab("other").unwrap();
        (first, other, before)
    });
    fs::rename(dir.project.join("file"), dir.project.join("moved")).unwrap();
    run(&worker, move |s| {
        s.follow_rename(first, "moved").unwrap();
        assert_eq!(s.active_tab(), Some(other));
        assert_eq!(s.open_tab("moved").unwrap(), first);
        assert!(s.tab(first).unwrap().path().ends_with("moved"));
        assert_eq!(s.tab(first).unwrap().view(), before.view());
        assert!(matches!(
            s.replace_selection(&before, "stale"),
            Err(FileError::StaleView)
        ));
        let pending = s.file(first).unwrap().prepare_save().unwrap();
        s.replace_selection(&s.tab(first).unwrap(), "B").unwrap();
        s.select_tab(other).unwrap();
        s.commit(first, pending).unwrap();
        assert_eq!(s.active_tab(), Some(other));
        assert_eq!(s.tab(first).unwrap().view().cursor, 2);
        assert_eq!(s.file(first).unwrap().document().text(), "ABbase");
        let TabClose::NeedsDecision(request) = s.close_tab(first).unwrap() else {
            panic!()
        };
        assert!(request.is_dirty());
        assert!(s.close(request, CloseChoice::KeepRecovery).unwrap());
        assert_eq!(s.inspect(0).unwrap().unwrap().text(), "ABbase");
        assert!(matches!(s.close_tab(other), Ok(TabClose::Closed)));
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("moved")).unwrap(), b"Abase");
}
