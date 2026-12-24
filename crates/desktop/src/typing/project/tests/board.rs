use super::*;
mod map;

#[test]
fn opening_the_board_is_an_explicit_non_repeating_command() {
    let keys = ModifiersState::CONTROL | ModifiersState::SHIFT;
    let key = Logical::Character("B".into());
    assert!(shortcut(&key, keys, false).is_some());
    assert!(shortcut(&key, keys, true).is_none());
    assert!(shortcut(&key, keys | ModifiersState::ALT, false).is_none());
}

use rustide_editor::{
    planning::{Stage, TaskId},
    workbench::{Rect, board::Control},
};

fn target(c: Control) -> Target {
    Target::Command(Key::Board(c))
}
fn rect(v: &View, c: Control) -> Rect {
    v.ui.frame()
        .items()
        .iter()
        .find(|i| i.target == target(c))
        .unwrap()
        .bounds
}
fn selected(v: &View) -> TaskId {
    let Some(Target::Command(Key::Board(Control::Card(id)))) = v.ui.frame().focus() else {
        panic!("no selected card")
    };
    id
}
fn click(v: &mut View, c: Control) {
    let b = rect(v, c);
    let (x, y) = (b.x + 10, b.y + 12);
    v.commands
        .dispatch(&mut v.ui, Input::Press { x, y })
        .unwrap();
    if !v.ui.awaiting_release() {
        v.paint()
    }
    assert!(!v.dispatch(Input::Release { x, y }));
}

fn drag(v: &mut View, id: TaskId, x: u32, y: u32) {
    let b = rect(v, Control::Card(id));
    assert!(!v.dispatch(Input::Press {
        x: b.x + 12,
        y: b.y + 12
    }));
    assert!(v.ui.board_motion(Some((x, y))));
    v.paint();
    assert!(!v.dispatch(Input::Release { x, y }));
}

fn open_board(f: &Fixture) -> View {
    let mut v = View::new(start(&f.0).unwrap());
    click(&mut v, Control::Open);
    assert!(v.ui.board_open());
    assert!(!v.ui.is_typing_view());
    assert!(v.shows("Project board"));
    v
}

#[test]
fn keyboard_board_moves_and_explicit_completion_survive_restart() {
    let f = Fixture::new();
    let mut v = open_board(&f);
    v.session(|s| assert!(s.plan().unwrap().tasks().is_empty()));
    let first = selected(&v);
    let before = rect(&v, Control::Card(first));
    v.key(Key::Down);
    assert!(rect(&v, Control::Card(first)).y > before.y);
    v.key(Key::Home);
    assert_eq!(rect(&v, Control::Card(first)), before);
    v.key(Key::BackTab);
    let review = selected(&v);
    let original = rect(&v, Control::Card(review));
    v.key(Key::Enter);
    for label in [
        "Card details",
        "Waiting for probe results",
        "Verified",
        "Unresolved",
        "Pending",
        "No probe result yet",
        "Last outcome",
    ] {
        assert!(v.shows(label), "{label}");
    }
    v.key(Key::Escape);
    v.key(Key::Right);
    assert!(v.shows("Mark card done?"));
    assert_eq!(v.ui.frame().focus(), Some(target(Control::Back)));
    v.key(Key::Enter);
    assert_eq!(selected(&v), review);
    assert_eq!(rect(&v, Control::Card(review)), original);
    v.key(Key::Right);
    v.key(Key::Tab);
    assert_eq!(v.ui.frame().focus(), Some(target(Control::Confirm)));
    v.key(Key::Enter);
    assert_eq!(selected(&v), review);
    assert!(v.shows("Unsaved"));
    v.session(|s| assert!(s.plan().unwrap().tasks().is_empty()));
    v.key(Key::Save);
    assert!(v.shows("Saved"));
    assert_eq!(selected(&v), review);
    v.key(Key::Escape);
    assert!(v.ui.is_typing_view());
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
    let mut v = open_board(&f);
    v.session(move |s| {
        let plan = s.plan().unwrap();
        let done = plan.column(Stage::Done).next().unwrap();
        assert_eq!(done.id(), review);
        assert!(done.card_status().blocked);
        assert_eq!(done.card_status().unresolved, 1);
    });
    v.key(Key::BackTab);
    assert_eq!(selected(&v), review);
    v.key(Key::Left);
    v.key(Key::Save);
    v.session(move |s| {
        assert_eq!(
            s.plan().unwrap().task(review).unwrap().stage(),
            Stage::Review
        )
    });
    v.key(Key::Escape);
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
    assert_eq!(fs::read(f.0.join(NAME)).unwrap(), BEFORE.as_bytes());
}

