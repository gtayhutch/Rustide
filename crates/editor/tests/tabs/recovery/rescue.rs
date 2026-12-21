use super::*;
use rustide_editor::workbench::{SourceInput, TabAction};

fn enter_name(ui: &mut Workbench<'_>, name: &str) {
    send(ui, Input::Activate(Target::Recovery(Choose(Rescue))));
    assert_eq!(ui.frame().focus(), Some(Target::Recovery(Path)));
    for c in name.chars() {
        send(ui, Input::Text(c));
    }
    assert!(
        ui.capture(Input::Activate(Target::Recovery(Confirm)))
            .is_err()
    );
    send(ui, Input::Activate(Target::Recovery(ReviewPath)));
}

fn confirm(ui: &mut Workbench<'_>) {
    assert_eq!(ui.frame().focus(), Some(Target::Recovery(Cancel)));
    send(ui, Input::Activate(Target::Recovery(Confirm)));
}

#[test]
fn rescue_after_changed_or_missing_original_keeps_exact_bytes_draft_and_editor() {
    for missing in [false, true] {
        let dir = Fixture::new();
        let project = dir.project.clone();
        fs::create_dir(project.join("copies")).unwrap();
        fs::write(project.join("other"), "open").unwrap();
        let mut worker = dir.worker();
        run(&worker, move |s| {
            let first = s.open_tab("file").unwrap();
            let bytes = "\u{feff}🐋\r\nkeep\n";
            s.replace(first, 0..4, bytes).unwrap();
            s.close(s.request_close(first).unwrap(), CloseChoice::KeepRecovery)
                .unwrap();
            let id = s.open_tab("other").unwrap();
            s.replace(id, 0..0, "still ").unwrap();
            let tab = s.tab(id).unwrap();
            let original = project.join("file");
            if missing {
                fs::remove_file(&original).unwrap();
            } else {
                fs::write(&original, b"external").unwrap();
            }
            let mut ui =
                Workbench::from_source(s.recovery_input().prepare().unwrap(), 480, 320).unwrap();
            restore(&mut ui);
            assert!(apply(&mut ui, s).is_err());
            let dest = project.join("copies/saved.txt");
            enter_name(&mut ui, "copies/saved.txt");
            apply(&mut ui, s).unwrap();
            assert!(!dest.exists());
            assert!(
                ui.frame()
                    .labels()
                    .iter()
                    .any(|l| l.text.replace('\\', "/") == "copies/saved.txt")
            );
            confirm(&mut ui);
            assert!(!dest.exists());
            apply(&mut ui, s).unwrap();
            assert_eq!(fs::read(dest).unwrap(), bytes.as_bytes());
            if missing {
                assert!(!original.exists());
            } else {
                assert_eq!(fs::read(original).unwrap(), b"external");
            }
            assert_eq!(s.inspect(0).unwrap().unwrap().text(), bytes);
            assert_eq!(s.active_tab(), Some(id));
            assert_eq!(s.tab(id).unwrap().revision(), tab.revision());
            assert_eq!(s.tab(id).unwrap().view(), tab.view());
            assert_eq!(s.file(id).unwrap().document().text(), "still open");
            assert!(s.tab(id).unwrap().is_dirty());
            assert_eq!(s.tabs().count(), 1);
            s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
                .unwrap();
        });
        worker.shutdown().unwrap();
    }
}

#[test]
fn an_occupied_name_or_a_changed_draft_cannot_be_retargeted() {
    let dir = Fixture::new();
    let project = dir.project.clone();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        draft(s);
        let mut ui =
            Workbench::from_source(s.recovery_input().prepare().unwrap(), 640, 420).unwrap();
        enter_name(&mut ui, "saved.txt");
        apply(&mut ui, s).unwrap();
        fs::write(project.join("saved.txt"), b"raced").unwrap();
        confirm(&mut ui);
        assert!(matches!(
            apply(&mut ui, s),
            Err(FileError::DestinationExists)
        ));
        assert_eq!(fs::read(project.join("saved.txt")).unwrap(), b"raced");
        assert_eq!(fs::read_dir(&project).unwrap().count(), 2);
        enter_name(&mut ui, "another");
        apply(&mut ui, s).unwrap();
        let preview = s.inspect(0).unwrap().unwrap();
        s.discard(&preview).unwrap();
        confirm(&mut ui);
        assert!(matches!(apply(&mut ui, s), Err(FileError::StaleRecovery)));
        assert!(!project.join("another").exists());
    });
    worker.shutdown().unwrap();
}

