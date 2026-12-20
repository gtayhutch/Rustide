use super::*;
use rustide_editor::planning::{MapPosition, NodeId, Outline, OutlineKey as Key, Plan};

fn point(x: i32, y: i32) -> MapPosition {
    MapPosition { x, y }
}

fn selected(view: &Outline, plan: &Plan) -> NodeId {
    let rows = view.rows(plan).unwrap();
    let mut focused = rows.iter().filter(|r| r.selected);
    let chosen = focused.next().unwrap();
    assert!(focused.next().is_none());
    chosen.node
}

#[test]
fn a_note_becomes_one_card_and_keeps_both_directions_after_restart() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    let (risk, idea, worker_node, task) = run(&worker, |s| {
        let mut plan = s.plan().unwrap();
        let mut outline = plan.outline();
        let risk = outline
            .add_note(&mut plan, "Startup race", "", point(-40, 0))
            .unwrap();
        let idea = outline
            .add_note(
                &mut plan,
                "Wait for a healthy database",
                "Keep the worker offline until ready",
                point(0, 0),
            )
            .unwrap();
        let worker_node = outline
            .add_note(&mut plan, "Worker", "", point(40, 0))
            .unwrap();
        outline.key(&plan, Key::Home).unwrap();
        outline.connect(&mut plan, idea, "motivates").unwrap();
        outline.key(&plan, Key::Down).unwrap();
        outline.connect(&mut plan, worker_node, "protects").unwrap();
        s.save_plan(&mut plan).unwrap();
        let mut plan = s.plan().unwrap();
        assert!(plan.tasks().is_empty());
        let mut map = plan.focus_node(idea).unwrap();
        let task = map.convert(&mut plan).unwrap();
        assert!(matches!(map.convert(&mut plan), Err(PlanError::NotNote)));
        assert_eq!(
            plan.task(task).unwrap().goal(),
            "Keep the worker offline until ready"
        );
        assert_eq!(plan.node(idea).unwrap().position, point(0, 0));
        plan.task_mut(task)
            .unwrap()
            .rename("Gate on database readiness")
            .unwrap();
        assert_eq!(plan.node(idea).unwrap().title, "Gate on database readiness");
        assert!(matches!(
            map.move_node(&mut plan, point(1, 1)),
            Err(PlanError::Stale)
        ));
        let mut outline = plan.outline();
        outline.key(&plan, Key::Down).unwrap();
        outline.move_node(&mut plan, point(17, -25)).unwrap();
        assert_eq!(plan.column(Stage::Backlog).next().unwrap().id(), task);
        assert_eq!(
            plan.task(task).unwrap().goal(),
            "Keep the worker offline until ready"
        );
        assert!(s.active_tab().is_none());
        s.save_plan(&mut plan).unwrap();
        (risk, idea, worker_node, task)
    });
    worker.shutdown().unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let mut plan = s.plan().unwrap();
        assert_eq!(plan.tasks().len(), 1);
        assert_eq!(
            plan.nodes().map(|n| n.id).collect::<Vec<_>>(),
            [risk, idea, worker_node]
        );
        let node = plan.node(idea).unwrap();
        assert_eq!(node.task, Some(task));
        assert_eq!(node.title, "Gate on database readiness");
        assert_eq!(node.position, point(17, -25));
        let links = plan
            .map_links()
            .iter()
            .map(|l| (l.from(), l.to(), l.label()))
            .collect::<Vec<_>>();
        assert_eq!(
            links,
            [(risk, idea, "motivates"), (idea, worker_node, "protects")]
        );
        let view = plan.focus_node(idea).unwrap();
        assert_eq!(selected(&view, &plan), idea);
        assert_eq!(plan.column(Stage::Backlog).len(), 1);
        assert!(s.active_tab().is_none());
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"base");
}

