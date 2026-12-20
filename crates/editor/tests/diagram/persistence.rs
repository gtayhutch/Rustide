use crate::support::{Fixture, run};
use rustide_editor::planning::{MapPosition, Plan};
use rustide_editor::workspace::diagram::{DiagramEdit, DiagramItem, DiagramStatus, DiagramView};
use rustide_editor::workspace::{CloseChoice, Session};
use std::fs;
use std::path::Path;

const FILE: &str = "compose.yaml";
const SOURCE: &str = "services:\n  api:\n    image: app\n  db:\n    image: postgres\n";
const WITHOUT_DB: &str = "services:\n  api:\n    image: app\n";
const REORDERED: &str = "services:\n  db:\n    image: postgres\n  api:\n    image: app\n";
const POSITION: MapPosition = MapPosition { x: -127, y: 309 };
const NOTE: &str = "Review backups 🧭";

fn refresh(s: &mut Session) {
    let tab = s.tab(s.active_tab().unwrap()).unwrap();
    let result = s.request_diagram(&tab).unwrap().analyze();
    assert!(matches!(
        s.publish_diagram(result),
        Ok(DiagramStatus::Current)
    ));
}

fn view(s: &mut Session, plan: &Plan) -> DiagramView {
    let tab = s.tab(s.active_tab().unwrap()).unwrap();
    s.diagram_view(&tab, plan).unwrap()
}

fn focus(s: &mut Session, plan: &Plan, index: usize) -> DiagramView {
    let current = view(s, plan);
    s.focus_diagram(&current, DiagramItem::Service(index))
        .unwrap();
    view(s, plan)
}

fn annotate_db(s: &mut Session, plan: &mut Plan) {
    refresh(s);
    let db = focus(s, plan, 1);
    assert_eq!(db.nodes()[1].name, "db");
    s.edit_diagram_node(&db, plan, DiagramEdit::Move(POSITION))
        .unwrap();
    let moved = view(s, plan);
    s.edit_diagram_node(&moved, plan, DiagramEdit::Note(NOTE))
        .unwrap();
}

fn check_db(current: &DiagramView, index: usize) {
    let db = &current.nodes()[index];
    assert_eq!(db.name, "db");
    assert!(db.manual);
    assert_eq!(db.position, POSITION);
    assert_eq!(db.note, NOTE);
    assert!(current.unresolved_annotations().is_empty());
}

#[test]
fn annotations_survive_restart_without_following_the_same_service_in_another_file() {
    let dir = Fixture::new();
    fs::create_dir(dir.project.join("other")).unwrap();
    for path in [FILE, "other/compose.yaml"] {
        fs::write(dir.project.join(path), SOURCE).unwrap();
    }
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_tab(FILE).unwrap();
        let mut plan = s.plan().unwrap();
        annotate_db(s, &mut plan);
        check_db(&view(s, &plan), 1);
        assert!(s.plan().unwrap().service_annotations().is_empty());
        s.save_plan(&mut plan).unwrap();
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();

    let mut worker = dir.worker();
    run(&worker, |s| {
        let plan = s.plan().unwrap();
        let other = s.open_tab("other/compose.yaml").unwrap();
        refresh(s);
        let separate = view(s, &plan);
        assert_eq!(separate.nodes().len(), 2);
        assert_eq!(separate.nodes()[1].name, "db");
        assert!(
            separate
                .nodes()
                .iter()
                .all(|n| !n.manual && n.note.is_empty())
        );
        assert!(separate.unresolved_annotations().is_empty());
        s.close(s.request_close(other).unwrap(), CloseChoice::Discard)
            .unwrap();
        let id = s.open_tab(FILE).unwrap();
        refresh(s);
        check_db(&view(s, &plan), 1);
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();
    for path in [FILE, "other/compose.yaml"] {
        assert_eq!(fs::read_to_string(dir.project.join(path)).unwrap(), SOURCE);
    }
}

#[test]
fn missing_service_keeps_its_annotation_and_recovers_it_at_a_new_index() {
    let dir = Fixture::new();
    fs::write(dir.project.join(FILE), SOURCE).unwrap();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_tab(FILE).unwrap();
        let mut plan = s.plan().unwrap();
        annotate_db(s, &mut plan);
        s.replace(id, 0..SOURCE.len(), WITHOUT_DB).unwrap();
        refresh(s);
        let missing = view(s, &plan);
        assert_eq!(missing.nodes().len(), 1);
        let api = &missing.nodes()[0];
        assert_eq!(api.name, "api");
        assert!(!api.manual && api.note.is_empty());
        assert_eq!(missing.unresolved_annotations().len(), 1);
        let orphan = &missing.unresolved_annotations()[0];
        assert_eq!(orphan.path(), Path::new(FILE));
        assert_eq!(orphan.service(), "db");
        assert_eq!(orphan.position(), Some(POSITION));
        assert_eq!(orphan.note(), NOTE);
        s.save_plan(&mut plan).unwrap();
        let mut reloaded = s.plan().unwrap();

        s.replace(id, 0..WITHOUT_DB.len(), REORDERED).unwrap();
        refresh(s);
        let reordered = view(s, &reloaded);
        check_db(&reordered, 0);
        let api = &reordered.nodes()[1];
        assert_eq!(api.name, "api");
        assert!(!api.manual && api.note.is_empty());
        let db = focus(s, &reloaded, 0);
        s.edit_diagram_node(&db, &mut reloaded, DiagramEdit::ResetPosition)
            .unwrap();
        let reset = view(s, &reloaded);
        assert!(!reset.nodes()[0].manual);
        assert_eq!(reset.nodes()[0].note, NOTE);
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read_to_string(dir.project.join(FILE)).unwrap(), SOURCE);
}

#[test]
fn an_old_diagram_view_cannot_overwrite_a_newer_plan_annotation() {
    let dir = Fixture::new();
    fs::write(dir.project.join(FILE), SOURCE).unwrap();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_tab(FILE).unwrap();
        let mut plan = s.plan().unwrap();
        refresh(s);
        let stale = focus(s, &plan, 1);
        plan.set_service_annotation(Path::new(FILE), "db", Some(POSITION), NOTE)
            .unwrap();
        assert!(
            s.edit_diagram_node(&stale, &mut plan, DiagramEdit::Note("stale"))
                .is_err()
        );
        check_db(&view(s, &plan), 1);
        let current = focus(s, &plan, 1);
        s.edit_diagram_node(&current, &mut plan, DiagramEdit::Note("confirmed"))
            .unwrap();
        let edited = view(s, &plan);
        assert_eq!(edited.nodes()[1].note, "confirmed");
        assert_eq!(edited.nodes()[1].position, POSITION);
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();
}
