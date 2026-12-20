use super::*;
use rustide_editor::planning::{MoveKey, Plan, Position, STAGES, TaskId};

fn ids(plan: &Plan, stage: Stage) -> Vec<TaskId> {
    plan.column(stage).map(|task| task.id()).collect()
}

#[test]
fn keyboard_and_pointer_move_the_same_card_without_renumbering_it() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    let (a, b, c, d) = run(&worker, |s| {
        let mut plan = s.plan().unwrap();
        let a = plan.create("A", "first").unwrap();
        let b = plan.create("B", "second").unwrap();
        let c = plan.create("C", "third").unwrap();
        plan.task_mut(b)
            .unwrap()
            .set_blocker(Some("Needs evidence"))
            .unwrap();
        let down = plan.focus_card(a).unwrap().key(MoveKey::Down);
        assert!(matches!(
            plan.move_card(down),
            Ok(MoveResult::Moved(Position {
                stage: Stage::Backlog,
                row: 1
            }))
        ));
        assert_eq!(ids(&plan, Stage::Backlog), [b, a, c]);
        let drag = plan.focus_card(b).unwrap();
        assert!(matches!(
            plan.move_card(drag.drop_at(Stage::Backlog, 3)),
            Ok(MoveResult::Moved(Position {
                stage: Stage::Backlog,
                row: 2
            }))
        ));
        assert_eq!(ids(&plan, Stage::Backlog), [a, c, b]);
        let right = plan.focus_card(b).unwrap().key(MoveKey::Right);
        assert!(matches!(
            plan.move_card(right),
            Ok(MoveResult::Moved(Position {
                stage: Stage::Ready,
                row: 0
            }))
        ));
        let drag = plan.focus_card(c).unwrap();
        assert!(matches!(
            plan.move_card(drag.drop_at(Stage::Ready, 0)),
            Ok(MoveResult::Moved(_))
        ));
        let d = plan.create("D", "fourth").unwrap();
        plan.task_mut(c).unwrap().rename("Updated").unwrap();
        s.save_plan(&mut plan).unwrap();
        (a, b, c, d)
    });
    worker.shutdown().unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let plan = s.plan().unwrap();
        assert_eq!(
            plan.tasks().iter().map(|t| t.id()).collect::<Vec<_>>(),
            [a, b, c, d]
        );
        assert_eq!(ids(&plan, Stage::Backlog), [a, d]);
        assert_eq!(ids(&plan, Stage::Ready), [c, b]);
        assert_eq!(plan.task(b).unwrap().blocker(), Some("Needs evidence"));
        assert_eq!(plan.task(c).unwrap().title(), "Updated");
        assert_eq!(
            STAGES
                .iter()
                .map(|&stage| plan.column(stage).len())
                .sum::<usize>(),
            4
        );
        assert!(s.active_tab().is_none());
    });
    worker.shutdown().unwrap();
}

fn complete_if_requested(plan: &mut Plan, id: TaskId, result: MoveResult) -> Position {
    match result {
        MoveResult::Moved(position) | MoveResult::Unchanged(position) => position,
        MoveResult::ConfirmCompletion(prompt) => {
            assert_eq!(prompt.task(plan).unwrap().id(), id);
            assert_ne!(plan.position(id).unwrap().stage, Stage::Done);
            let to = prompt.destination();
            assert_eq!(to.stage, Stage::Done);
            assert_eq!(prompt.confirm(plan).unwrap(), to);
            to
        }
    }
}

fn place(plan: &mut Plan, id: TaskId, stage: Stage, gap: usize) -> Position {
    let command = plan.focus_card(id).unwrap().drop_at(stage, gap);
    let result = plan.move_card(command).unwrap();
    complete_if_requested(plan, id, result)
}