#[test]
fn keyboard_links_are_directional_and_cycles_expand_only_one_level() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let mut p = s.plan().unwrap();
        let mut v = p.outline();
        for key in [
            Key::Up,
            Key::Down,
            Key::Left,
            Key::Right,
            Key::Home,
            Key::End,
            Key::Enter,
        ] {
            v.key(&p, key).unwrap();
        }
        assert!(v.rows(&p).unwrap().is_empty());
        assert!(matches!(v.convert(&mut p), Err(PlanError::UnknownNode)));
        let a = v.add_note(&mut p, "Same", "", point(10, 10)).unwrap();
        let b = v.add_note(&mut p, "Same", "", point(10, 10)).unwrap();
        v.key(&p, Key::Home).unwrap();
        v.key(&p, Key::Up).unwrap();
        assert_eq!(v.start_link(&p).unwrap(), a);
        v.key(&p, Key::End).unwrap();
        v.key(&p, Key::Down).unwrap();
        assert_eq!(selected(&v, &p), b);
        v.cancel_link();
        assert!(matches!(
            v.finish_link(&mut p, "aborted"),
            Err(PlanError::InvalidMapLink)
        ));
        assert!(p.map_links().is_empty());
        v.start_link(&p).unwrap();
        v.key(&p, Key::Up).unwrap();
        assert_eq!(v.link_source(&p).unwrap(), Some(b));
        assert!(v.finish_link(&mut p, " ").is_err());
        v.finish_link(&mut p, "mitigates").unwrap();
        v.start_link(&p).unwrap();
        v.key(&p, Key::Down).unwrap();
        v.finish_link(&mut p, "explains").unwrap();
        assert_eq!(v.link_source(&p).unwrap(), None);
        v.key(&p, Key::Right).unwrap();
        let rows = v.rows(&p).unwrap();
        assert_eq!(rows.len(), 4);
        assert!(rows[1].expanded && rows[1].selected);
        assert_eq!(rows[2].via.unwrap().from(), b);
        assert_eq!(rows[3].via.unwrap().to(), b);
        v.key(&p, Key::Right).unwrap();
        assert_eq!(selected(&v, &p), a);
        assert!(v.convert(&mut p).is_err());
        v.key(&p, Key::Left).unwrap();
        assert_eq!(selected(&v, &p), b);
        v.key(&p, Key::Left).unwrap();
        assert_eq!(v.rows(&p).unwrap().len(), 2);
        for target in [a, b, a, b] {
            v.key(&p, Key::Enter).unwrap();
            v.key(&p, Key::Down).unwrap();
            v.key(&p, Key::Enter).unwrap();
            assert_eq!(selected(&v, &p), target);
            assert_eq!(v.rows(&p).unwrap().len(), 2);
        }
        v.key(&p, Key::Right).unwrap();
        v.key(&p, Key::End).unwrap();
        v.relabel(&mut p, "explains startup").unwrap();
        assert_eq!(p.map_links()[1].label(), "explains startup");
        v.unlink(&mut p).unwrap();
        assert_eq!(selected(&v, &p), b);
        assert!(matches!(v.remove_node(&mut p), Err(PlanError::LinkedNode)));
        v.key(&p, Key::Enter).unwrap();
        v.key(&p, Key::Right).unwrap();
        v.unlink(&mut p).unwrap();
        v.remove_node(&mut p).unwrap();
        assert_eq!(selected(&v, &p), a);
        assert!(p.node(b).is_err());
        assert!(p.map_links().is_empty());
        v.remove_node(&mut p).unwrap();
        assert!(v.rows(&p).unwrap().is_empty());
        assert_eq!(p.generation(), 0);
    });
    worker.shutdown().unwrap();
    assert!(!bank(&dir, "plan-a").exists());
}

#[test]
fn linked_tasks_follow_the_board_and_cannot_be_duplicated_or_deleted_from_the_map() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let mut p = s.plan().unwrap();
        let existing = p.create("Shared", "Initial").unwrap();
        let mut v = p.outline();
        let placed = v.place_task(&mut p, existing, point(2, 3)).unwrap();
        assert!(matches!(
            v.place_task(&mut p, existing, point(1, 3)),
            Err(PlanError::AlreadyMapped)
        ));
        assert!(matches!(
            v.edit_note(&mut p, "Wrong", ""),
            Err(PlanError::NotNote)
        ));
        p.task_mut(existing).unwrap().set_goal("Revised").unwrap();
        assert_eq!(p.node(placed).unwrap().body, "Revised");
        let mut v = p.focus_node(placed).unwrap();
        let other = v.add_note(&mut p, "Other", "", point(3, 4)).unwrap();
        v.connect(&mut p, placed, "blocks").unwrap();
        v.connect(&mut p, placed, "also references").unwrap();
        assert!(matches!(
            v.connect(&mut p, placed, "blocks"),
            Err(PlanError::InvalidMapLink)
        ));
        assert!(matches!(
            v.connect(&mut p, other, "self"),
            Err(PlanError::InvalidMapLink)
        ));
        v.select_link(&p, other, placed, "blocks").unwrap();
        assert!(v.relabel(&mut p, "also references").is_err());
        assert_eq!(p.map_links()[0].label(), "blocks");
        v.unlink(&mut p).unwrap();
        v.select_link(&p, other, placed, "also references").unwrap();
        v.unlink(&mut p).unwrap();
        v.edit_note(&mut p, "Title only", "").unwrap();
        let converted = v.convert(&mut p).unwrap();
        assert_eq!(p.task(converted).unwrap().goal(), "Title only");
        v.remove_node(&mut p).unwrap();
        assert_eq!(p.tasks().len(), 2);
        assert_eq!(p.column(Stage::Backlog).len(), 2);
        assert_eq!(p.task(existing).unwrap().goal(), "Revised");
        assert!(p.node(other).is_err());
        let new_id = v.place_task(&mut p, converted, point(-1, 10)).unwrap();
        assert_ne!(new_id, other);
        assert!(matches!(
            v.connect(&mut p, other, "old"),
            Err(PlanError::UnknownNode)
        ));
        s.save_plan(&mut p).unwrap();
        assert_eq!(
            s.plan().unwrap().node(new_id).unwrap().task,
            Some(converted)
        );
    });
    worker.shutdown().unwrap();
}

