#![forbid(unsafe_code)]

use rustide_editor::Document;
use rustide_editor::compose::{Analysis, Input as Source};
use rustide_editor::workbench::{Error, Input, Key, Rect, Reveal, Target, Workbench};

const EXAMPLE: &str = concat!(
    "# 会社\r\nservices:\r\n  worker:\r\n    depends_on:\r\n      db:\r\n",
    "        condition: service_healthy\r\n  db:\r\n",
    "    healthcheck:\r\n      test: [CMD, private_probe]\r\n",
);

fn fixture(text: &str) -> (Source, Analysis) {
    let d = Document::new(text);
    let source = Source::new("compose.yaml", &d.snapshot()).unwrap();
    let facts = source.analyze().unwrap();
    (source, facts)
}

fn route(ui: &mut Workbench<'_>, input: Input) -> Option<Reveal> {
    let pending = ui.capture(input).unwrap();
    ui.dispatch(pending).unwrap()
}

fn rect(ui: &Workbench<'_>, target: Target) -> Rect {
    ui.frame()
        .items()
        .iter()
        .find(|r| r.target == target)
        .unwrap()
        .bounds
}

#[test]
fn pointer_keys_and_accessibility_reach_the_same_reference_not_a_declaration() {
    let (source, facts) = fixture(EXAMPLE);
    let mut ui = Workbench::new(&facts, 1100, 660).unwrap();
    let id = Target::Dependency(0);
    let Rect { x, y, .. } = rect(&ui, id);
    assert!(route(&mut ui, Input::Press { x, y }).is_none());
    let click = route(&mut ui, Input::Release { x, y }).unwrap();
    assert_eq!(ui.frame().focus(), Some(id));
    let accessible = route(&mut ui, Input::Activate(id)).unwrap();
    route(&mut ui, Input::Key(Key::Escape));
    assert_eq!(ui.frame().focus(), Some(Target::Service(0)));
    route(&mut ui, Input::Key(Key::Tab));
    assert_eq!(ui.frame().focus(), Some(Target::Declaration));
    route(&mut ui, Input::Key(Key::Down));
    let keyboard = route(&mut ui, Input::Key(Key::Enter)).unwrap();
    for jump in [click, accessible, keyboard] {
        assert_eq!(jump.evidence().resolve(&source), Some("db"));
        assert_eq!(
            jump.evidence().range(),
            facts.dependencies()[0].target_source().range()
        );
    }
    assert!(
        ui.frame()
            .labels()
            .iter()
            .all(|run| !run.text.contains("private_probe"))
    );
}

#[test]
fn deferred_actions_cannot_cross_views_resize_or_focus_round_trips() {
    let (_, facts) = fixture(EXAMPLE);
    let mut ui = Workbench::new(&facts, 1100, 660).unwrap();
    let mut other = Workbench::new(&facts, 1100, 660).unwrap();
    let click = || Input::Activate(Target::Declaration);
    let old = ui.capture(click()).unwrap();
    assert_eq!(other.dispatch(old).err(), Some(Error::Stale));
    let old = ui.capture(click()).unwrap();
    ui.resize(1100, 660).unwrap();
    assert_eq!(ui.dispatch(old).err(), Some(Error::Stale));
    let old = ui.capture(click()).unwrap();
    ui.set_active(false);
    assert_eq!(ui.frame().focus(), None);
    assert_eq!(ui.capture(click()).err(), Some(Error::Inactive));
    ui.set_active(true);
    assert_eq!(ui.dispatch(old).err(), Some(Error::Stale));
    let old = ui.capture(click()).unwrap();
    route(&mut ui, Input::Key(Key::Tab));
    route(&mut ui, Input::Key(Key::BackTab));
    assert_eq!(ui.dispatch(old).err(), Some(Error::Stale));
}

#[test]
fn a_quick_click_can_arrive_in_one_frame_and_capture_loss_cancels_it() {
    let (_, facts) = fixture(EXAMPLE);
    let mut ui = Workbench::new(&facts, 980, 520).unwrap();
    let Rect { x, y, .. } = rect(&ui, Target::Dependency(0));
    let down = ui.capture(Input::Press { x, y }).unwrap();
    let up = ui.capture(Input::Release { x, y }).unwrap();
    assert!(ui.dispatch(down).unwrap().is_none());
    assert!(ui.dispatch(up).unwrap().is_some());
    route(&mut ui, Input::Press { x, y });
    let late = ui.capture(Input::Release { x, y }).unwrap();
    route(&mut ui, Input::Cancel);
    assert_eq!(ui.dispatch(late).err(), Some(Error::Stale));
    assert!(route(&mut ui, Input::Release { x, y }).is_none());
}

