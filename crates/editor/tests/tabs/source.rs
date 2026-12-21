use super::strip::send;
use super::*;
use rustide_editor::workbench::{Input, Key, TabDecision, Target, Workbench};
use rustide_editor::workspace::Session;

fn apply(ui: &mut Workbench<'_>, s: &mut Session) -> Result<(), FileError> {
    let (result, updated) = s.apply_source_request(ui.take_tab_request().unwrap());
    ui.set_source(updated.prepare().unwrap());
    result
}

#[test]
fn save_conflict_leaves_unsaved_bytes_and_shows_only_a_safe_explanation() {
    let dir = Fixture::new();
    let path = dir.project.join("file");
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let id = s.open_tab("file").unwrap();
        s.replace(id, 0..0, "local ").unwrap();
        let mut ui = Workbench::from_source(s.source_input().prepare().unwrap(), 480, 320).unwrap();
        fs::write(&path, "external private text").unwrap();
        send(&mut ui, Input::Key(Key::Home));
        let before = ui.source_position();
        send(&mut ui, Input::Key(Key::Save));
        assert!(matches!(apply(&mut ui, s), Err(FileError::Conflict(_))));
        assert_eq!(ui.source_position(), before);
        assert!(
            ui.frame()
                .labels()
                .iter()
                .any(|l| l.text.contains("Save conflict"))
        );
        assert!(
            !ui.frame()
                .labels()
                .iter()
                .any(|l| l.text.contains("external private"))
        );
        assert_eq!(s.file(id).unwrap().document().text(), "local base");
        assert!(s.tab(id).unwrap().is_dirty());
        assert_eq!(fs::read(&path).unwrap(), b"external private text");
        send(&mut ui, Input::Key(Key::CloseTab));
        send(
            &mut ui,
            Input::Activate(Target::Decision(TabDecision::Discard)),
        );
        apply(&mut ui, s).unwrap();
        assert!(ui.source_position().is_none());
    });
    worker.shutdown().unwrap();
}

#[test]
fn diagram_reveal_selects_exact_unsaved_reference_then_enter_checks_disk_before_moving() {
    let dir = Fixture::new();
    let path = dir.project.join("compose.yaml");
    let text = "\u{feff}# saved\r\nservices:\r\n  web:\r\n    depends_on:\r\n      db:\r\n        condition: service_started\r\n  db:\r\n    image: local\r\n";
    fs::write(&path, text).unwrap();
    let mut worker = dir.worker();
    let request = run(&worker, |s| {
        let id = s.open_tab("compose.yaml").unwrap();
        s.replace(id, 3..3, &"# 会社 🧭\r\n".repeat(20)).unwrap();
        s.request_diagram(&s.tab(id).unwrap()).unwrap()
    });
    let result = request.analyze();
    let diagram = run(&worker, move |s| {
        s.publish_diagram(result).unwrap();
        let plan = s.plan().unwrap();
        s.diagram_view(&s.tab(s.active_tab().unwrap()).unwrap(), &plan)
            .unwrap()
    });
    let diagram = std::sync::Arc::new(diagram);
    let mut ui = Workbench::from_diagram(&diagram, 960, 460).unwrap();
    let event = ui.capture(Input::Activate(Target::Dependency(0))).unwrap();
    let jump = ui.dispatch(event).unwrap().unwrap();
    let exact = jump.evidence().range();
    let row = jump.evidence().line() - 1;
    let original = diagram.clone();
    let input = run(&worker, move |s| s.reveal_source(&original, jump).unwrap());
    ui.set_source(input.prepare().unwrap());
    assert_eq!(ui.source_position().unwrap().selection(), exact);
    assert!(ui.source_lines().unwrap().contains(&row));
    assert!(ui.frame().labels().iter().any(|l| l.text == "db"));
    send(&mut ui, Input::Key(Key::Down));
    let pos = ui.source_position().unwrap();
    send(&mut ui, Input::Key(Key::Enter));
    let request = ui.take_tab_request().unwrap();
    let input = run(&worker, move |s| {
        let id = s.active_tab().unwrap();
        let before = s.tab(id).unwrap().view();
        assert_eq!(before.anchor..before.cursor, exact);
        assert_eq!(&s.file(id).unwrap().document().text()[exact], "db");
        let (result, update) = s.apply_source_request(request);
        result.unwrap();
        assert_eq!(s.tab(id).unwrap().view().cursor, pos.cursor);
        assert_eq!(s.tab(id).unwrap().view().anchor, pos.anchor);
        update
    });
    ui.set_source(input.prepare().unwrap());
    send(&mut ui, Input::Key(Key::Home));
    send(&mut ui, Input::Key(Key::Enter));
    let request = ui.take_tab_request().unwrap();
    fs::write(path, "changed outside").unwrap();
    let input = run(&worker, move |s| {
        let id = s.active_tab().unwrap();
        let (result, update) = s.apply_source_request(request);
        assert!(matches!(result, Err(FileError::Conflict(_))));
        assert_eq!(s.tab(id).unwrap().view().cursor, pos.cursor);
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
        update
    });
    ui.set_source(input.prepare().unwrap());
    assert_eq!(
        ui.source_notice(),
        Some(rustide_editor::workbench::SourceNotice::NavigationFailed)
    );
    assert_eq!(ui.source_position().unwrap().cursor, pos.cursor);
    worker.shutdown().unwrap();
}

