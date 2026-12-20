use super::*;
use rustide_editor::planning::{MAX_CHECKS, MAX_PAYLOAD, MAX_TEXT};
use std::path::Path;

#[path = "service_links.rs"]
mod service_links;

#[test]
fn service_annotations_are_exact_and_survive_concurrent_edits_and_restart() {
    use rustide_editor::planning::{MAX_COORDINATE, MapPosition};
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let mut p = s.plan().unwrap();
        let one = Path::new("one/compose.yaml");
        let two = Path::new("two/compose.yaml");
        let point = Some(MapPosition { x: -42, y: 100 });
        p.set_service_annotation(one, "api", point, "remove")
            .unwrap();
        p.set_service_annotation(two, "api", None, "keep 🧭")
            .unwrap();
        p.set_service_annotation(one, "API", point, "").unwrap();
        s.save_plan(&mut p).unwrap();
        let mut stale = s.plan().unwrap();
        stale.set_service_annotation(two, "api", None, "").unwrap();
        p.set_service_annotation(one, "api", None, "").unwrap();
        p.set_service_annotation(one, "api", None, "").unwrap();
        p.set_service_annotation(one, "API", point, "update")
            .unwrap();
        for (path, service, pos, note) in [
            (Path::new("../compose.yaml"), "api", point, ""),
            (Path::new("a//b"), "api", point, ""),
            (one, "a/b", point, ""),
            (
                one,
                "API",
                Some(MapPosition {
                    x: MAX_COORDINATE + 1,
                    y: 0,
                }),
                "",
            ),
            (one, "API", point, " "),
            (one, "API", point, "x\0y"),
        ] {
            assert!(p.set_service_annotation(path, service, pos, note).is_err());
        }
        assert!(matches!(
            p.set_service_annotation(one, "API", point, &"x".repeat(MAX_TEXT + 1)),
            Err(PlanError::Limit)
        ));
        s.save_plan(&mut p).unwrap();
        assert!(matches!(s.save_plan(&mut stale), Err(PlanError::Stale)));
        assert_eq!(stale.service_annotations().len(), 2);
        assert!(s.active_tab().is_none());
    });
    worker.shutdown().unwrap();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let p = s.plan().unwrap();
        let entries = p.service_annotations();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].path(), Path::new("two/compose.yaml"));
        assert_eq!(entries[0].service(), "api");
        assert_eq!(entries[0].note(), "keep 🧭");
        assert_eq!(entries[0].position(), None);
        assert_eq!(entries[1].path(), Path::new("one/compose.yaml"));
        assert_eq!(entries[1].service(), "API");
        assert_eq!(entries[1].note(), "update");
        assert_eq!(entries[1].position(), Some(MapPosition { x: -42, y: 100 }));
    });
    worker.shutdown().unwrap();
}

#[test]
fn a_full_annotation_list_allows_replacement_and_explicit_removal() {
    use rustide_editor::planning::MAX_SERVICE_ANNOTATIONS;
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let mut p = s.plan().unwrap();
        let path = Path::new("compose.yaml");
        for i in 0..MAX_SERVICE_ANNOTATIONS {
            p.set_service_annotation(path, &format!("db{i}"), None, "keep")
                .unwrap();
        }
        assert!(matches!(
            p.set_service_annotation(path, "new", None, "extra"),
            Err(PlanError::Limit)
        ));
        p.set_service_annotation(path, "db0", None, "replace")
            .unwrap();
        p.set_service_annotation(path, "db1", None, "").unwrap();
        p.set_service_annotation(path, "new", None, "extra")
            .unwrap();
        s.save_plan(&mut p).unwrap();
        let reloaded = s.plan().unwrap();
        let entries = reloaded.service_annotations();
        assert_eq!(entries.len(), MAX_SERVICE_ANNOTATIONS);
        assert_eq!(entries[0].note(), "replace");
        assert_eq!(entries.last().unwrap().service(), "new");
    });
    worker.shutdown().unwrap();
}

#[test]
fn losing_a_save_race_never_redirects_a_provisional_task_id() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let mut first = s.plan().unwrap();
        let mut second = s.plan().unwrap();
        let winner = first.create("First", "Keep this task").unwrap();
        let other = second.create("Second", "Keep this separate").unwrap();
        assert_ne!(winner, other);
        s.save_plan(&mut first).unwrap();
        assert!(matches!(s.save_plan(&mut second), Err(PlanError::Stale)));
        assert_eq!(second.task(other).unwrap().title(), "Second");

        let mut current = s.plan().unwrap();
        assert!(current.task(other).is_err());
        assert!(current.task_mut(other).is_err());
        assert_eq!(current.task(winner).unwrap().title(), "First");
        assert_eq!(current.tasks().len(), 1);
    });
    worker.shutdown().unwrap();
}

#[test]
fn restarting_invalidates_the_previous_draft_even_when_disk_bytes_match() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    let (mut old, task) = run(&worker, |s| {
        let mut plan = s.plan().unwrap();
        let task = plan.create("Committed", "Persist across restart").unwrap();
        s.save_plan(&mut plan).unwrap();
        plan.task_mut(task).unwrap().rename("Pending").unwrap();
        (plan, task)
    });
    worker.shutdown().unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        assert!(matches!(s.save_plan(&mut old), Err(PlanError::Stale)));
        assert_eq!(old.task(task).unwrap().title(), "Pending");
        let current = s.plan().unwrap();
        assert_eq!(current.task(task).unwrap().title(), "Committed");
        assert_eq!(current.generation(), 1);
    });
    worker.shutdown().unwrap();
}

