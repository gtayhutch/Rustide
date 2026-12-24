use super::*;
use Control::*;
use rustide_editor::planning::{MapPosition, NodeId};

fn note(v: &mut View, title: &str, body: &str) -> NodeId {
    v.key(Key::Board(New));
    v.input_text(title);
    v.key(Key::Tab);
    v.input_text(body);
    v.key(Key::Tab);
    v.key(Key::Enter);
    node(v)
}

fn node(v: &View) -> NodeId {
    v.ui.frame()
        .items()
        .iter()
        .find_map(|i| match i.target {
            Target::Command(Key::Board(Node(id))) if i.selected => Some(id),
            _ => None,
        })
        .expect("visible map selection")
}

#[test]
fn outline_links_and_conversion_keep_identity_through_board_save_and_restart() {
    let f = Fixture::new();
    let mut v = open_board(&f);
    click(&mut v, Map);
    assert!(v.shows("New note"));
    let a = note(&mut v, "Startup", "Probe");
    let b = note(&mut v, "Startup", "Wait");
    assert_ne!(a, b);
    v.key(Key::Home);
    assert_eq!(node(&v), a);
    v.key(Key::Board(Link));
    v.key(Key::Down);
    v.key(Key::Board(Link));
    v.input_text("motivates");
    v.key(Key::Tab);
    v.key(Key::Enter);
    v.key(Key::Home);
    v.key(Key::Right);
    v.key(Key::Right);
    assert!(v.shows("motivates"));
    v.key(Key::Board(Convert));
    assert!(!v.shows("Create a task?"));
    v.key(Key::Enter);
    assert_eq!(node(&v), b);
    click(&mut v, Convert);
    assert_eq!(v.ui.frame().focus(), Some(target(Back)));
    v.key(Key::Enter);
    assert_eq!(node(&v), b);
    v.key(Key::Board(Convert));
    v.key(Key::Tab);
    v.key(Key::Enter);
    assert_eq!(node(&v), b);
    v.key(Key::Escape);
    let task = selected(&v);
    v.key(Key::Right);
    v.key(Key::Board(Map));
    assert_eq!(node(&v), b);
    v.key(Key::Save);
    assert!(v.shows("Saved"));
    assert_eq!(node(&v), b);
    v.key(Key::Escape);
    v.key(Key::Escape);
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
    let mut v = open_board(&f);
    v.session(move |s| {
        let p = s.plan().unwrap();
        assert_eq!(p.tasks().len(), 7);
        assert_eq!(p.task(task).unwrap().stage(), Stage::Ready);
        assert_eq!(p.task(task).unwrap().goal(), "Wait");
        assert_eq!(p.node(b).unwrap().task, Some(task));
        assert_eq!(p.node(a).unwrap().task, None);
        assert_eq!(p.map_links().len(), 1);
        let l = &p.map_links()[0];
        assert_eq!((l.from(), l.to(), l.label()), (a, b, "motivates"));
    });
    v.key(Key::Board(Map));
    v.key(Key::End);
    assert_eq!(node(&v), b);
    v.key(Key::Escape);
    assert_eq!(selected(&v), task);
    v.key(Key::Escape);
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
    assert_eq!(fs::read(f.0.join(NAME)).unwrap(), BEFORE.as_bytes());
}

fn shift(v: &mut View, id: NodeId, dx: u32, dy: u32, drop: bool) {
    let b = rect(v, Node(id));
    let (x, y) = (b.x + b.width / 2, b.y + b.height / 2);
    assert!(!v.dispatch(Input::Press { x, y }));
    assert!(v.ui.board_motion(Some((x + dx, y + dy))));
    v.paint();
    if !drop {
        assert!(v.ui.board_motion(None));
        v.paint();
    }
    assert!(!v.dispatch(Input::Release {
        x: x + dx,
        y: y + dy
    }));
}

