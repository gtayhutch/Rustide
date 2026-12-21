use super::*;
use rustide_editor::workbench::{FileControl, PaintResult, SourceInput, TabAction, TabDecision};

fn source(dirty: bool) -> Workbench<'static> {
    let input = SourceInput::example(
        &[("a", dirty), ("b", false)],
        0,
        Document::new("one\ntwo\nthree").snapshot(),
        0..0,
        None,
    )
    .unwrap();
    Workbench::from_source(input.prepare().unwrap(), 480, 320).unwrap()
}
fn type_filter(ui: &mut Workbench<'_>, s: &str) {
    for c in s.chars() {
        route(ui, Input::Text(c));
    }
}

#[test]
fn opening_never_selects_or_executes_and_filters_are_local_to_one_palette() {
    let mut ui = source(true);
    let button = rect(&ui, Target::Palette);
    route(
        &mut ui,
        Input::Press {
            x: button.x,
            y: button.y,
        },
    );
    route(
        &mut ui,
        Input::Release {
            x: button.x,
            y: button.y,
        },
    );
    assert_eq!(ui.frame().focus(), Some(Target::Filter));
    press(&mut ui, Key::Enter);
    assert!(ui.take_tab_request().is_none());
    assert!(matches!(
        ui.capture(Input::Activate(Target::Save)),
        Err(Error::Hidden)
    ));
    press(&mut ui, Key::Save);
    assert!(ui.take_tab_request().is_none());
    type_filter(&mut ui, "CoPy fILe");
    assert_eq!(ui.frame().focus(), Some(Target::Command(Key::SaveCopy)));
    let old = ui.capture(Input::Key(Key::Enter)).unwrap();
    press(&mut ui, Key::Escape);
    assert_eq!(ui.frame().focus(), Some(Target::SourceLine(0)));
    press(&mut ui, Key::ShowPalette);
    assert_eq!(ui.frame().focus(), Some(Target::Filter));
    assert!(matches!(ui.dispatch(old), Err(Error::Stale)));
    assert!(ui.take_tab_request().is_none());
    type_filter(&mut ui, "comp");
    press(&mut ui, Key::Enter);
    assert_eq!(
        ui.take_tab_request().unwrap().action(),
        TabAction::Compare(0)
    );
}

#[test]
fn disabled_rows_and_an_excessive_or_hidden_filter_cannot_issue_a_previous_choice() {
    let mut ui = source(false);
    press(&mut ui, Key::ShowPalette);
    type_filter(&mut ui, "save");
    assert_eq!(ui.frame().focus(), Some(Target::Command(Key::SaveCopy)));
    assert!(
        ui.frame()
            .labels()
            .iter()
            .any(|l| l.text.contains("All changes are saved"))
    );
    assert_eq!(
        ui.capture(Input::Activate(Target::Command(Key::Save)))
            .err(),
        Some(Error::Hidden)
    );
    type_filter(&mut ui, &" ".repeat(124));
    let stale = ui.capture(Input::Key(Key::Enter)).unwrap();
    type_filter(&mut ui, "🧭");
    assert_eq!(ui.dispatch(stale).err(), Some(Error::Stale));
    press(&mut ui, Key::Enter);
    assert!(ui.take_tab_request().is_none());
    assert!(ui.frame().labels().iter().any(|l| l.text.contains("128")));
    press(&mut ui, Key::Backspace);
    type_filter(&mut ui, "close\u{202e}");
    press(&mut ui, Key::Enter);
    assert_eq!(ui.frame().focus(), Some(Target::Filter));
    assert!(ui.take_tab_request().is_none());
}

#[test]
fn pointer_choices_recheck_the_filtered_frame_and_close_requires_a_separate_decision() {
    let mut ui = source(true);
    press(&mut ui, Key::ShowPalette);
    type_filter(&mut ui, "close");
    let b = rect(&ui, Target::Command(Key::CloseTab));
    let down = Input::Press { x: b.x, y: b.y };
    let up = Input::Release { x: b.x, y: b.y };
    route(&mut ui, down);
    let late = ui.capture(up).unwrap();
    type_filter(&mut ui, "x");
    assert_eq!(ui.dispatch(late).err(), Some(Error::Stale));
    assert_eq!(ui.frame().focus(), Some(Target::Filter));
    press(&mut ui, Key::Backspace);
    route(&mut ui, down);
    route(&mut ui, up);
    assert_eq!(
        ui.frame().focus(),
        Some(Target::Decision(TabDecision::Cancel))
    );
    press(&mut ui, Key::ShowPalette);
    assert_eq!(
        ui.frame().focus(),
        Some(Target::Decision(TabDecision::Cancel))
    );
    press(&mut ui, Key::Enter);
    assert!(ui.take_tab_request().is_none());
}

#[test]
fn lost_focus_paint_resize_or_view_expires_text_and_enter() {
    for action in 0..5 {
        let mut ui = source(true);
        assert_eq!(ui.capture(Input::Text('x')).err(), Some(Error::Hidden));
        press(&mut ui, Key::ShowPalette);
        type_filter(&mut ui, "save");
        let old = ui.capture(Input::Key(Key::Enter)).unwrap();
        let text = ui.capture(Input::Text('s')).unwrap();
        match action {
            0 => {
                ui.set_active(false);
                ui.set_active(true);
            }
            1 => {
                route(&mut ui, Input::Cancel);
            }
            2 => ui.resize(690, 420).unwrap(),
            3 => ui.set_source(
                SourceInput::preview("new", Document::new("text").snapshot(), 0..0, false)
                    .prepare()
                    .unwrap(),
            ),
            _ => {
                let mut pixels = vec![0; 480 * 320];
                let paint = ui.begin_paint(&mut pixels).unwrap();
                assert_eq!(
                    ui.capture(Input::Key(Key::Enter)).err(),
                    Some(Error::Unpresented)
                );
                assert_eq!(
                    ui.finish_paint(paint, PaintResult::Partial),
                    Err(Error::Unpresented)
                );
                let paint = ui.begin_paint(&mut pixels).unwrap();
                ui.finish_paint(
                    paint,
                    PaintResult::FullClient {
                        width: 480,
                        height: 320,
                    },
                )
                .unwrap();
            }
        }
        assert!(matches!(ui.frame().focus(), Some(Target::SourceLine(_))));
        press(&mut ui, Key::ShowPalette);
        assert_eq!(ui.dispatch(old).err(), Some(Error::Stale));
        assert_eq!(ui.dispatch(text).err(), Some(Error::Stale));
        assert_eq!(ui.frame().focus(), Some(Target::Filter));
        assert!(ui.take_tab_request().is_none());
    }
}

