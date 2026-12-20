#![forbid(unsafe_code)]
#![cfg(feature = "local-files")]

//! Headless replay. Use the same data and logical clock as the desktop example.
//! Run with --release -- --nocapture --test-threads=1 to record timings.

#[expect(
    dead_code,
    reason = "The launch and editing fixtures run in the desktop example"
)]
#[path = "../examples/desktop/fixture.rs"]
mod fixture;
mod support;

use rustide_editor::agent::{Call, Event, Failure, Limits, Part, Scripted, State};
use rustide_editor::compose::{Condition, Issue};
use rustide_editor::planning::{
    MapPosition, MoveKey, MoveResult, OutlineKey, Plan, ServiceOwner, Stage, TaskId,
};
use rustide_editor::workspace::diagram::{DiagramItem, DiagramStatus, DiagramView};
use rustide_editor::workspace::{CloseChoice, ReviewError, Session, Tab, ViewState};
use std::fmt::Write;
use std::sync::mpsc::{TrySendError, sync_channel};
use std::time::Instant;
use std::{fs, iter};
use support::{Fixture, run};

fn active(s: &Session) -> Tab {
    s.tab(s.active_tab().unwrap()).unwrap()
}

fn close_all(s: &mut Session) {
    while let Some(id) = s.active_tab() {
        assert!(
            s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
                .unwrap()
        );
    }
}

fn populate_map(plan: &mut Plan) -> TaskId {
    let mut outline = plan.outline();
    let nodes: Vec<_> = (0..fixture::NODES)
        .map(|i| {
            let position = MapPosition {
                x: (i % 25) as i32 * 240,
                y: (i / 25) as i32 * 96,
            };
            outline
                .add_note(plan, &format!("s{i}"), "", position)
                .unwrap()
        })
        .collect();
    for (from, to) in fixture::edges() {
        plan.focus_node(nodes[from])
            .unwrap()
            .connect(plan, nodes[to], "waits for")
            .unwrap();
    }
    let task = plan.focus_node(nodes[0]).unwrap().convert(plan).unwrap();
    let movement = plan.focus_card(task).unwrap().key(MoveKey::Right);
    assert!(matches!(
        plan.move_card(movement).unwrap(),
        MoveResult::Moved(_)
    ));
    assert_eq!(plan.position(task).unwrap().stage, Stage::Ready);
    let position = MapPosition { x: -240, y: 96 };
    plan.drag_node(nodes[0])
        .unwrap()
        .drop_at(plan, position)
        .unwrap();
    let moved = plan.node(nodes[0]).unwrap();
    assert_eq!((moved.task, moved.position), (Some(task), position));
    assert_eq!((plan.nodes().len(), plan.map_links().len()), (500, 1000));
    for (link, (from, to)) in plan.map_links().iter().zip(fixture::edges()) {
        assert_eq!((link.from(), link.to()), (nodes[from], nodes[to]));
    }
    task
}

// Preserve every original edge. References crossing the split stay unresolved
// because one Compose input may declare at most 256 services.
const HALF: usize = fixture::NODES / 2;

fn source(first: usize) -> String {
    let mut text = String::from("services:\n");
    let mut previous = None;
    for (from, to) in fixture::edges().filter(|(i, _)| (first..first + HALF).contains(i)) {
        if previous != Some(from) {
            writeln!(text, "  s{from}:").unwrap();
            if from == 1 {
                text.push_str("    healthcheck:\n      test: [CMD, check]\n");
            }
            text.push_str("    depends_on:\n");
            previous = Some(from);
        }
        writeln!(text, "      s{to}:\n        condition: service_started").unwrap();
    }
    text
}

// Test-host geometry only. Use the real layout coordinates with a synthetic
// 200 × 64 node box, integer pan/zoom and half-open bounds.
fn hit(view: &DiagramView, zoom: i32, pan: (i32, i32), pointer: (i32, i32)) -> Option<usize> {
    view.nodes().iter().position(|node| {
        let x = pointer.0 - (node.position.x * zoom + pan.0);
        let y = pointer.1 - (node.position.y * zoom + pan.1);
        (0..200 * zoom).contains(&x) && (0..64 * zoom).contains(&y)
    })
}

