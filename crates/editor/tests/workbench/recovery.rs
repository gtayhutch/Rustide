use super::*;
use rustide_editor::workbench::{
    FileControl, RecoveryControl::*, RecoveryDecision::*, SourceInput, TabAction, Target::Recovery,
};

fn draft(saved: &str, local: &str) -> Workbench<'static> {
    let input = SourceInput::draft_comparison_preview("demo", saved.into(), local.into()).unwrap();
    Workbench::from_source(input.prepare().unwrap(), 480, 320).unwrap()
}

fn shown(ui: &Workbench<'_>, label: &str) -> bool {
    ui.frame().labels().iter().any(|l| l.text == label)
}

#[test]
fn draft_comparison_has_no_writes_and_navigates_beyond_the_first_excerpt() {
    let mut ui = center();
    route(&mut ui, Input::Key(Key::Tab));
    assert_eq!(ui.frame().focus(), Some(Recovery(Compare)));
    route(&mut ui, Input::Key(Key::Enter));
    assert_eq!(
        ui.take_tab_request().unwrap().action(),
        TabAction::CompareDraft
    );
    let context = "line\n".repeat(20);
    let mut ui = draft(
        &format!("\u{feff}one\r\n{context}old tail"),
        &format!("二\n{context}new tail 🦀"),
    );
    for label in ["BOM", "CRLF", "LF", "二", "+", "−"] {
        assert!(shown(&ui, label), "{label}");
    }
    for t in [
        Target::Save,
        Target::File(FileControl::SaveCopy),
        Recovery(Confirm),
        Recovery(Choose(Restore)),
        Recovery(Choose(Rescue)),
        Recovery(Choose(Discard)),
    ] {
        assert_eq!(ui.capture(Input::Activate(t)).err(), Some(Error::Hidden));
    }
    assert_eq!(ui.capture(Input::Text('x')).err(), Some(Error::Hidden));
    for key in [
        Key::SaveCopy,
        Key::Compare,
        Key::CloseTab,
        Key::ShowPalette,
        Key::NextChange,
    ] {
        route(&mut ui, Input::Key(key));
    }
    assert!(shown(&ui, "old tail") && shown(&ui, "EOF"));
    route(&mut ui, Input::Key(Key::Right));
    assert!(ui.frame().labels().iter().any(|l| l.text.contains('🦀')));
    let Rect { x, y, .. } = rect(&ui, Target::File(FileControl::Previous));
    route(&mut ui, Input::Press { x, y });
    route(&mut ui, Input::Release { x, y });
    assert!(shown(&ui, "二") && shown(&ui, "Column 1"));
    let pending = ui.capture(Input::Key(Key::NextChange)).unwrap();
    route(&mut ui, Input::Cancel);
    assert!(matches!(ui.dispatch(pending), Err(Error::Stale)));
    assert_eq!(ui.frame().focus(), Some(Recovery(Row(0))));
    assert!(ui.take_tab_request().is_none());
}

#[test]
fn draft_comparison_limits_inputs_and_marks_the_bounded_fallback() {
    assert!(matches!(
        SourceInput::draft_comparison_preview("bad\u{202e}name", String::new(), String::new()),
        Err(Error::InvalidDestination)
    ));
    assert!(matches!(
        SourceInput::draft_comparison_preview(
            "large",
            String::new(),
            "x".repeat(16 * 1024 * 1024 + 1)
        ),
        Err(Error::SourceLimit)
    ));
    let middle = "\n".repeat(8192);
    let mut ui = draft(&format!("first{middle}old"), &format!("new{middle}last"));
    assert!(
        ui.frame()
            .labels()
            .iter()
            .any(|l| l.text.contains("Paired in order"))
    );
    assert!(shown(&ui, "first") && shown(&ui, "new"));
    route(&mut ui, Input::Key(Key::PreviousChange));
    assert!(shown(&ui, "old") && shown(&ui, "last"));
    route(&mut ui, Input::Key(Key::NextChange));
    assert!(shown(&ui, "first") && shown(&ui, "new"));
}

#[test]
fn empty_draft_comparison_and_resize_keep_controls_visible_and_disjoint() {
    let mut ui = draft("", "");
    assert!(shown(&ui, "Identical bytes"));
    assert_eq!(ui.frame().items().len(), 1);
    route(&mut ui, Input::Key(Key::Tab));
    assert_eq!(ui.frame().focus(), Some(Target::File(FileControl::Back)));
    let mut ui = draft("gone", "");
    for (w, h) in [
        (480, 320),
        (481, 321),
        (810, 420),
        (1040, 610),
        (4096, 2012),
    ] {
        ui.resize(w, h).unwrap();
        assert!(shown(&ui, "gone"));
        for item in ui.frame().items() {
            let b = item.bounds;
            assert_eq!(ui.frame().hit(b.x, b.y), Some(item.target));
            assert_eq!(
                ui.frame().hit(b.x + b.width - 1, b.y + b.height - 1),
                Some(item.target)
            );
        }
        for b in ui
            .frame()
            .labels()
            .iter()
            .map(|l| l.bounds)
            .chain(ui.frame().tiles().iter().map(|t| t.bounds))
        {
            assert!(b.width > 0 && b.height > 0 && b.x + b.width <= w && b.y + b.height <= h);
        }
    }
}

