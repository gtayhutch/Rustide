use super::*;
use rustide_editor::{
    workbench::PaintResult, workbench::board::Control as C, workspace::diagram::DiagramItem::*,
};
const COMPOSE: &str = "# café\r\nservices:\r\n  web:\r\n    depends_on:\r\n      db:\r\n        condition: service_started\r\n        required: false\r\n        restart: true\r\n  db:\r\n    healthcheck:\r\n      test: [\"CMD\", \"opaque-command\"]\r\n";

fn project(f: &Fixture, text: &str) -> View {
    fs::write(f.0.join(NAME), text).unwrap();
    View::new(start(&f.0).unwrap())
}

fn target(c: C) -> Target {
    Target::Command(Key::Board(c))
}
fn press(v: &mut View, c: C) {
    v.key(Key::Board(c))
}
fn click(v: &mut View, c: C) {
    let b =
        v.ui.frame()
            .items()
            .iter()
            .find(|i| i.target == target(c))
            .unwrap()
            .bounds;
    let (x, y) = (b.x + b.width / 2, b.y + b.height / 2);
    v.commands
        .dispatch(&mut v.ui, Input::Press { x, y })
        .unwrap();
    if !v.ui.awaiting_release() {
        v.paint();
    }
    assert!(!v.dispatch(Input::Release { x, y }));
}

#[test]
fn explicit_diagram_shows_only_facts_and_reveals_the_exact_condition() {
    let f = Fixture::new();
    let mut v = project(&f, COMPOSE);
    assert!(v.ui.is_typing_view());
    click(&mut v, C::Diagram);
    assert!(v.shows("Compose"));
    assert!(v.shows("web") && v.shows("db"));
    assert!(!v.shows("opaque-command"));
    v.key(Key::Right);
    v.key(Key::Right);
    assert!(v.shows("service_started"));
    assert!(v.shows("optional"));
    assert!(v.shows("restart"));
    assert!(v.shows("Line 6"));
    click(&mut v, C::ShowSource);
    assert!(v.ui.is_typing_view());
    let at = COMPOSE.find("service_started").unwrap();
    assert_eq!(v.ui.source_position().unwrap().selection(), at..at + 15);
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
    assert_eq!(fs::read(f.0.join(NAME)).unwrap(), COMPOSE.as_bytes());
}

fn visible(v: &View, c: C) -> bool {
    v.ui.frame().items().iter().any(|i| i.target == target(c))
}

#[test]
fn arrow_hit_and_outline_share_selection_and_only_offer_exact_tokens() {
    let f = Fixture::new();
    let mut v = project(&f, COMPOSE);
    press(&mut v, C::Diagram);
    v.ui.set_high_contrast(true);
    v.paint();
    let (x, y) = midpoint(&v, 0, 1);
    assert_eq!(v.ui.frame().hit(x, y), Some(target(C::Pick(Dependency(0)))));
    // Wider pointer tolerance must not produce three high-contrast
    // button outlines or duplicate controls in the accessibility tree.
    assert!(!visible(&v, C::Pick(Dependency(0))));
    v.commands
        .dispatch(&mut v.ui, Input::Press { x, y })
        .unwrap();
    assert!(!v.dispatch(Input::Release { x, y }));
    assert_eq!(v.ui.frame().focus(), Some(target(C::Row(1))));
    assert!(v.shows("Condition"));
    for name in [
        "Reference",
        "Declaration",
        "Depends on",
        "Target",
        "Required",
        "Restart",
        "Health check",
        "Condition",
    ] {
        v.key(Key::Tab);
        assert!(v.shows(name), "{name}");
    }
    v.key(Key::BackTab);
    assert!(v.shows("Health check"));
    v.key(Key::BackTab);
    press(&mut v, C::ShowSource);
    assert_eq!(
        &COMPOSE[v.ui.source_position().unwrap().selection()],
        "true"
    );
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}