#[test]
fn dragging_zooming_and_keyboard_movement_share_one_placement() {
    let f = Fixture::new();
    let mut v = open_board(&f);
    let id = selected(&v);
    v.key(Key::Board(Map));
    click(&mut v, Place);
    let a = node(&v);
    v.key(Key::Board(Place));
    assert!(v.shows("Placement refused"));
    click(&mut v, ZoomIn);
    let before = rect(&v, Node(a));
    shift(&mut v, a, 50, 25, false);
    assert_eq!(rect(&v, Node(a)), before);
    shift(&mut v, a, 50, 25, true);
    assert_eq!(rect(&v, Node(a)).x, before.x + 50);
    v.key(Key::Board(Nudge(-1, 0)));
    assert_eq!(rect(&v, Node(a)).x, before.x + 30);
    let b = rect(&v, Canvas);
    let (x, y) = (b.x + 16, b.y + 20);
    assert!(!v.dispatch(Input::Press { x, y }));
    assert!(!v.dispatch(Input::Release { x: x + 80, y }));
    assert_eq!(rect(&v, Node(a)).x, before.x + 110);
    click(&mut v, Center);
    assert_eq!(rect(&v, Node(a)), before);
    v.key(Key::Save);
    v.session(move |s| {
        let p = s.plan().unwrap();
        assert_eq!(p.nodes().len(), 1);
        let n = p.node(a).unwrap();
        assert_eq!(n.position, MapPosition { x: 24, y: 20 });
        assert_eq!(n.task, Some(id));
        assert_eq!(p.task(id).unwrap().stage(), Stage::Backlog);
    });
    v.key(Key::Escape);
    assert_eq!(selected(&v), id);
    v.key(Key::Escape);
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}

#[test]
fn pointer_links_cancel_on_focus_change_and_cannot_retarget_a_conversion() {
    let f = Fixture::new();
    let mut v = open_board(&f);
    click(&mut v, Map);
    click(&mut v, New);
    click(&mut v, Create);
    assert!(v.shows("Enter a title"));
    assert!(!v.ui.board_allows_close());
    v.paint();
    v.key(Key::Escape);
    let a = note(&mut v, "Cache", "");
    let b = note(&mut v, "Store", "");
    click(&mut v, Row(0));
    assert_eq!(node(&v), a);
    click(&mut v, Link);
    click(&mut v, Link);
    assert!(v.shows("different destination"));
    click(&mut v, Node(b));
    assert_eq!(v.ui.frame().focus(), Some(target(Row(1))));
    click(&mut v, Link);
    v.input_text("uses");
    v.ui.set_active(false);
    v.ui.set_active(true);
    v.paint();
    click(&mut v, Create);
    assert!(v.shows("refused"));
    v.key(Key::Escape);
    v.key(Key::Board(Convert));
    v.key(Key::Tab);
    let late = v.ui.capture(Input::Key(Key::Enter)).unwrap();
    v.ui.set_high_contrast(true);
    v.paint();
    assert!(v.ui.dispatch(late).is_err());
    assert!(!v.shows("Create a task?"));
    v.key(Key::Save);
    v.session(move |s| {
        let p = s.plan().unwrap();
        assert_eq!(
            (p.tasks().len(), p.nodes().len(), p.map_links().len()),
            (6, 2, 0)
        );
    });
    v.key(Key::Escape);
    v.key(Key::Escape);
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}

#[test]
fn map_conflict_preserves_inspection_without_more_edits_or_blind_save() {
    let f = Fixture::new();
    let mut v = open_board(&f);
    v.key(Key::Board(Map));
    let id = note(&mut v, "Local", "");
    v.session(|s| {
        let mut p = s.plan().unwrap();
        p.create("External", "Keep").unwrap();
        s.save_plan(&mut p).unwrap();
    });
    v.key(Key::Save);
    assert!(v.shows("Save failed"));
    let before = rect(&v, Node(id));
    for c in [Convert, New, Place, Link, Save, Nudge(1, 0)] {
        v.key(Key::Board(c));
    }
    assert_eq!(rect(&v, Node(id)), before);
    assert!(!v.ui.board_allows_close());
    v.paint();
    v.key(Key::Enter);
    assert_eq!(node(&v), id);
    v.key(Key::Escape);
    v.key(Key::Escape);
    v.key(Key::Tab);
    v.key(Key::Enter);
    v.session(|s| {
        let p = s.plan().unwrap();
        assert_eq!(p.tasks()[0].title(), "External");
        assert_eq!(p.nodes().len(), 0);
    });
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}

#[expect(dead_code, reason = "Only the shared map fixture is used by this test")]
#[path = "../../../../../../editor/examples/desktop/fixture.rs"]
mod fixture;

