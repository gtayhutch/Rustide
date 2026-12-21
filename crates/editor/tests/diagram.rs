#![forbid(unsafe_code)]
#![cfg(feature = "local-files")]

#[path = "diagram/persistence.rs"]
mod persistence;
mod support;

use rustide_editor::planning::{OutlineKey, Plan};
use rustide_editor::workbench::{Input, Reveal, Target, Workbench};
use rustide_editor::workspace::diagram::{DiagramItem, DiagramStatus, DiagramView, SourcePart};
use rustide_editor::workspace::{FileError, Session, TabClose};
use std::fs;
use support::{Fixture, run};

const FILE: &str = "compose.yaml";
const SAMPLE: &str = concat!(
    "# café 🧭\r\nservices:\r\n  worker:\r\n    depends_on:\r\n      db:\r\n",
    "        condition: service_healthy # ready?\r\n  db:\r\n    healthcheck:\r\n",
    "      test: [CMD, private_probe]\r\n",
);

fn view(s: &Session, plan: &Plan) -> DiagramView {
    s.diagram_view(&s.tab(s.active_tab().unwrap()).unwrap(), plan)
        .unwrap()
}

#[test]
fn follow_the_keyboard_outline_to_exact_evidence() {
    let dir = Fixture::new();
    fs::write(dir.project.join(FILE), SAMPLE).unwrap();
    let mut worker = dir.worker();
    let request = run(&worker, |s| {
        let id = s.open_tab(FILE).unwrap();
        s.request_diagram(&s.tab(id).unwrap()).unwrap()
    });
    let result = request.analyze();
    run(&worker, move |s| {
        let plan = s.plan().unwrap();
        assert_eq!(view(s, &plan).status(), DiagramStatus::Pending);
        assert_eq!(s.publish_diagram(result).unwrap(), DiagramStatus::Current);
        let id = s.active_tab().unwrap();
        let first = view(s, &plan);
        assert_eq!(first.selected(), Some(DiagramItem::Service(0)));
        assert_eq!(first.nodes()[0].name, "worker");
        assert_eq!(first.edges()[0].target, Some(1));
        assert!(first.nodes()[0].position.x < first.nodes()[1].position.x);
        s.diagram_key(&first, OutlineKey::Right).unwrap();
        assert!(s.diagram_key(&first, OutlineKey::Down).is_err());
        let expanded = view(s, &plan);
        assert_eq!(expanded.outline().len(), 3);
        assert!(expanded.outline()[0].expanded);
        assert_eq!(expanded.outline()[1].depth, 1);
        s.diagram_key(&expanded, OutlineKey::Right).unwrap();
        let edge = view(s, &plan);
        assert_eq!(edge.selected(), Some(DiagramItem::Dependency(0)));
        let text = edge.render_text();
        assert!(text.contains("service_healthy"));
        assert!(!text.contains("private_probe"));
        println!("{text}");
        for (part, expected) in [
            (SourcePart::DependsOn, "depends_on"),
            (SourcePart::Condition, "service_healthy"),
            (SourcePart::Reference, "db"),
            (SourcePart::Target, "db"),
            (SourcePart::HealthCheck, "[CMD, private_probe]"),
        ] {
            s.jump_diagram(&view(s, &plan), part).unwrap();
            let selection = s.tab(id).unwrap().view();
            assert_eq!(&SAMPLE[selection.anchor..selection.cursor], expected);
            assert_eq!(
                selection.top_byte,
                SAMPLE[..selection.anchor].rfind('\n').unwrap() + 1
            );
        }
        s.diagram_key(&view(s, &plan), OutlineKey::Enter).unwrap();
        assert_eq!(view(s, &plan).selected(), Some(DiagramItem::Service(1)));
        assert!(!s.tab(id).unwrap().is_dirty());
        assert!(matches!(s.close_tab(id).unwrap(), TabClose::Closed));
    });
    worker.shutdown().unwrap();
}

fn analyze(s: &mut Session) -> DiagramStatus {
    let tab = s.tab(s.active_tab().unwrap()).unwrap();
    let result = s.request_diagram(&tab).unwrap().analyze();
    s.publish_diagram(result).unwrap()
}

