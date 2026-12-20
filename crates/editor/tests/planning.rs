#![forbid(unsafe_code)]
#![cfg(feature = "local-files")]

#[path = "planning/board.rs"]
mod board;
#[path = "planning/consistency.rs"]
mod consistency;
#[path = "planning/map.rs"]
mod map;
#[path = "planning/runs.rs"]
mod runs;
mod support;

use rustide_editor::agent::{Call, Event, Limits, Part, Scripted};
use rustide_editor::planning::{CheckState, LinkStatus, MoveResult, Outcome, PlanError, Stage};
use rustide_editor::workspace::{CloseChoice, ViewState};
use std::fs;
use support::{Fixture, run};

fn bank(dir: &Fixture, name: &str) -> std::path::PathBuf {
    fs::read_dir(&dir.home)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join(name)
}

#[test]
fn invalid_input_never_changes_the_previous_decision() {
    use rustide_editor::planning::{MAX_CHECKS, MAX_TITLE};
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let mut plan = s.plan().unwrap();
        assert!(plan.create("   ", "blank").is_err());
        assert!(plan.create("Title", "bad\0goal").is_err());
        let id = plan.create("Startup", "Wait").unwrap();
        assert_eq!(id.number(), 1);
        let mut card = plan.task_mut(id).unwrap();
        assert!(card.rename(&"é".repeat(MAX_TITLE / 2 + 1)).is_err());
        assert!(card.set_goal("").is_err());
        assert_eq!((card.title(), card.goal()), ("Startup", "Wait"));
        card.set_blocker(Some("Waiting")).unwrap();
        assert!(card.set_blocker(Some(" ")).is_err());
        assert_eq!(card.blocker(), Some("Waiting"));
        for i in 0..MAX_CHECKS {
            card.add_check(&format!("Check {i}")).unwrap();
        }
        assert!(matches!(card.add_check("Extra"), Err(PlanError::Limit)));
        card.set_check(0, CheckState::Verified).unwrap();
        assert!(
            card.set_check(0, CheckState::Unresolved(String::new()))
                .is_err()
        );
        assert_eq!(card.checks()[0].state(), &CheckState::Verified);
        assert!(card.remove_check(MAX_CHECKS).is_err());
        assert!(card.unlink(0).is_err());
        assert_eq!(card.checks().len(), MAX_CHECKS);
        s.save_plan(&mut plan).unwrap();
        let reloaded = s.plan().unwrap();
        assert_eq!(reloaded.task(id).unwrap().checks()[0].text(), "Check 0");
    });
    worker.shutdown().unwrap();
}

#[test]
fn snapshots_are_private_to_one_workspace_and_never_start_a_provider() {
    use rustide_editor::workspace::RecoveryWorker;
    let dir = Fixture::new();
    let mut worker = dir.worker();
    let (mut plan, task) = run(&worker, |s| {
        let mut plan = s.plan().unwrap();
        let task = plan.create("Goal", "Keep private").unwrap();
        let id = s.open_tab("file").unwrap();
        let stale = s.tab(id).unwrap();
        s.set_view(
            &stale,
            ViewState {
                cursor: 2,
                ..ViewState::default()
            },
        )
        .unwrap();
        assert!(s.link_task_file(&mut plan, task, &stale).is_err());
        let tab = s.tab(id).unwrap();
        s.link_task_file(&mut plan, task, &tab).unwrap();
        assert_eq!(
            s.task_link_status(&plan, task, 0).unwrap(),
            LinkStatus::MatchesIdentity
        );
        assert!(s.link_task_file(&mut plan, task, &tab).is_err());
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
        (plan, task)
    });
    assert!(!bank(&dir, "plan-a").exists() && !bank(&dir, "plan-b").exists());
    let (mut old, task) = run(&worker, move |s| {
        s.save_plan(&mut plan).unwrap();
        (plan, task)
    });
    worker.shutdown().unwrap();
    let original = bank(&dir, "plan-a");
    let bytes = fs::read(&original).unwrap();
    assert!(!bank(&dir, "attempts").exists());
    let other = dir.root.join("other");
    fs::create_dir(&other).unwrap();
    let mut worker = RecoveryWorker::start(&other, &dir.home).unwrap();
    run(&worker, move |s| {
        assert!(s.plan().unwrap().tasks().is_empty());
        assert!(matches!(s.save_plan(&mut old), Err(PlanError::Stale)));
        assert!(s.task_link_status(&old, task, 0).is_err());
        assert!(s.active_tab().is_none());
    });
    worker.shutdown().unwrap();
    // A same-content replacement does not inherit the former link.
    fs::rename(dir.project.join("file"), dir.project.join("original")).unwrap();
    fs::write(dir.project.join("file"), "base").unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let plan = s.plan().unwrap();
        assert_eq!(
            s.task_link_status(&plan, task, 0).unwrap(),
            LinkStatus::Unresolved
        );
        assert_eq!(plan.task(task).unwrap().links().len(), 1);
        assert!(s.active_tab().is_none());
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(original).unwrap(), bytes);
    assert_eq!(fs::read_dir(other).unwrap().count(), 0);
}

