use super::*;
use rustide_editor::{
    workbench::CaretCommand as Move,
    workspace::{CloseChoice, RecoveryWorker},
};
use std::{fs, time::Duration};

#[test]
fn altgr_typing_shortcuts_and_repeats_use_separate_paths() {
    let ctrl = ModifiersState::CONTROL;
    let altgr = ctrl | ModifiersState::ALT;
    for (logical, value) in [("q", "@"), ("7", "{"), ("l", "ł")] {
        let physical = Key::Character(logical.into());
        assert_eq!(
            key(&physical, Some(value), altgr, false, false).unwrap(),
            Some(Typing::Insert(value.to_owned()))
        );
        assert_eq!(
            key(&physical, Some(value), ctrl, false, false).unwrap(),
            None
        );
        assert_eq!(
            key(&physical, Some(value), altgr, true, false).unwrap(),
            None
        );
    }
    let none = ModifiersState::empty();
    assert_eq!(
        key(&Key::Named(NamedKey::Enter), Some("\r"), none, false, true).unwrap(),
        None
    );
    assert_eq!(
        key(&Key::Named(NamedKey::ArrowRight), None, ctrl, false, true).unwrap(),
        Some(Typing::Move(Move::WordRight, false))
    );
    assert_eq!(
        key(
            &Key::Named(NamedKey::Tab),
            Some("\t"),
            ModifiersState::SHIFT,
            false,
            false
        )
        .unwrap(),
        Some(Typing::Outdent)
    );
    assert_eq!(
        key(
            &Key::Named(NamedKey::Backspace),
            Some("\u{8}"),
            ctrl,
            false,
            true
        )
        .unwrap(),
        Some(Typing::Delete {
            forward: false,
            word: true
        })
    );
    assert!(
        key(
            &Key::Character("a".into()),
            Some(&"a".repeat(257)),
            none,
            false,
            false
        )
        .is_err()
    );
}

fn exercise(initial: &str, commands: Vec<Typing>, expected: &str, cursor: usize) {
    let files = worker::PracticeFiles::create(Profile::Small).unwrap();
    let project = files.0.join("project");
    fs::write(project.join("practice.txt"), initial).unwrap();
    let mut worker = RecoveryWorker::start(&project, files.0.join("home")).unwrap();
    let (id, view) = worker
        .submit(|s| {
            let id = s.open_tab("practice.txt").unwrap();
            (id, s.typing_input().unwrap())
        })
        .unwrap()
        .recv()
        .unwrap();
    let mut ui = Workbench::from_source(view.prepare().unwrap(), 680, 360).unwrap();
    let mut text = Text::load().unwrap();
    for input in commands {
        if let Typing::Move(cmd, extend) = input {
            ui.navigate_source(cmd, extend, &mut text).unwrap();
        } else {
            let before = ui.source_position().unwrap();
            let req = ui
                .typing_request(&input, Duration::ZERO, &mut text)
                .unwrap();
            let page = worker::resolve(&worker, &req, false).ok().unwrap();
            assert_eq!(ui.source_position().unwrap(), before);
            ui.set_source(page);
            assert!(matches!(
                worker::resolve(&worker, &req, false),
                Err(Reply::Refused)
            ));
        }
    }
    assert_eq!(ui.source_position().unwrap().cursor, cursor);
    let (result, actual) = worker
        .submit(move |s| {
            let text = s.file(id).unwrap().document().text().to_owned();
            let pos = s.tab(id).unwrap().view().cursor;
            s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
                .unwrap();
            (text, pos)
        })
        .unwrap()
        .recv()
        .unwrap();
    assert_eq!(result, expected);
    assert_eq!(actual, cursor);
    worker.shutdown().unwrap();
    assert_eq!(
        fs::read_to_string(project.join("practice.txt")).unwrap(),
        initial
    );
}

#[test]
fn edits_use_cluster_edges_newlines_and_directional_selection() {
    let back = || Typing::Delete {
        forward: false,
        word: false,
    };
    let delete = || Typing::Delete {
        forward: true,
        word: false,
    };
    exercise(
        "e\u{301}👨‍👩‍👧‍👦\r\nend",
        vec![delete(), Typing::Move(Move::Right, false), back(), delete()],
        "end",
        0,
    );
    exercise("\u{301}z", vec![Typing::Insert("a".into())], "a\u{301}z", 3);
    exercise(
        "hello world",
        vec![
            Typing::Delete {
                forward: true,
                word: true,
            },
            Typing::Move(Move::End, false),
            Typing::Delete {
                forward: false,
                word: true,
            },
        ],
        " ",
        1,
    );
    exercise(
        "word\r\nend",
        vec![
            Typing::Move(Move::WordRight, true),
            Typing::Insert("ł".into()),
            Typing::Newline,
            Typing::Tab,
            Typing::Outdent,
        ],
        "ł\r\n\r\nend",
        4,
    );
    exercise(
        "A\r\nB\r\nC",
        vec![
            Typing::Move(Move::Down, false),
            Typing::Move(Move::Down, false),
            Typing::Move(Move::DocumentStart, true),
            Typing::Tab,
            Typing::Outdent,
        ],
        "A\r\nB\r\nC",
        0,
    );
    exercise(
        "a\rb\nc",
        vec![Typing::Move(Move::Down, false), delete()],
        "a\r\nc",
        3,
    );
}