#[test]
fn missing_target_is_a_reference_only_and_defaults_have_no_fake_source() {
    let f = Fixture::new();
    let text = "services:\n  web:\n    depends_on: [missing]\n";
    let mut v = project(&f, text);
    press(&mut v, C::Diagram);
    click(&mut v, C::Row(0));
    click(&mut v, C::Row(1));
    assert!(v.shows("no declaration") && v.shows("Reference"));
    assert!(!visible(&v, C::Pick(Service(1))));
    v.key(Key::Right);
    assert_eq!(v.ui.frame().focus(), Some(target(C::Row(1))));
    for name in ["Declaration", "Depends on", "Reference"] {
        click(&mut v, C::Evidence);
        assert!(v.shows(name));
    }
    press(&mut v, C::ShowSource);
    assert_eq!(
        &text[v.ui.source_position().unwrap().selection()],
        "missing"
    );
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}

#[test]
fn failed_analysis_keeps_old_graph_inert_then_uses_unsaved_replacement() {
    let f = Fixture::new();
    let mut v = project(&f, COMPOSE);
    press(&mut v, C::Diagram);
    v.key(Key::Right);
    v.key(Key::Right);
    press(&mut v, C::ShowSource);
    v.insert("unsupported");
    press(&mut v, C::Diagram);
    assert!(v.shows("STALE") && v.shows("web") && v.shows("db"));
    assert!(!visible(&v, C::ShowSource) && !visible(&v, C::New));
    press(&mut v, C::ShowSource);
    assert!(v.ui.board_open());
    press(&mut v, C::Refresh);
    assert!(v.shows("STALE"));
    v.key(Key::Escape);
    v.key(Key::SelectAll);
    let new = "services:\r\n  test:\r\n    depends_on: [other]\r\n  other: {}\r\n";
    let (paste, _) =
        v.ui.begin_clipboard(
            rustide_editor::workbench::ClipboardCommand::Paste,
            &mut v.text,
        )
        .unwrap();
    let edit =
        v.ui.finish_clipboard(paste, Some(new), &mut v.text)
            .unwrap()
            .unwrap();
    assert!(!v.send(Request::Type(Box::new(edit))));
    press(&mut v, C::Diagram);
    assert!(!v.shows("STALE"));
    assert!(v.shows("test") && !v.shows("web"));
    v.key(Key::Right);
    v.key(Key::Right);
    assert!(v.shows("Default startup"));
    press(&mut v, C::ShowSource);
    assert_eq!(&new[v.ui.source_position().unwrap().selection()], "other");
    assert_eq!(fs::read(f.0.join(NAME)).unwrap(), COMPOSE.as_bytes());
    v.discard();
}

#[test]
fn external_write_refuses_jump_without_moving_the_caret_or_writing_back() {
    let f = Fixture::new();
    let mut v = project(&f, COMPOSE);
    let before = v.ui.source_position().unwrap();
    press(&mut v, C::Diagram);
    fs::write(f.0.join(NAME), "services: {}\n").unwrap();
    press(&mut v, C::ShowSource);
    assert!(v.shows("STALE") && !visible(&v, C::ShowSource));
    press(&mut v, C::Refresh);
    assert!(v.shows("Disk changed"));
    v.key(Key::Escape);
    assert_eq!(v.ui.source_position().unwrap(), before);
    assert_eq!(fs::read(f.0.join(NAME)).unwrap(), b"services: {}\n");
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}

