use super::{FileError, RecoveryWorker, Session, workspace_fixture};
use crate::workbench::{CaretStop, SourceMetrics, SourceRow, Typing, TypingQueue, Workbench};
use crate::workspace::{
    CloseChoice,
    recovery::probe::{TIMEOUT, arm_slow_write},
};
use std::{fs, ops::Range, sync::mpsc::sync_channel, time::Duration};

struct Ascii;
impl SourceMetrics for Ascii {
    fn x(&mut self, _: SourceRow<'_>, _: CaretStop) -> f32 {
        unreachable!()
    }
    fn nearest(&mut self, _: SourceRow<'_>, _: f32) -> CaretStop {
        unreachable!()
    }
    fn word(&mut self, _: SourceRow<'_>, _: f32) -> Range<usize> {
        unreachable!()
    }
    fn step(&mut self, row: SourceRow<'_>, byte: usize, forward: bool, word: bool) -> CaretStop {
        assert!(row.text.unwrap().is_ascii() && !word);
        CaretStop {
            byte: if forward { byte + 1 } else { byte - 1 },
            trailing: forward,
        }
    }
}

fn view(s: &Session) -> Workbench<'static> {
    Workbench::from_source(s.typing_input().unwrap().prepare().unwrap(), 680, 360).unwrap()
}

