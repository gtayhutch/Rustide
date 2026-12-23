#![forbid(unsafe_code)]

#[path = "workbench/divider.rs"]
mod divider;
#[path = "workbench/palette.rs"]
mod palette;
#[path = "workbench/recovery.rs"]
mod recovery;
#[path = "workbench/source.rs"]
mod source;
#[path = "workbench/tabs.rs"]
mod tabs;
#[path = "workbench/versions.rs"]
mod versions;

use rustide_editor::Document;
use rustide_editor::compose::{Analysis, Input as Source};
use rustide_editor::workbench::{Error, Input, Key, Pane, Rect, Reveal, Target, Workbench};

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
fn the_keyboard_target_has_a_continuous_outline_even_when_selection_stays_put() {
    let (_, facts) = fixture(EXAMPLE);
    let mut ui = Workbench::new(&facts, 900, 540).unwrap();
    let mut pixels = vec![0; 900 * 540];
    for target in [
        Target::Service(0),
        Target::Declaration,
        Target::Dependency(0),
    ] {
        assert_eq!(ui.frame().focus(), Some(target));
        let b = rect(&ui, target);
        ui.frame().paint(&mut pixels).unwrap();
        let top = (b.y * 900 + b.x) as usize;
        assert!(
            pixels[top..top + b.width as usize]
                .iter()
                .all(|&v| v == 0xff003bb5)
        );
        route(
            &mut ui,
            Input::Key(if target == Target::Service(0) {
                Key::Tab
            } else {
                Key::Down
            }),
        );
    }
}