fn exercise_layout(s: &mut Session, plan: &Plan, first: usize) {
    let view = s.diagram_view(&active(s), plan).unwrap();
    assert_eq!((view.nodes().len(), view.edges().len()), (250, 500));
    let facts = view.analysis().unwrap();
    assert_eq!(facts.diagnostics().len(), 18);
    for ((from, to), (edge, fact)) in fixture::edges()
        .skip(first * 2)
        .zip(view.edges().iter().zip(facts.dependencies()))
    {
        assert_eq!(edge.from, from - first);
        assert_eq!(fact.target(), format!("s{to}"));
        if (first..first + HALF).contains(&to) {
            assert_eq!(edge.target, Some(to - first));
        } else {
            assert_eq!(
                (edge.target, edge.issue),
                (None, Some(Issue::MissingService))
            );
        }
    }
    assert_eq!(view.render_text().matches("service_started").count(), 500);
    let MapPosition { x, y } = view.nodes()[1].position;
    let pan = (37 - 2 * x, 23 - 2 * y);
    assert_eq!(hit(&view, 1, (0, 0), (x + 10, y + 10)), Some(1));
    assert_eq!(hit(&view, 2, pan, (437, 23)), None);
    let picked = DiagramItem::Service(hit(&view, 2, pan, (436, 150)).unwrap());
    s.focus_diagram(&view, picked).unwrap();
    for key in [OutlineKey::Home, OutlineKey::Down] {
        s.diagram_key(&s.diagram_view(&active(s), plan).unwrap(), key)
            .unwrap();
    }
    let next = s.diagram_view(&active(s), plan).unwrap();
    assert_eq!(next.selected(), Some(picked));
    assert_eq!(picked, DiagramItem::Service(1));
    assert!(
        view.nodes()
            .iter()
            .zip(next.nodes())
            .all(|(a, b)| a.id == b.id && a.position == b.position)
    );
}

#[test]
fn graph_and_proposed_relationship() {
    let dir = Fixture::new();
    let files = [("first.yaml", 0), ("second.yaml", HALF)];
    for (path, first) in files {
        fs::write(dir.project.join(path), source(first)).unwrap();
    }
    let mut worker = dir.worker();
    let start = Instant::now();
    let (mut plan, task) = run(&worker, |s| {
        let mut plan = s.plan().unwrap();
        let task = populate_map(&mut plan);
        (plan, task)
    });
    let map = start.elapsed();
    let start = Instant::now();
    for (path, first) in files.into_iter().rev() {
        let request = run(&worker, move |s| {
            s.open_tab(path).unwrap();
            s.request_diagram(&active(s)).unwrap()
        });
        let result = request.analyze();
        plan = run(&worker, move |s| {
            assert_eq!(s.publish_diagram(result).unwrap(), DiagramStatus::Current);
            if first == 0 {
                let view = s.diagram_view(&active(s), &plan).unwrap();
                s.link_diagram_service(&view, &mut plan, ServiceOwner::Task(task))
                    .unwrap();
                assert_eq!(
                    s.diagram_view(&active(s), &plan).unwrap().nodes()[0].linked_owners,
                    [ServiceOwner::Task(task)]
                );
            }
            exercise_layout(s, &plan, first);
            plan
        });
    }
    let layout = start.elapsed();
    let start = Instant::now();
    let (review, proposal, request) = run(&worker, |s| {
        let tab = active(s);
        let start = s
            .file(tab.id())
            .unwrap()
            .document()
            .text()
            .find("service_started")
            .unwrap();
        let end = start + "service_started".len();
        s.set_view(
            &tab,
            ViewState {
                anchor: start,
                cursor: end,
                ..ViewState::default()
            },
        )
        .unwrap();
        let target = "service_healthy";
        let provider = Scripted::new([
            Part::ProposeEdit(Call {
                id: 1,
                document: tab.id(),
                revision: tab.revision(),
                range: start..end,
                bytes: target.len(),
            }),
            Part::Replacement(target.into()),
            Part::Complete,
            Part::Complete,
        ]);
        let review = s
            .start_review(&active(s), "Review startup", provider, Limits::default())
            .unwrap();
        for _ in 0..5 {
            assert!(!matches!(
                s.advance_review(review).unwrap(),
                Event::Reviewing(_)
            ));
        }
        let event = s.advance_review(review).unwrap();
        let Event::Reviewing(proposal) = event else {
            panic!("missing proposal")
        };
        (review, proposal, s.request_comparison(&active(s)).unwrap())
    });
    let result = request.analyze();
    run(&worker, move |s| {
        let panel = s.finish_comparison(result).unwrap();
        assert!(panel.unsaved_changes().unwrap().is_empty());
        let changes = panel.proposed_changes().unwrap();
        assert!(changes.services.is_empty());
        let [edge] = &changes.dependencies[..] else {
            panic!("expected one changed relationship")
        };
        assert_eq!((edge.dependent.name(), edge.target.name()), ("s0", "s1"));
        assert_eq!(edge.before.unwrap().condition, Condition::ServiceStarted);
        assert_eq!(edge.after.unwrap().condition, Condition::ServiceHealthy);
        s.reject_review(review, proposal).unwrap();
        assert!(!active(s).is_dirty());
        assert_eq!(
            s.diagram_view(&active(s), &plan)
                .unwrap()
                .analysis()
                .unwrap()
                .dependencies()[0]
                .condition(),
            Condition::ServiceStarted
        );
    });
    let preview = start.elapsed();
    run(&worker, close_all);
    worker.shutdown().unwrap();
    eprintln!(
        "nodes=500 edges=1000 unresolved=36 changed=1 map_us={} diagrams_us={} preview_us={}",
        map.as_micros(),
        layout.as_micros(),
        preview.as_micros()
    );
}