#[test]
fn private_positions_and_notes_survive_restart_without_creating_tasks() {
    let f = Fixture::new();
    let mut v = project(&f, COMPOSE);
    press(&mut v, C::Diagram);
    press(&mut v, C::Nudge(0, 1));
    assert!(v.shows("Your position") && v.shows("(0, 16)"));
    click(&mut v, C::New);
    v.input_text("probe");
    assert!(!v.ui.board_allows_close());
    v.paint();
    assert!(v.shows("Apply or cancel"));
    v.key(Key::Enter);
    assert!(v.shows("Your note") && v.shows("probe"));
    press(&mut v, C::ShowSource);
    assert!(v.shows("Save annotations"));
    v.key(Key::Escape);
    assert_eq!(v.ui.frame().focus(), Some(target(C::Back)));
    v.key(Key::Enter);
    v.session(|s| assert!(s.plan().unwrap().service_annotations().is_empty()));
    v.key(Key::Save);
    assert!(v.shows("Private annotations saved"));
    v.key(Key::Escape);
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
    drop(v);
    let mut v = View::new(start(&f.0).unwrap());
    press(&mut v, C::Diagram);
    assert!(v.shows("probe") && v.shows("(0, 16)"));
    click(&mut v, C::Reset);
    assert!(v.shows("Auto layout"));
    v.key(Key::Escape);
    v.key(Key::Tab);
    v.key(Key::Enter);
    press(&mut v, C::Open);
    assert!(v.shows("Sample"));
    v.session(|s| {
        let p = s.plan().unwrap();
        assert!(p.tasks().is_empty());
        assert_eq!(p.service_annotations()[0].position().unwrap().y, 16);
    });
    v.key(Key::Escape);
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
    assert_eq!(fs::read(f.0.join(NAME)).unwrap(), COMPOSE.as_bytes());
}

#[test]
fn external_change_keeps_unsaved_annotation_and_refuses_publication() {
    let f = Fixture::new();
    let mut v = project(&f, COMPOSE);
    press(&mut v, C::Diagram);
    press(&mut v, C::New);
    v.input_text("retained");
    v.key(Key::Enter);
    fs::write(f.0.join(NAME), "services: {}\n").unwrap();
    v.key(Key::Save);
    assert!(v.shows("STALE") && v.shows("Save refused"));
    assert!(!v.ui.board_allows_close());
    v.paint();
    v.key(Key::Tab);
    v.key(Key::Enter);
    v.session(|s| assert!(s.plan().unwrap().service_annotations().is_empty()));
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}

#[test]
fn minimum_size_contrast_and_obsolete_input_cannot_retarget_evidence() {
    let f = Fixture::new();
    let mut v = project(&f, COMPOSE);
    press(&mut v, C::Diagram);
    let old = v.ui.capture(Input::Key(Key::Board(C::ShowSource))).unwrap();
    for (w, h) in [(480, 320), (590, 340), (715, 370), (900, 400)] {
        v.ui.resize(w, h).unwrap();
        v.ui.set_high_contrast(true);
        let mut pixels = vec![0; (w * h) as usize];
        for action in [
            C::Center,
            C::ZoomIn,
            C::ZoomIn,
            C::ZoomOut,
            C::ZoomOut,
            C::ZoomOut,
            C::ZoomOut,
            C::Center,
        ] {
            let receipt = v.ui.begin_paint(&mut pixels).unwrap();
            v.ui.finish_paint(
                receipt,
                PaintResult::FullClient {
                    width: w,
                    height: h,
                },
            )
            .unwrap();
            let frame = v.ui.frame();
            assert!(frame.focus().is_some());
            for item in frame.items() {
                let b = item.bounds;
                assert!(b.x + b.width <= w && b.y + b.height <= h);
                if !matches!(
                    item.target,
                    Target::Command(Key::Board(C::Canvas | C::Pick(Dependency(_))))
                ) {
                    assert_eq!(
                        frame.hit(b.x + b.width / 2, b.y + b.height / 2),
                        Some(item.target)
                    );
                }
            }
            let p = v.ui.capture(Input::Key(Key::Board(action))).unwrap();
            v.ui.dispatch(p).unwrap();
        }
    }
    v.ui.resize(1040, 610).unwrap();
    v.paint();
    assert!(v.ui.dispatch(old).is_err());
    assert!(v.ui.board_allows_close());
    v.commands.collect(&mut v.ui);
    assert!(!v.complete());
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}

#[test]
fn first_error_has_no_graph_or_leaked_values_and_remains_closable() {
    let f = Fixture::new();
    let mut v = project(
        &f,
        "services:\n  $not-a-name:\n    environment: [PRIVATE_VALUE]\n",
    );
    press(&mut v, C::Diagram);
    assert!(v.shows("No previous result") && !v.shows("PRIVATE_VALUE"));
    assert!(!visible(&v, C::ShowSource) && !visible(&v, C::Pick(Service(0))));
    click(&mut v, C::Editor);
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}

