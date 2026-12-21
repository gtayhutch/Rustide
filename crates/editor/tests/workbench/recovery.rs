use super::*;
use rustide_editor::workbench::{
    RecoveryControl::*, RecoveryDecision::*, SourceInput, TabAction, Target::Recovery,
};

fn center() -> Workbench<'static> {
    Workbench::from_source(SourceInput::recovery_preview().prepare().unwrap(), 480, 320).unwrap()
}
#[test]
fn recovery_confirmation_is_cancel_first_and_ignores_a_second_click_or_orphan_release() {
    let mut ui = center();
    let Rect { x, y, .. } = rect(&ui, Recovery(Choose(Discard)));
    for _ in 0..2 {
        route(&mut ui, Input::Press { x, y });
        route(&mut ui, Input::Release { x, y });
    }
    assert!(ui.take_tab_request().is_none());
    assert_eq!(ui.frame().focus(), Some(Recovery(Cancel)));
    route(&mut ui, Input::Key(Key::Enter));
    assert!(ui.take_tab_request().is_none());
    assert!(matches!(
        ui.capture(Input::Activate(Recovery(Confirm))),
        Err(Error::Hidden)
    ));
    route(&mut ui, Input::Activate(Recovery(Choose(Discard))));
    let Rect { x, y, .. } = rect(&ui, Recovery(Confirm));
    route(&mut ui, Input::Press { x, y });
    let stale = ui.capture(Input::Release { x, y }).unwrap();
    ui.set_active(false);
    ui.set_active(true);
    assert!(matches!(ui.dispatch(stale), Err(Error::Stale)));
    route(&mut ui, Input::Release { x, y });
    assert!(ui.take_tab_request().is_none());
}

#[test]
fn compact_recovery_pages_and_confines_focus_and_actions_to_the_selected_item() {
    let mut ui = center();
    route(&mut ui, Input::Key(Key::End));
    assert!(matches!(ui.frame().focus(), Some(Recovery(Row(_)))));
    assert!(
        ui.capture(Input::Activate(Recovery(Choose(Restore))))
            .is_err()
    );
    route(&mut ui, Input::Key(Key::Tab));
    assert_eq!(ui.frame().focus(), Some(Recovery(Choose(Publish))));
    route(&mut ui, Input::Key(Key::Enter));
    route(&mut ui, Input::Key(Key::Tab));
    assert_eq!(ui.frame().focus(), Some(Recovery(Confirm)));
    route(&mut ui, Input::Key(Key::Enter));
    assert_eq!(
        ui.take_tab_request().unwrap().action(),
        TabAction::Resolve(Publish)
    );
    assert!(ui.take_tab_request().is_none());
    assert!(matches!(
        ui.capture(Input::Key(Key::Enter)),
        Err(Error::Inactive)
    ));
}

#[test]
fn path_entry_is_exact_bounded_and_disarmed_when_presentation_fails() {
    use rustide_editor::workbench::PaintResult;
    let mut ui = center();
    let path = "deploy/compose.yaml";
    route(&mut ui, Input::Activate(Recovery(Choose(Restore))));
    for c in path.chars().chain(['\u{202e}']).chain(path.chars()) {
        route(&mut ui, Input::Text(c));
    }
    assert!(ui.capture(Input::Activate(Recovery(Confirm))).is_err());
    route(&mut ui, Input::Key(Key::Backspace));
    for c in "x".repeat(121).chars().chain(path.chars()) {
        route(&mut ui, Input::Text(c));
    }
    assert!(ui.capture(Input::Activate(Recovery(Confirm))).is_err());
    route(&mut ui, Input::Key(Key::Backspace));
    for c in path.chars() {
        route(&mut ui, Input::Text(c));
    }
    let choice = ui.capture(Input::Activate(Recovery(Confirm))).unwrap();
    let mut pixels = vec![0; 480 * 320];
    let transfer = ui.begin_paint(&mut pixels).unwrap();
    assert_eq!(
        ui.finish_paint(transfer, PaintResult::Partial),
        Err(Error::Unpresented)
    );
    assert!(matches!(ui.dispatch(choice), Err(Error::Stale)));
    assert_eq!(ui.frame().focus(), Some(Recovery(Row(0))));
    assert!(ui.take_tab_request().is_none());
}