#[test]
fn release_outside_a_held_item_or_after_blur_has_no_action() {
    let (_, facts) = fixture(EXAMPLE);
    let mut ui = Workbench::new(&facts, 480, 320).unwrap();
    let Rect { x, y, .. } = rect(&ui, Target::Declaration);
    let down = Input::Press { x, y };
    let up = Input::Release { x, y };
    route(&mut ui, down);
    assert!(route(&mut ui, Input::Release { x: u32::MAX, y }).is_none());
    assert!(route(&mut ui, up).is_none());
    route(&mut ui, down);
    ui.set_active(false);
    ui.set_active(true);
    assert!(route(&mut ui, up).is_none());
    assert!(route(&mut ui, Input::Activate(Target::Service(1))).is_none());
    assert_eq!(
        ui.capture(Input::Activate(Target::Dependency(0))).err(),
        Some(Error::Hidden)
    );
    assert_eq!(
        route(&mut ui, Input::Activate(Target::Declaration))
            .unwrap()
            .evidence()
            .line(),
        7
    );
}

#[test]
fn focusing_and_rebinding_repaint_the_same_pixels_as_a_fresh_frame() {
    let (_, facts) = fixture(EXAMPLE);
    let mut ui = Workbench::new(&facts, 840, 360).unwrap();
    let mut pixels = vec![0; 840 * 360];
    ui.frame().paint(&mut pixels).unwrap();
    let original = pixels.clone();
    route(&mut ui, Input::Key(Key::Down));
    ui.frame().paint(&mut pixels).unwrap();
    assert!(original != pixels);
    assert!(
        ui.frame()
            .items()
            .iter()
            .all(|r| !matches!(r.target, Target::Dependency(_)))
    );
    let declaration = route(&mut ui, Input::Key(Key::Enter)).unwrap();
    assert_eq!(
        declaration.evidence().range(),
        facts.services()[1].declaration().range()
    );
    route(&mut ui, Input::Key(Key::Escape));
    route(&mut ui, Input::Key(Key::Up));
    ui.frame().paint(&mut pixels).unwrap();
    assert!(original == pixels);
}

#[test]
fn missing_services_still_navigate_to_the_reference_and_never_gain_a_node() {
    let (source, facts) = fixture("services:\n  app:\n    depends_on:\n      - absent\n");
    let mut ui = Workbench::new(&facts, 640, 480).unwrap();
    assert_eq!(ui.frame().items().len(), 3);
    assert!(
        ui.frame()
            .items()
            .iter()
            .any(|r| r.name.contains("Missing target"))
    );
    let jump = route(&mut ui, Input::Activate(Target::Dependency(0))).unwrap();
    assert_eq!(jump.evidence().resolve(&source), Some("absent"));
    assert_eq!(
        ui.capture(Input::Activate(Target::Service(1))).err(),
        Some(Error::Hidden)
    );
}

#[test]
fn limits_fail_before_writing_and_relayout_keeps_the_focused_row_visible() {
    let mut text = String::from("services:\n  api:\n    depends_on:\n");
    for i in 0..50 {
        text += &format!("      - target{i}\n");
    }
    for i in 0..50 {
        text += &format!("  target{i}:\n    image: local\n");
    }
    let (_, facts) = fixture(&text);
    assert!(matches!(
        Workbench::new(&facts, u32::MAX, 640),
        Err(Error::Size)
    ));
    let mut ui = Workbench::new(&facts, 1220, 724).unwrap();
    route(&mut ui, Input::Key(Key::Tab));
    route(&mut ui, Input::Key(Key::End));
    let end = Target::Dependency(49);
    assert_eq!(ui.frame().focus(), Some(end));
    for (w, h) in [
        (480, 320),
        (839, 465),
        (840, 460),
        (1200, 650),
        (3840, 2160),
    ] {
        ui.resize(w, h).unwrap();
        let frame = ui.frame();
        let _ = rect(&ui, end);
        for item in frame.items() {
            let r = item.bounds;
            assert!(r.x + r.width <= w && r.y + r.height <= h);
            assert_eq!(frame.hit(r.x, r.y), Some(item.target));
            assert_eq!(
                frame.hit(r.x + r.width - 1, r.y + r.height - 1),
                Some(item.target)
            );
            assert_ne!(frame.hit(r.x + r.width, r.y), Some(item.target));
        }
        let mut tiny = [42; 10];
        assert_eq!(frame.paint(&mut tiny), Err(Error::Buffer));
        assert_eq!(tiny, [42; 10]);
        let mut pixels = vec![0; (w * h) as usize];
        frame.paint(&mut pixels).unwrap();
        assert!(pixels.iter().all(|p| *p != 0));
    }
    let stale = ui.capture(Input::Activate(end)).unwrap();
    assert_eq!(ui.resize(0, 0), Err(Error::Size));
    assert_eq!(ui.dispatch(stale).err(), Some(Error::Stale));
    assert_eq!(
        ui.capture(Input::Key(Key::Enter)).err(),
        Some(Error::Inactive)
    );
    ui.resize(500, 350).unwrap();
    assert_eq!(ui.frame().focus(), Some(end));
    route(&mut ui, Input::Key(Key::Escape));
    route(&mut ui, Input::Key(Key::End));
    assert_eq!(ui.frame().focus(), Some(Target::Service(50)));
    let _ = rect(&ui, Target::Service(50));
}