#[test]
fn draft_wheel_is_scoped_to_a_continuously_active_shared_viewport() {
    use rustide_editor::workbench::PaintResult;
    let text = format!("start\n{}end", "line\n".repeat(20));
    let mut ui = draft(&text, &text);
    let wheel = |x, y, units| Input::SourceWheel { x, y, units };
    let fraction = wheel(100, 150, 119);
    let rest = wheel(400, 150, 1);
    route(&mut ui, fraction);
    assert!(shown(&ui, "start"));
    route(&mut ui, rest);
    assert!(!shown(&ui, "start"));
    route(
        &mut ui,
        Input::Scroll {
            x: 400,
            y: 150,
            rows: -1,
        },
    );
    route(&mut ui, fraction);
    route(&mut ui, wheel(400, 20, 1));
    route(&mut ui, rest);
    assert!(shown(&ui, "start"));
    for reset in 0..3 {
        route(&mut ui, Input::Key(Key::Home));
        route(&mut ui, fraction);
        match reset {
            0 => {
                ui.set_active(false);
                ui.set_active(true);
            }
            1 => ui.resize(480, 320).unwrap(),
            _ => {
                ui.invalidate_surface();
                let paint = ui.begin_paint(&mut vec![0; 480 * 320]).unwrap();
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
        route(&mut ui, rest);
        assert!(shown(&ui, "start"));
    }
}

fn center() -> Workbench<'static> {
    Workbench::from_source(SourceInput::recovery_preview().prepare().unwrap(), 480, 320).unwrap()
}

#[test]
fn disk_requests_require_matching_input_and_visible_approval() {
    let mut ui = center();
    for _ in 0..2 {
        route(&mut ui, Input::Key(Key::Tab));
    }
    assert_eq!(ui.frame().focus(), Some(Recovery(Choose(InspectDisk))));
    route(&mut ui, Input::Key(Key::Enter));
    assert_eq!(ui.frame().focus(), Some(Recovery(Path)));
    for c in "deploy/compose.yaml".chars() {
        assert!(ui.capture(Input::Activate(Recovery(Confirm))).is_err());
        route(&mut ui, Input::Text(c));
    }
    route(&mut ui, Input::Key(Key::Enter));
    assert!(ui.take_tab_request().is_none());
    let pending = ui.capture(Input::Activate(Recovery(Confirm))).unwrap();
    ui.set_active(false);
    ui.set_active(true);
    assert!(matches!(ui.dispatch(pending), Err(Error::Stale)));
    assert!(ui.take_tab_request().is_none());
    assert_eq!(ui.frame().focus(), Some(Recovery(Row(0))));
    route(&mut ui, Input::Activate(Recovery(Choose(InspectDisk))));
    assert!(ui.capture(Input::Activate(Recovery(Confirm))).is_err());
    for c in "deploy/compose.yaml".chars() {
        route(&mut ui, Input::Text(c));
    }
    route(&mut ui, Input::Key(Key::BackTab));
    assert_eq!(ui.frame().focus(), Some(Recovery(Confirm)));
    route(&mut ui, Input::Key(Key::Enter));
    assert_eq!(
        ui.take_tab_request().unwrap().action(),
        TabAction::Resolve(InspectDisk)
    );
    assert!(ui.take_tab_request().is_none());
}

#[test]
fn disk_and_saved_pairs_have_separate_alignments_and_no_write_controls() {
    let display =
        SourceInput::draft_disk_preview("demo", "removed\nnew".into(), "new".into(), "new".into())
            .unwrap();
    let mut ui = Workbench::from_source(display.prepare().unwrap(), 480, 320).unwrap();
    assert!(shown(&ui, "Identical bytes"));
    route(&mut ui, Input::Key(Key::Tab));
    let switch = Target::File(FileControl::SwitchReference);
    assert_eq!(ui.frame().focus(), Some(switch));
    route(&mut ui, Input::Key(Key::Enter));
    assert!(shown(&ui, "removed") && shown(&ui, "1 changed row"));
    let pending = ui
        .capture(Input::Activate(Target::File(FileControl::Next)))
        .unwrap();
    let b = rect(&ui, switch);
    route(&mut ui, Input::Press { x: b.x, y: b.y });
    route(&mut ui, Input::Release { x: b.x, y: b.y });
    assert_eq!(ui.frame().focus(), Some(switch));
    assert!(shown(&ui, "Identical bytes") && !shown(&ui, "removed"));
    assert!(matches!(ui.dispatch(pending), Err(Error::Stale)));
    for target in [
        Target::Save,
        Target::File(FileControl::SaveCopy),
        Recovery(Choose(Restore)),
        Recovery(Choose(Rescue)),
        Recovery(Confirm),
    ] {
        assert_eq!(
            ui.capture(Input::Activate(target)).err(),
            Some(Error::Hidden)
        );
    }
    route(&mut ui, Input::Key(Key::SaveCopy));
    route(&mut ui, Input::Key(Key::Escape));
    assert_eq!(ui.frame().focus(), Some(Recovery(Row(0))));
    assert!(ui.take_tab_request().is_none());
    assert!(matches!(
        SourceInput::draft_disk_preview(
            "demo",
            String::new(),
            String::new(),
            "x".repeat(16 * 1024 * 1024 + 1)
        ),
        Err(Error::SourceLimit)
    ));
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
    route(&mut ui, Input::Key(Key::Compare));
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
