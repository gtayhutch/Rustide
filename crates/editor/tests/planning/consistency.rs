use super::*;
use rustide_editor::planning::{MAX_CHECKS, MAX_PAYLOAD, MAX_TEXT};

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