#[test]
fn losing_focus_or_a_save_race_retires_the_old_gesture() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let mut p = s.plan().unwrap();
        let task = p.create("Task", "Do this").unwrap();
        let mut v = p.outline();
        let id = v.add_note(&mut p, "First", "", point(1, 2)).unwrap();
        let other = v.add_note(&mut p, "Second", "", point(3, 4)).unwrap();
        s.save_plan(&mut p).unwrap();
        assert!(matches!(v.rows(&p), Err(PlanError::Stale)));
        let mut competing = s.plan().unwrap();
        let drag = p.drag_node(id).unwrap();
        assert!(matches!(
            drag.drop_at(&mut competing, point(0, 0)),
            Err(PlanError::Stale)
        ));
        let drag = p.drag_node(id).unwrap();
        let mut v = p.outline();
        v.key(&p, Key::Down).unwrap();
        assert!(matches!(
            drag.drop_at(&mut p, point(0, 0)),
            Err(PlanError::Stale)
        ));
        assert_eq!(p.node(id).unwrap().position, point(1, 2));
        assert_eq!(p.node(other).unwrap().position, point(3, 4));

        v.start_link(&p).unwrap();
        v.key(&p, Key::Home).unwrap();
        let finish = p.focus_card(task).unwrap().drop_at(Stage::Done, 0);
        let MoveResult::ConfirmCompletion(prompt) = p.move_card(finish).unwrap() else {
            panic!()
        };
        assert!(matches!(
            v.finish_link(&mut p, "late"),
            Err(PlanError::Stale)
        ));
        let drag = p.drag_node(id).unwrap();
        assert!(matches!(prompt.confirm(&mut p), Err(PlanError::Stale)));
        p.cancel_board_action();
        assert!(matches!(
            drag.drop_at(&mut p, point(0, 0)),
            Err(PlanError::Stale)
        ));
        p.drag_node(id)
            .unwrap()
            .drop_at(&mut p, point(10, 20))
            .unwrap();
        s.save_plan(&mut p).unwrap();

        let mut v = competing.focus_node(id).unwrap();
        let uncommitted = v.convert(&mut competing).unwrap();
        assert!(matches!(s.save_plan(&mut competing), Err(PlanError::Stale)));
        assert_eq!(competing.node(id).unwrap().task, Some(uncommitted));
        let fresh = s.plan().unwrap();
        assert_eq!(fresh.node(id).unwrap().position, point(10, 20));
        assert_eq!(fresh.node(id).unwrap().task, None);
        assert_eq!(fresh.tasks().len(), 1);
        assert_eq!(fresh.task(task).unwrap().stage(), Stage::Backlog);
        assert!(fresh.map_links().is_empty());
    });
    worker.shutdown().unwrap();
}