#[test]
fn list_pages_and_confirmation_controls_are_visible_disjoint_and_resize_safe() {
    let mut ui = center();
    for (w, h) in [
        (480, 320),
        (520, 405),
        (739, 509),
        (740, 510),
        (1040, 610),
        (4096, 2012),
    ] {
        ui.resize(w, h).unwrap();
        route(&mut ui, Input::Key(Key::Home));
        route(&mut ui, Input::Key(Key::PageDown));
        route(&mut ui, Input::Key(Key::End));
        let first = rect(&ui, Recovery(Choose(Discard)));
        for page in 0..2 {
            let f = ui.frame();
            for b in f
                .items()
                .iter()
                .map(|i| i.bounds)
                .chain(f.labels().iter().map(|l| l.bounds))
                .chain(f.tiles().iter().map(|t| t.bounds))
            {
                assert!(b.x + b.width <= w && b.y + b.height <= h && b.width > 0 && b.height > 0);
            }
            for item in f.items() {
                let b = item.bounds;
                assert_eq!(f.hit(b.x, b.y), Some(item.target));
                assert_eq!(
                    f.hit(b.x + b.width - 1, b.y + b.height - 1),
                    Some(item.target)
                );
            }
            if page == 0 {
                route(&mut ui, Input::Activate(Recovery(Choose(Discard))));
            }
        }
        let confirm = rect(&ui, Recovery(Confirm));
        assert!(confirm.y + confirm.height <= first.y);
        let decision = ui.capture(Input::Activate(Recovery(Confirm))).unwrap();
        ui.resize(w, h).unwrap();
        assert!(matches!(ui.dispatch(decision), Err(Error::Stale)));
        assert!(ui.take_tab_request().is_none());
    }
}

#[test]
fn rescue_displays_the_whole_destination_and_separates_review_from_creation() {
    let name = "a".repeat(120);
    assert!(SourceInput::rescue_preview(&(name.clone() + "b")).is_err());
    for (w, h) in [(480, 320), (485, 324), (563, 409), (564, 410), (1040, 610)] {
        let mut ui = center();
        ui.resize(w, h).unwrap();
        route(&mut ui, Input::Activate(Recovery(Choose(Rescue))));
        for c in "new".chars() {
            route(&mut ui, Input::Text(c));
        }
        let review = rect(&ui, Recovery(ReviewPath));
        ui.set_source(
            SourceInput::rescue_preview(&name)
                .unwrap()
                .prepare()
                .unwrap(),
        );
        let create = rect(&ui, Recovery(Confirm));
        assert!(review.x + review.width <= create.x);
        assert_eq!(ui.frame().focus(), Some(Recovery(Cancel)));
        let visible: String = ui
            .frame()
            .labels()
            .iter()
            .filter(|label| label.text.starts_with('a'))
            .map(|label| label.text.as_str())
            .collect();
        assert_eq!(visible, name);
        route(
            &mut ui,
            Input::Press {
                x: review.x,
                y: review.y,
            },
        );
        route(
            &mut ui,
            Input::Release {
                x: review.x,
                y: review.y,
            },
        );
        assert!(ui.take_tab_request().is_none());
        let chosen = ui.capture(Input::Activate(Recovery(Confirm))).unwrap();
        ui.set_active(false);
        ui.set_active(true);
        assert!(matches!(ui.dispatch(chosen), Err(Error::Stale)));
        assert!(ui.capture(Input::Activate(Recovery(Confirm))).is_err());
    }
}
