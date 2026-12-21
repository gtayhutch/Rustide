use super::strip::send;
use super::*;
use rustide_editor::workbench::{FileControl, Input, Key, SourceNotice, Target, Workbench};
use rustide_editor::workspace::Session;

fn apply(ui: &mut Workbench<'_>, s: &mut Session) -> Result<(), FileError> {
    let (result, update) = s.apply_source_request(ui.take_tab_request().unwrap());
    ui.set_source(update.prepare().unwrap());
    result
}

#[test]
fn comparison_and_copy_preserve_the_conflicted_binding_and_dirty_bytes() {
    let dir = Fixture::new();
    let file = dir.project.join("file");
    let copy = dir.project.join("file.copy");
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let id = s.open_tab("file").unwrap();
        s.replace(id, 0..0, "\u{feff}local 🐋\r\n").unwrap();
        let before = s.tab(id).unwrap();
        fs::write(&file, "other\nbase").unwrap();
        let mut ui = Workbench::from_source(s.source_input().prepare().unwrap(), 800, 430).unwrap();
        send(&mut ui, Input::Key(Key::Save));
        assert!(matches!(apply(&mut ui, s), Err(FileError::Conflict(_))));
        assert!(!ui.frame().labels().iter().any(|l| l.text.contains("other")));
        send(&mut ui, Input::Key(Key::Compare));
        apply(&mut ui, s).unwrap();
        assert!(ui.frame().labels().iter().any(|l| l.text.contains("local")));
        assert!(ui.frame().labels().iter().any(|l| l.text.contains("other")));
        send(
            &mut ui,
            Input::Activate(Target::File(FileControl::SaveCopy)),
        );
        apply(&mut ui, s).unwrap();
        assert!(!copy.exists());
        assert_eq!(ui.frame().focus(), Some(Target::File(FileControl::Cancel)));
        assert!(ui.frame().labels().iter().any(|l| l.text == "file.copy"));
        send(&mut ui, Input::Key(Key::Tab));
        send(&mut ui, Input::Key(Key::Enter));
        apply(&mut ui, s).unwrap();
        assert_eq!(ui.source_notice(), Some(SourceNotice::Copied));
        assert_eq!(
            fs::read(&copy).unwrap(),
            "\u{feff}local 🐋\r\nbase".as_bytes()
        );
        assert_eq!(fs::read(&file).unwrap(), b"other\nbase");
        assert_eq!(s.tab(id).unwrap().path(), before.path());
        assert_eq!(s.tab(id).unwrap().view(), before.view());
        assert!(s.tab(id).unwrap().is_dirty());
        assert!(matches!(s.save(id), Err(FileError::Conflict(_))));
        assert!(s.undo(id).unwrap());
        assert_eq!(s.file(id).unwrap().document().text(), "base");
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();
}

fn create(ui: &mut Workbench<'_>) {
    send(ui, Input::Activate(Target::File(FileControl::Create)));
}

#[test]
fn confirmation_never_retargets_a_taken_name_or_replays_after_an_edit() {
    let dir = Fixture::new();
    let copy = dir.project.join("file.copy");
    let other = dir.project.join("file.copy-2");
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let id = s.open_tab("file").unwrap();
        let mut ui = Workbench::from_source(s.source_input().prepare().unwrap(), 480, 320).unwrap();
        send(&mut ui, Input::Key(Key::SaveCopy));
        apply(&mut ui, s).unwrap();
        send(&mut ui, Input::Key(Key::Enter));
        assert!(ui.take_tab_request().is_none() && !copy.exists());
        send(&mut ui, Input::Key(Key::SaveCopy));
        apply(&mut ui, s).unwrap();
        fs::write(&copy, b"other writer").unwrap();
        create(&mut ui);
        assert!(matches!(
            apply(&mut ui, s),
            Err(FileError::DestinationExists)
        ));
        assert_eq!(ui.source_notice(), Some(SourceNotice::DestinationTaken));
        assert!(!other.exists());
        send(&mut ui, Input::Key(Key::SaveCopy));
        apply(&mut ui, s).unwrap();
        assert!(ui.frame().labels().iter().any(|l| l.text == "file.copy-2"));
        create(&mut ui);
        s.replace(id, 0..0, "new ").unwrap();
        assert!(matches!(apply(&mut ui, s), Err(FileError::StaleView)));
        assert!(!other.exists());
        assert_eq!(fs::read(copy).unwrap(), b"other writer");
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();
}