#[test]
fn pointer_drops_use_displayed_gaps_and_cannot_confirm_completion() {
    let f = Fixture::new();
    let mut v = open_board(&f);
    let first = selected(&v);
    v.key(Key::Tab);
    let second = selected(&v);
    let b = rect(&v, Control::Card(second));
    drag(&mut v, first, b.x + 18, b.y + b.height);
    assert_eq!(rect(&v, Control::Card(first)), b);
    let w = v.ui.frame().size().0;
    drag(&mut v, first, w - 90, b.y);
    assert!(v.shows("Mark card done?"));
    click(&mut v, Control::Back);
    assert_eq!(rect(&v, Control::Card(first)), b);
    click(&mut v, Control::Card(first));
    let ask = rect(&v, Control::Finish);
    click(&mut v, Control::Finish);
    let confirm = rect(&v, Control::Confirm);
    assert!(confirm.x + confirm.width <= ask.x);
    click(&mut v, Control::Confirm);
    assert!(rect(&v, Control::Card(first)).x > w - 240);
    click(&mut v, Control::Save);
    v.session(move |s| {
        let plan = s.plan().unwrap();
        assert_eq!(plan.column(Stage::Done).next().unwrap().id(), first);
        assert_eq!(plan.column(Stage::Backlog).next().unwrap().id(), second);
    });
    click(&mut v, Control::Editor);
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}

#[test]
fn losing_focus_cancels_drag_and_retires_presented_completion() {
    let f = Fixture::new();
    let mut v = open_board(&f);
    v.key(Key::BackTab);
    let id = selected(&v);
    let b = rect(&v, Control::Card(id));
    assert!(!v.dispatch(Input::Press {
        x: b.x + 10,
        y: b.y + 10
    }));
    assert!(v.ui.board_motion(None));
    v.paint();
    assert!(!v.dispatch(Input::Release { x: 960, y: 170 }));
    assert_eq!(selected(&v), id);
    v.key(Key::Right);
    v.key(Key::Tab);
    let old = v.ui.capture(Input::Key(Key::Enter)).unwrap();
    v.ui.set_active(false);
    v.ui.set_active(true);
    v.paint();
    assert!(v.ui.dispatch(old).is_err());
    assert_eq!(selected(&v), id);
    v.key(Key::Right);
    v.ui.resize(480, 320).unwrap();
    assert_eq!(selected(&v), id);
    v.ui.resize(1040, 610).unwrap();
    v.paint();
    assert_eq!(rect(&v, Control::Card(id)), b);
    v.key(Key::Escape);
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}

#[test]
fn unsaved_board_and_editor_close_have_separate_decisions() {
    let f = Fixture::new();
    let mut v = View::new(start(&f.0).unwrap());
    v.insert("local");
    let pos = v.ui.source_position();
    v.key(Key::Board(Control::Open));
    v.key(Key::Right);
    let (tx, _) = std::sync::mpsc::sync_channel(1);
    let mut host = Host::new(Profile::Project, tx, None);
    host.busy = false;
    assert!(host.begin_close(&mut v.ui));
    v.paint();
    assert!(v.shows("Unsaved board"));
    assert!(!host.waiting());
    assert_eq!(v.ui.frame().focus(), Some(target(Control::Back)));
    v.key(Key::Enter);
    v.key(Key::Save);
    v.key(Key::Escape);
    assert_eq!(v.ui.source_position(), pos);
    v.discard();
    assert_eq!(fs::read(f.0.join(NAME)).unwrap(), BEFORE.as_bytes());
}

