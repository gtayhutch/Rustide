use super::*;
use rustide_editor::workbench::PaintResult::{Failed, FullClient, Partial};

fn send(ui: &mut Workbench<'_>, input: Input) {
    assert!(route(ui, input).is_none());
}

fn grab(ui: &mut Workbench<'_>) {
    let x = ui.frame().divider().position;
    send(ui, Input::Press { x, y: 120 });
    assert!(ui.is_dragging());
}

const FULL: rustide_editor::workbench::PaintResult = FullClient {
    width: 1040,
    height: 610,
};

#[test]
fn grab_offset_survives_a_queued_gesture_and_release_never_opens_a_card() {
    let (_, facts) = large();
    let mut ui = Workbench::new(&facts, 1040, 610).unwrap();
    let d = ui.frame().divider();
    let x = d.position + 3;
    assert!(ui.frame().hit_divider(x, 56));
    assert!(!ui.frame().hit_divider(x, 55));
    assert!(!ui.frame().hit_divider(x, 574));
    assert!(!ui.frame().hit_divider(d.bounds.x + d.bounds.width, 56));
    let pending = [
        Input::Press { x, y: 300 },
        Input::Move { x: x as i32 + 120 },
        Input::Release { x: x + 125, y: 300 },
    ]
    .map(|ev| ui.capture(ev).unwrap());
    let old = ui.capture(Input::Activate(Target::Declaration)).unwrap();
    for event in pending {
        assert!(ui.dispatch(event).unwrap().is_none());
    }
    assert_eq!(ui.frame().divider().position, d.position + 125);
    assert_eq!(ui.frame().focus(), Some(Target::Service(0)));
    assert!(!ui.is_dragging());
    assert_eq!(ui.dispatch(old).err(), Some(Error::Stale));
    ui.resize(480, 320).unwrap();
    assert_eq!(ui.frame().divider().position, ui.frame().divider().maximum);
    // Pushing against the temporary constraint cannot overwrite the preference.
    press(&mut ui, Key::ResizeRight);
    ui.resize(1040, 610).unwrap();
    assert_eq!(ui.frame().divider().position, d.position + 125);
    press(&mut ui, Key::ResetDivider);
    assert_eq!(ui.frame().divider().position, d.position);
    let b = rect(&ui, Target::Declaration);
    send(&mut ui, Input::Press { x: b.x, y: b.y });
    send(&mut ui, Input::Move { x: b.x as i32 + 2 });
    assert!(route(&mut ui, Input::Release { x: b.x + 2, y: b.y }).is_some());
}

#[test]
fn keyboard_and_pointer_share_limits_without_stealing_focus_or_scroll() {
    let (_, facts) = large();
    let mut ui = Workbench::new(&facts, 1040, 610).unwrap();
    press(&mut ui, Key::Down);
    press(&mut ui, Key::Tab);
    press(&mut ui, Key::End);
    wheel(&mut ui, Pane::Services, 5);
    let old = ui.frame().pane(Pane::Services).visible();
    let d = ui.frame().divider();
    press(&mut ui, Key::ResizeRight);
    assert_eq!(ui.frame().divider().position, d.position + 16);
    for _ in 0..40 {
        press(&mut ui, Key::ResizeRight);
    }
    assert_eq!(ui.frame().divider().position, d.maximum);
    assert_eq!(ui.frame().pane(Pane::Dependencies).capacity(), 5);
    assert_eq!(ui.frame().focus(), Some(Target::Dependency(24)));
    assert_eq!(ui.frame().pane(Pane::Services).visible(), old);
    for _ in 0..45 {
        press(&mut ui, Key::ResizeLeft);
    }
    assert_eq!(ui.frame().divider().position, d.minimum);
    assert_eq!(ui.frame().pane(Pane::Dependencies).capacity(), 4);
    assert_eq!(ui.frame().focus(), Some(Target::Dependency(24)));
    wheel(&mut ui, Pane::Dependencies, i32::MIN);
    press(&mut ui, Key::ResetDivider);
    assert_eq!(ui.frame().focus(), None);
    grab(&mut ui);
    send(&mut ui, Input::Move { x: i32::MAX });
    assert_eq!(ui.frame().divider().position, d.maximum);
    send(&mut ui, Input::Move { x: i32::MIN });
    assert_eq!(ui.frame().divider().position, d.minimum);
    send(&mut ui, Input::Cancel);
    assert_eq!(ui.frame().divider().position, d.position);
    assert_eq!(ui.frame().focus(), None);
    assert_eq!(ui.frame().pane(Pane::Services).visible(), old);
}

#[test]
fn delayed_paints_coalesce_until_the_final_drag_position_is_confirmed() {
    let (_, facts) = large();
    let mut ui = Workbench::new(&facts, 1040, 610).unwrap();
    let mut pixels = vec![0; 1040 * 610];
    ui.invalidate_surface();
    let first = ui.take_repaint(&mut pixels).unwrap().unwrap();
    ui.finish_paint(first, FULL).unwrap();
    assert!(ui.take_repaint(&mut pixels).unwrap().is_none());
    grab(&mut ui);
    send(&mut ui, Input::Move { x: 360 });
    let slow = ui.take_repaint(&mut pixels).unwrap().unwrap();
    for x in 361..=440 {
        send(&mut ui, Input::Move { x });
        assert!(ui.take_repaint(&mut []).unwrap().is_none());
    }
    let obsolete = ui.capture(Input::Move { x: 400 }).unwrap();
    send(&mut ui, Input::Release { x: 445, y: 300 });
    assert!(!ui.is_dragging());
    assert_eq!(ui.frame().divider().position, 445);
    assert_eq!(ui.finish_paint(slow, FULL), Err(Error::Stale));
    assert_eq!(
        ui.capture(Input::Key(Key::Enter)).err(),
        Some(Error::Unpresented)
    );
    let final_paint = ui.take_repaint(&mut pixels).unwrap().unwrap();
    assert!(!ui.frame().hit_divider(445, 120));
    ui.finish_paint(final_paint, FULL).unwrap();
    assert!(ui.frame().hit_divider(445, 120));
    assert!(ui.take_repaint(&mut pixels).unwrap().is_none());
    grab(&mut ui);
    assert_eq!(ui.dispatch(obsolete).err(), Some(Error::Stale));
    assert_eq!(ui.frame().divider().position, 445);
}