#[test]
fn a_picker_result_is_only_a_proposal_and_cannot_recreate_a_missing_original() {
    let dir = Fixture::new();
    let file = dir.project.join("file");
    let folder = dir.project.join("copies");
    fs::create_dir(&folder).unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let id = s.open_tab("file").unwrap();
        fs::remove_file(&file).unwrap();
        let mut ui = Workbench::from_source(s.source_input().prepare().unwrap(), 480, 320).unwrap();
        send(&mut ui, Input::Key(Key::Compare));
        apply(&mut ui, s).unwrap();
        assert!(ui.frame().labels().iter().any(|l| l.text == "File missing"));
        for name in [
            "file",
            "FILE",
            "../outside",
            "copies/bad\u{202e}txt",
            &"a".repeat(121),
        ] {
            send(&mut ui, Input::Key(Key::SaveCopy));
            assert!(
                s.prepare_copy_at(ui.take_tab_request().unwrap(), name)
                    .is_err()
            );
            ui.set_source(s.source_input().prepare().unwrap());
        }
        let target = folder.join("chosen.txt");
        send(&mut ui, Input::Key(Key::SaveCopy));
        let input = s
            .prepare_copy_at(ui.take_tab_request().unwrap(), "copies/chosen.txt")
            .unwrap();
        ui.set_source(input.prepare().unwrap());
        assert!(!target.exists());
        create(&mut ui);
        apply(&mut ui, s).unwrap();
        assert!(!file.exists());
        assert_eq!(fs::read(target).unwrap(), b"base");
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();
}

#[test]
fn a_background_close_conflict_compares_and_copies_that_tabs_bytes() {
    use rustide_editor::workbench::TabDecision;
    let dir = Fixture::new();
    let file = dir.project.join("file");
    let copy = dir.project.join("file.copy");
    fs::write(dir.project.join("second"), b"unrelated").unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let id = s.open_tab("file").unwrap();
        s.replace(id, 0..0, "local ").unwrap();
        let second = s.open_tab("second").unwrap();
        let mut ui = Workbench::from_source(s.source_input().prepare().unwrap(), 850, 430).unwrap();
        fs::write(&file, b"changed").unwrap();
        send(&mut ui, Input::Activate(Target::CloseTab(0)));
        send(
            &mut ui,
            Input::Activate(Target::Decision(TabDecision::Save)),
        );
        assert!(matches!(apply(&mut ui, s), Err(FileError::Conflict(_))));
        send(&mut ui, Input::Key(Key::Compare));
        apply(&mut ui, s).unwrap();
        assert!(ui.frame().labels().iter().any(|l| l.text == "changed"));
        assert!(!ui.frame().labels().iter().any(|l| l.text == "unrelated"));
        send(&mut ui, Input::Key(Key::SaveCopy));
        apply(&mut ui, s).unwrap();
        create(&mut ui);
        apply(&mut ui, s).unwrap();
        assert_eq!(fs::read(copy).unwrap(), b"local base");
        assert_eq!(s.active_tab(), Some(second));
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
        s.close(s.request_close(second).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();
}

#[test]
fn normalized_aliases_of_missing_names_and_synthetic_confirmations_are_refused() {
    use rustide_editor::workbench::SourceInput;
    let dir = Fixture::new();
    let path = dir.project.join("résumé");
    fs::write(&path, b"base").unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let id = s.open_tab("résumé").unwrap();
        fs::remove_file(&path).unwrap();
        let mut ui = Workbench::from_source(s.source_input().prepare().unwrap(), 480, 320).unwrap();
        send(&mut ui, Input::Key(Key::SaveCopy));
        let request = ui.take_tab_request().unwrap();
        assert!(matches!(
            s.prepare_copy_at(request, "RE\u{301}SUME\u{301}"),
            Err(FileError::AlreadyOpen)
        ));
        let snapshot = s.file(id).unwrap().document().snapshot();
        let preview = SourceInput::copy_preview("résumé", snapshot, "untrusted").unwrap();
        ui.set_source(preview.prepare().unwrap());
        create(&mut ui);
        assert!(matches!(apply(&mut ui, s), Err(FileError::StaleView)));
        assert!(!path.with_file_name("untrusted").exists());
        send(&mut ui, Input::Key(Key::SaveCopy));
        apply(&mut ui, s).unwrap();
        create(&mut ui);
        apply(&mut ui, s).unwrap();
        assert_eq!(
            fs::read(path.with_file_name("résumé.copy")).unwrap(),
            b"base"
        );
        assert!(!path.exists());
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();
}

#[test]
fn a_replaced_parent_or_tab_round_trip_invalidates_a_prepared_copy() {
    let dir = Fixture::new();
    let folder = dir.project.join("copies");
    let old = dir.project.join("old");
    fs::create_dir(&folder).unwrap();
    fs::write(dir.project.join("second"), b"unrelated").unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let second = s.open_tab("second").unwrap();
        let id = s.open_tab("file").unwrap();
        let mut ui = Workbench::from_source(s.source_input().prepare().unwrap(), 480, 320).unwrap();
        for switch in [true, false] {
            send(&mut ui, Input::Key(Key::SaveCopy));
            let input = s
                .prepare_copy_at(ui.take_tab_request().unwrap(), "copies/chosen")
                .unwrap();
            ui.set_source(input.prepare().unwrap());
            create(&mut ui);
            if switch {
                s.select_tab(second).unwrap();
                s.select_tab(id).unwrap();
            } else {
                fs::rename(&folder, &old).unwrap();
                fs::create_dir(&folder).unwrap();
            }
            assert!(apply(&mut ui, s).is_err());
            assert!(!folder.join("chosen").exists() && !old.join("chosen").exists());
        }
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
        s.close(s.request_close(second).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();
}
