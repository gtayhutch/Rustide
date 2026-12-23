use super::*;
use rustide_editor::{
    workbench::CaretCommand as Move,
    workspace::{CloseChoice, RecoveryWorker},
};
use std::{fs, time::Duration};

#[test]
fn clipboard_shortcuts_require_a_fresh_plain_ctrl_press() {
    let ctrl = ModifiersState::CONTROL;
    for k in ["c", "X", "v"] {
        let logical = Key::Character(k.into());
        assert!(key(&logical, None, ctrl, false, false).unwrap().is_some());
        for (keys, synthetic, repeat) in [
            (ctrl, true, false),
            (ctrl, false, true),
            (ctrl | ModifiersState::SHIFT, false, false),
            (ctrl | ModifiersState::SUPER, false, false),
        ] {
            assert_eq!(key(&logical, None, keys, synthetic, repeat).unwrap(), None);
        }
        assert_eq!(
            key(
                &logical,
                Some("ł"),
                ctrl | ModifiersState::ALT,
                false,
                false
            )
            .unwrap(),
            Some(Typing::Insert("ł".into()))
        );
    }
}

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
fn japanese_preedit_tracks_the_caret_and_only_commit_reaches_the_worker() {
    use crate::preview;
    use winit::dpi::PhysicalSize;
    let files = worker::PracticeFiles::create(Profile::Compose).unwrap();
    let project = files.0.join("project");
    let mut worker = RecoveryWorker::start(&project, files.0.join("home")).unwrap();
    let (id, input) = worker
        .submit(|s| {
            let id = s.open_tab("practice.txt").unwrap();
            (id, s.typing_input().unwrap())
        })
        .unwrap()
        .recv()
        .unwrap();
    let mut ui = Workbench::from_source(input.prepare().unwrap(), 680, 360).unwrap();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let mut host = Host::new(
        Profile::Compose,
        tx,
        Some(simulation::Stream::new().unwrap()),
    );
    host.busy = false;
    let mut text = Text::load().unwrap();
    let mut controls = controls::Controls::default();
    let mut ime = |event, host: &mut Host, ui: &mut Workbench<'_>, text: &mut Text| {
        assert!(host.intercept(&WindowEvent::Ime(event), &mut controls, ui, text));
    };
    let paint = |ui: &mut Workbench<'_>, text: &mut Text| {
        let view = ui.frame().viewport();
        let (w, h) = view.physical_size();
        let mut pixels = vec![0; (w * h) as usize];
        assert!(
            preview::paint(ui, text, pixels.as_mut_slice(), |_| {
                Ok((PhysicalSize::new(w, h), view.scale()))
            })
            .unwrap()
        );
        pixels
    };
    for (scale, high) in [1., 1.25, 1.5, 2., 3.]
        .into_iter()
        .flat_map(|s| [(s, false), (s, true)])
    {
        ui.set_high_contrast(high);
        let w = (680. * scale) as u32;
        ui.resize_scaled(w, (360. * scale) as u32, scale).unwrap();
        let clean = paint(&mut ui, &mut text);
        let at = text.candidate.unwrap();
        assert_eq!(ui.tab_document(0), Some(id));
        assert_eq!(ui.source_document(), Some(id));
        let waiting = ui.capture_source_selection(0, 0, &mut text).unwrap();
        ime(Ime::Enabled, &mut host, &mut ui, &mut text);
        ime(
            Ime::Preedit("にほ".into(), Some((6, 6))),
            &mut host,
            &mut ui,
            &mut text,
        );
        let pixels = paint(&mut ui, &mut text);
        // Beginning a composition need not replace the frame. A selection
        // that passed capture before preedit must still leave it intact.
        assert!(ui.dispatch(waiting).is_err());
        assert!(ui.capture_source_selection(0, 0, &mut text).is_err());
        assert_eq!(ui.composition().unwrap().text(), "にほ");
        assert!(!controls::Controls::default().view_key(&mut ui, &Key::Named(NamedKey::F8), false));
        let after = text.candidate.unwrap();
        assert!(after.x > at.x && after.y == at.y);
        let line = ((at.y + at.height - 1) * w + at.x) as usize;
        assert_eq!(pixels[line], if high { 0 } else { 0x087765 });
        if high {
            assert_eq!(pixels[line - w as usize], 0);
            assert!(pixels.contains(&0xffed92));
        }
        let stream = host.stream.as_mut().unwrap();
        for _ in 0..2 {
            stream.tick(stream.next().unwrap()).unwrap();
        }
        ime(
            Ime::Preedit("日本".into(), Some((0, 6))),
            &mut host,
            &mut ui,
            &mut text,
        );
        assert_ne!(paint(&mut ui, &mut text), pixels);
        assert_eq!(text.candidate, Some(at));
        ime(
            Ime::Preedit("語".repeat(85), Some((255, 255))),
            &mut host,
            &mut ui,
            &mut text,
        );
        paint(&mut ui, &mut text);
        let long = text.candidate.unwrap();
        assert!(long.x + long.width <= w);
        ime(Ime::Disabled, &mut host, &mut ui, &mut text);
        ime(Ime::Commit("late".into()), &mut host, &mut ui, &mut text);
        assert_eq!(paint(&mut ui, &mut text), clean);
        assert!(rx.try_recv().is_err());
    }
    assert_eq!(ui.source_row(0).unwrap().text, Some(""));
    // Backspacing the final marked character can end a Windows
    // composition with an empty result before the disable notification.
    for event in [
        Ime::Enabled,
        Ime::Preedit("に".into(), Some((3, 3))),
        Ime::Preedit(String::new(), None),
        Ime::Commit(String::new()),
        Ime::Disabled,
    ] {
        ime(event, &mut host, &mut ui, &mut text);
    }
    assert!(host.blocked.is_none() && host.deferred.is_none());
    assert!(ui.composition().is_none() && rx.try_recv().is_err());
    for event in [
        Ime::Enabled,
        Ime::Preedit("にほん".into(), None),
        Ime::Preedit(String::new(), None),
        Ime::Commit("日本".into()),
        Ime::Commit("duplicate".into()),
        Ime::Disabled,
    ] {
        ime(event, &mut host, &mut ui, &mut text);
    }
    let Request::Type(request) = rx.try_recv().unwrap() else {
        panic!("expected typing")
    };
    assert!(rx.try_recv().is_err());
    let page = worker::resolve(&worker, &request, false).ok().unwrap();
    host.receive(Reply::Page(Box::new(page)), &mut ui, &mut text)
        .unwrap();
    assert_eq!(ui.source_row(0).unwrap().text, Some("日本"));
    assert_eq!(ui.source_position().unwrap().cursor, 6);
    ime(Ime::Enabled, &mut host, &mut ui, &mut text);
    ime(Ime::Commit("語".repeat(86)), &mut host, &mut ui, &mut text);
    assert!(matches!(host.blocked, Some(TypingStatus::Limit)));
    assert!(ui.composition().is_none() && rx.try_recv().is_err());
    worker
        .submit(move |s| {
            let doc = s.file(id).unwrap().document();
            assert_eq!((doc.revision(), doc.undo_depth()), (1, 1));
            s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
                .unwrap();
        })
        .unwrap()
        .recv()
        .unwrap();
    worker.shutdown().unwrap();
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
