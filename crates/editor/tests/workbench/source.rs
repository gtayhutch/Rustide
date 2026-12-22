use super::*;
use rustide_editor::workbench::{PaintResult, SourceInput, TabAction};
use std::ops::Range;

#[test]
fn native_rows_keep_utf8_ranges_and_omit_breaks_and_cell_labels() {
    let doc = Document::new("a\u{301}\r\n日本\r\n\n");
    let page = SourceInput::caret_example(&[("sample", false)], 0, doc.snapshot()).unwrap();
    let ui = Workbench::from_source(page, 480, 320).unwrap();
    let first = ui.source_row(0).unwrap();
    assert_eq!(
        (first.start, first.text, first.next),
        (0, Some("a\u{301}"), 5)
    );
    assert_eq!(ui.source_row(1).unwrap().text, Some("日本"));
    assert_eq!(ui.source_row(2).unwrap().text, Some(""));
    let last = ui.source_row(3).unwrap();
    assert_eq!((last.start, last.end, last.next), (14, 14, 14));
    assert!(ui.source_row(4).is_none());
    assert!(
        !ui.frame()
            .labels()
            .iter()
            .any(|label| label.font == rustide_editor::workbench::Font::Source)
    );
}

fn display(text: &str, selection: Range<usize>) -> Workbench<'static> {
    let doc = Document::new(text);
    let page = SourceInput::preview("demo.rs", doc.snapshot(), selection, false)
        .prepare()
        .unwrap();
    Workbench::from_source(page, 480, 320).unwrap()
}

#[test]
fn exact_utf8_selection_survives_scrolling_and_stale_releases() {
    let prefix = "\u{feff}one\r\ntwo\r三\n\tlet x = ";
    let text = format!("{prefix}🧭;\n{}", "row\n".repeat(200));
    let range = prefix.len()..prefix.len() + 4;
    let mut ui = display(&text, range.clone());
    let start = text.find('\t').unwrap();
    assert_eq!(ui.frame().focus(), Some(Target::SourceLine(start)));
    let pos = ui.source_position().unwrap();
    assert_eq!(pos.selection(), range);
    assert!(ui.frame().labels().iter().any(|l| l.text == "🧭"));
    let Rect { x, y, .. } = rect(&ui, Target::SourceLine(start));
    route(&mut ui, Input::Press { x, y });
    let late = ui.capture(Input::Release { x, y }).unwrap();
    route(
        &mut ui,
        Input::Scroll {
            x,
            y,
            rows: i32::MAX,
        },
    );
    assert!(matches!(ui.dispatch(late), Err(Error::Stale)));
    assert_eq!(ui.frame().focus(), None);
    assert_eq!(ui.source_position().unwrap().selection(), range);
    assert_eq!(ui.source_lines().unwrap().end, 205);
    press(&mut ui, Key::Enter);
    assert!(ui.take_tab_request().is_none());
    assert_eq!(ui.frame().focus(), Some(Target::SourceLine(start)));
    press(&mut ui, Key::End);
    assert_eq!(ui.frame().focus(), Some(Target::SourceLine(text.len())));
    press(&mut ui, Key::Home);
    assert_eq!(ui.source_position().unwrap().selection(), 0..0);
    press(&mut ui, Key::PageDown);
    press(&mut ui, Key::PageDown);
    assert!(ui.source_lines().unwrap().start > 0);
    press(&mut ui, Key::PageUp);
    route(
        &mut ui,
        Input::Scroll {
            x,
            y,
            rows: i32::MIN,
        },
    );
    assert_eq!(ui.source_lines().unwrap().start, 0);
    route(&mut ui, Input::Activate(Target::SourceLine(start)));
    press(&mut ui, Key::Enter);
    let request = ui.take_tab_request().unwrap();
    assert_eq!(request.action(), TabAction::Navigate(0));
    assert_eq!(request.source_position().unwrap().selection(), start..start);
}

