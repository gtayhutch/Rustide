use super::*;
use rustide_editor::workbench::{Error, Input, Key, TabDecision, Target, Workbench};
use rustide_editor::workspace::Session;

pub(super) fn send(ui: &mut Workbench<'_>, input: Input) {
    let pending = ui.capture(input).unwrap();
    assert!(ui.dispatch(pending).unwrap().is_none());
}

fn apply(ui: &mut Workbench<'_>, s: &mut Session) -> Result<(), FileError> {
    let request = ui.take_tab_request().unwrap();
    assert!(ui.take_tab_request().is_none());
    assert!(matches!(
        ui.capture(Input::Key(Key::CloseTab)),
        Err(Error::Inactive)
    ));
    let result = s.apply_tab_request(request);
    ui.set_tabs(s.tab_strip());
    result
}

#[test]
fn keyboard_wraps_and_closes_only_the_confirmed_document() {
    let dir = Fixture::new();
    fs::write(dir.project.join("second"), "two").unwrap();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let first = s.open_tab("file").unwrap();
        s.replace_selection(&s.tab(first).unwrap(), "edit ")
            .unwrap();
        let second = s.open_tab("second").unwrap();
        let mut ui = Workbench::from_tabs(s.tab_strip(), 480, 320).unwrap();
        send(&mut ui, Input::Key(Key::NextTab));
        apply(&mut ui, s).unwrap();
        assert_eq!(s.active_tab(), Some(first));
        assert_eq!(s.tab(first).unwrap().view().cursor, 5);
        send(&mut ui, Input::Key(Key::PreviousTab));
        apply(&mut ui, s).unwrap();
        assert_eq!(s.active_tab(), Some(second));
        send(&mut ui, Input::Activate(Target::CloseTab(0)));
        send(
            &mut ui,
            Input::Activate(Target::Decision(TabDecision::Save)),
        );
        apply(&mut ui, s).unwrap();
        assert_eq!(s.active_tab(), Some(second));
        assert_eq!(s.tabs().count(), 1);
        send(&mut ui, Input::Key(Key::CloseTab));
        apply(&mut ui, s).unwrap();
        assert_eq!(s.active_tab(), None);
        assert_eq!(
            ui.frame().focus(),
            Some(Target::Recovery(
                rustide_editor::workbench::RecoveryControl::Open
            ))
        );
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"edit base");
}

#[test]
fn conflict_keeps_the_live_tab_and_older_recovery_needs_an_explicit_choice() {
    let dir = Fixture::new();
    let path = dir.project.join("file");
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let id = s.open_tab("file").unwrap();
        s.replace(id, 0..0, "local ").unwrap();
        let mut ui = Workbench::from_tabs(s.tab_strip(), 480, 320).unwrap();
        send(&mut ui, Input::Key(Key::CloseTab));
        send(&mut ui, Input::Key(Key::Tab));
        fs::write(&path, "external").unwrap();
        send(&mut ui, Input::Key(Key::Enter));
        assert!(matches!(apply(&mut ui, s), Err(FileError::Conflict(_))));
        assert!(s.tab(id).unwrap().is_dirty());
        assert!(ui.frame().items()[0].name.contains("unsaved"));
        assert_eq!(s.file(id).unwrap().document().text(), "local base");
        send(&mut ui, Input::Key(Key::CloseTab));
        send(
            &mut ui,
            Input::Activate(Target::Decision(TabDecision::KeepRecovery)),
        );
        apply(&mut ui, s).unwrap();
        assert_eq!(s.active_tab(), None);
        assert_eq!(s.inspect(0).unwrap().unwrap().text(), "local base");
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"external");
}

#[test]
fn saved_tab_with_older_recovery_cannot_be_mistaken_for_a_plain_close() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        s.replace(id, 0..0, "draft ").unwrap();
        s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery)
            .unwrap();
        let recovery = s.inspect(0).unwrap().unwrap();
        let id = s.restore(&recovery, "file").unwrap();
        assert!(s.undo(id).unwrap());
        let mut ui = Workbench::from_tabs(s.tab_strip(), 480, 320).unwrap();
        assert!(!ui.frame().items()[0].name.contains("unsaved"));
        send(&mut ui, Input::Key(Key::CloseTab));
        assert!(matches!(
            ui.capture(Input::Activate(Target::Decision(TabDecision::Save))),
            Err(Error::Hidden)
        ));
        send(&mut ui, Input::Key(Key::Enter));
        assert!(ui.take_tab_request().is_none());
        assert!(s.inspect(0).unwrap().is_some());
        send(&mut ui, Input::Key(Key::CloseTab));
        send(&mut ui, Input::Key(Key::Up));
        send(&mut ui, Input::Key(Key::Enter));
        apply(&mut ui, s).unwrap();
        assert!(s.inspect(0).unwrap().is_none());
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"base");
}