#[test]
fn history_shortcuts_preserve_altgr_and_ignore_synthetic_and_repeated_keys() {
    let ctrl = ModifiersState::CONTROL;
    let shifted = ctrl | ModifiersState::SHIFT;
    for (letter, keys, expected) in [
        ("z", ctrl, Typing::Undo),
        ("Z", shifted, Typing::Redo),
        ("Y", ctrl, Typing::Redo),
    ] {
        let letter = Key::Character(letter.into());
        assert_eq!(
            key(&letter, None, keys, false, false).unwrap(),
            Some(expected)
        );
        assert_eq!(key(&letter, None, keys, false, true).unwrap(), None);
        assert_eq!(key(&letter, None, keys, true, false).unwrap(), None);
    }
    assert_eq!(
        key(
            &Key::Character("z".into()),
            Some("ż"),
            ctrl | ModifiersState::ALT,
            false,
            false
        )
        .unwrap(),
        Some(Typing::Insert("ż".into()))
    );
}

#[test]
fn backspaces_undo_by_run_without_crossing_clusters_or_line_endings() {
    let back = || Typing::Delete {
        forward: false,
        word: false,
    };
    let end = || Typing::Move(Move::DocumentEnd, false);
    let initial = "Ae\u{301}👨‍👩‍👧‍👦";
    exercise(
        initial,
        vec![end(), back(), back(), Typing::Undo],
        initial,
        initial.len(),
    );
    exercise(
        initial,
        vec![end(), back(), back(), Typing::Undo, Typing::Redo],
        "A",
        1,
    );
    exercise(
        "ab\r\ncd",
        vec![end(), back(), back(), back(), back(), Typing::Undo],
        "ab",
        2,
    );
    exercise(
        "",
        vec![Typing::Insert("abc".into()), back(), back(), Typing::Undo],
        "abc",
        3,
    );
}

#[test]
fn moving_away_and_back_starts_a_group_and_undo_restores_selection_direction() {
    exercise(
        "",
        vec![
            Typing::Insert("a".into()),
            Typing::Move(Move::Left, false),
            Typing::Move(Move::Right, false),
            Typing::Insert("b".into()),
            Typing::Undo,
        ],
        "a",
        1,
    );
    exercise(
        "abc",
        vec![
            Typing::Move(Move::End, false),
            Typing::Move(Move::Home, true),
            Typing::Insert("x".into()),
            Typing::Undo,
            Typing::Insert("y".into()),
        ],
        "y",
        1,
    );
    exercise(
        "abc",
        vec![
            Typing::Move(Move::End, false),
            Typing::Move(Move::Home, true),
            Typing::Insert("x".into()),
            Typing::Undo,
        ],
        "abc",
        0,
    );
    exercise("", vec![Typing::Undo, Typing::Redo], "", 0);
}

#[test]
fn a_focus_change_splits_input_while_earlier_keys_are_waiting() {
    let mut q = TypingQueue::default();
    q.push(Typing::Insert("before".into()), Duration::ZERO)
        .unwrap();
    q.end_run();
    q.push(Typing::Insert("after".into()), Duration::ZERO)
        .unwrap();
    assert_eq!(q.pop(), Some(Typing::Insert("before".into())));
    assert_eq!(q.pop(), Some(Typing::Insert("after".into())));
}

#[test]
fn fast_text_is_coalesced_without_crossing_a_movement() {
    let mut q = TypingQueue::default();
    let keys = ModifiersState::empty();
    let mut expected = String::new();
    for i in 0..5000 {
        let c = if i % 80 == 79 {
            "\n"
        } else if i < 2000 {
            "x"
        } else {
            "ł"
        };
        expected.push_str(c);
        let logical = if c == "\n" {
            Key::Named(NamedKey::Enter)
        } else {
            Key::Character(c.into())
        };
        q.push(
            key(&logical, Some(c), keys, false, c == "x" && i > 0)
                .unwrap()
                .unwrap(),
            Duration::from_millis(i),
        )
        .unwrap();
    }
    q.push(Typing::Move(Move::Home, false), Duration::from_secs(5))
        .unwrap();
    q.push(Typing::Insert("first".into()), Duration::from_secs(5))
        .unwrap();
    let at = expected.rfind('\n').unwrap() + 1;
    expected.insert_str(at, "first");
    let batches: Vec<_> = std::iter::from_fn(|| q.pop()).collect();
    assert!(batches.len() < 150);
    exercise("", batches, &expected, at + 5);
}