#[test]
fn clipboard_edits_restore_directed_selections_and_do_not_join_keyboard_runs() {
    use crate::workbench::{CaretCommand::*, ClipboardCommand::*};
    let (root, project, home) = workspace_fixture("clipboard-history");
    let initial = "abc\r\nend\nlast";
    fs::write(project.join("a"), initial).unwrap();
    let mut s = Session::new(&project, &home).unwrap();
    let id = s.open_tab("a").unwrap();
    let mut ui = view(&s);
    let key = |s: &mut Session, ui: &mut Workbench<'_>, key| {
        let request = ui.typing_request(&key, Duration::ZERO, &mut Ascii).unwrap();
        ui.set_source(s.apply_typing(request).unwrap().prepare().unwrap());
    };
    for command in [Copy, Cut] {
        assert!(ui.begin_clipboard(command, &mut Ascii).is_err());
    }
    ui.navigate_source(End, false, &mut Ascii).unwrap();
    ui.navigate_source(Left, true, &mut Ascii).unwrap();
    ui.navigate_source(Left, true, &mut Ascii).unwrap();
    let (copy, output) = ui.begin_clipboard(Copy, &mut Ascii).unwrap();
    assert_eq!(output.as_deref(), Some("bc"));
    assert!(
        ui.finish_clipboard(copy, None, &mut Ascii)
            .unwrap()
            .is_none()
    );
    let (cut, output) = ui.begin_clipboard(Cut, &mut Ascii).unwrap();
    assert_eq!(output.as_deref(), Some("bc"));
    assert!(!s.tab(id).unwrap().is_dirty());
    let delete = ui.finish_clipboard(cut, None, &mut Ascii).unwrap().unwrap();
    ui.set_source(s.apply_typing(delete).unwrap().prepare().unwrap());
    assert_eq!(s.file(id).unwrap().document().text(), "a\r\nend\nlast");
    key(&mut s, &mut ui, Typing::Undo);
    let before = ui.source_position().unwrap();
    assert_eq!((before.anchor, before.cursor), (3, 1));
    let (paste, output) = ui.begin_clipboard(Paste, &mut Ascii).unwrap();
    assert!(output.is_none());
    let edit = ui
        .finish_clipboard(paste, Some("1\n2\r3\r\n\t4"), &mut Ascii)
        .unwrap()
        .unwrap();
    let stale = edit.clone();
    ui.set_source(s.apply_typing(edit).unwrap().prepare().unwrap());
    assert!(matches!(s.apply_typing(stale), Err(FileError::StaleView)));
    let pasted = "a1\r\n2\r\n3\r\n\t4\r\nend\nlast";
    assert_eq!(s.file(id).unwrap().document().text(), pasted);
    key(&mut s, &mut ui, Typing::Insert("x".into()));
    key(&mut s, &mut ui, Typing::Undo);
    assert_eq!(s.file(id).unwrap().document().text(), pasted);
    key(&mut s, &mut ui, Typing::Undo);
    assert_eq!(s.file(id).unwrap().document().text(), initial);
    assert_eq!(ui.source_position().unwrap(), before);
    key(&mut s, &mut ui, Typing::Redo);
    assert_eq!(s.file(id).unwrap().document().text(), pasted);
    drop(s);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn clipboard_preserves_local_breaks_including_at_adjacent_terminators() {
    use crate::workbench::{CaretCommand::*, ClipboardCommand::Paste};
    let (root, project, home) = workspace_fixture("clipboard-breaks");
    for (name, initial, movement, input, expected) in [
        ("lf", "end\n", Home, "a\r\nb\rc", "a\nb\ncend\n"),
        ("cr", "end\r", DocumentEnd, "x\ny", "end\rx\ry"),
        ("empty", "", Home, "a\rb", "a\nb"),
        ("adjacent", "a\rb\n", Right, "\n", "a\r\rb\n"),
        ("boundary", "\rb\n", Right, "\n", "\r\r\nb\n"),
    ] {
        fs::write(project.join(name), initial).unwrap();
        let mut s = Session::new(&project, &home).unwrap();
        let id = s.open_tab(name).unwrap();
        let mut ui = view(&s);
        ui.navigate_source(movement, false, &mut Ascii).unwrap();
        let (target, _) = ui.begin_clipboard(Paste, &mut Ascii).unwrap();
        let edit = ui
            .finish_clipboard(target, Some(input), &mut Ascii)
            .unwrap()
            .unwrap();
        ui.set_source(s.apply_typing(edit).unwrap().prepare().unwrap());
        assert_eq!(s.file(id).unwrap().document().text(), expected);
        let undo = ui
            .typing_request(&Typing::Undo, Duration::ZERO, &mut Ascii)
            .unwrap();
        s.apply_typing(undo).unwrap();
        assert_eq!(s.file(id).unwrap().document().text(), initial);
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn clipboard_requires_the_original_live_target_and_enforces_limits_after_conversion() {
    use crate::workbench::{CaretCommand::*, ClipboardCommand::*, MAX_LINE_BYTES};
    let (root, project, home) = workspace_fixture("clipboard-bounds");
    fs::write(project.join("a"), "row\r\nend").unwrap();
    let mut s = Session::new(&project, &home).unwrap();
    let id = s.open_tab("a").unwrap();
    let mut ui = view(&s);
    let paste = |ui: &Workbench<'_>, value: &str| {
        let (target, _) = ui.begin_clipboard(Paste, &mut Ascii)?;
        ui.finish_clipboard(target, Some(value), &mut Ascii)
    };
    for value in [
        "",
        "\0",
        "x\u{1b}",
        &"x".repeat(MAX_LINE_BYTES),
        &"\n".repeat(32769),
        &format!("a\n{}\nb", "b".repeat(MAX_LINE_BYTES + 1)),
        &"z".repeat(65537),
    ] {
        assert!(paste(&ui, value).is_err());
    }
    let exact = paste(&ui, &"\n".repeat(32768)).unwrap().unwrap();
    assert_eq!(exact.text.len(), 65536);
    let (pending, _) = ui.begin_clipboard(Paste, &mut Ascii).unwrap();
    ui.navigate_source(End, true, &mut Ascii).unwrap();
    assert!(ui.finish_clipboard(pending, Some("y"), &mut Ascii).is_err());
    let (cut, _) = ui.begin_clipboard(Cut, &mut Ascii).unwrap();
    ui.begin_composition().unwrap();
    assert!(ui.finish_clipboard(cut, None, &mut Ascii).is_err());
    assert!(ui.begin_clipboard(Paste, &mut Ascii).is_err());
    ui.cancel_composition();
    let (cut, _) = ui.begin_clipboard(Cut, &mut Ascii).unwrap();
    ui.set_active(false);
    assert!(ui.finish_clipboard(cut, None, &mut Ascii).is_err());
    ui.set_active(true);
    let (pending, _) = ui.begin_clipboard(Paste, &mut Ascii).unwrap();
    assert_eq!(s.file(id).unwrap().document().text(), "row\r\nend");
    s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
        .unwrap();
    let reopened = s.open_tab("a").unwrap();
    let next = view(&s);
    assert!(
        next.finish_clipboard(pending, Some("x"), &mut Ascii)
            .is_err()
    );
    assert!(s.apply_typing(exact).is_err());
    assert!(!s.tab(reopened).unwrap().is_dirty());
    drop(s);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn refused_input_preserves_the_frame_selection_and_pending_commands() {
    use crate::workbench::{Error, MAX_LINE_BYTES};
    let (root, project, home) = workspace_fixture("typing-limits");
    let original = "A".repeat(MAX_LINE_BYTES);
    fs::write(project.join("a"), &original).unwrap();
    let mut s = Session::new(&project, &home).unwrap();
    let id = s.open_tab("a").unwrap();
    let mut ui = view(&s);
    let insert = Typing::Insert("b".into());
    assert!(matches!(
        ui.typing_request(&insert, Duration::ZERO, &mut Ascii),
        Err(Error::SourceLimit)
    ));
    ui.invalidate_surface();
    assert!(matches!(
        ui.typing_request(&insert, Duration::ZERO, &mut Ascii),
        Err(Error::Unpresented)
    ));
    ui.set_active(false);
    assert!(matches!(
        ui.typing_request(&insert, Duration::ZERO, &mut Ascii),
        Err(Error::Inactive)
    ));
    assert_eq!(s.file(id).unwrap().document().text(), original);
    assert_eq!(s.tab(id).unwrap().view().cursor, 0);
    assert!(!s.tab(id).unwrap().is_dirty());
    let mut queue = TypingQueue::default();
    assert!(
        queue
            .push(Typing::Insert("x".repeat(257)), Duration::ZERO)
            .is_err()
    );
    assert!(
        queue
            .push(Typing::Insert("\r".into()), Duration::ZERO)
            .is_err()
    );
    for _ in 0..8192 {
        queue.push(Typing::Newline, Duration::ZERO).unwrap();
    }
    assert!(queue.push(Typing::Tab, Duration::ZERO).is_err());
    for _ in 0..8192 {
        assert_eq!(queue.pop(), Some(Typing::Newline));
    }
    assert_eq!(queue.pop(), None);
    drop(s);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn typing_rechecks_the_live_view_and_never_retargets_a_reopened_path() {
    let (root, project, home) = workspace_fixture("typing-view");
    fs::write(project.join("a"), "base").unwrap();
    let mut s = Session::new(&project, &home).unwrap();
    let id = s.open_tab("a").unwrap();
    let ui = view(&s);
    let build = || {
        ui.typing_request(&Typing::Insert("X".into()), Duration::ZERO, &mut Ascii)
            .unwrap()
    };
    let stale = build();
    s.apply_typing(build()).unwrap();
    assert!(matches!(s.apply_typing(stale), Err(FileError::StaleView)));
    assert_eq!(s.file(id).unwrap().document().text(), "Xbase");
    let fresh = view(&s)
        .typing_request(&Typing::Insert("Y".into()), Duration::ZERO, &mut Ascii)
        .unwrap();
    s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
        .unwrap();
    let next = s.open_tab("a").unwrap();
    assert!(s.apply_typing(fresh).is_err());
    assert_eq!(s.file(next).unwrap().document().text(), "base");
    drop(s);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn six_thousand_keys_stay_ordered_through_a_blocked_checkpoint_and_full_queue() {
    let (root, project, home) = workspace_fixture("typing-checkpoint");
    let original = "\nseed\n".repeat(1000);
    fs::write(project.join("a"), &original).unwrap();
    let mut worker = RecoveryWorker::start(&project, &home).unwrap();
    let (event, events) = sync_channel(5);
    let (resume, wait) = sync_channel(1);
    let (id, initial) = worker
        .submit(move |s| {
            let id = s.open_tab("a").unwrap();
            for letter in ["A", "B"] {
                s.replace(id, 1..2, letter).unwrap();
                s.service(s.due().unwrap());
            }
            s.replace(id, 1..2, "C").unwrap();
            arm_slow_write(event, wait);
            let before = s.typing_input().unwrap();
            if let super::State::Pending { due, .. } = &mut s.open[0].state {
                *due = std::time::Instant::now();
            }
            (id, before)
        })
        .unwrap()
        .recv_timeout(TIMEOUT)
        .unwrap();
    events.recv_timeout(TIMEOUT).unwrap();
    resume.send(()).unwrap();
    events.recv_timeout(TIMEOUT).unwrap();
    events.recv_timeout(TIMEOUT).unwrap(); // all bytes written, sync pending
    let mut ui = Workbench::from_source(initial.prepare().unwrap(), 680, 360).unwrap();
    let fillers: Vec<_> = (0..super::RECOVERY_SLOTS)
        .map(|_| worker.submit(|_| ()).unwrap())
        .collect();
    let mut input = TypingQueue::default();
    let mut expected = String::new();
    for i in 0..6000 {
        let c = if i % 100 == 99 {
            '\n'
        } else if i < 3000 {
            'k'
        } else {
            char::from(b'a' + (i % 26) as u8)
        };
        expected.push(c);
        input
            .push(
                if c == '\n' {
                    Typing::Newline
                } else {
                    Typing::Insert(c.to_string())
                },
                Duration::from_millis(i as u64),
            )
            .unwrap();
    }
    let (key, at) = input.front().unwrap();
    let first = ui.typing_request(key, at, &mut Ascii).unwrap();
    assert!(matches!(
        worker.submit(move |s| s.apply_typing(first)),
        Err(FileError::QueueFull)
    ));
    resume.send(()).unwrap();
    for reply in fillers {
        reply.recv_timeout(TIMEOUT).unwrap();
    }
    let mut batches = 0;
    while let Some((key, at)) = input.front() {
        let req = ui.typing_request(key, at, &mut Ascii).unwrap();
        let reply = worker.submit(move |s| s.apply_typing(req)).unwrap();
        input.pop();
        ui.set_source(
            reply
                .recv_timeout(TIMEOUT)
                .unwrap()
                .unwrap()
                .prepare()
                .unwrap(),
        );
        batches += 1;
    }
    assert_eq!(batches, 120);
    assert_eq!(ui.source_position().unwrap().cursor, expected.len());
    expected.push_str(&original.replacen("seed", "Ceed", 1));
    worker
        .submit(move |s| {
            assert_eq!(s.file(id).unwrap().document().text(), expected);
            s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
                .unwrap();
        })
        .unwrap()
        .recv_timeout(TIMEOUT)
        .unwrap();
    worker.shutdown().unwrap();
    assert_eq!(fs::read_to_string(project.join("a")).unwrap(), original);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn composition_is_transient_single_use_and_separate_from_typing() {
    let (root, project, home) = workspace_fixture("composition");
    fs::write(project.join("a"), "").unwrap();
    let mut s = Session::new(&project, &home).unwrap();
    let id = s.open_tab("a").unwrap();
    let mut ui = view(&s);
    send(&mut s, &mut ui, Typing::Insert("a".into()));
    ui.begin_composition().unwrap();
    ui.update_composition("にほん", Some((9, 9))).unwrap();
    ui.update_composition("日本", Some((0, 6))).unwrap();
    assert_eq!(ui.composition().unwrap().text(), "日本");
    assert_eq!(s.file(id).unwrap().document().revision(), 1);
    assert_eq!(ui.source_row(0).unwrap().text, Some("a"));
    ui.update_composition("", None).unwrap();
    let commit = ui.commit_composition("日本", &mut Ascii).unwrap();
    assert!(ui.commit_composition("日本", &mut Ascii).is_err());
    ui.set_source(s.apply_typing(commit.clone()).unwrap().prepare().unwrap());
    assert!(matches!(s.apply_typing(commit), Err(FileError::StaleView)));
    send(&mut s, &mut ui, Typing::Insert("b".into()));
    for text in ["a日本", "a", ""] {
        send(&mut s, &mut ui, Typing::Undo);
        assert_eq!(s.file(id).unwrap().document().text(), text);
    }
    drop(s);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn cancelled_invalid_and_retargeted_compositions_cannot_write() {
    let (root, project, home) = workspace_fixture("composition-cancel");
    fs::write(project.join("a"), "").unwrap();
    fs::write(project.join("b"), "").unwrap();
    let mut s = Session::new(&project, &home).unwrap();
    let a = s.open_tab("a").unwrap();
    let mut ui = view(&s);
    let begin = |ui: &mut Workbench<'_>| {
        ui.begin_composition().unwrap();
        ui.update_composition("に", Some((3, 3))).unwrap();
    };
    begin(&mut ui);
    ui.set_active(false);
    ui.set_active(true);
    assert!(ui.commit_composition("日", &mut Ascii).is_err());
    begin(&mut ui);
    assert!(ui.update_composition("語", Some((1, 2))).is_err());
    assert!(ui.composition().is_none());
    begin(&mut ui);
    let huge = "x".repeat(Typing::MAX_INSERT_BYTES + 1);
    assert!(ui.commit_composition(&huge, &mut Ascii).is_err());
    assert!(ui.composition().is_none());
    begin(&mut ui);
    ui.cancel_composition();
    assert!(ui.commit_composition("日", &mut Ascii).is_err());
    begin(&mut ui);
    let stale = ui.commit_composition("日", &mut Ascii).unwrap();
    begin(&mut ui);
    let b = s.open_tab("b").unwrap();
    ui.set_source(s.typing_input().unwrap().prepare().unwrap());
    assert!(ui.commit_composition("日", &mut Ascii).is_err());
    assert!(s.apply_typing(stale).is_err());
    for id in [a, b] {
        assert_eq!(s.file(id).unwrap().document().revision(), 0);
        assert!(!s.tab(id).unwrap().is_dirty());
    }
    drop(s);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn five_thousand_separate_keys_undo_by_line_and_redo_exactly() {
    let (root, project, home) = workspace_fixture("typing-history");
    let original = "\r\nend";
    fs::write(project.join("a"), original).unwrap();
    let mut s = Session::new(&project, &home).unwrap();
    let id = s.open_tab("a").unwrap();
    let mut ui = view(&s);
    let mut expected = String::new();
    let mut steps = vec![0];
    for i in 0..100 {
        for _ in 0..50 {
            let c = ["x", "ł", "界"][i % 3];
            let req = ui
                .typing_request(&Typing::Insert(c.into()), Duration::ZERO, &mut Ascii)
                .unwrap();
            ui.set_source(s.apply_typing(req).unwrap().prepare().unwrap());
            expected.push_str(c);
        }
        steps.push(expected.len());
        let req = ui
            .typing_request(&Typing::Newline, Duration::ZERO, &mut Ascii)
            .unwrap();
        ui.set_source(s.apply_typing(req).unwrap().prepare().unwrap());
        expected.push_str("\r\n");
        steps.push(expected.len());
    }
    assert_eq!(
        s.file(id).unwrap().document().text(),
        format!("{expected}{original}")
    );
    assert_eq!(s.file(id).unwrap().document().undo_depth(), steps.len() - 1);
    for &len in steps.iter().rev().skip(1) {
        send(&mut s, &mut ui, Typing::Undo);
        assert_eq!(
            s.file(id).unwrap().document().text(),
            format!("{}{original}", &expected[..len])
        );
        assert_eq!(s.tab(id).unwrap().view().cursor, len);
    }
    assert!(!s.tab(id).unwrap().is_dirty());
    assert!(!s.undo(id).unwrap());
    for &len in steps.iter().skip(1) {
        send(&mut s, &mut ui, Typing::Redo);
        assert_eq!(
            s.file(id).unwrap().document().text(),
            format!("{}{original}", &expected[..len])
        );
        assert_eq!(s.tab(id).unwrap().view().cursor, len);
    }
    assert!(!s.redo(id).unwrap());
    drop(s);
    fs::remove_dir_all(root).unwrap();
}

fn send(s: &mut Session, ui: &mut Workbench<'_>, key: Typing) {
    let req = ui.typing_request(&key, Duration::ZERO, &mut Ascii).unwrap();
    ui.set_source(s.apply_typing(req).unwrap().prepare().unwrap());
}

#[test]
fn typed_replacement_keeps_the_original_selection_across_batches() {
    use crate::workbench::CaretCommand::{End, Left};
    let (root, project, home) = workspace_fixture("typed-replacement");
    fs::write(project.join("a"), "x old\r\nend").unwrap();
    let mut s = Session::new(&project, &home).unwrap();
    let id = s.open_tab("a").unwrap();
    let mut ui = view(&s);
    ui.navigate_source(End, false, &mut Ascii).unwrap();
    for _ in 0..3 {
        ui.navigate_source(Left, true, &mut Ascii).unwrap();
    }
    let before = ui.source_position().unwrap();
    for (ms, text) in [(0, "n"), (50, "ew"), (100, "_name"), (850, "!")] {
        let req = ui
            .typing_request(
                &Typing::Insert(text.into()),
                Duration::from_millis(ms),
                &mut Ascii,
            )
            .unwrap();
        ui.set_source(s.apply_typing(req).unwrap().prepare().unwrap());
    }
    let doc = s.file(id).unwrap().document();
    assert_eq!(doc.undo_depth(), 2);
    assert_eq!(doc.history_bytes, "old".len() + "new_name!".len());
    send(&mut s, &mut ui, Typing::Undo);
    assert_eq!(s.file(id).unwrap().document().text(), "x new_name\r\nend");
    send(&mut s, &mut ui, Typing::Undo);
    assert_eq!(ui.source_position().unwrap(), before);
    assert!(!s.tab(id).unwrap().is_dirty());
    send(&mut s, &mut ui, Typing::Redo);
    assert_eq!(ui.source_position().unwrap().selection(), 10..10);
    assert_eq!(s.file(id).unwrap().document().text(), "x new_name\r\nend");
    drop(s);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn pauses_survive_batching_and_branching_never_extends_an_old_run() {
    let (root, project, home) = workspace_fixture("typing-times");
    fs::write(project.join("a"), "").unwrap();
    let mut s = Session::new(&project, &home).unwrap();
    let id = s.open_tab("a").unwrap();
    let mut ui = view(&s);
    let mut q = TypingQueue::default();
    // The batch "bc" must join "a" on its first timestamp and "d" on
    // its last. The worker sees everything back to back.
    for batch in [
        &[("a", 0)][..],
        &[("b", 700), ("c", 1400)],
        &[("d", 2149), ("e", 2899), ("f", 2800)],
    ] {
        for &(letter, ms) in batch {
            q.push(Typing::Insert(letter.into()), Duration::from_millis(ms))
                .unwrap();
        }
        while let Some((key, time)) = q.front() {
            let req = ui.typing_request(key, time, &mut Ascii).unwrap();
            ui.set_source(s.apply_typing(req).unwrap().prepare().unwrap());
            q.pop();
        }
    }
    assert_eq!(s.file(id).unwrap().document().undo_depth(), 3);
    for expected in ["abcde", "abcd", ""] {
        send(&mut s, &mut ui, Typing::Undo);
        assert_eq!(s.file(id).unwrap().document().text(), expected);
    }
    send(&mut s, &mut ui, Typing::Redo);
    let insert = Typing::Insert("x".into());
    let req = ui
        .typing_request(&insert, Duration::from_millis(2200), &mut Ascii)
        .unwrap();
    ui.set_source(s.apply_typing(req).unwrap().prepare().unwrap());
    assert_eq!(s.file(id).unwrap().document().redo_depth(), 0);
    assert_eq!(s.file(id).unwrap().document().history_bytes, 5);
    send(&mut s, &mut ui, Typing::Undo);
    assert_eq!(s.file(id).unwrap().document().text(), "abcd");
    drop(s);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn save_tab_switch_and_non_keyboard_edits_split_runs_even_at_the_same_caret() {
    let (root, project, home) = workspace_fixture("typing-breaks");
    fs::write(project.join("a"), "").unwrap();
    fs::write(project.join("b"), "").unwrap();
    let mut s = Session::new(&project, &home).unwrap();
    let id = s.open_tab("a").unwrap();
    let type_key = |s: &mut Session, c: &str| {
        let mut ui = view(s);
        send(s, &mut ui, Typing::Insert(c.into()));
    };
    type_key(&mut s, "a");
    s.save(id).unwrap();
    type_key(&mut s, "b");
    s.open_tab("b").unwrap();
    type_key(&mut s, "q");
    s.select_tab(id).unwrap();
    type_key(&mut s, "c");
    // Paste and committed composition use ordinary, standalone edits.
    s.replace_selection(&s.tab(id).unwrap(), "paste").unwrap();
    type_key(&mut s, "d");
    s.replace_selection(&s.tab(id).unwrap(), "語").unwrap();
    type_key(&mut s, "e");
    for text in ["abcpasted語", "abcpasted", "abcpaste", "abc", "ab", "a", ""] {
        assert!(s.undo(id).unwrap());
        let doc = s.file(id).unwrap().document();
        assert_eq!(doc.text(), text);
        assert_eq!(doc.is_dirty(), text != "a");
    }
    drop(s);
    assert_eq!(fs::read(project.join("a")).unwrap(), b"a");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn extending_a_full_history_keeps_the_oldest_step_and_counts_the_new_bytes() {
    let (root, project, home) = workspace_fixture("typing-full");
    fs::write(project.join("a"), "").unwrap();
    let mut s = Session::new(&project, &home).unwrap();
    let id = s.open_tab("a").unwrap();
    for i in 0..crate::MAX_GROUPS - 1 {
        s.replace(id, i..i, "x").unwrap();
    }
    let mut ui = view(&s);
    for c in ["a", "b", "c"] {
        send(&mut s, &mut ui, Typing::Insert(c.into()));
    }
    let doc = s.file(id).unwrap().document();
    assert_eq!(doc.undo_depth(), crate::MAX_GROUPS);
    assert_eq!(doc.history_bytes, crate::MAX_GROUPS + 2);
    for _ in 0..crate::MAX_GROUPS {
        assert!(s.undo(id).unwrap());
    }
    assert_eq!(s.file(id).unwrap().document().text(), "");
    drop(s);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn accepted_agent_insertion_is_one_step_between_typing_runs() {
    use crate::agent::{Call, Limits, Part, Scripted, State};
    let (root, project, home) = workspace_fixture("typing-agent");
    fs::write(project.join("a"), "").unwrap();
    let mut s = Session::new(&project, &home).unwrap();
    let id = s.open_tab("a").unwrap();
    let mut ui = view(&s);
    for c in ["a", "b"] {
        send(&mut s, &mut ui, Typing::Insert(c.into()));
    }
    let stale = ui
        .typing_request(&Typing::Undo, Duration::ZERO, &mut Ascii)
        .unwrap();
    let tab = s.tab(id).unwrap();
    let call = Call {
        id: 1,
        document: id,
        revision: tab.revision(),
        range: 2..2,
        bytes: 1,
    };
    let provider = Scripted::new([
        Part::ProposeEdit(call),
        Part::Replacement("X".into()),
        Part::Complete,
        Part::Complete,
    ]);
    let review = s
        .start_review(&tab, "insert", provider, Limits::default())
        .unwrap();
    for _ in 0..8 {
        if s.review_panel(review).unwrap().state != State::Running {
            break;
        }
        s.advance_review(review).unwrap();
    }
    let panel = s.review_panel(review).unwrap();
    s.focus_review(panel.focus_target()).unwrap();
    s.accept_review(&s.tab(id).unwrap(), review, panel.diff.unwrap().id())
        .unwrap();
    assert!(matches!(s.apply_typing(stale), Err(FileError::StaleView)));
    let mut ui = view(&s);
    for c in ["c", "d"] {
        send(&mut s, &mut ui, Typing::Insert(c.into()));
    }
    assert_eq!(s.file(id).unwrap().document().text(), "abXcd");
    for text in ["abX", "ab", ""] {
        send(&mut s, &mut ui, Typing::Undo);
        assert_eq!(s.file(id).unwrap().document().text(), text);
    }
    for text in ["ab", "abX", "abXcd"] {
        send(&mut s, &mut ui, Typing::Redo);
        assert_eq!(s.file(id).unwrap().document().text(), text);
    }
    drop(s);
    fs::remove_dir_all(root).unwrap();
}