#[test]
fn missing_original_aliases_and_ambiguous_or_escaping_destinations_are_refused() {
    let dir = Fixture::new();
    let project = dir.project.clone();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        draft(s);
        fs::remove_file(project.join("file")).unwrap();
        let mut ui =
            Workbench::from_source(s.recovery_input().prepare().unwrap(), 480, 320).unwrap();
        for path in [
            "file",
            "FiLe",
            "./file",
            "../escape",
            "/escape",
            "missing/child",
            "folder/",
            "a//b",
            "./other",
        ] {
            enter_name(&mut ui, path);
            let request = ui.take_tab_request().unwrap();
            assert_eq!(request.action(), TabAction::PrepareRescue);
            let (result, next) = s.apply_source_request(request);
            assert!(result.is_err());
            ui.set_source(next.prepare().unwrap());
            assert!(
                ui.capture(Input::Activate(Target::Recovery(Confirm)))
                    .is_err()
            );
            ui.set_source(s.recovery_input().prepare().unwrap());
        }
        let page = SourceInput::rescue_preview("fake")
            .unwrap()
            .prepare()
            .unwrap();
        ui.set_source(page);
        confirm(&mut ui);
        assert!(matches!(apply(&mut ui, s), Err(FileError::StaleView)));
        assert_eq!(fs::read_dir(&project).unwrap().count(), 0);
        assert!(s.inspect(0).unwrap().is_some());
    });
    worker.shutdown().unwrap();
}

#[test]
fn replacing_the_folder_or_editing_while_reviewing_stops_creation() {
    let dir = Fixture::new();
    let folder = dir.project.join("copies");
    let moved = dir.project.join("moved");
    fs::create_dir(&folder).unwrap();
    fs::write(dir.project.join("active"), "text").unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        draft(s);
        let id = s.open_tab("active").unwrap();
        for swap in [true, false] {
            let mut ui =
                Workbench::from_source(s.recovery_input().prepare().unwrap(), 480, 320).unwrap();
            enter_name(&mut ui, "copies/keep.txt");
            apply(&mut ui, s).unwrap();
            confirm(&mut ui);
            if swap {
                fs::rename(&folder, &moved).unwrap();
                fs::create_dir(&folder).unwrap();
            } else {
                s.replace(id, 0..0, "edit").unwrap();
            }
            assert!(apply(&mut ui, s).is_err());
            assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
            assert_eq!(fs::read_dir(&moved).unwrap().count(), 0);
            assert_eq!(s.inspect(0).unwrap().unwrap().text(), "new 🦀\r\nbase");
        }
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();
}

#[test]
fn a_retry_preserves_selection_and_cancellation_never_creates_the_checked_name() {
    let dir = Fixture::new();
    let second = dir.project.join("second");
    let saved = dir.project.join("second.txt");
    fs::write(&second, b"other").unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        draft(s);
        let id = s.open_tab("second").unwrap();
        s.replace(id, 0..0, "local ").unwrap();
        s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery)
            .unwrap();
        fs::remove_file(&second).unwrap();
        let mut ui =
            Workbench::from_source(s.recovery_input().prepare().unwrap(), 480, 320).unwrap();
        send(&mut ui, Input::Key(Key::Down));
        send(&mut ui, Input::Activate(Target::Recovery(Choose(Restore))));
        for c in "second".chars() {
            send(&mut ui, Input::Text(c));
        }
        send(&mut ui, Input::Activate(Target::Recovery(Confirm)));
        assert!(apply(&mut ui, s).is_err());
        assert_eq!(ui.frame().focus(), Some(Target::Recovery(Row(1))));
        enter_name(&mut ui, "second");
        assert!(matches!(
            apply(&mut ui, s),
            Err(FileError::DestinationExists)
        ));
        assert_eq!(ui.frame().focus(), Some(Target::Recovery(Path)));
        for c in ".txt".chars() {
            send(&mut ui, Input::Text(c));
        }
        send(&mut ui, Input::Activate(Target::Recovery(ReviewPath)));
        apply(&mut ui, s).unwrap();
        send(&mut ui, Input::Key(Key::Enter));
        assert!(ui.take_tab_request().is_none());
        assert!(!saved.exists());
        enter_name(&mut ui, "second.txt");
        apply(&mut ui, s).unwrap();
        send(&mut ui, Input::Key(Key::Tab));
        send(&mut ui, Input::Key(Key::Enter));
        apply(&mut ui, s).unwrap();
        assert_eq!(fs::read(&saved).unwrap(), b"local other");
        assert_eq!(s.inspect(1).unwrap().unwrap().text(), "local other");
        assert!(s.inspect(0).unwrap().is_some() && !second.exists());
        assert_eq!(ui.frame().focus(), Some(Target::Recovery(Row(1))));
        assert!(
            ui.frame()
                .labels()
                .iter()
                .any(|l| l.text.contains("Private draft kept"))
        );
    });
    worker.shutdown().unwrap();
}