fn with_source(source: &str, test: impl FnOnce(&mut Session, &mut Plan) + Send + 'static) {
    use rustide_editor::workspace::CloseChoice;
    let dir = Fixture::new();
    fs::write(dir.project.join(FILE), source).unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let id = s.open_tab(FILE).unwrap();
        let mut plan = s.plan().unwrap();
        test(s, &mut plan);
        for tab in s.tabs().collect::<Vec<_>>() {
            s.close(s.request_close(tab.id()).unwrap(), CloseChoice::Discard)
                .unwrap();
        }
        assert!(s.tab(id).is_err());
    });
    worker.shutdown().unwrap();
}

fn activate(ui: &mut Workbench<'_>, target: Target) -> Option<Reveal> {
    let pending = ui.capture(Input::Activate(target)).unwrap();
    ui.dispatch(pending).unwrap()
}

#[test]
fn workbench_reveals_exact_reference_and_declaration_in_the_unsaved_tab() {
    use rustide_editor::workspace::CloseChoice;
    const PREFIX: &str = "# draft 🧭\r\n";
    let dir = Fixture::new();
    fs::write(dir.project.join(FILE), SAMPLE).unwrap();
    let mut worker = dir.worker();
    let first = run(&worker, |s| {
        let id = s.open_tab(FILE).unwrap();
        s.replace(id, 0..0, PREFIX).unwrap();
        assert_eq!(analyze(s), DiagramStatus::Current);
        let plan = s.plan().unwrap();
        view(s, &plan)
    });
    // Resolve on the host, then send only the captured view and typed action.
    let reference = activate(
        &mut Workbench::from_diagram(&first, 1080, 720).unwrap(),
        Target::Dependency(0),
    )
    .unwrap();
    let next = run(&worker, move |s| {
        s.reveal_workbench(&first, reference).unwrap();
        let selected = s.tab(s.active_tab().unwrap()).unwrap().view();
        let start = PREFIX.len() + SAMPLE.find("db:").unwrap();
        assert_eq!((selected.anchor, selected.cursor), (start, start + 2));
        assert_eq!(selected.top_byte, start - 6);
        let plan = s.plan().unwrap();
        view(s, &plan)
    });
    let declaration = {
        let mut ui = Workbench::from_diagram(&next, 1080, 720).unwrap();
        assert!(activate(&mut ui, Target::Service(1)).is_none());
        activate(&mut ui, Target::Declaration).unwrap()
    };
    run(&worker, move |s| {
        s.reveal_workbench(&next, declaration).unwrap();
        let tab = s.tab(s.active_tab().unwrap()).unwrap();
        let start = PREFIX.len() + SAMPLE.rfind("db:").unwrap();
        assert_eq!((tab.view().anchor, tab.view().cursor), (start, start + 2));
        assert_eq!(tab.view().top_byte, start - 2);
        assert!(tab.is_dirty());
        s.close(s.request_close(tab.id()).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join(FILE)).unwrap(), SAMPLE.as_bytes());
}

#[test]
fn a_workbench_jump_cannot_borrow_a_fresh_binding_after_switching_tabs() {
    with_source(SAMPLE, |s, plan| {
        assert_eq!(analyze(s), DiagramStatus::Current);
        let tab = s.tab(s.active_tab().unwrap()).unwrap();
        let before = view(s, plan);
        let mut offline = Workbench::new(before.analysis().unwrap(), 1080, 720).unwrap();
        let unbound = activate(&mut offline, Target::Declaration).unwrap();
        assert!(matches!(
            s.reveal_workbench(&before, unbound),
            Err(FileError::StaleView)
        ));
        let mut ui = Workbench::from_diagram(&before, 1080, 720).unwrap();
        let late = activate(&mut ui, Target::Declaration).unwrap();
        let rebound = activate(&mut ui, Target::Declaration).unwrap();
        s.open_tab("file").unwrap();
        s.select_tab(tab.id()).unwrap();
        let after = view(s, plan);
        assert!(matches!(
            s.reveal_workbench(&before, late),
            Err(FileError::StaleView)
        ));
        assert!(matches!(
            s.reveal_workbench(&after, rebound),
            Err(FileError::StaleView)
        ));
        assert_eq!(s.tab(tab.id()).unwrap().view(), tab.view());
    });
}

#[test]
fn invalid_edits_retain_a_visibly_stale_graph_until_an_exact_refresh() {
    use rustide_editor::workspace::diagram::DiagramEdit;
    with_source(SAMPLE, |s, plan| {
        let id = s.active_tab().unwrap();
        assert!(s.refresh_diagram(&s.tab(id).unwrap()).unwrap().is_none());
        assert_eq!(analyze(s), DiagramStatus::Current);
        s.focus_diagram(&view(s, plan), DiagramItem::Dependency(0))
            .unwrap();
        let good = view(s, plan);
        let late = s.request_diagram(&s.tab(id).unwrap()).unwrap();
        s.replace(id, 0..SAMPLE.len(), "services: [secret]")
            .unwrap();
        assert!(s.publish_diagram(late.analyze()).is_err());
        assert!(s.jump_diagram(&good, SourcePart::Condition).is_err());
        let changed = view(s, plan);
        assert_eq!(changed.status(), DiagramStatus::Changed);
        assert!(Workbench::from_diagram(&changed, 1080, 720).is_err());
        assert!(changed.is_stale());
        let bad = s.refresh_diagram(&s.tab(id).unwrap()).unwrap().unwrap();
        assert!(s.refresh_diagram(&s.tab(id).unwrap()).unwrap().is_none());
        assert!(view(s, plan).is_stale());
        assert_eq!(
            s.publish_diagram(bad.analyze()).unwrap(),
            DiagramStatus::Failed
        );
        let stale = view(s, plan);
        assert_eq!(stale.nodes().len(), 2);
        assert_eq!(stale.edges()[0].target, Some(1));
        assert_eq!(
            stale.analysis().unwrap().source().revision(),
            good.analysis().unwrap().source().revision()
        );
        assert!(stale.error().is_some());
        assert!(stale.render_text().contains("[STALE]"));
        assert!(!stale.render_text().contains("secret"));
        assert!(stale.evidence(SourcePart::Condition).is_none());
        assert!(s.jump_diagram(&stale, SourcePart::Condition).is_err());
        assert!(s.focus_diagram(&stale, DiagramItem::Service(0)).is_err());
        assert!(
            s.edit_diagram_node(&stale, plan, DiagramEdit::Note("x"))
                .is_err()
        );
        println!("{}", stale.render_text());

        assert!(s.undo(id).unwrap());
        assert!(view(s, plan).error().is_none());
        let obsolete = s.refresh_diagram(&s.tab(id).unwrap()).unwrap().unwrap();
        let newer = "services:\n  db: {}\n  aux:\n    depends_on: [worker]\n  worker:\n    depends_on: [db]\n";
        s.replace(id, 0..SAMPLE.len(), newer).unwrap();
        let update = s.refresh_diagram(&s.tab(id).unwrap()).unwrap().unwrap();
        assert_eq!(
            s.publish_diagram(update.analyze()).unwrap(),
            DiagramStatus::Current
        );
        assert!(s.publish_diagram(obsolete.analyze()).is_err());
        let fresh = view(s, plan);
        assert!(!fresh.is_stale());
        assert_eq!(fresh.selected(), Some(DiagramItem::Dependency(1)));
        assert_eq!(fresh.edges()[1].from, 2);
        assert!(fresh.outline().last().unwrap().selected);
        assert!(fresh.evidence(SourcePart::Condition).is_none());
        s.jump_diagram(&fresh, SourcePart::Reference).unwrap();
        let v = s.tab(id).unwrap().view();
        assert_eq!(v.anchor, newer.rfind("db").unwrap());
        assert!(s.tab(id).unwrap().is_dirty());
    });
}

#[test]
fn background_publication_preserves_focus_and_rejects_replayed_views_and_requests() {
    with_source(SAMPLE, |s, plan| {
        let id = s.active_tab().unwrap();
        let early = s.request_diagram(&s.tab(id).unwrap()).unwrap();
        let latest = s.request_diagram(&s.tab(id).unwrap()).unwrap();
        assert!(s.publish_diagram(early.analyze()).is_err());
        assert_eq!(view(s, plan).status(), DiagramStatus::Pending);
        let other = s.open_tab("file").unwrap();
        s.publish_diagram(latest.analyze()).unwrap();
        assert_eq!(s.active_tab(), Some(other));
        assert!(s.diagram_view(&s.tab(other).unwrap(), plan).is_err());
        s.select_tab(id).unwrap();
        let old = view(s, plan);
        s.select_tab(other).unwrap();
        s.select_tab(id).unwrap();
        assert!(s.jump_diagram(&old, SourcePart::Declaration).is_err());

        let late = s.request_diagram(&s.tab(id).unwrap()).unwrap();
        s.save_as(id, "another.yaml").unwrap();
        assert!(s.publish_diagram(late.analyze()).is_err());
        assert!(s.diagram_view(&s.tab(id).unwrap(), plan).is_err());
        let closing = s.request_diagram(&s.tab(id).unwrap()).unwrap();
        assert!(matches!(s.close_tab(id).unwrap(), TabClose::Closed));
        let reopened = s.open_tab("another.yaml").unwrap();
        assert_ne!(id, reopened);
        assert!(s.publish_diagram(closing.analyze()).is_err());
        assert_eq!(analyze(s), DiagramStatus::Current);
    });
}

#[test]
fn a_disk_change_blocks_source_navigation_without_moving_the_selection() {
    with_source(SAMPLE, |s, plan| {
        analyze(s);
        let tab = s.tab(s.active_tab().unwrap()).unwrap();
        let before = view(s, plan);
        let mut ui = Workbench::from_diagram(&before, 1080, 720).unwrap();
        let request = activate(&mut ui, Target::Declaration).unwrap();
        fs::write(tab.path(), "services: {}").unwrap();
        assert!(s.reveal_workbench(&before, request).is_err());
        assert!(s.jump_diagram(&before, SourcePart::Declaration).is_err());
        assert_eq!(s.tab(tab.id()).unwrap().view(), tab.view());
    });
}

#[test]
fn cycles_and_missing_targets_have_one_bounded_outline_and_unique_automatic_positions() {
    use OutlineKey::*;
    use rustide_editor::compose::Issue;
    use rustide_editor::planning::MapPosition;
    use rustide_editor::workspace::diagram::DiagramEdit;
    with_source(
        "services:\n  loopback:\n    depends_on: [loopback]\n  web:\n    depends_on: [api, absent]\n  api:\n    depends_on: [web]\n  other: {}\n",
        |s, plan| {
            analyze(s);
            let graph = view(s, plan);
            let positions = graph
                .nodes()
                .iter()
                .map(|n| (n.position.x, n.position.y))
                .collect::<std::collections::BTreeSet<_>>();
            assert_eq!(positions.len(), 4);
            assert_eq!(graph.edges().len(), 4);
            assert_eq!(graph.edges()[2].target, None);
            assert_eq!(graph.edges()[2].issue, Some(Issue::MissingService));
            assert!(
                s.focus_diagram(&graph, DiagramItem::Service(usize::MAX))
                    .is_err()
            );
            assert!(s.focus_diagram(&graph, DiagramItem::Dependency(4)).is_err());
            let mut key = |key, selected| {
                s.diagram_key(&view(s, plan), key).unwrap();
                assert_eq!(view(s, plan).selected(), Some(selected));
            };
            use DiagramItem::{Dependency, Service};
            key(Up, Service(0));
            key(End, Service(3));
            key(Down, Service(3));
            key(Home, Service(0));
            key(Enter, Service(0));
            key(Down, Dependency(0));
            key(Enter, Service(0));
            key(Down, Service(1));
            key(Right, Service(1));
            key(Down, Dependency(1));
            key(Down, Dependency(2));
            key(Enter, Dependency(2));
            let missing = view(s, plan);
            assert!(missing.outline()[3].label.contains("no declaration"));
            assert!(missing.evidence(SourcePart::Reference).is_some());
            assert!(s.jump_diagram(&missing, SourcePart::Target).is_err());
            s.diagram_key(&missing, Left).unwrap();
            s.diagram_key(&view(s, plan), Left).unwrap();
            assert_eq!(view(s, plan).outline().len(), 4);
            s.edit_diagram_node(
                &view(s, plan),
                plan,
                DiagramEdit::Move(MapPosition::default()),
            )
            .unwrap();
            let moved = view(s, plan);
            assert!(moved.nodes()[1].manual);
            assert!(
                moved
                    .nodes()
                    .iter()
                    .filter(|n| !n.manual)
                    .all(|n| n.position != MapPosition::default())
            );
        },
    );
}

#[test]
fn an_initial_error_does_not_invent_a_previous_graph_or_a_keyboard_target() {
    with_source("invalid", |s, plan| {
        assert_eq!(analyze(s), DiagramStatus::Failed);
        let failed = view(s, plan);
        assert!(!failed.is_stale());
        assert!(failed.analysis().is_none());
        assert!(failed.error().is_some());
        s.replace(s.active_tab().unwrap(), 0..7, "services: {}")
            .unwrap();
        assert_eq!(analyze(s), DiagramStatus::Current);
        s.diagram_key(&view(s, plan), OutlineKey::Down).unwrap();
        assert!(view(s, plan).selected().is_none());
        assert!(
            s.jump_diagram(&view(s, plan), SourcePart::Declaration)
                .is_err()
        );
    });
}

#[test]
fn polling_a_refresh_does_not_steal_focus_from_a_concurrent_find() {
    use rustide_editor::FindQuery;
    use rustide_editor::workspace::FindAction;
    with_source(SAMPLE, |s, plan| {
        analyze(s);
        let id = s.active_tab().unwrap();
        s.replace(id, 0..0, "# changed\n").unwrap();
        let tab = s.tab(id).unwrap();
        let find = s
            .prepare_find(&tab, FindAction::Start(FindQuery::new("worker").unwrap()))
            .unwrap();
        let request = s.refresh_diagram(&tab).unwrap().unwrap();
        s.publish_diagram(request.analyze()).unwrap();
        let prior = view(s, plan);
        let hit = s.finish_find(find.run().unwrap()).unwrap().unwrap();
        let start = "# changed\n".len() + SAMPLE.find("worker").unwrap();
        assert_eq!(hit.range, start..start + 6);
        assert!(s.jump_diagram(&prior, SourcePart::Declaration).is_err());
        assert_eq!(view(s, plan).status(), DiagramStatus::Current);
    });
}

#[test]
fn sibling_conditions_keep_the_shared_key_and_distinct_optional_flags() {
    const SOURCE: &str = concat!(
        "services:\n  app:\n    depends_on:\n",
        "      db:\n        condition: service_healthy\n        required: false\n        restart: true\n",
        "      job:\n        condition: service_completed_successfully\n",
        "  db:\n    healthcheck:\n      disable: true\n  job: {}\n"
    );
    with_source(SOURCE, |s, plan| {
        assert_eq!(analyze(s), DiagramStatus::Current);
        s.focus_diagram(&view(s, plan), DiagramItem::Dependency(0))
            .unwrap();
        let db = view(s, plan);
        let key = db.evidence(SourcePart::DependsOn).unwrap().range();
        let label = &db.outline()[1].label;
        for word in ["optional", "restart", "disables"] {
            assert!(label.contains(word));
        }
        for (part, expected) in [
            (SourcePart::Required, "false"),
            (SourcePart::Restart, "true"),
            (SourcePart::HealthCheck, "disable: true"),
        ] {
            assert_eq!(&SOURCE[db.evidence(part).unwrap().range()], expected);
        }
        s.diagram_key(&db, OutlineKey::Down).unwrap();
        let job = view(s, plan);
        assert_eq!(job.evidence(SourcePart::DependsOn).unwrap().range(), key);
        assert!(job.evidence(SourcePart::Required).is_none());
        assert!(job.evidence(SourcePart::Restart).is_none());
        assert!(
            job.outline()[2]
                .label
                .contains("service_completed_successfully")
        );
    });
}

#[test]
fn a_full_graph_keeps_all_edges_but_only_one_expanded_neighborhood() {
    use rustide_editor::compose::{MAX_DEPENDENCIES, MAX_LIST_ITEMS, MAX_SERVICES};
    let targets = (0..MAX_SERVICES)
        .map(|n| format!("service_{n}"))
        .collect::<Vec<_>>()
        .join(",");
    let mut source = String::from("services:\n");
    for i in 0..MAX_SERVICES {
        if i < MAX_DEPENDENCIES / MAX_LIST_ITEMS {
            source.push_str(&format!("  service_{i}:\n    depends_on: [{targets}]\n"));
        } else {
            source.push_str(&format!("  service_{i}: {{}}\n"));
        }
    }
    with_source(&source, |s, plan| {
        assert_eq!(analyze(s), DiagramStatus::Current);
        s.focus_diagram(
            &view(s, plan),
            DiagramItem::Dependency(MAX_DEPENDENCIES - 1),
        )
        .unwrap();
        let full = view(s, plan);
        assert_eq!(full.nodes().len(), MAX_SERVICES);
        assert_eq!(full.edges().len(), MAX_DEPENDENCIES);
        assert_eq!(full.outline().len(), MAX_SERVICES + MAX_LIST_ITEMS);
        assert_eq!(full.outline().iter().filter(|row| row.selected).count(), 1);
        s.diagram_key(&full, OutlineKey::Enter).unwrap();
        assert_eq!(
            view(s, plan).selected(),
            Some(DiagramItem::Service(MAX_SERVICES - 1))
        );
    });
}