#[test]
fn fractional_motion_is_local_to_the_presented_document_and_lost_input_cancels_capture() {
    let text = "one\n".repeat(40);
    let mut ui = display(&text, 0..3);
    let wheel = |units| Input::SourceWheel {
        x: 112,
        y: 133,
        units,
    };
    for _ in 0..119 {
        route(&mut ui, wheel(1));
    }
    assert_eq!(ui.source_lines().unwrap().start, 0);
    route(&mut ui, wheel(1));
    assert_eq!(ui.source_lines().unwrap().start, 1);
    route(&mut ui, wheel(-120));
    assert_eq!(ui.source_lines().unwrap().start, 0);
    route(&mut ui, wheel(118));
    ui.set_active(false);
    ui.set_active(true);
    route(&mut ui, wheel(2));
    assert_eq!(ui.source_lines().unwrap().start, 0);
    ui.set_source(
        SourceInput::preview("new", Document::new(&text).snapshot(), 0..3, true)
            .prepare()
            .unwrap(),
    );
    route(&mut ui, wheel(118));
    assert_eq!(ui.source_lines().unwrap().start, 0);
    let Rect { x, y, .. } = rect(&ui, Target::SourceLine(4));
    route(&mut ui, Input::Press { x, y });
    let release = ui.capture(Input::Release { x, y }).unwrap();
    ui.invalidate_surface();
    let mut pixels = vec![0; 480 * 320];
    let old = ui.take_repaint(&mut pixels).unwrap().unwrap();
    ui.set_active(false);
    ui.set_active(true);
    let ok = PaintResult::FullClient {
        width: 480,
        height: 320,
    };
    assert_eq!(ui.finish_paint(old, ok), Err(Error::Stale));
    assert!(matches!(ui.capture(wheel(120)), Err(Error::Unpresented)));
    let current = ui.take_repaint(&mut pixels).unwrap().unwrap();
    ui.finish_paint(current, ok).unwrap();
    assert!(matches!(ui.dispatch(release), Err(Error::Stale)));
    route(&mut ui, Input::Release { x, y });
    assert_eq!(ui.source_position().unwrap().selection(), 0..3);
    assert!(ui.take_tab_request().is_none());
}

#[test]
fn sparse_seek_handles_long_columns_controls_and_terminators_without_expanding_the_file() {
    let prefix = "\t界x".repeat(75_000);
    let text = format!("{prefix}target\u{202e}\n\u{0007}end");
    let at = prefix.len();
    let mut ui = display(&text, at..at + 6);
    assert!(ui.frame().labels().iter().any(|r| r.text == "target"));
    assert!(
        ui.frame()
            .labels()
            .iter()
            .all(|r| r.text.len() < 256 && !r.text.contains(['\u{202e}', '\u{7}']))
    );
    let x = ui.source_position().unwrap().horizontal_columns;
    assert!(x > 250_000);
    press(&mut ui, Key::Left);
    assert_eq!(ui.source_position().unwrap().horizontal_columns, x - 8);
    press(&mut ui, Key::Right);
    assert_eq!(ui.source_position().unwrap().horizontal_columns, x);
    press(&mut ui, Key::End);
    assert_eq!(ui.frame().focus(), Some(Target::SourceLine(at + 10)));
    let mut many = display(&"\n".repeat(110_000), 0..0);
    press(&mut many, Key::End);
    assert_eq!(many.source_lines().unwrap().end, 110_001);
    assert!(many.frame().items().len() < 16);
    assert_eq!(display("", 0..0).source_lines(), Some(0..1));
    let snapshot = Document::new("é").snapshot();
    for range in [0..1, 1..2, 2..3] {
        assert!(matches!(
            SourceInput::preview("x", snapshot.clone(), range, false).prepare(),
            Err(Error::InvalidSelection)
        ));
    }
    let huge = Document::new(&"x".repeat(16 * 1024 * 1024 + 1)).snapshot();
    assert!(matches!(
        SourceInput::preview("x", huge, 0..0, false).prepare(),
        Err(Error::SourceLimit)
    ));
}