#[test]
fn loss_and_delayed_failures_restore_the_last_committed_width() {
    let (_, facts) = large();
    for loss in [
        "blur",
        "resize",
        "escape",
        "capture",
        "second",
        "failure",
        "partial",
        "buffer",
        "invalidate",
    ] {
        let mut ui = Workbench::new(&facts, 1040, 610).unwrap();
        let mut pixels = vec![0; 1040 * 610];
        let first = ui.begin_paint(&mut pixels).unwrap();
        ui.finish_paint(first, FULL).unwrap();
        grab(&mut ui);
        send(&mut ui, Input::Move { x: 530 });
        let late = ui.capture(Input::Release { x: 534, y: 120 }).unwrap();
        let slow = ui.take_repaint(&mut pixels).unwrap().unwrap();
        match loss {
            "blur" => {
                ui.set_active(false);
                ui.set_active(true);
            }
            "resize" => ui.resize(1040, 610).unwrap(),
            "escape" => press(&mut ui, Key::Escape),
            "capture" => send(&mut ui, Input::Cancel),
            "second" => send(&mut ui, Input::Press { x: 530, y: 110 }),
            "invalidate" => ui.invalidate_surface(),
            "buffer" => assert_eq!(ui.begin_paint(&mut []).err(), Some(Error::Buffer)),
            _ => {}
        }
        if matches!(loss, "failure" | "partial") {
            let result = if loss == "failure" { Failed } else { Partial };
            assert_eq!(ui.finish_paint(slow, result), Err(Error::Unpresented));
            assert!(ui.take_repaint(&mut pixels).unwrap().is_none());
        } else {
            assert_eq!(ui.finish_paint(slow, FULL), Err(Error::Stale));
        }
        assert!(!ui.is_dragging(), "{loss}");
        assert_eq!(ui.frame().divider().position, 260, "{loss}");
        assert_eq!(ui.dispatch(late).err(), Some(Error::Stale));
        assert_eq!(
            ui.capture(Input::Key(Key::Enter)).err(),
            Some(Error::Unpresented)
        );
        let new = ui.begin_paint(&mut pixels).unwrap();
        ui.finish_paint(new, FULL).unwrap();
        assert!(ui.frame().hit_divider(260, 120));
    }
}

#[test]
fn a_lost_completion_stays_paused_and_old_timers_cannot_stop_a_new_paint() {
    let (_, facts) = large();
    let mut ui = Workbench::new(&facts, 1040, 610).unwrap();
    let mut pixels = vec![0; 1040 * 610];
    let initial = ui.begin_paint(&mut pixels).unwrap();
    let first_timer = initial.watch();
    ui.finish_paint(initial, FULL).unwrap();
    grab(&mut ui);
    let lost = ui.take_repaint(&mut pixels).unwrap().unwrap();
    send(&mut ui, Input::Move { x: 480 });
    assert_eq!(
        ui.capture(Input::Key(Key::Enter)).err(),
        Some(Error::Dragging)
    );
    assert_eq!(
        ui.capture(Input::Activate(Target::Declaration)).err(),
        Some(Error::Dragging)
    );
    assert_eq!(ui.expire_paint(first_timer), Err(Error::Stale));
    assert!(ui.is_dragging());
    ui.expire_paint(lost.watch()).unwrap();
    assert!(!ui.is_dragging());
    assert_eq!(ui.frame().divider().position, 260);
    assert!(ui.take_repaint(&mut pixels).unwrap().is_none());
    assert_eq!(
        ui.capture(Input::Key(Key::Enter)).err(),
        Some(Error::Unpresented)
    );
    let recovered = ui.begin_paint(&mut pixels).unwrap();
    ui.finish_paint(recovered, FULL).unwrap();
    assert_eq!(ui.finish_paint(lost, Failed), Err(Error::Stale));
    assert!(ui.frame().hit_divider(260, 120));
}

#[test]
fn a_wrong_size_or_failed_transfer_cancels_even_if_the_drag_has_moved() {
    let (_, facts) = large();
    let mut pixels = vec![0; 1040 * 610];
    for outcome in [
        Failed,
        Partial,
        FullClient {
            width: 610,
            height: 1040,
        },
    ] {
        let mut ui = Workbench::new(&facts, 1040, 610).unwrap();
        let initial = ui.begin_paint(&mut pixels).unwrap();
        ui.finish_paint(initial, FULL).unwrap();
        grab(&mut ui);
        let first = ui.take_repaint(&mut pixels).unwrap().unwrap();
        send(&mut ui, Input::Move { x: 500 });
        assert_eq!(ui.finish_paint(first, outcome), Err(Error::Unpresented));
        assert!(!ui.is_dragging());
        assert_eq!(ui.frame().divider().position, 260);
        assert!(ui.take_repaint(&mut pixels).unwrap().is_none());
    }
}