fn populated(f: &Fixture) -> (View, Vec<NodeId>) {
    let mut v = View::new(start(&f.0).unwrap());
    let ids = v.session(|s| {
        let mut p = s.plan().unwrap();
        p.create("Existing", "Unrelated").unwrap();
        let mut m = p.outline();
        let nodes: Vec<_> = (0..fixture::NODES)
            .map(|i| {
                m.add_note(
                    &mut p,
                    &format!("s{i}"),
                    "",
                    MapPosition {
                        x: (i % 25) as i32 * 240,
                        y: (i / 25) as i32 * 96,
                    },
                )
                .unwrap()
            })
            .collect();
        for (i, j) in fixture::edges() {
            p.focus_node(nodes[i])
                .unwrap()
                .connect(&mut p, nodes[j], "waits for")
                .unwrap();
        }
        s.save_plan(&mut p).unwrap();
        nodes
    });
    v.key(Key::Board(Open));
    v.key(Key::Board(Map));
    (v, ids)
}

#[test]
fn five_hundred_nodes_keep_their_links_positions_and_outline_order() {
    let f = Fixture::new();
    let (mut v, ids) = populated(&f);
    assert!(v.shows("500 nodes"));
    assert!(v.shows("1000 links"));
    assert!(v.ui.frame().items().len() < 60);
    v.key(Key::End);
    assert_eq!(node(&v), ids[499]);
    v.key(Key::Right);
    // Last node has two incoming links followed by two outgoing links.
    for _ in 0..3 {
        v.key(Key::Down);
    }
    assert!(v.shows("waits for"));
    v.key(Key::Enter);
    assert_eq!(node(&v), ids[0]);
    click(&mut v, Node(ids[1]));
    assert_eq!(v.ui.frame().focus(), Some(target(Row(1))));
    v.key(Key::Home);
    v.key(Key::Board(Convert));
    click(&mut v, Confirm);
    shift(&mut v, ids[0], 20, 10, true);
    v.key(Key::Escape);
    let id = selected(&v);
    v.key(Key::Right);
    v.key(Key::Save);
    v.session(move |s| {
        let p = s.plan().unwrap();
        assert_eq!(p.task(id).unwrap().stage(), Stage::Ready);
        assert_eq!(p.task(id).unwrap().goal(), "s0");
        assert_eq!(p.node(ids[0]).unwrap().task, Some(id));
        assert_eq!((p.nodes().len(), p.map_links().len()), (500, 1000));
        for (n, (i, j)) in p.map_links().iter().zip(fixture::edges()) {
            assert_eq!((n.from(), n.to(), n.label()), (ids[i], ids[j], "waits for"));
        }
        for (i, n) in p.nodes().enumerate() {
            let pos = if i == 0 {
                MapPosition { x: 20, y: 10 }
            } else {
                MapPosition {
                    x: (i % 25) as i32 * 240,
                    y: (i / 25) as i32 * 96,
                }
            };
            assert_eq!((n.id, n.position), (ids[i], pos));
        }
    });
    v.key(Key::Escape);
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}

#[test]
#[ignore = "release measurement, run serially"]
fn measure_map_frames_and_hit_testing() {
    let f = Fixture::new();
    let (mut v, ids) = populated(&f);
    let mut frames = Vec::new();
    let mut hits = Vec::new();
    let mut peak = 0;
    for round in 0..=20 {
        for key in [
            Key::End,
            Key::Home,
            Key::Right,
            Key::Right,
            Key::Enter,
            Key::Board(ZoomOut),
            Key::Board(Pan(1, 0)),
            Key::Board(Pan(-1, 0)),
            Key::Board(ZoomIn),
            Key::Up,
        ] {
            let time = Instant::now();
            v.key(key);
            let elapsed = time.elapsed();
            let id = node(&v);
            let b = rect(&v, Node(id));
            let frame = v.ui.frame();
            peak = peak.max(frame.items().len());
            let time = Instant::now();
            for _ in 0..256 {
                let hit = std::hint::black_box(frame).hit(b.x + 1, b.y + 1);
                std::hint::black_box(hit);
            }
            let lookup = time.elapsed();
            assert_eq!(frame.hit(b.x + 1, b.y + 1), Some(target(Node(id))));
            if round > 0 {
                frames.push(elapsed.as_nanos());
                hits.push(lookup.as_nanos() / 256);
            }
        }
        assert_eq!(node(&v), ids[0]);
    }
    for (kind, mut series) in [("frame", frames), ("hit_batch_mean", hits)] {
        series.sort_unstable();
        println!(
            "map {kind} n={} peak_items={peak} ns_p50={} ns_p95={} ns_p99={}",
            series.len(),
            series[99],
            series[189],
            series[197]
        );
    }
    v.key(Key::Escape);
    v.key(Key::Escape);
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}