#[test]
fn replanted_or_shared_storage_blocks_planning_but_not_editor_recovery() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    let mut prior = run(&worker, |s| {
        let mut plan = s.plan().unwrap();
        plan.create("Original", "Keep").unwrap();
        s.save_plan(&mut plan).unwrap();
        plan
    });
    let a = bank(&dir, "plan-a");
    let original = fs::read(&a).unwrap();
    let alias = dir.root.join("alias");
    fs::hard_link(&a, &alias).unwrap();
    run(&worker, move |s| {
        assert!(s.save_plan(&mut prior).is_err());
        assert!(s.plan().is_err());
    });
    fs::remove_file(&alias).unwrap();
    fs::rename(&a, &alias).unwrap();
    fs::copy(&alias, &a).unwrap();
    run(&worker, |s| {
        assert!(matches!(s.plan(), Err(PlanError::Damaged)));
        let id = s.open_tab("file").unwrap();
        s.replace(id, 0..0, "my ").unwrap();
        s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery)
            .unwrap();
        assert_eq!(s.inspect(0).unwrap().unwrap().text(), "my base");
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(alias).unwrap(), original);
    assert_eq!(fs::read(a).unwrap(), original);
    assert!(!bank(&dir, "plan-b").exists());
}

#[cfg(unix)]
#[test]
fn a_widened_permission_blocks_both_loading_and_publishing() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Fixture::new();
    let mut worker = dir.worker();
    let mut plan = run(&worker, |s| {
        let mut plan = s.plan().unwrap();
        plan.create("Private", "Private").unwrap();
        s.save_plan(&mut plan).unwrap();
        plan
    });
    let a = bank(&dir, "plan-a");
    assert_eq!(
        fs::metadata(&a).unwrap().permissions().mode() & 0o777,
        0o600
    );
    fs::set_permissions(&a, fs::Permissions::from_mode(0o644)).unwrap();
    run(&worker, move |s| {
        assert!(s.plan().is_err());
        assert!(s.save_plan(&mut plan).is_err());
    });
    worker.shutdown().unwrap();
    assert!(!bank(&dir, "plan-b").exists());
}

