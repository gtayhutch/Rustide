use super::*;
use TabDecision::*;
use rustide_editor::workbench::{PaintResult, TabAction, TabDecision, TabStrip};

fn preview() -> TabStrip {
    TabStrip::preview(
        &[
            ("src/lib.rs", true),
            ("tests/lib.rs", false),
            ("compose.yaml", true),
            ("資料\n\u{202e}.txt", false),
        ],
        2,
    )
    .unwrap()
}

#[test]
fn four_compact_tabs_have_separate_close_targets_and_an_isolated_prompt() {
    let (_, facts) = fixture(EXAMPLE);
    let mut ui = Workbench::new(&facts, 480, 320).unwrap();
    ui.set_tabs(preview());
    assert!(ui.frame().items()[0].name.contains("src/lib.rs"));
    assert!(ui.frame().items()[0].name.contains("unsaved"));
    for i in 0..4 {
        for target in [Target::Tab(i), Target::CloseTab(i)] {
            let b = rect(&ui, target);
            assert!(b.width >= 28 && b.height >= 28);
            assert_eq!(ui.frame().hit(b.x, b.y), Some(target));
            assert_eq!(
                ui.frame().hit(b.x + b.width - 1, b.y + b.height - 1),
                Some(target)
            );
        }
    }
    assert!(
        ui.frame()
            .items()
            .iter()
            .all(|item| !item.name.contains(['\n', '\u{202e}']))
    );
    let Rect { x, y, .. } = rect(&ui, Target::CloseTab(0));
    let select = rect(&ui, Target::Tab(0));
    route(&mut ui, Input::Press { x, y });
    route(&mut ui, Input::Release { x: select.x, y });
    assert!(ui.take_tab_request().is_none());
    let late = ui.capture(Input::Activate(Target::CloseTab(1))).unwrap();
    route(&mut ui, Input::Press { x, y });
    route(&mut ui, Input::Release { x, y });
    assert!(matches!(ui.dispatch(late), Err(Error::Stale)));
    assert_eq!(ui.frame().focus(), Some(Target::Decision(Cancel)));
    assert!(
        ui.frame()
            .labels()
            .iter()
            .any(|l| l.text.contains("src/lib.rs"))
    );
    assert!(
        ui.frame()
            .items()
            .iter()
            .all(|i| matches!(i.target, Target::Decision(_)))
    );
    assert!(matches!(
        ui.capture(Input::Activate(Target::Tab(1))),
        Err(Error::Hidden)
    ));
    assert!(!ui.frame().hit_divider(ui.frame().divider().position, 140));
    for key in [Key::NextTab, Key::CloseTab, Key::Enter] {
        press(&mut ui, key);
    }
    assert_eq!(ui.frame().focus(), Some(Target::Service(0)));
    assert!(ui.take_tab_request().is_none());
    press(&mut ui, Key::CloseTab);
    press(&mut ui, Key::Tab);
    let stale = ui.capture(Input::Key(Key::Enter)).unwrap();
    ui.set_active(false);
    ui.set_active(true);
    assert!(matches!(ui.dispatch(stale), Err(Error::Stale)));
    assert_eq!(ui.frame().focus(), Some(Target::Service(0)));
    assert!(ui.take_tab_request().is_none());
}

#[test]
fn delayed_paints_and_lost_surfaces_never_confirm_a_decision() {
    let mut ui = Workbench::from_tabs(preview(), 480, 320).unwrap();
    let mut pixels = vec![0; 480 * 320];
    let ok = PaintResult::FullClient {
        width: 480,
        height: 320,
    };
    ui.invalidate_surface();
    let start = ui.take_repaint(&mut pixels).unwrap().unwrap();
    ui.finish_paint(start, ok).unwrap();
    press(&mut ui, Key::CloseTab);
    let dialog = ui.take_repaint(&mut pixels).unwrap().unwrap();
    assert!(matches!(
        ui.capture(Input::Key(Key::Enter)),
        Err(Error::Unpresented)
    ));
    ui.set_tabs(preview());
    assert_eq!(ui.finish_paint(dialog, ok), Err(Error::Stale));
    let next = ui.take_repaint(&mut pixels).unwrap().unwrap();
    ui.finish_paint(next, ok).unwrap();
    assert_eq!(ui.frame().focus(), Some(Target::Tab(2)));
    press(&mut ui, Key::CloseTab);
    let dialog = ui.take_repaint(&mut pixels).unwrap().unwrap();
    ui.finish_paint(dialog, ok).unwrap();
    press(&mut ui, Key::BackTab);
    assert_eq!(ui.frame().focus(), Some(Target::Decision(Discard)));
    let late = ui.take_repaint(&mut pixels).unwrap().unwrap();
    assert_eq!(
        ui.finish_paint(late, PaintResult::Partial),
        Err(Error::Unpresented)
    );
    let retry = ui.begin_paint(&mut pixels).unwrap();
    ui.finish_paint(retry, ok).unwrap();
    assert_eq!(ui.frame().focus(), Some(Target::Tab(2)));
    press(&mut ui, Key::Enter);
    assert!(ui.take_tab_request().is_none());
}

#[test]
fn tab_gestures_and_semantic_activation_use_one_snapshot_and_a_single_request() {
    assert!(TabStrip::preview(&[("x", false); 5], 0).is_err());
    assert!(TabStrip::preview(&[("x", false)], 1).is_err());
    let mut ui = Workbench::from_tabs(preview(), 840, 330).unwrap();
    let rect = rect(&ui, Target::Tab(1));
    let x = rect.x;
    let y = rect.y;
    route(&mut ui, Input::Press { x, y });
    let pending = ui.capture(Input::Release { x, y }).unwrap();
    ui.set_tabs(preview());
    assert!(matches!(ui.dispatch(pending), Err(Error::Stale)));
    route(&mut ui, Input::Release { x, y });
    assert!(ui.take_tab_request().is_none());
    route(&mut ui, Input::Press { x, y });
    route(&mut ui, Input::Release { x, y });
    assert_eq!(
        ui.take_tab_request().unwrap().action(),
        TabAction::Select(1)
    );
    assert!(ui.frame().items().is_empty());
    assert!(matches!(
        ui.capture(Input::Key(Key::NextTab)),
        Err(Error::Inactive)
    ));
    ui.set_tabs(preview());
    press(&mut ui, Key::CloseTab);
    press(&mut ui, Key::Escape);
    assert!(ui.take_tab_request().is_none());
    route(&mut ui, Input::Activate(Target::CloseTab(0)));
    let stale = ui
        .capture(Input::Activate(Target::Decision(Discard)))
        .unwrap();
    press(&mut ui, Key::Escape);
    press(&mut ui, Key::CloseTab);
    assert!(matches!(ui.dispatch(stale), Err(Error::Stale)));
    press(&mut ui, Key::Down);
    press(&mut ui, Key::Enter);
    assert_eq!(
        ui.take_tab_request().unwrap().action(),
        TabAction::Close(2, Save)
    );
}