#[test]
fn high_contrast_keeps_controls_legible_and_marks_only_the_active_target() {
    use rustide_editor::workbench::TabStrip;
    fn luminance(rgb: u32) -> f64 {
        let linear = |shift: u32| {
            let v = f64::from((rgb >> shift) & 255) / 255.;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(16) + 0.7152 * linear(8) + 0.0722 * linear(0)
    }
    let (_, facts) = fixture(EXAMPLE);
    let mut ui = Workbench::new(&facts, 480, 320).unwrap();
    ui.set_tabs(TabStrip::preview(&[("compose.yaml", true), ("test", false)], 0).unwrap());
    ui.set_high_contrast(true);
    for scale in [1., 1.25, 1.5, 2.] {
        let (w, h) = ((480. * scale) as u32, (320. * scale) as u32);
        ui.resize_scaled(w, h, scale).unwrap();
        let mut pixels = vec![0; (w * h) as usize];
        for key in [
            Key::Tab,
            Key::ShowPalette,
            Key::Down,
            Key::Escape,
            Key::CloseTab,
            Key::Tab,
            Key::Escape,
        ] {
            press(&mut ui, key);
            let frame = ui.frame();
            if key == Key::Down {
                assert!(matches!(frame.focus(), Some(Target::Command(_))));
            }
            if key == Key::CloseTab {
                assert!(matches!(frame.focus(), Some(Target::Decision(_))));
            }
            let focus = rect(&ui, frame.focus().unwrap());
            frame.paint(&mut pixels).unwrap();
            let at = |x, y| pixels[(w * y + x) as usize];
            let b = frame.viewport().physical_rect(focus);
            let inner = frame.viewport().physical_rect(Rect {
                x: focus.x + 2,
                y: focus.y + 2,
                width: focus.width - 4,
                height: focus.height - 4,
            });
            for (r, color) in [(b, 0xff000000), (inner, 0xffffdc00)] {
                let right = r.x + r.width - 1;
                let bottom = r.y + r.height - 1;
                for x in r.x..=right {
                    assert_eq!(at(x, r.y), color);
                    assert_eq!(at(x, bottom), color);
                }
                for y in r.y..=bottom {
                    assert_eq!(at(r.x, y), color);
                    assert_eq!(at(right, y), color);
                }
            }
            // Sample the actual composited background before glyph blending.
            for label in frame.labels() {
                let r = frame.viewport().physical_rect(label.bounds);
                let bg = at(r.x + r.width / 2, r.y + r.height / 2);
                let (a, b) = (luminance(label.argb), luminance(bg));
                assert!(
                    (a.max(b) + 0.05) / (a.min(b) + 0.05) >= 7.,
                    "{key:?} {:?} on {bg:x}",
                    label.text
                );
            }
        }
        ui.set_active(false);
        ui.frame().paint(&mut pixels).unwrap();
        assert!(!pixels.contains(&0xffffdc00));
        ui.set_active(true);
    }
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
    assert_eq!(
        ui.frame()
            .items()
            .iter()
            .filter(|item| item.target != Target::Palette)
            .count(),
        3
    );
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
fn scaled_layout_and_pointer_edges_agree_at_fractional_sizes() {
    use rustide_editor::workbench::{PaintResult, Viewport};

    let (_, facts) = fixture(EXAMPLE);
    let mut ui = Workbench::new(&facts, 840, 460).unwrap();
    ui.invalidate_surface();
    for scale in [1.0, 1.25, 1.5, 2.0, 3.0] {
        let (w, h) = ((840.0 * scale) as u32 + 1, (460.0 * scale) as u32 + 1);
        ui.resize_scaled(w, h, scale).unwrap();
        let grid = ui.frame().viewport();
        assert_eq!(grid.physical_size(), (w, h));
        assert_eq!(grid.logical_size(), ui.frame().size());
        let mut pixels = vec![0; (w * h) as usize];
        let attempt = ui.take_repaint(&mut pixels).unwrap().unwrap();
        assert!(!pixels.contains(&0));
        ui.finish_paint(
            attempt,
            PaintResult::FullClient {
                width: w,
                height: h,
            },
        )
        .unwrap();
        let (lw, lh) = grid.logical_size();
        for x in 0..lw {
            let r = grid.physical_rect(Rect {
                x,
                y: 0,
                width: 1,
                height: lh,
            });
            assert_eq!(r.height, h);
            for px in r.x..r.x + r.width {
                assert_eq!(
                    grid.logical_point(px as f64 + 0.99, h as f64 - 0.1),
                    Some((x, lh - 1))
                );
            }
        }
        for item in ui.frame().items() {
            let r = grid.physical_rect(item.bounds);
            let (x, y) = grid
                .logical_point((r.x + r.width - 1) as f64, (r.y + r.height - 1) as f64)
                .unwrap();
            assert_eq!(ui.frame().hit(x, y), Some(item.target));
        }
        assert_eq!(grid.logical_point(-0.01, 0.0), None);
        assert_eq!(grid.logical_point(w as f64, 0.0), None);
        assert_eq!(grid.logical_point(0.0, f64::NAN), None);
    }
    assert!(Viewport::new(5120, 3072, 1.0).is_ok());
    for scale in [0.0, f64::NAN, f64::INFINITY] {
        assert!(Viewport::new(800, 600, scale).is_err());
    }
}

#[test]
fn frame_budget_accepts_5k_and_rejects_excess_before_painting() {
    let (_, facts) = fixture(EXAMPLE);
    let ui = Workbench::new(&facts, 5120, 2880).unwrap();
    let mut pixels = vec![0; 5120 * 2880];
    ui.frame().paint(&mut pixels).unwrap();
    assert!(pixels.iter().all(|&p| p != 0));
    assert!(matches!(
        Workbench::new(&facts, 5120, 3073),
        Err(Error::Size)
    ));
    assert!(matches!(
        Workbench::new(&facts, u32::MAX, u32::MAX),
        Err(Error::Size)
    ));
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

fn large() -> (Source, Analysis) {
    let mut text =
        String::from("services:\n  seed:\n    depends_on:\n      - api\n  api:\n    depends_on:\n");
    for i in 0..24 {
        text += &format!("      - worker{i}\n");
    }
    for i in 0..24 {
        text += &format!("  worker{i}:\n    image: local\n");
    }
    fixture(&text)
}

fn wheel(ui: &mut Workbench<'_>, pane: Pane, rows: i32) {
    let Rect { x, y, .. } = ui.frame().pane(pane).bounds();
    assert!(route(ui, Input::Scroll { x, y, rows }).is_none());
}

fn press(ui: &mut Workbench<'_>, key: Key) {
    assert!(route(ui, Input::Key(key)).is_none());
}

#[test]
fn scrolling_preserves_selection_and_hidden_focus_cannot_open_a_file() {
    let (source, facts) = large();
    let mut ui = Workbench::new(&facts, 480, 320).unwrap();
    press(&mut ui, Key::Down);
    assert_eq!(ui.frame().pane(Pane::Services).visible(), 0..3);
    assert_eq!(ui.frame().pane(Pane::Dependencies).visible(), 0..1);
    let queued = ui.capture(Input::Activate(Target::Service(1))).unwrap();
    wheel(&mut ui, Pane::Services, i32::MAX);
    assert_eq!(ui.frame().pane(Pane::Services).visible(), 23..26);
    assert_eq!(ui.frame().keyboard_pane(), Some(Pane::Services));
    assert_eq!(ui.frame().focus(), None);
    assert_eq!(
        ui.capture(Input::Activate(Target::Service(1))).err(),
        Some(Error::Hidden)
    );
    assert_eq!(ui.frame().pane(Pane::Dependencies).total(), 24);
    let b = rect(&ui, Target::Service(25));
    assert_eq!(ui.frame().hit(b.x, b.y), Some(Target::Service(25)));
    wheel(&mut ui, Pane::Dependencies, i32::MAX);
    assert_eq!(ui.frame().pane(Pane::Dependencies).visible(), 23..24);
    press(&mut ui, Key::Enter);
    assert_eq!(ui.frame().focus(), Some(Target::Service(1)));
    assert_eq!(ui.frame().pane(Pane::Dependencies).visible(), 23..24);
    let reveal = route(&mut ui, Input::Key(Key::Enter)).unwrap();
    assert_eq!(reveal.evidence().resolve(&source), Some("api"));
    wheel(&mut ui, Pane::Services, i32::MIN);
    assert_eq!(ui.dispatch(queued).err(), Some(Error::Stale));
    press(&mut ui, Key::Down);
    assert_eq!(ui.frame().focus(), Some(Target::Dependency(24)));
    wheel(&mut ui, Pane::Dependencies, i32::MIN);
    assert_eq!(ui.frame().focus(), None);
    press(&mut ui, Key::Enter);
    assert_eq!(ui.frame().focus(), Some(Target::Dependency(24)));
    let jump = route(&mut ui, Input::Key(Key::Enter)).unwrap();
    assert_eq!(jump.evidence().resolve(&source), Some("worker23"));
    assert_eq!(
        jump.evidence().range(),
        facts.dependencies()[24].target_source().range()
    );
}

#[test]
fn page_keys_use_the_focused_panes_edges_then_move_one_viewport() {
    let (_, facts) = large();
    let mut ui = Workbench::new(&facts, 480, 320).unwrap();
    for (key, i) in [
        (Key::PageDown, 2),
        (Key::PageDown, 5),
        (Key::PageUp, 3),
        (Key::PageUp, 0),
    ] {
        press(&mut ui, key);
        assert_eq!(ui.frame().focus(), Some(Target::Service(i)));
    }
    press(&mut ui, Key::Down);
    press(&mut ui, Key::Tab);
    for i in 1..=24 {
        press(&mut ui, Key::PageDown);
        assert_eq!(ui.frame().focus(), Some(Target::Dependency(i)));
    }
    press(&mut ui, Key::PageDown);
    assert_eq!(ui.frame().focus(), Some(Target::Dependency(24)));
    ui.resize(1160, 680).unwrap();
    assert_eq!(ui.frame().pane(Pane::Dependencies).visible(), 19..24);
    for i in [20, 15, 10, 5, 1] {
        press(&mut ui, Key::PageUp);
        assert_eq!(ui.frame().focus(), Some(Target::Dependency(i)));
    }
    press(&mut ui, Key::PageUp);
    assert_eq!(ui.frame().focus(), Some(Target::Declaration));
    press(&mut ui, Key::PageDown);
    assert_eq!(ui.frame().focus(), Some(Target::Dependency(5)));
    press(&mut ui, Key::PageDown);
    assert_eq!(ui.frame().pane(Pane::Dependencies).visible(), 5..10);
    press(&mut ui, Key::Escape);
    press(&mut ui, Key::Down);
    assert_eq!(ui.frame().pane(Pane::Dependencies).visible(), 0..0);
    press(&mut ui, Key::Tab);
    press(&mut ui, Key::PageDown);
    assert_eq!(ui.frame().focus(), Some(Target::Declaration));
    press(&mut ui, Key::Escape);
    press(&mut ui, Key::Up);
    assert_eq!(ui.frame().pane(Pane::Dependencies).visible(), 0..5);
}

#[test]
fn wheel_targets_only_a_pane_and_cancels_pointer_capture_even_at_a_limit() {
    let (_, facts) = large();
    let mut ui = Workbench::new(&facts, 480, 320).unwrap();
    let split = ui.frame().pane(Pane::Services).bounds().width;
    for (x, y) in [
        (split, 120),
        (20, 55),
        (10, 284),
        (u32::MAX, 120),
        (100, 320),
    ] {
        route(&mut ui, Input::Scroll { x, y, rows: 1 });
        assert_eq!(ui.frame().pane(Pane::Services).visible(), 0..3);
    }
    let Rect { x, y, .. } = rect(&ui, Target::Service(1));
    route(&mut ui, Input::Press { x, y });
    let late = ui.capture(Input::Release { x, y }).unwrap();
    wheel(&mut ui, Pane::Services, -1);
    assert_eq!(ui.dispatch(late).err(), Some(Error::Stale));
    route(&mut ui, Input::Release { x, y });
    assert_eq!(ui.frame().focus(), Some(Target::Service(0)));
    route(&mut ui, Input::Press { x, y });
    wheel(&mut ui, Pane::Services, 1);
    route(&mut ui, Input::Release { x, y });
    assert_eq!(ui.frame().focus(), None);
    assert_eq!(ui.frame().pane(Pane::Services).visible(), 1..4);
    wheel(&mut ui, Pane::Services, 0);
    assert_eq!(ui.frame().pane(Pane::Services).visible(), 1..4);
    ui.set_active(false);
    assert_eq!(
        ui.capture(Input::Scroll { x, y, rows: 1 }).err(),
        Some(Error::Inactive)
    );
    ui.set_active(true);
    route(&mut ui, Input::Press { x, y });
    route(&mut ui, Input::Release { x, y });
    assert_eq!(ui.frame().focus(), Some(Target::Service(2)));
}

#[test]
fn only_a_confirmed_full_paint_of_the_current_attempt_enables_input() {
    use rustide_editor::workbench::PaintResult::*;
    let (_, facts) = large();
    let mut ui = Workbench::new(&facts, 480, 320).unwrap();
    let mut pixels = vec![0; 480 * 320];
    let full = FullClient {
        width: 480,
        height: 320,
    };
    let Rect { x, y, .. } = rect(&ui, Target::Declaration);
    let enter = Input::Key(Key::Enter);
    let old = ui.capture(enter).unwrap();
    ui.invalidate_surface();
    assert_eq!(ui.dispatch(old).err(), Some(Error::Stale));
    assert_eq!(ui.capture(enter).err(), Some(Error::Unpresented));
    assert_eq!(ui.frame().hit(x, y), None);
    for outcome in [
        Failed,
        Partial,
        FullClient {
            width: 960,
            height: 640,
        },
    ] {
        let attempt = ui.begin_paint(&mut pixels).unwrap();
        assert_eq!(
            ui.capture(Input::Activate(Target::Declaration)).err(),
            Some(Error::Unpresented)
        );
        assert_eq!(ui.finish_paint(attempt, outcome), Err(Error::Unpresented));
        assert_eq!(ui.capture(enter).err(), Some(Error::Unpresented));
    }
    let first = ui.begin_paint(&mut pixels).unwrap();
    let retry = ui.begin_paint(&mut pixels).unwrap();
    assert_eq!(ui.finish_paint(first, full), Err(Error::Stale));
    assert_eq!(ui.capture(enter).err(), Some(Error::Unpresented));
    ui.finish_paint(retry, full).unwrap();
    assert_eq!(ui.frame().hit(x, y), Some(Target::Declaration));
    route(&mut ui, Input::Press { x, y });
    let up = ui.capture(Input::Release { x, y }).unwrap();
    assert_eq!(ui.begin_paint(&mut []).err(), Some(Error::Buffer));
    assert_eq!(ui.dispatch(up).err(), Some(Error::Stale));
    assert_eq!(ui.capture(enter).err(), Some(Error::Unpresented));
    let good = ui.begin_paint(&mut pixels).unwrap();
    ui.finish_paint(good, full).unwrap();
    assert!(route(&mut ui, Input::Release { x, y }).is_none());
    assert_eq!(ui.capture(enter).err(), Some(Error::Unpresented));
}

#[test]
fn paint_confirmation_cannot_cross_focus_resize_scroll_or_views() {
    use rustide_editor::workbench::PaintResult::FullClient;
    let (_, facts) = large();
    let mut a = Workbench::new(&facts, 480, 320).unwrap();
    let mut b = Workbench::new(&facts, 480, 320).unwrap();
    let full = FullClient {
        width: 480,
        height: 320,
    };
    let mut pixels = vec![0; 480 * 320];
    let attempt = a.begin_paint(&mut pixels).unwrap();
    b.invalidate_surface();
    assert_eq!(b.finish_paint(attempt, full), Err(Error::Stale));
    let attempt = a.begin_paint(&mut pixels).unwrap();
    a.set_active(false);
    a.set_active(true);
    assert_eq!(a.finish_paint(attempt, full), Err(Error::Stale));
    let attempt = a.begin_paint(&mut pixels).unwrap();
    assert_eq!(a.resize(0, 0), Err(Error::Size));
    assert_eq!(a.begin_paint(&mut pixels).err(), Some(Error::Inactive));
    a.resize(480, 320).unwrap();
    assert_eq!(a.finish_paint(attempt, full), Err(Error::Stale));
    let attempt = a.begin_paint(&mut pixels).unwrap();
    a.finish_paint(attempt, full).unwrap();
    wheel(&mut a, Pane::Services, 1);
    assert_eq!(
        a.capture(Input::Key(Key::Enter)).err(),
        Some(Error::Unpresented)
    );
    assert_eq!(
        b.capture(Input::Key(Key::Enter)).err(),
        Some(Error::Unpresented)
    );
}

#[test]
fn the_pinned_declaration_never_pages_up_into_a_lower_row() {
    let (_, facts) = large();
    let mut ui = Workbench::new(&facts, 839, 600).unwrap();
    press(&mut ui, Key::Down);
    press(&mut ui, Key::Tab);
    let pending = ui.capture(Input::Activate(Target::Dependency(1))).unwrap();
    wheel(&mut ui, Pane::Dependencies, 8);
    assert_eq!(ui.frame().pane(Pane::Dependencies).visible(), 8..13);
    press(&mut ui, Key::PageUp);
    assert_eq!(ui.frame().focus(), Some(Target::Declaration));
    assert_eq!(ui.frame().pane(Pane::Dependencies).visible(), 0..5);
    assert_eq!(ui.dispatch(pending).err(), Some(Error::Stale));
    press(&mut ui, Key::End);
    for (width, height) in [(840, 600), (4096, 320), (480, 4096), (480, 320), (839, 600)] {
        ui.resize(width, height).unwrap();
        let f = ui.frame();
        assert_eq!(f.focus(), Some(Target::Dependency(24)));
        for pane in [Pane::Services, Pane::Dependencies] {
            let layout = f.pane(pane);
            assert_eq!(
                layout.visible().len(),
                layout.capacity().min(layout.total())
            );
            let indices: Vec<_> = f
                .items()
                .iter()
                .filter_map(|item| match (pane, item.target) {
                    (Pane::Services, Target::Service(i)) => Some(i),
                    (Pane::Dependencies, Target::Dependency(i)) => Some(i - 1),
                    _ => None,
                })
                .collect();
            assert!(indices.into_iter().eq(layout.visible()));
        }
    }
}