#[test]
fn returning_from_the_board_fits_both_endpoints_without_moving_them() {
    let f = Fixture::new();
    let mut v = open_board(&f);
    v.key(Key::Board(Map));
    v.key(Key::Enter);
    assert_eq!(v.ui.frame().focus(), Some(target(Field(0))));
    v.key(Key::Escape);
    v.key(Key::Board(Place));
    let a = node(&v);
    let b = note(&mut v, "DB", "");
    let r = rect(&v, Node(a));
    let (x, y) = (r.x + 50, r.y + 20);
    assert!(!v.dispatch(Input::Press { x, y }));
    assert!(!v.dispatch(Input::Release {
        x: x - 190,
        y: y - 101
    }));
    v.key(Key::Board(Link));
    v.key(Key::Down);
    v.key(Key::Board(Link));
    v.input_text("waits for");
    v.key(Key::Tab);
    v.key(Key::Enter);
    v.key(Key::Board(Convert));
    click(&mut v, Confirm);
    v.key(Key::Escape);
    v.key(Key::Board(Map));
    assert_eq!(node(&v), b);
    assert_eq!(rect(&v, Node(b)).x - rect(&v, Node(a)).x, 430);
    assert!(v.shows("waits for"));
    v.key(Key::Save);
    v.session(move |s| {
        let p = s.plan().unwrap();
        assert_eq!(
            p.node(a).unwrap().position,
            MapPosition { x: -190, y: -101 }
        );
        assert_eq!(p.node(b).unwrap().position, MapPosition { x: 240, y: 0 });
    });
    v.key(Key::Escape);
    v.key(Key::Escape);
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}

#[test]
fn narrow_map_has_reachable_controls_even_at_zoom_limits_and_signed_extremes() {
    use rustide_editor::{planning::MAX_COORDINATE, workbench::PaintResult};
    let f = Fixture::new();
    let mut v = View::new(start(&f.0).unwrap());
    let ids = v.session(|s| {
        let mut p = s.plan().unwrap();
        p.create("Existing", "Read").unwrap();
        let mut m = p.outline();
        let ids = [-MAX_COORDINATE, MAX_COORDINATE].map(|x| {
            m.add_note(&mut p, "Boundary", "", MapPosition { x, y: x })
                .unwrap()
        });
        m.connect(&mut p, ids[0], "across").unwrap();
        s.save_plan(&mut p).unwrap();
        ids
    });
    v.key(Key::Board(Open));
    v.key(Key::Board(Map));
    for (w, h) in [(480, 320), (590, 340), (900, 400)] {
        v.ui.resize(w, h).unwrap();
        v.ui.set_high_contrast(true);
        let mut pixels = vec![0; w as usize * h as usize];
        for c in [
            Center, ZoomIn, ZoomIn, ZoomIn, ZoomOut, ZoomOut, ZoomOut, ZoomOut, ZoomOut, Center,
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
                if item.target != target(Canvas) {
                    assert_eq!(
                        frame.hit(b.x + b.width / 2, b.y + b.height / 2),
                        Some(item.target)
                    );
                }
            }
            let pending = v.ui.capture(Input::Key(Key::Board(c))).unwrap();
            v.ui.dispatch(pending).unwrap();
        }
    }
    v.ui.resize(1040, 610).unwrap();
    v.paint();
    v.key(Key::End);
    assert_eq!(node(&v), ids[1]);
    v.key(Key::Board(Nudge(1, 0)));
    assert!(v.shows("boundary reached"));
    assert!(v.shows("Saved"));
    v.key(Key::Home);
    assert_eq!(node(&v), ids[0]);
    v.key(Key::Escape);
    assert!(v.shows("Project board"));
    v.key(Key::Escape);
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}
