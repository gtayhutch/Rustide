use super::{FileError, RecoveryWorker, Session, workspace_fixture};
use crate::workbench::{CaretStop, SourceMetrics, SourceRow, Typing, TypingQueue, Workbench};
use crate::workspace::{
    CloseChoice,
    recovery::probe::{TIMEOUT, arm_slow_write},
};
use std::{fs, ops::Range, sync::mpsc::sync_channel};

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
        ui.typing_request(&insert, &mut Ascii),
        Err(Error::SourceLimit)
    ));
    ui.invalidate_surface();
    assert!(matches!(
        ui.typing_request(&insert, &mut Ascii),
        Err(Error::Unpresented)
    ));
    ui.set_active(false);
    assert!(matches!(
        ui.typing_request(&insert, &mut Ascii),
        Err(Error::Inactive)
    ));
    assert_eq!(s.file(id).unwrap().document().text(), original);
    assert_eq!(s.tab(id).unwrap().view().cursor, 0);
    assert!(!s.tab(id).unwrap().is_dirty());
    let mut queue = TypingQueue::default();
    assert!(queue.push(Typing::Insert("x".repeat(257))).is_err());
    assert!(queue.push(Typing::Insert("\r".into())).is_err());
    for _ in 0..8192 {
        queue.push(Typing::Newline).unwrap();
    }
    assert!(queue.push(Typing::Tab).is_err());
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
        ui.typing_request(&Typing::Insert("X".into()), &mut Ascii)
            .unwrap()
    };
    let stale = build();
    s.apply_typing(build()).unwrap();
    assert!(matches!(s.apply_typing(stale), Err(FileError::StaleView)));
    assert_eq!(s.file(id).unwrap().document().text(), "Xbase");
    let fresh = view(&s)
        .typing_request(&Typing::Insert("Y".into()), &mut Ascii)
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
            .push(if c == '\n' {
                Typing::Newline
            } else {
                Typing::Insert(c.to_string())
            })
            .unwrap();
    }
    let first = ui
        .typing_request(input.front().unwrap(), &mut Ascii)
        .unwrap();
    assert!(matches!(
        worker.submit(move |s| s.apply_typing(first)),
        Err(FileError::QueueFull)
    ));
    resume.send(()).unwrap();
    for reply in fillers {
        reply.recv_timeout(TIMEOUT).unwrap();
    }
    let mut batches = 0;
    while let Some(key) = input.front() {
        let req = ui.typing_request(key, &mut Ascii).unwrap();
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