#[test]
fn every_pointer_gap_and_movement_key_agrees_with_the_displayed_rows() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        // Ten sources, fifteen possible drop gaps and six keyboard moves.
        // Include an empty column, unequal lengths and duplicate titles.
        let mut plan = s.plan().unwrap();
        for (stage, count) in STAGES.into_iter().zip([3, 1, 0, 4, 2]) {
            for row in 0..count {
                let id = plan.create("Task", "Goal").unwrap();
                place(&mut plan, id, stage, row);
            }
        }
        let initial = STAGES.map(|stage| ids(&plan, stage));
        for (source, cards) in initial.iter().enumerate() {
            for (row, &id) in cards.iter().enumerate() {
                let from = Position {
                    stage: STAGES[source],
                    row,
                };
                let mut check =
                    |target: usize, final_row: usize, key: Option<MoveKey>, gap: usize| {
                        let mut expected = initial.clone();
                        expected[source].remove(row);
                        expected[target].insert(final_row, id);
                        let focus = plan.focus_card(id).unwrap();
                        let command = match key {
                            Some(key) => focus.key(key),
                            None => focus.drop_at(STAGES[target], gap),
                        };
                        let result = plan.move_card(command).unwrap();
                        let to = Position {
                            stage: STAGES[target],
                            row: final_row,
                        };
                        assert_eq!(matches!(result, MoveResult::Unchanged(_)), from == to);
                        assert_eq!(
                            matches!(result, MoveResult::ConfirmCompletion(_)),
                            from.stage != Stage::Done && to.stage == Stage::Done
                        );
                        assert_eq!(complete_if_requested(&mut plan, id, result), to);
                        assert_eq!(plan.position(id).unwrap(), to);
                        assert_eq!(STAGES.map(|stage| ids(&plan, stage)), expected);
                        // Reverse the gesture to start the next case from the same layout.
                        let restore = row + usize::from(target == source && final_row < row);
                        assert_eq!(place(&mut plan, id, from.stage, restore), from);
                        assert_eq!(STAGES.map(|stage| ids(&plan, stage)), initial);
                    };
                for (target, column) in initial.iter().enumerate() {
                    for gap in 0..=column.len() {
                        let final_row = if target == source && gap > row {
                            gap - 1
                        } else {
                            gap
                        };
                        check(target, final_row, None, gap);
                    }
                }
                let last = cards.len() - 1;
                let left = source.saturating_sub(1);
                let right = (source + 1).min(STAGES.len() - 1);
                for (key, target, new_row) in [
                    (MoveKey::Up, source, row.saturating_sub(1)),
                    (MoveKey::Down, source, (row + 1).min(last)),
                    (MoveKey::Home, source, 0),
                    (MoveKey::End, source, last),
                    (MoveKey::Left, left, row.min(initial[left].len())),
                    (MoveKey::Right, right, row.min(initial[right].len())),
                ] {
                    check(target, new_row, Some(key), 0);
                }
            }
        }
        assert_eq!(plan.generation(), 0);
    });
    worker.shutdown().unwrap();
    assert!(!bank(&dir, "plan-a").exists());
}

fn completion(plan: &mut Plan, id: TaskId) -> rustide_editor::planning::Completion {
    let command = plan.focus_card(id).unwrap().key(MoveKey::Right);
    let MoveResult::ConfirmCompletion(prompt) = plan.move_card(command).unwrap() else {
        panic!("moving from Review to Done requires a decision");
    };
    prompt
}