#[test]
fn competing_plan_save_keeps_working_copy_and_blocks_blind_retry() {
    let f = Fixture::new();
    let mut v = open_board(&f);
    let id = selected(&v);
    v.key(Key::Right);
    let moved = rect(&v, Control::Card(id));
    v.session(|s| {
        let mut p = s.plan().unwrap();
        p.create("Different plan", "Keep the published version")
            .unwrap();
        s.save_plan(&mut p).unwrap();
    });
    v.key(Key::Save);
    assert!(v.shows("Save failed"));
    assert_eq!(rect(&v, Control::Card(id)), moved);
    v.key(Key::Save);
    assert!(!v.commands.ready());
    v.key(Key::Escape);
    v.key(Key::Tab);
    v.key(Key::Enter);
    v.key(Key::Board(Control::Open));
    assert!(v.shows("Different plan"));
    v.key(Key::Escape);
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}

#[test]
fn creating_a_card_is_bounded_and_keeps_duplicate_titles_distinct() {
    let f = Fixture::new();
    let mut v = open_board(&f);
    let original = selected(&v);
    click(&mut v, Control::New);
    click(&mut v, Control::Create);
    assert!(v.shows("Enter both"));
    v.input_text("Startup notese\u{301}");
    v.ui.erase_board_char(crate::text::selectable);
    v.paint();
    assert!(!v.ui.board_allows_close());
    v.paint();
    assert!(v.shows("before closing"));
    for value in [
        "Wait for a healthy database",
        "Verify startup",
        "Preserve the probe",
    ] {
        v.key(Key::Tab);
        v.input_text(value);
    }
    click(&mut v, Control::Create);
    let id = selected(&v);
    assert_ne!(id, original);
    v.key(Key::Enter);
    assert!(v.shows("Verify startup"));
    assert!(v.shows("Preserve the probe"));
    v.key(Key::Escape);
    v.key(Key::Save);
    v.session(move |s| {
        let plan = s.plan().unwrap();
        let t = plan.task(id).unwrap();
        assert_eq!(t.title(), plan.task(original).unwrap().title());
        assert_eq!(t.stage(), Stage::Backlog);
        assert_eq!(t.card_status().pending, 2);
        assert_eq!(t.goal(), "Wait for a healthy database");
    });
    v.key(Key::Board(Control::New));
    v.input_text(&"🦀".repeat(33));
    assert!(v.shows("Field full"));
    v.key(Key::Escape);
    v.key(Key::Escape);
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}

#[test]
fn narrow_board_keeps_focus_and_confirmation_on_visible_controls() {
    use rustide_editor::workbench::PaintResult;
    let f = Fixture::new();
    let mut v = open_board(&f);
    let ui = &mut v.ui;
    for (w, h) in [
        (480, 320),
        (589, 340),
        (590, 450),
        (720, 417),
        (923, 610),
        (924, 610),
    ] {
        ui.resize(w, h).unwrap();
        ui.set_high_contrast(true);
        let mut pixels = vec![0; w as usize * h as usize];
        let mut show = |ui: &mut Workbench<'_>| {
            let receipt = ui.begin_paint(&mut pixels).unwrap();
            ui.finish_paint(
                receipt,
                PaintResult::FullClient {
                    width: w,
                    height: h,
                },
            )
            .unwrap();
            assert!(ui.frame().focus().is_some());
            for item in ui.frame().items() {
                let b = item.bounds;
                assert_eq!(ui.frame().hit(b.x, b.y), Some(item.target));
                assert_eq!(
                    ui.frame().hit(b.x + b.width - 1, b.y + b.height - 1),
                    Some(item.target)
                );
            }
        };
        show(ui);
        for key in [
            Key::BackTab,
            Key::Right,
            Key::PageDown,
            Key::Tab,
            Key::Escape,
            Key::Tab,
            Key::Board(Control::New),
            Key::Escape,
        ] {
            let pending = ui.capture(Input::Key(key)).unwrap();
            ui.dispatch(pending).unwrap();
            show(ui);
            if key == Key::Right {
                assert_eq!(ui.frame().focus(), Some(target(Control::Back)));
            }
        }
    }
    v.ui.resize(1040, 610).unwrap();
    v.paint();
    v.key(Key::Escape);
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}
