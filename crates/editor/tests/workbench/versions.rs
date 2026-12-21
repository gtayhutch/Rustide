use super::*;
use rustide_editor::workbench::{FileControl, SourceInput, TabAction};
fn comparison(disk: Option<&[u8]>) -> Workbench<'static> {
    let input = SourceInput::comparison_preview(
        "source.txt",
        Document::new("head\r\nlocal\nlast\n").snapshot(),
        disk.map(Vec::from),
    );
    Workbench::from_source(input.prepare().unwrap(), 480, 320).unwrap()
}
#[test]
fn compare_binds_keyboard_pointer_and_hidden_source_commands() {
    let mut ui = comparison(Some(b"head\nexternal\nlast\n"));
    assert!(ui.frame().labels().iter().any(|l| l.text.contains("CRLF")));
    assert!(matches!(
        ui.capture(Input::Activate(Target::Save)),
        Err(Error::Hidden)
    ));
    press(&mut ui, Key::NextChange);
    press(&mut ui, Key::CloseTab);
    assert!(ui.take_tab_request().is_none());
    let b = rect(&ui, Target::File(FileControl::SaveCopy));
    route(&mut ui, Input::Press { x: b.x, y: b.y });
    route(&mut ui, Input::Release { x: b.x, y: b.y });
    assert_eq!(
        ui.take_tab_request().unwrap().action(),
        TabAction::PrepareCopy(0)
    );
}

fn shown(ui: &Workbench<'_>, text: &str) -> bool {
    ui.frame().labels().iter().any(|l| l.text == text)
}

#[test]
fn missing_and_unsupported_disk_data_do_not_simulate_a_deletion() {
    for (data, status) in [
        (None, "File missing"),
        (Some(&b"private\xff"[..]), "Unsupported text"),
        (Some(&b"private\0"[..]), "Unsupported text"),
    ] {
        let mut ui = comparison(data);
        assert!(shown(&ui, status) && shown(&ui, "Comparison unavailable") && shown(&ui, "local"));
        assert!(
            !ui.frame()
                .labels()
                .iter()
                .any(|l| l.text.contains("private"))
        );
        assert_eq!(
            ui.capture(Input::Activate(Target::File(FileControl::Next)))
                .err(),
            Some(Error::Hidden)
        );
        press(&mut ui, Key::Tab);
        assert_eq!(
            ui.frame().focus(),
            Some(Target::File(FileControl::SaveCopy))
        );
        press(&mut ui, Key::Escape);
        assert!(ui.frame().items().iter().any(|i| i.target == Target::Save));
    }
    assert!(shown(
        &comparison(Some(b"head\r\nlocal\nlast\n")),
        "Identical bytes"
    ));
    assert!(shown(
        &comparison(Some(b"\xef\xbb\xbfhead\r\nlocal\nlast\n")),
        "BOM"
    ));
}

#[test]
fn long_lines_and_distant_changes_are_reachable_without_moving_the_edit_caret() {
    let middle = "same\n".repeat(90);
    let input = SourceInput::comparison_preview(
        "many.txt",
        Document::new(&format!("firstabcdefghijk\n{middle}last")).snapshot(),
        Some(format!("short\n{middle}end").into_bytes()),
    );
    let mut ui = Workbench::from_source(input.prepare().unwrap(), 480, 320).unwrap();
    let original = ui.source_position();
    assert!(shown(&ui, "›") && shown(&ui, "short"));
    press(&mut ui, Key::Right);
    assert!(shown(&ui, "defghijk") && shown(&ui, "‹"));
    press(&mut ui, Key::NextChange);
    assert!(shown(&ui, "last") && shown(&ui, "end") && shown(&ui, "Column 1"));
    press(&mut ui, Key::NextChange);
    assert!(shown(&ui, "short"));
    press(&mut ui, Key::PreviousChange);
    assert!(shown(&ui, "end"));
    press(&mut ui, Key::Home);
    assert!(shown(&ui, "short"));
    press(&mut ui, Key::PageDown);
    assert!(!shown(&ui, "short") && !shown(&ui, "end"));
    press(&mut ui, Key::Escape);
    assert_eq!(ui.source_position(), original);
    assert!(ui.take_tab_request().is_none());
}

#[test]
fn a_copy_needs_an_unabridged_destination_and_a_current_visible_confirmation() {
    let local = Document::new("contents").snapshot();
    for bad in ["", "bad\nname", "reverse\u{202e}txt", &"x".repeat(121)] {
        assert!(matches!(
            SourceInput::copy_preview("source", local.clone(), bad),
            Err(Error::InvalidDestination)
        ));
    }
    let name = "x".repeat(120);
    for event in 0..4 {
        let input = SourceInput::copy_preview("source", local.clone(), &name).unwrap();
        let mut ui = Workbench::from_source(input.prepare().unwrap(), 480, 320).unwrap();
        let rendered: String = ui
            .frame()
            .labels()
            .iter()
            .filter(|l| l.text.starts_with('x'))
            .map(|l| l.text.as_str())
            .collect();
        assert_eq!(rendered, name);
        let create = Target::File(FileControl::Create);
        assert_eq!(ui.frame().focus(), Some(Target::File(FileControl::Cancel)));
        press(&mut ui, Key::BackTab);
        assert_eq!(ui.frame().focus(), Some(create));
        let late = ui.capture(Input::Key(Key::Enter)).unwrap();
        match event {
            0 => {
                ui.set_active(false);
                ui.set_active(true);
            }
            1 => ui.resize(920, 520).unwrap(),
            2 => {
                route(&mut ui, Input::Cancel);
            }
            _ => {
                assert!(ui.begin_paint(&mut []).is_err());
            }
        }
        assert!(ui.dispatch(late).is_err());
        assert!(ui.take_tab_request().is_none());
        assert!(!ui.frame().items().iter().any(|i| i.target == create));
    }
}