#[test]
fn comparison_commands_are_isolated_from_tab_controls_and_copy_confirmation() {
    let snapshot = Document::new("local").snapshot();
    let page = SourceInput::comparison_preview("x", snapshot.clone(), Some(b"other".to_vec()));
    let mut ui = Workbench::from_source(page.prepare().unwrap(), 480, 320).unwrap();
    press(&mut ui, Key::ShowPalette);
    type_filter(&mut ui, "next");
    assert_eq!(ui.frame().focus(), Some(Target::Command(Key::NextChange)));
    assert_eq!(
        ui.capture(Input::Activate(Target::Command(Key::NextTab)))
            .err(),
        Some(Error::Hidden)
    );
    press(&mut ui, Key::Enter);
    assert!(
        ui.frame()
            .items()
            .iter()
            .any(|i| i.target == Target::File(FileControl::Next))
    );
    press(&mut ui, Key::ShowPalette);
    type_filter(&mut ui, "copy");
    press(&mut ui, Key::Enter);
    assert_eq!(
        ui.take_tab_request().unwrap().action(),
        TabAction::PrepareCopy(0)
    );
    ui.set_source(
        SourceInput::copy_preview("x", snapshot, "y")
            .unwrap()
            .prepare()
            .unwrap(),
    );
    press(&mut ui, Key::ShowPalette);
    assert_eq!(ui.frame().focus(), Some(Target::File(FileControl::Cancel)));
    assert_eq!(
        ui.capture(Input::Activate(Target::Palette)).err(),
        Some(Error::Hidden)
    );
    press(&mut ui, Key::Escape);
    assert!(ui.take_tab_request().is_none());
}

#[test]
fn scrolling_cannot_invoke_a_hidden_command_or_change_the_source_preview() {
    let mut ui = source(true);
    press(&mut ui, Key::ShowPalette);
    press(&mut ui, Key::Down);
    let b = rect(&ui, Target::Command(Key::Save));
    route(
        &mut ui,
        Input::Scroll {
            x: b.x,
            y: b.y,
            rows: i32::MAX,
        },
    );
    assert_eq!(ui.frame().focus(), Some(Target::Filter));
    assert_eq!(
        ui.capture(Input::Activate(Target::Command(Key::Save)))
            .err(),
        Some(Error::Hidden)
    );
    press(&mut ui, Key::Enter);
    assert!(ui.take_tab_request().is_none());
    press(&mut ui, Key::End);
    assert_eq!(ui.frame().focus(), Some(Target::Command(Key::PreviousTab)));
    press(&mut ui, Key::Down);
    assert_eq!(ui.frame().focus(), Some(Target::Command(Key::Save)));
    press(&mut ui, Key::Up);
    assert_eq!(ui.frame().focus(), Some(Target::Command(Key::PreviousTab)));
    press(&mut ui, Key::PageUp);
    assert_ne!(ui.frame().focus(), Some(Target::Command(Key::PreviousTab)));
    press(&mut ui, Key::Escape);
    assert_eq!(ui.source_position().unwrap().selection(), 0..0);
    press(&mut ui, Key::ShowPalette);
    type_filter(&mut ui, "last");
    press(&mut ui, Key::Enter);
    assert_eq!(ui.source_position().unwrap().selection(), 8..8);
    assert!(ui.take_tab_request().is_none());
}

#[test]
fn diagram_commands_and_geometry_stay_within_the_client() {
    let (_, facts) = fixture(EXAMPLE);
    let mut ui = Workbench::new(&facts, 480, 320).unwrap();
    for (w, h) in [
        (480, 320),
        (502, 382),
        (683, 412),
        (1040, 610),
        (4096, 2012),
    ] {
        ui.resize(w, h).unwrap();
        route(&mut ui, Input::Activate(Target::Palette));
        let divider = ui.frame().divider();
        assert!(!ui.frame().hit_divider(divider.position, 220));
        for key in [Key::Home, Key::PageDown, Key::End, Key::BackTab] {
            press(&mut ui, key);
            let f = ui.frame();
            for r in f
                .tiles()
                .iter()
                .map(|i| i.bounds)
                .chain(f.labels().iter().map(|l| l.bounds))
                .chain(f.items().iter().map(|i| i.bounds))
            {
                assert!(r.x + r.width <= w && r.y + r.height <= h && r.width > 0 && r.height > 0);
            }
            for i in f.items() {
                let b = i.bounds;
                assert_eq!(f.hit(b.x, b.y), Some(i.target));
                assert_eq!(f.hit(b.x + b.width - 1, b.y + b.height - 1), Some(i.target));
            }
        }
        type_filter(&mut ui, "pane switch");
        press(&mut ui, Key::Enter);
        assert_eq!(ui.frame().focus(), Some(Target::Declaration));
        press(&mut ui, Key::Escape);
    }
}