#[test]
fn finishing_is_a_separate_decision_bound_to_the_exact_card_and_draft() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    let (id, other) = run(&worker, |s| {
        let mut plan = s.plan().unwrap();
        let id = plan.create("Release", "Check startup").unwrap();
        let other = plan.create("Release", "Check shutdown").unwrap();
        let mut card = plan.task_mut(id).unwrap();
        card.add_check("Worker waits").unwrap();
        card.add_check("Health check intact").unwrap();
        card.add_check("Update notes").unwrap();
        card.set_check(0, CheckState::Verified).unwrap();
        card.set_check(1, CheckState::Unresolved("Awaiting review".into()))
            .unwrap();
        card.set_blocker(Some("Waiting for review")).unwrap();
        place(&mut plan, id, Stage::Review, 0);
        place(&mut plan, other, Stage::Done, 0);
        s.save_plan(&mut plan).unwrap();

        let prompt = completion(&mut plan, id);
        assert_eq!(
            prompt.destination(),
            Position {
                stage: Stage::Done,
                row: 0
            }
        );
        let observed = prompt.task(&plan).unwrap();
        assert_eq!(observed.id(), id);
        assert_eq!(
            observed.card_status(),
            rustide_editor::planning::CardStatus {
                stage: Stage::Review,
                blocked: true,
                verified: 1,
                unresolved: 1,
                pending: 1,
                last_outcome: None,
            }
        );
        drop(prompt);
        assert_eq!(ids(&plan, Stage::Review), [id]);
        assert_eq!(ids(&plan, Stage::Done), [other]);

        let lost_focus = completion(&mut plan, id);
        plan.cancel_board_action();
        assert!(matches!(
            lost_focus.confirm(&mut plan),
            Err(PlanError::Stale)
        ));
        let replaced = completion(&mut plan, id);
        let _other_focus = plan.focus_card(other).unwrap();
        assert!(matches!(replaced.confirm(&mut plan), Err(PlanError::Stale)));
        let old_checks = completion(&mut plan, id);
        plan.task_mut(id)
            .unwrap()
            .edit_check(0, "Startup verified")
            .unwrap();
        assert!(matches!(old_checks.task(&plan), Err(PlanError::Stale)));
        assert!(matches!(
            old_checks.confirm(&mut plan),
            Err(PlanError::Stale)
        ));

        let before_save = completion(&mut plan, id);
        s.save_plan(&mut plan).unwrap();
        assert!(matches!(
            before_save.confirm(&mut plan),
            Err(PlanError::Stale)
        ));
        let cross_draft = completion(&mut plan, id);
        let mut second = s.plan().unwrap();
        assert!(matches!(
            cross_draft.confirm(&mut second),
            Err(PlanError::Stale)
        ));
        assert_eq!(ids(&second, Stage::Review), [id]);

        let approved = completion(&mut plan, id);
        approved.confirm(&mut plan).unwrap();
        assert_eq!(ids(&plan, Stage::Done), [id, other]);
        assert_eq!(ids(&s.plan().unwrap(), Stage::Review), [id]);
        let card = plan.task(id).unwrap();
        assert!(card.card_status().blocked);
        assert_eq!(card.card_status().pending, 2);
        assert_eq!(card.card_status().unresolved, 1);
        s.save_plan(&mut plan).unwrap();
        (id, other)
    });
    worker.shutdown().unwrap();

    let mut worker = dir.worker();
    run(&worker, move |s| {
        let mut plan = s.plan().unwrap();
        assert_eq!(ids(&plan, Stage::Done), [id, other]);
        let reopen = plan.focus_card(id).unwrap().key(MoveKey::Left);
        assert!(matches!(plan.move_card(reopen), Ok(MoveResult::Moved(_))));
        assert_eq!(ids(&plan, Stage::Review), [id]);
        assert_eq!(plan.task(id).unwrap().blocker(), Some("Waiting for review"));
        s.save_plan(&mut plan).unwrap();
        assert_eq!(ids(&s.plan().unwrap(), Stage::Done), [other]);
    });
    worker.shutdown().unwrap();
}

#[test]
fn invalid_drops_cancelled_drags_and_stale_saves_cannot_redirect_cards() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let mut plan = s.plan().unwrap();
        let a = plan.create("A", "One").unwrap();
        let b = plan.create("B", "Two").unwrap();
        s.save_plan(&mut plan).unwrap();
        let mut competing = s.plan().unwrap();
        for (stage, gap) in [
            (Stage::Backlog, 3),
            (Stage::Done, 1),
            (Stage::Ready, usize::MAX),
        ] {
            let command = plan.focus_card(a).unwrap().drop_at(stage, gap);
            assert!(matches!(
                plan.move_card(command),
                Err(PlanError::InvalidDrop)
            ));
        }
        let released_late = plan.focus_card(a).unwrap();
        plan.cancel_board_action();
        assert!(matches!(
            plan.move_card(released_late.drop_at(Stage::Ready, 0)),
            Err(PlanError::Stale)
        ));
        let queued = plan.focus_card(a).unwrap().key(MoveKey::Down);
        plan.task_mut(b).unwrap().rename("Changed").unwrap();
        assert!(matches!(plan.move_card(queued), Err(PlanError::Stale)));
        assert_eq!(ids(&plan, Stage::Backlog), [a, b]);

        let drag = plan.focus_card(b).unwrap();
        let moved = plan.focus_card(a).unwrap().key(MoveKey::End);
        assert!(matches!(plan.move_card(moved), Ok(MoveResult::Moved(_))));
        assert!(matches!(
            plan.move_card(drag.drop_at(Stage::Review, 0)),
            Err(PlanError::Stale)
        ));
        s.save_plan(&mut plan).unwrap();
        place(&mut competing, a, Stage::InProgress, 0);
        assert!(matches!(s.save_plan(&mut competing), Err(PlanError::Stale)));
        assert_eq!(ids(&competing, Stage::InProgress), [a]);
        assert_eq!(ids(&s.plan().unwrap(), Stage::Backlog), [b, a]);
    });
    worker.shutdown().unwrap();
}