#[test]
fn stale_and_unbound_commands_cannot_close_reopened_files_or_discard_new_edits() {
    use rustide_editor::workbench::TabStrip;
    let dir = Fixture::new();
    fs::write(dir.project.join("two"), "two").unwrap();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let first = s.open_tab("file").unwrap();
        let second = s.open_tab("two").unwrap();
        let mut ui = Workbench::from_tabs(
            TabStrip::preview(&[("file", false), ("two", false)], 1).unwrap(),
            480,
            320,
        )
        .unwrap();
        send(&mut ui, Input::Key(Key::CloseTab));
        assert!(matches!(apply(&mut ui, s), Err(FileError::StaleView)));
        send(&mut ui, Input::Activate(Target::CloseTab(0)));
        s.select_tab(first).unwrap();
        s.select_tab(second).unwrap();
        assert!(matches!(apply(&mut ui, s), Err(FileError::StaleView)));
        send(&mut ui, Input::Activate(Target::CloseTab(0)));
        assert!(matches!(s.close_tab(first), Ok(TabClose::Closed)));
        assert!(matches!(apply(&mut ui, s), Err(FileError::StaleView)));
        send(&mut ui, Input::Key(Key::CloseTab));
        assert!(matches!(s.close_tab(second), Ok(TabClose::Closed)));
        let reopened = s.open_tab("two").unwrap();
        assert_ne!(reopened, second);
        assert!(matches!(apply(&mut ui, s), Err(FileError::StaleView)));
        s.replace(reopened, 0..0, "draft ").unwrap();
        ui.set_tabs(s.tab_strip());
        send(&mut ui, Input::Key(Key::CloseTab));
        s.replace(reopened, 0..0, "new ").unwrap();
        send(
            &mut ui,
            Input::Activate(Target::Decision(TabDecision::Discard)),
        );
        assert!(matches!(apply(&mut ui, s), Err(FileError::StaleView)));
        assert_eq!(s.file(reopened).unwrap().document().text(), "new draft two");
        send(&mut ui, Input::Key(Key::CloseTab));
        send(
            &mut ui,
            Input::Activate(Target::Decision(TabDecision::Discard)),
        );
        apply(&mut ui, s).unwrap();
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("two")).unwrap(), b"two");
}

#[test]
fn a_tab_switch_retires_the_diagram_and_captured_source_actions() {
    let dir = Fixture::new();
    fs::write(
        dir.project.join("compose.yaml"),
        "services:\n  web:\n    image: local\n",
    )
    .unwrap();
    let mut worker = dir.worker();
    let request = run(&worker, |s| {
        s.open_tab("file").unwrap();
        let id = s.open_tab("compose.yaml").unwrap();
        s.request_diagram(&s.tab(id).unwrap()).unwrap()
    });
    let result = request.analyze();
    let (diagram, strip) = run(&worker, move |s| {
        s.publish_diagram(result).unwrap();
        let plan = s.plan().unwrap();
        let view = s
            .diagram_view(&s.tab(s.active_tab().unwrap()).unwrap(), &plan)
            .unwrap();
        (view, s.tab_strip())
    });
    let mut ui = Workbench::from_diagram(&diagram, 980, 500).unwrap();
    ui.set_tabs(strip);
    let pending = ui.capture(Input::Activate(Target::Declaration)).unwrap();
    send(&mut ui, Input::Key(Key::NextTab));
    let request = ui.take_tab_request().unwrap();
    ui.set_tabs(run(&worker, move |s| {
        s.apply_tab_request(request).unwrap();
        s.tab_strip()
    }));
    assert!(matches!(ui.dispatch(pending), Err(Error::Stale)));
    assert!(matches!(
        ui.capture(Input::Activate(Target::Declaration)),
        Err(Error::Hidden)
    ));
    assert_eq!(ui.frame().focus(), Some(Target::Tab(0)));
    run(&worker, |s| {
        while let Some(id) = s.active_tab() {
            assert!(matches!(s.close_tab(id), Ok(TabClose::Closed)));
        }
    });
    worker.shutdown().unwrap();
}