#[test]
fn one_task_survives_two_real_attempts_a_rename_and_a_missing_link() {
    use rustide_editor::agent::State;
    use rustide_editor::planning::MapPosition;
    use rustide_editor::workspace::{CardContext, CardRunOptions};
    let dir = Fixture::new();
    let path = dir.project.join("file");
    fs::write(&path, "condition: service_started").unwrap();
    let mut worker = dir.worker();
    let (task, idea, risk) = run(&worker, |s| {
        let mut plan = s.plan().unwrap();
        let mut map = plan.outline();
        let risk = map
            .add_note(&mut plan, "Startup race", "", MapPosition::default())
            .unwrap();
        let idea = map
            .add_note(
                &mut plan,
                "Wait for a healthy database",
                "Keep the worker offline until ready",
                MapPosition { x: 10, y: 20 },
            )
            .unwrap();
        plan.focus_node(risk)
            .unwrap()
            .connect(&mut plan, idea, "motivates")
            .unwrap();
        let task = plan.focus_node(idea).unwrap().convert(&mut plan).unwrap();
        let place = plan.focus_card(task).unwrap().drop_at(Stage::InProgress, 0);
        assert!(matches!(plan.move_card(place), Ok(MoveResult::Moved(_))));
        let mut card = plan.task_mut(task).unwrap();
        card.set_blocker(Some("Waiting for startup evidence"))
            .unwrap();
        card.add_check("Worker requires service_healthy").unwrap();
        card.add_check("Existing health check is unchanged")
            .unwrap();
        card.set_check(1, CheckState::Unresolved("Needs a second review".into()))
            .unwrap();
        let id = s.open_tab("file").unwrap();
        s.set_view(
            &s.tab(id).unwrap(),
            ViewState {
                anchor: 11,
                cursor: 26,
                ..ViewState::default()
            },
        )
        .unwrap();
        let tab = s.tab(id).unwrap();
        s.link_task_file(&mut plan, task, &tab).unwrap();
        s.save_plan(&mut plan).unwrap();
        let prepare = |script| {
            CardRunOptions::new(
                "Offline",
                Scripted::new(script),
                CardContext::Selection,
                Limits::default(),
            )
            .unwrap()
        };
        let card = plan.focus_card(task).unwrap();
        let prompt = s
            .prepare_card_run(&plan, card, &tab, prepare(vec![Part::Complete]))
            .unwrap();
        assert_eq!(prompt.goal(), plan.task(task).unwrap().goal());
        assert_eq!(prompt.selection(), "service_started");
        let first = prompt.confirm(s, &plan).unwrap();
        assert!(matches!(
            s.record_task_attempt(&mut plan, task, first),
            Err(PlanError::ReviewUnavailable)
        ));
        s.cancel_review(first).unwrap();
        assert!(matches!(
            s.record_task_attempt(&mut plan, task, first),
            Err(PlanError::ReviewUnavailable)
        ));
        let card = plan.focus_card(task).unwrap();
        let retry = s
            .prepare_card_run(
                &plan,
                card,
                &s.tab(id).unwrap(),
                prepare(vec![
                    Part::ProposeEdit(Call {
                        id: 1,
                        document: id,
                        revision: 0,
                        range: 11..26,
                        bytes: 15,
                    }),
                    Part::Replacement("service_healthy".into()),
                    Part::Complete,
                    Part::Complete,
                ]),
            )
            .unwrap()
            .confirm(s, &plan)
            .unwrap();
        let attempts = s.card_reviews(&plan, task).unwrap();
        assert_eq!(attempts.len(), 2);
        assert!(!attempts[0].attached && attempts[1].attached);
        assert_eq!(
            (attempts[0].id, attempts[0].state),
            (first, State::Cancelled)
        );
        assert_eq!((attempts[1].id, attempts[1].state), (retry, State::Running));
        for _ in 0..5 {
            s.advance_review(retry).unwrap();
        }
        let Event::Reviewing(proposal) = s.advance_review(retry).unwrap() else {
            panic!()
        };
        let link = s.card_reviews(&plan, task).unwrap()[1];
        assert_eq!(link.state, State::Reviewing);
        let panel = s.review_panel(link.id).unwrap();
        assert_eq!(panel.task, Some(task));
        s.focus_review(panel.focus_target()).unwrap();
        s.accept_review(&s.tab(id).unwrap(), retry, proposal)
            .unwrap();
        assert_eq!(
            s.card_reviews(&plan, task).unwrap()[1].state,
            State::Accepted
        );
        let mut card = plan.task_mut(task).unwrap();
        card.rename("Wait for database readiness").unwrap();
        card.set_check(0, CheckState::Verified).unwrap();
        assert_eq!(card.stage(), Stage::InProgress);
        assert_eq!(card.blocker(), Some("Waiting for startup evidence"));
        plan.focus_node(idea)
            .unwrap()
            .move_node(&mut plan, MapPosition { x: -7, y: 56 })
            .unwrap();
        s.save_plan(&mut plan).unwrap();
        s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery)
            .unwrap();
        (task, idea, risk)
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"condition: service_started");
    fs::rename(&path, dir.project.join("moved")).unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let mut plan = s.plan().unwrap();
        assert_eq!(plan.tasks().len(), 1);
        let card = plan.task(task).unwrap();
        assert_eq!(card.id(), task);
        assert_eq!(card.title(), "Wait for database readiness");
        let node = plan.node(idea).unwrap();
        assert_eq!(node.task, Some(task));
        assert_eq!(node.title, card.title());
        assert_eq!(node.position, MapPosition { x: -7, y: 56 });
        assert_eq!(plan.map_links().len(), 1);
        let edge = &plan.map_links()[0];
        assert_eq!(
            (edge.from(), edge.to(), edge.label()),
            (risk, idea, "motivates")
        );
        assert_eq!(card.goal(), "Keep the worker offline until ready");
        assert_eq!(card.stage(), Stage::InProgress);
        assert!(card.blocker().is_some());
        assert_eq!(card.checks()[0].state(), &CheckState::Verified);
        assert_eq!(
            card.checks()[1].state(),
            &CheckState::Unresolved("Needs a second review".into())
        );
        assert_eq!(card.links()[0].path().to_str(), Some("file"));
        assert_eq!(card.links()[0].span(), 11..26);
        assert_eq!(
            s.task_link_status(&plan, task, 0).unwrap(),
            LinkStatus::Unresolved
        );
        assert_eq!(card.attempts().len(), 2);
        assert_eq!(card.attempts()[0].outcome(), Outcome::Cancelled);
        assert_eq!(card.attempts()[1].outcome(), Outcome::Accepted);
        assert_eq!(card.attempts()[1].revision(), 0);
        assert!(card.attempts()[0].number() < card.attempts()[1].number());
        assert!(s.active_tab().is_none());
        assert!(s.interrupted_reviews().unwrap().is_empty());
        assert_eq!(
            s.inspect(0).unwrap().unwrap().text(),
            "condition: service_healthy"
        );
        let mut card = plan.task_mut(task).unwrap();
        card.set_blocker(None).unwrap();
        assert_eq!(card.stage(), Stage::InProgress);
        let finish = plan.focus_card(task).unwrap().drop_at(Stage::Done, 0);
        let MoveResult::ConfirmCompletion(prompt) = plan.move_card(finish).unwrap() else {
            panic!()
        };
        let status = prompt.task(&plan).unwrap().card_status();
        assert_eq!(status.last_outcome, Some(Outcome::Accepted));
        assert_eq!(status.unresolved, 1);
        assert_eq!(status.stage, Stage::InProgress);
        prompt.confirm(&mut plan).unwrap();
        s.save_plan(&mut plan).unwrap();
        assert_eq!(s.plan().unwrap().task(task).unwrap().stage(), Stage::Done);
    });
    worker.shutdown().unwrap();
}