#[test]
fn conversion_refuses_to_strand_a_note_when_the_task_budget_is_full() {
    use rustide_editor::planning::{MAX_CHECKS, MAX_PAYLOAD, MAX_TEXT};
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let mut p = s.plan().unwrap();
        let count = MAX_PAYLOAD / (MAX_TEXT * MAX_CHECKS);
        let text = "z".repeat(MAX_TEXT);
        for i in 0..count {
            let task = p.create("A", "B").unwrap();
            let mut edit = p.task_mut(task).unwrap();
            for _ in 0..MAX_CHECKS - usize::from(i == 0) {
                edit.add_check(&text).unwrap();
            }
        }
        let mut v = p.outline();
        let note = v.add_note(&mut p, "Keep me", &text, point(-7, 5)).unwrap();
        let source = v.add_note(&mut p, "How?", "", point(10, 0)).unwrap();
        v.connect(&mut p, note, "asks").unwrap();
        v.key(&p, Key::Home).unwrap();
        assert!(matches!(v.convert(&mut p), Err(PlanError::Limit)));
        assert_eq!(selected(&v, &p), note);
        assert_eq!(p.tasks().len(), count);
        assert_eq!(p.column(Stage::Backlog).len(), count);
        s.save_plan(&mut p).unwrap();
        let mut p = s.plan().unwrap();
        assert_eq!(p.node(note).unwrap().task, None);
        assert_eq!(p.node(note).unwrap().body, text);
        assert_eq!(p.map_links()[0].from(), source);
        let first = p.tasks()[0].id();
        p.task_mut(first).unwrap().remove_check(0).unwrap();
        let task = p.focus_node(note).unwrap().convert(&mut p).unwrap();
        assert_eq!(task.number(), count as u64 + 1);
        s.save_plan(&mut p).unwrap();
        let p = s.plan().unwrap();
        assert_eq!(p.node(note).unwrap().task, Some(task));
        assert_eq!(p.task(task).unwrap().goal(), text);
        assert_eq!(p.map_links()[0].to(), note);
    });
    worker.shutdown().unwrap();
}

#[test]
fn invalid_nodes_and_full_collections_leave_the_saved_map_intact() {
    use rustide_editor::planning::{
        MAX_COORDINATE, MAX_LABEL, MAX_MAP_LINKS, MAX_NODES, MAX_TASKS, MAX_TEXT, MAX_TITLE,
    };
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let mut p = s.plan().unwrap();
        let mut other = s.plan().unwrap();
        let foreign = other
            .outline()
            .add_note(&mut other, "Private", "", point(0, 0))
            .unwrap();
        let mut v = p.outline();
        let corner = point(-MAX_COORDINATE, MAX_COORDINATE);
        let a = v.add_note(&mut p, "α", "🧭", corner).unwrap();
        let b = v.add_note(&mut p, "β", "", point(0, 0)).unwrap();
        assert!(matches!(
            v.connect(&mut p, foreign, "wrong draft"),
            Err(PlanError::UnknownNode)
        ));
        assert!(v.edit_note(&mut p, " ", "").is_err());
        assert!(v.edit_note(&mut p, "C", "x\0y").is_err());
        assert!(
            v.edit_note(&mut p, &"é".repeat(MAX_TITLE / 2 + 1), "")
                .is_err()
        );
        assert!(v.edit_note(&mut p, "C", &"x".repeat(MAX_TEXT + 1)).is_err());
        for pos in [
            point(i32::MIN, 0),
            point(1, i32::MAX),
            point(MAX_COORDINATE + 1, 0),
        ] {
            assert!(matches!(
                v.move_node(&mut p, pos),
                Err(PlanError::InvalidPosition)
            ));
        }
        assert!(v.connect(&mut p, a, &"x".repeat(MAX_LABEL + 1)).is_err());
        assert!(p.map_links().is_empty());
        for _ in 2..MAX_NODES {
            v.add_note(&mut p, "Repeated", "", point(0, 0)).unwrap();
        }
        assert!(matches!(
            v.add_note(&mut p, "No room", "", corner),
            Err(PlanError::Limit)
        ));
        v.key(&p, Key::Home).unwrap();
        for i in 0..MAX_MAP_LINKS {
            v.connect(&mut p, b, &format!("label {i}")).unwrap();
        }
        assert!(matches!(
            v.connect(&mut p, b, "No room"),
            Err(PlanError::Limit)
        ));
        v.key(&p, Key::Right).unwrap();
        assert_eq!(v.rows(&p).unwrap().len(), MAX_NODES + MAX_MAP_LINKS);
        for _ in 0..MAX_TASKS {
            p.create("New", "Goal").unwrap();
        }
        assert!(matches!(
            p.focus_node(a).unwrap().convert(&mut p),
            Err(PlanError::Limit)
        ));
        s.save_plan(&mut p).unwrap();
        let p = s.plan().unwrap();
        assert_eq!(p.nodes().len(), MAX_NODES);
        assert_eq!(p.node(a).unwrap().position, corner);
        assert_eq!(p.node(a).unwrap().body, "🧭");
        assert_eq!(p.node(a).unwrap().task, None);
        assert_eq!(p.node(b).unwrap().title, "β");
        assert_eq!(p.node(b).unwrap().position, point(0, 0));
        assert_eq!(p.map_links().len(), MAX_MAP_LINKS);
        assert_eq!(p.tasks().len(), MAX_TASKS);
    });
    worker.shutdown().unwrap();
}