#[test]
fn stream_while_scrolled_away_then_cancel() {
    let dir = Fixture::new();
    let messages: Vec<_> = fixture::messages().collect();
    assert_eq!(messages.len(), 10_000);
    let history = messages.join("\n");
    let path = dir.project.join("history");
    fs::write(&path, &history).unwrap();
    let middle = history.find("Task 5000\n").unwrap();
    let anchor = ViewState {
        anchor: middle,
        cursor: middle,
        top_byte: middle,
        horizontal_columns: 0,
    };
    let mut worker = dir.worker();
    let log = run(&worker, move |s| {
        let log = s.open_tab("history").unwrap();
        s.set_view(
            &active(s),
            ViewState {
                top_byte: history.len(),
                ..anchor
            },
        )
        .unwrap();
        s.set_view(&active(s), anchor).unwrap();
        s.open_tab("file").unwrap();
        log
    });
    let start = Instant::now();
    let mut updates = fixture::updates();
    let mut accepted = 0;
    let mut late = 0;
    // Each independent review stays below the 1,024-frame cap. The provider
    // pulls at most one part, with room for both late events after cancellation.
    for batch in 0..3 {
        let (tx, rx) = sync_channel(2);
        let review = run(&worker, move |s| {
            let provider = Scripted::new(iter::from_fn(move || rx.try_recv().ok()));
            let id = s
                .start_review(&active(s), "Stream", provider, Limits::default())
                .unwrap();
            assert!(matches!(s.advance_review(id).unwrap(), Event::Requested(_)));
            id
        });
        let mut expected = String::new();
        for _ in 0..1000 {
            let (at, update) = updates.next().unwrap();
            assert_eq!(at, fixture::UPDATE_PERIOD * accepted);
            assert!(at < fixture::CANCEL_AT);
            tx.try_send(Part::Text(update.clone())).unwrap();
            expected.push_str(&update);
            let panel = run(&worker, move |s| {
                assert_eq!(s.advance_review(review).unwrap(), Event::Text);
                // Mirror only the known fixture input in an unsaved scratch
                // tab. Provider output has no authority to edit either file.
                let end = s.file(log).unwrap().document().text().len();
                s.replace(log, end..end, &update).unwrap();
                assert_eq!(s.tab(log).unwrap().view(), anchor);
                s.review_panel(review).unwrap()
            });
            assert!(panel.text == expected);
            accepted += 1;
        }
        if batch < 2 {
            tx.try_send(Part::Complete).unwrap();
            run(&worker, move |s| {
                assert_eq!(s.advance_review(review).unwrap(), Event::Explained)
            });
            continue;
        }
        assert_eq!(fixture::UPDATE_PERIOD * accepted, fixture::CANCEL_AT);
        run(&worker, move |s| s.cancel_review(review).unwrap());
        for (at, update) in updates.by_ref() {
            assert!(at > fixture::CANCEL_AT);
            tx.try_send(Part::Text(update)).unwrap();
            let panel = run(&worker, move |s| {
                assert!(matches!(
                    s.advance_review(review),
                    Err(ReviewError::Agent(Failure::NotRunning))
                ));
                s.review_panel(review).unwrap()
            });
            assert_eq!(panel.state, State::Cancelled);
            assert!(panel.text == expected);
            late += 1;
        }
        assert!(matches!(
            tx.try_send(Part::Complete),
            Err(TrySendError::Full(_))
        ));
    }
    let elapsed = start.elapsed();
    assert_eq!((accepted, late), (3000, 2));
    let mut expected = messages.join("\n");
    for (_, update) in fixture::updates().take(3000) {
        expected.push_str(&update);
    }
    run(&worker, move |s| {
        assert!(s.file(log).unwrap().document().text() == expected);
        assert_eq!(s.tab(log).unwrap().view(), anchor);
        assert!(!active(s).is_dirty());
        close_all(s);
    });
    worker.shutdown().unwrap();
    assert!(fs::read_to_string(path).unwrap() == messages.join("\n"));
    eprintln!(
        "messages=10000 updates={accepted} late={late} batches=3 queue_peak=2 stream_us={}",
        elapsed.as_micros()
    );
}
