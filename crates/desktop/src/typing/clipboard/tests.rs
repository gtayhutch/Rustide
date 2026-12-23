use super::*;
use crate::typing::{Host, Profile, Text, Workbench, worker};
use rustide_editor::{
    workbench::{CaretCommand, ClipboardCommand::*},
    workspace::{CloseChoice, RecoveryWorker},
};
use std::{cell::RefCell, fs, sync::mpsc, time::Duration};

#[derive(Default)]
struct Fake {
    contents: RefCell<Vec<u8>>,
    calls: RefCell<Vec<&'static str>>,
    fail: Option<&'static str>,
}

impl Fake {
    fn step(&self, action: &'static str) -> Result<()> {
        self.calls.borrow_mut().push(action);
        if self.fail == Some(action) {
            Err(FAILED)
        } else {
            Ok(())
        }
    }
}

impl Clipboard for Fake {
    fn open(&self) -> Result<()> {
        self.step("open")
    }
    fn empty(&self) -> Result<()> {
        self.step("empty")?;
        self.contents.borrow_mut().clear();
        Ok(())
    }
    fn write(&self, bytes: &[u8]) -> Result<()> {
        self.step("write")?;
        self.contents.borrow_mut().extend_from_slice(bytes);
        Ok(())
    }
    fn read(&self, bytes: &mut [u8]) -> Result<usize> {
        self.step("read")?;
        assert_eq!(bytes.len(), CAPACITY);
        let data = self.contents.borrow();
        let n = data.len().min(bytes.len());
        bytes[..n].copy_from_slice(&data[..n]);
        Ok(n)
    }
    fn close(&self) -> Result<()> {
        self.step("close")
    }
}

#[test]
fn only_paste_reads_and_every_successful_open_is_closed() {
    let fake = Fake::default();
    assert!(transfer(&fake, Some("text\0tail")).is_err());
    assert!(transfer(&fake, Some(&"\n".repeat(LIMIT))).is_err());
    assert!(fake.calls.borrow().is_empty());
    assert!(matches!(
        transfer(&fake, Some("A\rB\nC\r\n日本👋")),
        Ok(None)
    ));
    assert_eq!(*fake.calls.borrow(), ["open", "empty", "write", "close"]);
    fake.calls.borrow_mut().clear();
    assert!(matches!(transfer(&fake, None), Ok(Some(s)) if s=="A\r\nB\r\nC\r\n日本👋"));
    assert_eq!(*fake.calls.borrow(), ["open", "read", "close"]);
    for (step, expected) in [
        ("open", &["open"][..]),
        ("empty", &["open", "empty", "close"]),
        ("write", &["open", "empty", "write", "close"]),
        ("read", &["open", "read", "close"]),
        ("close", &["open", "empty", "write", "close"]),
    ] {
        let fake = Fake {
            fail: Some(step),
            ..Fake::default()
        };
        assert!(transfer(&fake, (step != "read").then_some("ab")).is_err());
        assert_eq!(*fake.calls.borrow(), expected);
    }
}

#[test]
fn bounded_utf16_requires_a_terminator_and_rejects_bad_surrogates_and_expansion() {
    for bytes in [
        vec![],
        vec![0, 0],
        vec![65, 0],
        vec![65, 0, 0],
        vec![0, 216, 0, 0],
        vec![0, 220, 0, 0],
    ] {
        let fake = Fake {
            contents: RefCell::new(bytes),
            ..Fake::default()
        };
        assert!(matches!(
            transfer(&fake, None),
            Err(TypingStatus::ClipboardFailed)
        ));
    }
    // Padding beyond the text terminator is not part of the text.
    assert!(matches!(decode(&[65,0,0,0,0,216,1]), Ok(s) if s=="A"));
    let fake = Fake::default();
    let exact = "a".repeat(LIMIT);
    assert!(transfer(&fake, Some(&exact)).is_ok());
    assert!(matches!(transfer(&fake,None), Ok(Some(s)) if s==exact));
    *fake.contents.borrow_mut() = [65, 0].repeat(LIMIT + 1);
    fake.contents.borrow_mut().extend([0, 0]);
    assert!(matches!(
        transfer(&fake, None),
        Err(TypingStatus::ClipboardLimit)
    ));
    *fake.contents.borrow_mut() = [0xe5, 0x65].repeat(LIMIT / 3 + 1);
    fake.contents.borrow_mut().extend([0, 0]);
    assert!(matches!(
        transfer(&fake, None),
        Err(TypingStatus::ClipboardLimit)
    ));
}

#[test]
fn failed_or_cancelled_cut_never_deletes_and_only_successful_paste_reaches_worker() {
    let files = worker::PracticeFiles::create(Profile::Practice).unwrap();
    let project = files.0.join("project");
    let line = "日本👋";
    fs::write(project.join("practice.txt"), format!("{line}\r\nend")).unwrap();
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
    let (tx, rx) = mpsc::sync_channel(1);
    let mut host = Host::new(Profile::Practice, tx, None);
    let mut text = Text::load().unwrap();
    ui.navigate_source(CaretCommand::End, true, &mut text)
        .unwrap();
    let position = ui.source_position().unwrap();
    for fail in ["open", "empty", "write", "close", "cancel"] {
        let fake = Fake {
            fail: Some(fail),
            ..Fake::default()
        };
        let (target, data) = ui.begin_clipboard(Cut, &mut text).unwrap();
        assert_eq!(data.as_deref(), Some(line));
        host.clipboard = Some(target);
        host.busy = true;
        let result = transfer(&fake, data.as_deref());
        if fail == "cancel" {
            assert!(result.is_ok());
            host.queue
                .push(Typing::Clipboard(Paste), Duration::ZERO)
                .unwrap();
            host.cancel_clipboard(&mut ui);
            assert!(!host.waiting());
            // A late reply cannot acknowledge a different request in flight.
            host.busy = true;
        }
        host.receive(Reply::Clipboard(result), &mut ui, &mut text)
            .unwrap();
        assert_eq!(host.busy, fail == "cancel");
        assert!(rx.try_recv().is_err());
        assert_eq!(ui.source_position().unwrap(), position);
        assert!(ui.accepts_composition());
    }
    let fake = Fake::default();
    for (cmd, expected) in [(Cut, ""), (Paste, line)] {
        let (target, data) = ui.begin_clipboard(cmd, &mut text).unwrap();
        host.clipboard = Some(target);
        host.busy = true;
        let result = transfer(&fake, data.as_deref());
        host.receive(Reply::Clipboard(result), &mut ui, &mut text)
            .unwrap();
        let crate::typing::Request::Type(req) = rx.try_recv().unwrap() else {
            panic!("expected typing")
        };
        assert!(rx.try_recv().is_err());
        let page = worker::resolve(&worker, &req, false).ok().unwrap();
        host.receive(Reply::Page(Box::new(page)), &mut ui, &mut text)
            .unwrap();
        assert_eq!(ui.source_row(0).unwrap().text, Some(expected));
    }
    let (target, _) = ui.begin_clipboard(Paste, &mut text).unwrap();
    host.clipboard = Some(target);
    host.busy = true;
    assert!(host.begin_close(&mut ui));
    host.receive(Reply::Clipboard(transfer(&fake, None)), &mut ui, &mut text)
        .unwrap();
    assert!(rx.try_recv().is_err());
    worker
        .submit(move |s| {
            s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
                .unwrap()
        })
        .unwrap()
        .recv()
        .unwrap();
    worker.shutdown().unwrap();
}