#[test]
fn switching_keeps_each_view_and_a_stale_save_cannot_publish_new_text() {
    let dir = Fixture::new();
    let lines = "abcde\r\n".repeat(70);
    fs::write(dir.project.join("second"), &lines).unwrap();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let first = s.open_tab("file").unwrap();
        let second = s.open_tab("second").unwrap();
        let mut ui = Workbench::from_source(s.source_input().prepare().unwrap(), 480, 320).unwrap();
        send(
            &mut ui,
            Input::Scroll {
                x: 120,
                y: 150,
                rows: 18,
            },
        );
        send(&mut ui, Input::Key(Key::NextTab));
        apply(&mut ui, s).unwrap();
        assert_eq!(s.active_tab(), Some(first));
        let saved = s.tab(second).unwrap().view();
        assert_eq!(saved.top_byte, 7 * 18);
        assert_eq!(saved.cursor, 0);
        send(&mut ui, Input::Key(Key::PreviousTab));
        apply(&mut ui, s).unwrap();
        assert_eq!(ui.source_lines().unwrap().start, 18);
        s.replace(second, 0..0, "one ").unwrap();
        ui.set_source(s.source_input().prepare().unwrap());
        send(&mut ui, Input::Activate(Target::Save));
        s.replace(second, 0..0, "two ").unwrap();
        assert!(matches!(apply(&mut ui, s), Err(FileError::StaleView)));
        assert_eq!(
            ui.source_notice(),
            Some(rustide_editor::workbench::SourceNotice::Stale)
        );
        assert!(s.tab(second).unwrap().is_dirty());
        send(&mut ui, Input::Key(Key::Save));
        apply(&mut ui, s).unwrap();
        assert_eq!(
            ui.source_notice(),
            Some(rustide_editor::workbench::SourceNotice::Saved)
        );
        assert!(!s.tab(second).unwrap().is_dirty());
        assert!(ui.capture(Input::Activate(Target::Save)).is_err());
        for id in [second, first] {
            assert!(matches!(s.close_tab(id), Ok(TabClose::Closed)));
        }
    });
    worker.shutdown().unwrap();
    assert_eq!(
        fs::read_to_string(dir.project.join("second")).unwrap(),
        format!("two one {lines}")
    );
}

#[test]
fn a_failed_background_save_identifies_the_right_tab_and_never_overwrites_a_missing_file() {
    let dir = Fixture::new();
    let file = dir.project.join("file");
    fs::write(dir.project.join("second"), "active").unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let first = s.open_tab("file").unwrap();
        s.replace(first, 0..0, "dirty ").unwrap();
        let active = s.open_tab("second").unwrap();
        let mut ui = Workbench::from_source(s.source_input().prepare().unwrap(), 480, 320).unwrap();
        send(&mut ui, Input::Activate(Target::CloseTab(0)));
        fs::remove_file(&file).unwrap();
        send(
            &mut ui,
            Input::Activate(Target::Decision(TabDecision::Save)),
        );
        assert!(matches!(apply(&mut ui, s), Err(FileError::Conflict(_))));
        assert_eq!(
            ui.source_notice(),
            Some(rustide_editor::workbench::SourceNotice::Conflict {
                tab: 1,
                missing: true
            })
        );
        assert_eq!(s.active_tab(), Some(active));
        assert!(s.tab(first).unwrap().is_dirty());
        assert!(!file.exists());
        send(&mut ui, Input::Key(Key::Escape));
        assert_eq!(ui.source_notice(), None);
        assert!(ui.take_tab_request().is_none());
        s.close(s.request_close(first).unwrap(), CloseChoice::Discard)
            .unwrap();
        assert!(matches!(s.close_tab(active), Ok(TabClose::Closed)));
    });
    worker.shutdown().unwrap();
}
