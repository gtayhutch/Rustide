use super::strip::send;
use super::*;
use rustide_editor::agent::{Limits, Scripted};
use rustide_editor::workbench::{
    Input, Key, RecoveryControl::*, RecoveryDecision::*, Target, Workbench,
};
use rustide_editor::workspace::Session;

#[path = "recovery/rescue.rs"]
mod rescue;

fn apply(ui: &mut Workbench<'_>, s: &mut Session) -> Result<(), FileError> {
    let (result, update) = s.apply_source_request(ui.take_tab_request().unwrap());
    assert!(ui.take_tab_request().is_none());
    ui.set_source(update.prepare().unwrap());
    result
}

fn draft(s: &mut Session) {
    let id = s.open_tab("file").unwrap();
    s.replace(id, 0..0, "new 🦀\r\n").unwrap();
    s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery)
        .unwrap();
}

fn restore(ui: &mut Workbench<'_>) {
    send(ui, Input::Activate(Target::Recovery(Choose(Restore))));
    assert_eq!(ui.frame().focus(), Some(Target::Recovery(Path)));
    for c in "fil".chars() {
        send(ui, Input::Text(c));
    }
    assert!(
        ui.capture(Input::Activate(Target::Recovery(Confirm)))
            .is_err()
    );
    send(ui, Input::Text('e'));
    send(ui, Input::Activate(Target::Recovery(Confirm)));
}

#[test]
fn empty_editor_opens_a_draft_only_after_a_matching_choice_and_disk_recheck() {
    let dir = Fixture::new();
    let file = dir.project.join("file");
    let mut worker = dir.worker();
    run(&worker, move |s| {
        draft(s);
        let mut ui = Workbench::from_source(s.source_input().prepare().unwrap(), 480, 320).unwrap();
        send(&mut ui, Input::Key(Key::Enter));
        apply(&mut ui, s).unwrap();
        assert_eq!(s.active_tab(), None);
        restore(&mut ui);
        fs::write(&file, "changed").unwrap();
        assert!(matches!(
            apply(&mut ui, s),
            Err(FileError::RecoveryMismatch)
        ));
        assert!(s.inspect(0).unwrap().is_some());
        assert_eq!(s.active_tab(), None);
        fs::write(&file, "base").unwrap();
        restore(&mut ui);
        apply(&mut ui, s).unwrap();
        let id = s.active_tab().unwrap();
        assert_eq!(s.file(id).unwrap().document().text(), "new 🦀\r\nbase");
        assert_eq!(fs::read(&file).unwrap(), b"base");
        assert!(s.file(id).unwrap().document().is_dirty());
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();
}

#[test]
fn damaged_drafts_are_inert_and_never_hide_an_independent_review_notice() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        draft(s);
        let id = s.open_tab("file").unwrap();
        let review = s
            .start_review(
                &s.tab(id).unwrap(),
                "private",
                Scripted::new([]),
                Limits::default(),
            )
            .unwrap();
        s.interrupt_review(review).unwrap();
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();
    let store = fs::read_dir(&dir.home)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    for bank in ["0a", "0b"] {
        fs::write(store.join(bank), "damaged draft").unwrap();
    }
    let mut worker = dir.worker();
    run(&worker, |s| {
        let mut ui =
            Workbench::from_source(s.recovery_input().prepare().unwrap(), 480, 320).unwrap();
        assert!(
            ui.frame()
                .labels()
                .iter()
                .any(|label| label.text == "Unavailable")
        );
        assert!(
            ui.capture(Input::Activate(Target::Recovery(Choose(Discard))))
                .is_err()
        );
        for id in [Row(1), Choose(Acknowledge), Confirm] {
            send(&mut ui, Input::Activate(Target::Recovery(id)));
        }
        apply(&mut ui, s).unwrap();
        assert!(s.interrupted_reviews().unwrap().is_empty());
        assert!(matches!(s.inspect(0), Err(FileError::InvalidJournal)));
    });
    worker.shutdown().unwrap();
    for bank in ["0a", "0b"] {
        assert_eq!(fs::read(store.join(bank)).unwrap(), b"damaged draft");
    }
}

#[test]
fn an_old_discard_cannot_clear_a_slot_reused_with_identical_text() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        draft(s);
        let mut ui =
            Workbench::from_source(s.recovery_input().prepare().unwrap(), 480, 320).unwrap();
        send(&mut ui, Input::Activate(Target::Recovery(Choose(Discard))));
        let old = s.inspect(0).unwrap().unwrap();
        s.discard(&old).unwrap();
        draft(s);
        send(&mut ui, Input::Activate(Target::Recovery(Confirm)));
        assert!(matches!(
            apply(&mut ui, s),
            Err(FileError::StaleRecovery | FileError::StaleView)
        ));
        assert_eq!(s.inspect(0).unwrap().unwrap().text(), old.text());
    });
    worker.shutdown().unwrap();
}

#[test]
fn palette_recovery_separates_draft_discard_from_an_interruption() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        draft(s);
        let id = s.open_tab("file").unwrap();
        let run = s
            .start_review(
                &s.tab(id).unwrap(),
                "private prompt",
                Scripted::new([]),
                Limits::default(),
            )
            .unwrap();
        s.interrupt_review(run).unwrap();
        let mut ui = Workbench::from_source(s.source_input().prepare().unwrap(), 900, 550).unwrap();
        send(&mut ui, Input::Key(Key::ShowPalette));
        for c in "recovery".chars() {
            send(&mut ui, Input::Text(c));
        }
        send(&mut ui, Input::Activate(Target::Command(Key::Recovery)));
        apply(&mut ui, s).unwrap();
        assert!(
            !ui.frame()
                .labels()
                .iter()
                .any(|l| l.text.contains("private prompt"))
        );
        send(&mut ui, Input::Activate(Target::Recovery(Row(1))));
        send(
            &mut ui,
            Input::Activate(Target::Recovery(Choose(Acknowledge))),
        );
        send(&mut ui, Input::Activate(Target::Recovery(Confirm)));
        apply(&mut ui, s).unwrap();
        assert!(s.interrupted_reviews().unwrap().is_empty());
        assert!(s.inspect(0).unwrap().is_some());
        send(&mut ui, Input::Activate(Target::Recovery(Choose(Discard))));
        send(&mut ui, Input::Activate(Target::Recovery(Confirm)));
        s.replace(id, 0..0, "edit").unwrap();
        assert!(matches!(apply(&mut ui, s), Err(FileError::StaleView)));
        assert!(s.inspect(0).unwrap().is_some());
        send(&mut ui, Input::Key(Key::Recovery));
        apply(&mut ui, s).unwrap();
        send(&mut ui, Input::Activate(Target::Recovery(Choose(Discard))));
        send(&mut ui, Input::Activate(Target::Recovery(Confirm)));
        apply(&mut ui, s).unwrap();
        assert!(s.inspect(0).unwrap().is_none());
        assert_eq!(s.file(id).unwrap().document().text(), "editbase");
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();
}