#[test]
fn stale_note_submission_preserves_field_and_keeps_close_guard() {
    let f = Fixture::new();
    let mut v = project(&f, COMPOSE);
    press(&mut v, C::Diagram);
    press(&mut v, C::New);
    v.input_text(" ");
    v.key(Key::Enter);
    assert!(v.shows("clear the whole field"));
    v.input_text("private");
    fs::write(f.0.join(NAME), "services: {}\n").unwrap();
    v.key(Key::Enter);
    assert!(v.shows("STALE") && v.shows("private"));
    assert!(!v.ui.board_allows_close());
    v.paint();
    v.key(Key::Escape);
    v.key(Key::Escape);
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}

#[test]
fn dragging_another_service_selects_it_but_cancelled_drags_and_panning_never_edit() {
    let f = Fixture::new();
    let mut v = project(&f, COMPOSE);
    press(&mut v, C::Diagram);
    let b =
        v.ui.frame()
            .items()
            .iter()
            .find(|i| i.target == target(C::Pick(Service(1))))
            .unwrap()
            .bounds;
    let (x, y) = (b.x + 14, b.y + 22);
    assert!(!v.dispatch(Input::Press { x, y }));
    assert!(v.ui.board_motion(None));
    v.paint();
    assert!(!v.dispatch(Input::Release { x, y: y + 42 }));
    assert!(!visible(&v, C::Save));
    assert!(!v.dispatch(Input::Press { x, y }));
    assert!(v.ui.board_motion(Some((x, y + 42))));
    v.paint();
    assert!(!v.dispatch(Input::Release { x, y: y + 42 }));
    assert!(v.shows("Your position") && v.shows("(280, 42)"));
    assert_eq!(v.ui.frame().focus(), Some(target(C::Row(1))));
    v.key(Key::Save);
    press(&mut v, C::Pan(-1, -1));
    assert!(!visible(&v, C::Save));
    v.key(Key::Escape);
    v.session(|s| {
        let p = s.plan().unwrap();
        assert_eq!(p.service_annotations()[0].service(), "db");
        assert_eq!(p.service_annotations()[0].position().unwrap().y, 42);
    });
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}

#[test]
fn unrelated_service_on_route_never_creates_two_apparent_dependencies() {
    use rustide_editor::planning::MapPosition;
    let f = Fixture::new();
    let text = "services:\n  web:\n    depends_on: [db]\n  cache: {}\n  db: {}\n";
    let mut v = project(&f, text);
    v.session(|s| {
        let mut plan = s.plan().unwrap();
        for (name, x) in [("web", -224), ("cache", 0), ("db", 224)] {
            plan.set_service_annotation(
                std::path::Path::new(NAME),
                name,
                Some(MapPosition { x, y: 0 }),
                "",
            )
            .unwrap();
        }
        s.save_plan(&mut plan).unwrap();
    });
    press(&mut v, C::Diagram);
    for i in 0..3 {
        assert!(visible(&v, C::Pick(Service(i))));
    }
    for (a, b) in [(0, 1), (1, 2)] {
        let (x, y) = midpoint(&v, a, b);
        assert_eq!(v.ui.frame().hit(x, y), Some(target(C::Canvas)));
    }
    v.key(Key::Right);
    v.key(Key::Right);
    assert!(v.shows("Route hidden"));
    press(&mut v, C::ShowSource);
    assert_eq!(&text[v.ui.source_position().unwrap().selection()], "db");
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}

fn midpoint(v: &View, a: usize, b: usize) -> (u32, u32) {
    let node = |i| {
        v.ui.frame()
            .items()
            .iter()
            .find(|it| it.target == target(C::Pick(Service(i))))
            .unwrap()
            .bounds
    };
    let (a, b) = (node(a), node(b));
    ((a.x + a.width + b.x) / 2, a.y + a.height / 2)
}
