use super::*;
use rustide_editor::workbench::FileControl;

fn shown(ui: &Workbench<'_>, label: &str) -> bool {
    ui.frame().labels().iter().any(|l| l.text == label)
}

fn request(ui: &mut Workbench<'_>) {
    send(ui, Input::Activate(Target::Recovery(Choose(InspectDisk))));
    for c in "file".chars() {
        send(ui, Input::Text(c));
    }
    send(ui, Input::Activate(Target::Recovery(Confirm)));
}

#[test]
fn select_snapshot_explicitly_and_toggle_without_rereading_or_restoring() {
    let dir = Fixture::new();
    let file = dir.project.join("file");
    let mut worker = dir.worker();
    run(&worker, move |s| {
        draft(s);
        let mut ui =
            Workbench::from_source(s.recovery_input().prepare().unwrap(), 850, 510).unwrap();
        request(&mut ui);
        fs::write(&file, "\u{feff}changed\r\n").unwrap();
        apply(&mut ui, s).unwrap();
        for label in [
            "changed",
            "BOM",
            "CRLF",
            "new 🦀",
            "Show saved",
            "Disk snapshot · Changed",
        ] {
            assert!(shown(&ui, label), "{label}");
        }
        fs::write(&file, "later").unwrap();
        send(
            &mut ui,
            Input::Activate(Target::File(FileControl::SwitchReference)),
        );
        assert!(shown(&ui, "Saved baseline") && shown(&ui, "Show disk"));
        assert!(!shown(&ui, "changed"));
        send(&mut ui, Input::Key(Key::Compare));
        assert!(shown(&ui, "changed") && !shown(&ui, "later"));
        assert!(ui.take_tab_request().is_none());
        send(&mut ui, Input::Key(Key::Escape));
        request(&mut ui);
        apply(&mut ui, s).unwrap();
        assert!(shown(&ui, "later") && !shown(&ui, "changed"));
        assert_eq!(s.active_tab(), None);
        assert_eq!(s.inspect(0).unwrap().unwrap().text(), "new 🦀\r\nbase");
        assert_eq!(fs::read(&file).unwrap(), b"later");
    });
    worker.shutdown().unwrap();
}

#[test]
fn disk_replacement_is_distinct_even_when_saved_bytes_match() {
    let dir = Fixture::new();
    let file = dir.project.join("file");
    let mut worker = dir.worker();
    run(&worker, move |s| {
        draft(s);
        let mut ui =
            Workbench::from_source(s.recovery_input().prepare().unwrap(), 480, 320).unwrap();
        request(&mut ui);
        apply(&mut ui, s).unwrap();
        assert!(shown(&ui, "Disk snapshot · Saved"));
        send(&mut ui, Input::Key(Key::Escape));
        fs::rename(&file, file.with_extension("old")).unwrap();
        fs::write(&file, "base").unwrap();
        request(&mut ui);
        apply(&mut ui, s).unwrap();
        assert!(shown(&ui, "Disk snapshot · Replaced"));
        send(&mut ui, Input::Key(Key::Escape));
        restore(&mut ui);
        assert!(matches!(
            apply(&mut ui, s),
            Err(FileError::RecoveryMismatch)
        ));
        assert!(s.inspect(0).unwrap().is_some());
    });
    worker.shutdown().unwrap();
}

#[test]
fn refusal_leaves_the_private_comparison_available_and_no_disk_text() {
    let dir = Fixture::new();
    let file = dir.project.join("file");
    let mut worker = dir.worker();
    run(&worker, move |s| {
        draft(s);
        let mut ui =
            Workbench::from_source(s.recovery_input().prepare().unwrap(), 480, 320).unwrap();
        for bad in 0..6 {
            fs::remove_file(&file).unwrap();
            match bad {
                0 => {}
                1 => fs::write(&file, b"private\xff").unwrap(),
                2 => fs::write(&file, b"private\0").unwrap(),
                3 => fs::File::create(&file)
                    .unwrap()
                    .set_len(16 * 1024 * 1024 + 1)
                    .unwrap(),
                4 => fs::create_dir(&file).unwrap(),
                _ => {
                    let other = file.with_extension("linked");
                    fs::write(&other, "private").unwrap();
                    fs::hard_link(other, &file).unwrap();
                }
            }
            request(&mut ui);
            assert!(apply(&mut ui, s).is_err());
            assert_eq!(ui.frame().focus(), Some(Target::Recovery(Row(0))));
            send(&mut ui, Input::Key(Key::Compare));
            apply(&mut ui, s).unwrap();
            assert!(shown(&ui, "Saved baseline") && shown(&ui, "new 🦀"));
            assert!(
                ui.frame()
                    .labels()
                    .iter()
                    .all(|l| !l.text.contains("private"))
            );
            assert!(
                ui.capture(Input::Activate(Target::File(FileControl::SwitchReference)))
                    .is_err()
            );
            send(&mut ui, Input::Key(Key::Escape));
            if bad == 4 {
                fs::remove_dir(&file).unwrap();
            }
            if bad == 0 || bad == 4 {
                fs::write(&file, "placeholder").unwrap();
            }
        }
        assert_eq!(s.active_tab(), None);
        assert!(s.inspect(0).unwrap().is_some());
    });
    worker.shutdown().unwrap();
}

#[test]
fn stale_draft_or_tab_bindings_invalidate_the_requested_read() {
    for discard in [true, false] {
        let dir = Fixture::new();
        let file = dir.project.join("file");
        fs::write(dir.project.join("other"), "live").unwrap();
        let mut worker = dir.worker();
        run(&worker, move |s| {
            draft(s);
            fs::write(&file, "disk-only").unwrap();
            let mut ui =
                Workbench::from_source(s.recovery_input().prepare().unwrap(), 480, 320).unwrap();
            request(&mut ui);
            if discard {
                let old = s.inspect(0).unwrap().unwrap();
                s.discard(&old).unwrap();
                assert!(matches!(apply(&mut ui, s), Err(FileError::StaleRecovery)));
            } else {
                let id = s.open_tab("other").unwrap();
                assert!(matches!(apply(&mut ui, s), Err(FileError::StaleView)));
                s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
                    .unwrap();
            }
            assert!(!shown(&ui, "disk-only"));
            assert_eq!(fs::read(&file).unwrap(), b"disk-only");
        });
        worker.shutdown().unwrap();
    }
}