#[test]
fn a_lone_incomplete_second_bank_is_not_a_recoverable_empty_plan() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let mut plan = s.plan().unwrap();
        let task = plan.create("Keep", "Keep the original").unwrap();
        s.save_plan(&mut plan).unwrap();
        plan.task_mut(task).unwrap().rename("Later").unwrap();
        s.save_plan(&mut plan).unwrap();
        assert_eq!(plan.generation(), 2);
    });
    worker.shutdown().unwrap();
    let a = bank(&dir, "plan-a");
    let b = bank(&dir, "plan-b");
    fs::remove_file(&a).unwrap();
    fs::write(&b, []).unwrap();
    let mut worker = dir.worker();
    run(&worker, |s| assert!(s.plan().is_err()));
    worker.shutdown().unwrap();
    assert!(!a.exists());
    assert_eq!(fs::metadata(b).unwrap().len(), 0);
}

#[test]
fn later_generations_require_both_banks_after_restart() {
    for (generation, missing, remaining) in [(2, "plan-a", "plan-b"), (3, "plan-b", "plan-a")] {
        let dir = Fixture::new();
        let mut worker = dir.worker();
        run(&worker, move |s| {
            let mut plan = s.plan().unwrap();
            let task = plan.create("First", "Track each save").unwrap();
            for n in 1..=generation {
                plan.task_mut(task)
                    .unwrap()
                    .rename(&format!("Task {n}"))
                    .unwrap();
                s.save_plan(&mut plan).unwrap();
            }
            assert_eq!(plan.generation(), generation);
        });
        worker.shutdown().unwrap();
        let remaining = bank(&dir, remaining);
        let bytes = fs::read(&remaining).unwrap();
        let missing = bank(&dir, missing);
        fs::remove_file(&missing).unwrap();
        let mut worker = dir.worker();
        run(&worker, |s| assert!(s.plan().is_err()));
        worker.shutdown().unwrap();
        assert_eq!(fs::read(remaining).unwrap(), bytes);
        assert!(!missing.exists());
    }
}

#[test]
fn a_live_worker_refuses_to_reinitialize_an_observed_plan_after_deletion() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    let mut prior = run(&worker, |s| {
        let mut plan = s.plan().unwrap();
        plan.create("Original", "Never reset silently").unwrap();
        s.save_plan(&mut plan).unwrap();
        s.plan().unwrap()
    });
    fs::remove_file(bank(&dir, "plan-a")).unwrap();
    run(&worker, move |s| {
        assert!(s.plan().is_err());
        assert!(s.save_plan(&mut prior).is_err());
        assert_eq!(prior.tasks()[0].title(), "Original");
    });
    worker.shutdown().unwrap();
    assert!(!bank(&dir, "plan-a").exists());
    assert!(!bank(&dir, "plan-b").exists());
}

#[test]
fn oversized_check_lists_can_be_trimmed_and_saved_without_losing_other_work() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let mut plan = s.plan().unwrap();
        let task = plan.create("T", "G").unwrap();
        s.save_plan(&mut plan).unwrap();
        let count = MAX_PAYLOAD / (MAX_CHECKS * MAX_TEXT);
        let text = "x".repeat(MAX_TEXT);
        for i in 0..count {
            let id = if i == 0 {
                task
            } else {
                plan.create("T", "G").unwrap()
            };
            let mut card = plan.task_mut(id).unwrap();
            for _ in 0..MAX_CHECKS {
                card.add_check(&text).unwrap();
            }
        }
        plan.task_mut(task)
            .unwrap()
            .set_check(0, CheckState::Verified)
            .unwrap();
        assert!(matches!(s.save_plan(&mut plan), Err(PlanError::Limit)));
        assert!(s.plan().unwrap().task(task).unwrap().checks().is_empty());
        let mut card = plan.task_mut(task).unwrap();
        assert!(card.edit_check(0, " ").is_err());
        card.edit_check(0, &text).unwrap();
        assert!(card.edit_check(MAX_CHECKS, "Invalid").is_err());
        assert!(card.remove_check(MAX_CHECKS).is_err());
        assert_eq!(card.checks()[0].state(), &CheckState::Verified);
        assert_eq!(card.checks()[0].text(), text);
        card.edit_check(0, "Check again").unwrap();
        card.remove_check(1).unwrap();
        s.save_plan(&mut plan).unwrap();
        let saved = s.plan().unwrap();
        assert_eq!(saved.tasks().len(), count);
        let checks = saved.task(task).unwrap().checks();
        assert_eq!(checks.len(), MAX_CHECKS - 1);
        assert_eq!(checks[0].text(), "Check again");
        assert_eq!(checks[0].state(), &CheckState::Pending);
        assert_eq!(saved.tasks()[count - 1].checks().len(), MAX_CHECKS);
    });
    worker.shutdown().unwrap();
}
