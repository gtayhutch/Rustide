use super::{strip::send, *};
use rustide_editor::workbench::{FileControl, Input, Key, SourceNotice, Target, Workbench};
use rustide_editor::workspace::Session;

fn choose(ui: &mut Workbench<'_>, filter: &str, key: Key) {
    send(ui, Input::Key(Key::ShowPalette));
    for c in filter.chars() {
        send(ui, Input::Text(c));
    }
    assert_eq!(ui.frame().focus(), Some(Target::Command(key)));
    send(ui, Input::Key(Key::Enter));
}

fn apply(ui: &mut Workbench<'_>, s: &mut Session) -> Result<(), FileError> {
    let req = ui.take_tab_request().unwrap();
    assert!(ui.take_tab_request().is_none());
    let (result, input) = s.apply_source_request(req);
    ui.set_source(input.prepare().unwrap());
    result
}

#[test]
fn file_commands_preserve_save_conflicts_copy_confirmation_and_stale_tab_refusal() {
    let dir = Fixture::new();
    let file = dir.project.join("file");
    let copy = dir.project.join("file.copy");
    fs::write(dir.project.join("second"), "other").unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let second = s.open_tab("second").unwrap();
        let first = s.open_tab("file").unwrap();
        s.replace(first, 0..0, "new ").unwrap();
        let mut ui = Workbench::from_source(s.source_input().prepare().unwrap(), 920, 480).unwrap();
        choose(&mut ui, "file save", Key::Save);
        fs::write(&file, "external").unwrap();
        assert!(matches!(apply(&mut ui, s), Err(FileError::Conflict(_))));
        assert!(matches!(
            ui.source_notice(),
            Some(SourceNotice::Conflict { tab: 2, .. })
        ));
        choose(&mut ui, "disk", Key::Compare);
        apply(&mut ui, s).unwrap();
        assert!(ui.frame().labels().iter().any(|l| l.text == "external"));
        choose(&mut ui, "copy", Key::SaveCopy);
        apply(&mut ui, s).unwrap();
        assert_eq!(ui.frame().focus(), Some(Target::File(FileControl::Cancel)));
        assert!(!copy.exists());
        send(&mut ui, Input::Key(Key::Tab));
        send(&mut ui, Input::Key(Key::Enter));
        apply(&mut ui, s).unwrap();
        assert_eq!(fs::read(copy).unwrap(), b"new base");
        assert_eq!(fs::read(file).unwrap(), b"external");
        choose(&mut ui, "save", Key::Save);
        s.select_tab(second).unwrap();
        s.select_tab(first).unwrap();
        assert!(matches!(apply(&mut ui, s), Err(FileError::StaleView)));
        choose(&mut ui, "next tab", Key::NextTab);
        apply(&mut ui, s).unwrap();
        assert_eq!(s.active_tab(), Some(second));
        for id in [first, second] {
            s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
                .unwrap();
        }
    });
    worker.shutdown().unwrap();
}

#[test]
fn editor_choices_and_shortcuts_use_the_same_versioned_controls() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        s.replace(id, 0..0, "new ").unwrap();
        let mut ui = Workbench::from_source(s.source_input().prepare().unwrap(), 480, 320).unwrap();
        choose(&mut ui, "undo edit", Key::Undo);
        apply(&mut ui, s).unwrap();
        assert_eq!(s.file(id).unwrap().document().text(), "base");
        send(&mut ui, Input::Key(Key::ShowPalette));
        for c in "undo".chars() {
            send(&mut ui, Input::Text(c));
        }
        assert!(
            ui.frame()
                .labels()
                .iter()
                .any(|l| l.text == "There is nothing to undo.")
        );
        send(&mut ui, Input::Key(Key::Enter));
        assert!(ui.take_tab_request().is_none());
        send(&mut ui, Input::Key(Key::Escape));
        send(&mut ui, Input::Key(Key::Redo));
        apply(&mut ui, s).unwrap();
        assert_eq!(s.file(id).unwrap().document().text(), "new base");
        choose(&mut ui, "select all", Key::SelectAll);
        apply(&mut ui, s).unwrap();
        assert_eq!(ui.source_position().unwrap().selection(), 0..8);
        choose(&mut ui, "undo", Key::Undo);
        s.replace(id, 0..8, "intervening").unwrap();
        assert!(matches!(apply(&mut ui, s), Err(FileError::StaleView)));
        assert_eq!(s.file(id).unwrap().document().text(), "intervening");
        choose(&mut ui, "save", Key::Save);
        apply(&mut ui, s).unwrap();
        assert_eq!(ui.source_notice(), Some(SourceNotice::Saved));
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"intervening");
}
