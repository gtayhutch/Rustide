use super::{Fixture, PlanError, run};
use rustide_editor::compose::ServiceId;
use rustide_editor::planning::{MAX_SERVICE_LINKS, MapPosition, MoveKey, ServiceOwner};

#[test]
fn a_note_and_its_card_keep_independent_service_links_across_restart() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    let (node, task, key) = run(&worker, |s| {
        let mut p = s.plan().unwrap();
        let key = ServiceId::new("dev/compose.yaml", "api").unwrap();
        let mut outline = p.outline();
        let node = outline
            .add_note(&mut p, "Wait", "", MapPosition::default())
            .unwrap();
        let note = ServiceOwner::Node(node);
        p.link_service(note, &key).unwrap();
        assert!(matches!(outline.convert(&mut p), Err(PlanError::Stale)));
        let task = p.focus_node(node).unwrap().convert(&mut p).unwrap();
        assert_eq!(p.service_links().len(), 1);
        assert_eq!(p.service_links()[0].owner(), note);
        let movement = p.focus_card(task).unwrap().key(MoveKey::Right);
        p.link_service(ServiceOwner::Task(task), &key).unwrap();
        assert!(matches!(p.move_card(movement), Err(PlanError::Stale)));
        assert!(p.link_service(note, &key).is_err());
        assert!(p.service_annotations().is_empty());
        p.set_service_annotation(key.path(), key.name(), None, "keep")
            .unwrap();
        assert!(p.service_annotations()[0].id() == &key);
        s.save_plan(&mut p).unwrap();
        (node, task, key)
    });
    worker.shutdown().unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let mut p = s.plan().unwrap();
        let note = ServiceOwner::Node(node);
        assert_eq!(p.service_links().len(), 2);
        assert!(p.service_links().iter().all(|link| link.service() == &key));
        assert_eq!(p.service_links()[0].owner(), note);
        assert_eq!(p.service_links()[1].owner(), ServiceOwner::Task(task));
        assert!(matches!(
            p.focus_node(node).unwrap().remove_node(&mut p),
            Err(PlanError::LinkedNode)
        ));
        p.unlink_service(note, &key).unwrap();
        assert!(p.unlink_service(note, &key).is_err());
        p.focus_node(node).unwrap().remove_node(&mut p).unwrap();
        s.save_plan(&mut p).unwrap();
        let current = s.plan().unwrap();
        assert_eq!(current.service_links().len(), 1);
        assert_eq!(current.service_links()[0].owner(), ServiceOwner::Task(task));
        assert!(current.service_annotations()[0].id() == &key);
        assert!(s.active_tab().is_none());
    });
    worker.shutdown().unwrap();
}

#[test]
fn competing_drafts_cannot_redirect_links_or_overwrite_a_newer_decision() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let mut a = s.plan().unwrap();
        let mut b = s.plan().unwrap();
        let first = a.create("A", "G").unwrap();
        let other = b.create("A", "G").unwrap();
        let node = b
            .outline()
            .add_note(&mut b, "A", "", MapPosition::default())
            .unwrap();
        let key = ServiceId::new("compose.yaml", "api").unwrap();
        assert!(matches!(
            a.link_service(ServiceOwner::Task(other), &key),
            Err(PlanError::UnknownTask)
        ));
        assert!(matches!(
            a.link_service(ServiceOwner::Node(node), &key),
            Err(PlanError::UnknownNode)
        ));
        a.link_service(ServiceOwner::Task(first), &key).unwrap();
        b.link_service(ServiceOwner::Node(node), &key).unwrap();
        s.save_plan(&mut a).unwrap();
        assert!(matches!(s.save_plan(&mut b), Err(PlanError::Stale)));
        assert_eq!(b.service_links()[0].owner(), ServiceOwner::Node(node));
        assert_eq!(
            s.plan().unwrap().service_links()[0].owner(),
            ServiceOwner::Task(first)
        );
    });
    worker.shutdown().unwrap();
}

#[test]
fn a_full_link_list_allows_only_explicit_replacement() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let mut p = s.plan().unwrap();
        let owner = ServiceOwner::Task(p.create("T", "G").unwrap());
        for i in 0..MAX_SERVICE_LINKS {
            p.link_service(
                owner,
                &ServiceId::new(format!("{i}/compose.yaml"), "api").unwrap(),
            )
            .unwrap();
        }
        let other = ServiceId::new("0/compose.yaml", "API").unwrap();
        assert!(matches!(
            p.link_service(owner, &other),
            Err(PlanError::Limit)
        ));
        assert!(p.unlink_service(owner, &other).is_err());
        p.unlink_service(owner, &ServiceId::new("0/compose.yaml", "api").unwrap())
            .unwrap();
        p.link_service(owner, &other).unwrap();
        s.save_plan(&mut p).unwrap();
        let current = s.plan().unwrap();
        assert_eq!(current.service_links().len(), MAX_SERVICE_LINKS);
        assert!(current.service_links().last().unwrap().service() == &other);
    });
    worker.shutdown().unwrap();
}
