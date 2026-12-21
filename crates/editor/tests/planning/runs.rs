use super::*;
use rustide_editor::agent::{Failure, Frame, Provider, Request, State};
use rustide_editor::planning::{Plan, TaskId};
use rustide_editor::workspace::{
    CardContext, CardRunOptions, FileError, ReviewError, Session, TabClose,
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

fn options(parts: Vec<Part>) -> CardRunOptions {
    CardRunOptions::new(
        "Offline script",
        Scripted::new(parts),
        CardContext::Selection,
        Limits::default(),
    )
    .unwrap()
}

fn setup(s: &mut Session) -> (Plan, TaskId, rustide_editor::DocumentId) {
    let id = s.open_tab("file").unwrap();
    s.set_view(
        &s.tab(id).unwrap(),
        ViewState {
            anchor: 4,
            cursor: 0,
            ..ViewState::default()
        },
    )
    .unwrap();
    let mut plan = s.plan().unwrap();
    let task = plan.create("Local title", "Approved goal").unwrap();
    s.save_plan(&mut plan).unwrap();
    (plan, task, id)
}

#[test]
fn an_approved_review_is_visible_from_its_card_and_is_recorded_once() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    let task = run(&worker, |s| {
        let (mut plan, task, id) = setup(s);
        let focus = plan.focus_card(task).unwrap();
        let tab = s.tab(id).unwrap();
        let prompt = s
            .prepare_card_run(
                &plan,
                focus,
                &tab,
                options(vec![Part::Text("Ready".into()), Part::Complete]),
            )
            .unwrap();
        assert_eq!(prompt.task(), task);
        assert_eq!(prompt.title(), "Local title");
        assert_eq!(prompt.goal(), "Approved goal");
        assert_eq!(prompt.destination(), "Offline script");
        assert_eq!(prompt.tab().path(), tab.path());
        assert_eq!(prompt.range(), 0..4);
        assert_eq!(prompt.selection(), "base");
        assert_eq!(prompt.limits(), Limits::default());
        assert_eq!(prompt.context_bytes(), 17);
        assert!(s.card_reviews(&plan, task).unwrap().is_empty());
        assert!(s.tab_review(id).unwrap().is_none());
        let review = prompt.confirm(s, &plan).unwrap();
        let current = s.card_reviews(&plan, task).unwrap();
        assert_eq!(current.len(), 1);
        assert_eq!(current[0].state, State::Running);
        assert_eq!(current[0].turns, 0);
        assert_eq!(current[0].id, review);
        assert_eq!(s.review_panel(review).unwrap().task, Some(task));
        assert!(matches!(s.advance_review(review), Ok(Event::Requested(_))));
        assert!(matches!(s.advance_review(review), Ok(Event::Text)));
        assert_eq!(s.card_reviews(&plan, task).unwrap()[0].turns, 1);
        assert_eq!(s.review_panel(review).unwrap().text, "Ready");
        assert!(matches!(s.advance_review(review), Ok(Event::Explained)));
        assert_eq!(
            s.card_reviews(&plan, task).unwrap()[0].state,
            State::Explained
        );
        assert!(plan.task(task).unwrap().attempts().is_empty());
        s.save_plan(&mut plan).unwrap();
        assert!(s.card_reviews(&plan, task).unwrap()[0].published);
        s.save_plan(&mut plan).unwrap();
        assert!(matches!(s.close_tab(id), Ok(TabClose::Closed)));
        task
    });
    worker.shutdown().unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let plan = s.plan().unwrap();
        assert!(s.card_reviews(&plan, task).unwrap().is_empty());
        let card = plan.task(task).unwrap();
        assert_eq!(card.attempts().len(), 1);
        assert_eq!(card.attempts()[0].outcome(), Outcome::Explained);
        assert_eq!(card.stage(), Stage::Backlog);
        assert!(s.active_tab().is_none());
    });
    worker.shutdown().unwrap();
}

struct Witness {
    requests: Arc<AtomicUsize>,
    expected_goal: &'static str,
    expected_range: std::ops::Range<usize>,
    expected_text: &'static str,
    turn: Option<rustide_editor::agent::TurnId>,
}

impl Provider for Witness {
    fn begin(&mut self, request: Request<'_>) {
        self.requests.fetch_add(1, Ordering::Relaxed);
        assert_eq!(request.goal, self.expected_goal);
        assert_eq!(request.range, self.expected_range);
        assert_eq!(request.selection, self.expected_text);
        assert_eq!(
            request.context_bytes,
            request.goal.len() + request.selection.len()
        );
        assert!(request.history.is_empty() && request.instructions.is_empty());
        assert!(request.previous.is_none());
        self.turn = Some(request.turn);
    }

    fn pull(&mut self) -> Option<Frame> {
        Some(Frame {
            turn: self.turn.take()?,
            sequence: 0,
            part: Part::Text("received".into()),
        })
    }
}

fn witness(calls: &Arc<AtomicUsize>) -> Witness {
    Witness {
        requests: calls.clone(),
        expected_goal: "Approved goal",
        expected_range: 0..4,
        expected_text: "base",
        turn: None,
    }
}

fn preview(
    s: &mut Session,
    p: &mut Plan,
    task: TaskId,
    options: CardRunOptions,
) -> Result<rustide_editor::workspace::CardRunPrompt, ReviewError> {
    let focus = p.focus_card(task)?;
    let tab = s.tab(s.active_tab().unwrap())?;
    s.prepare_card_run(p, focus, &tab, options)
}

#[test]
fn only_the_selected_dirty_bytes_and_chosen_check_leave_the_card() {
    let dir = Fixture::new();
    let linked = dir.project.join("not-shared");
    fs::write(&linked, "excluded linked file").unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let (mut p, task, id) = setup(s);
        let linked_id = s.open_tab("not-shared").unwrap();
        s.link_task_file(&mut p, task, &s.tab(linked_id).unwrap())
            .unwrap();
        assert!(matches!(s.close_tab(linked_id), Ok(TabClose::Closed)));
        fs::remove_file(linked).unwrap();
        assert_eq!(
            s.task_link_status(&p, task, 0).unwrap(),
            LinkStatus::Unresolved
        );
        s.select_tab(id).unwrap();
        let mut edit = p.task_mut(task).unwrap();
        edit.set_blocker(Some("private reason")).unwrap();
        edit.add_check("omitted").unwrap();
        edit.add_check("Ready?").unwrap();
        edit.set_check(1, CheckState::Unresolved("private annotation".into()))
            .unwrap();
        s.save_plan(&mut p).unwrap();
        s.replace(id, 0..4, "left🧭right").unwrap();
        s.set_view(
            &s.tab(id).unwrap(),
            ViewState {
                anchor: 8,
                cursor: 4,
                ..ViewState::default()
            },
        )
        .unwrap();
        let sent = Arc::new(AtomicUsize::new(0));
        let goal = "Approved goal\n\nAcceptance check\nReady?";
        let spy = Witness {
            expected_text: "🧭",
            expected_range: 4..8,
            expected_goal: goal,
            ..witness(&sent)
        };
        let mut opts =
            CardRunOptions::new("Recorder", spy, CardContext::Selection, Limits::default())
                .unwrap();
        opts.include_check(1).unwrap();
        opts.include_check(1).unwrap();
        assert!(opts.include_check(usize::MAX).is_err());
        let prompt = preview(s, &mut p, task, opts).unwrap();
        assert_eq!(prompt.goal(), goal);
        assert_eq!(prompt.selection(), "🧭");
        assert!(prompt.tab().is_dirty());
        assert_eq!(prompt.range(), 4..8);
        let run = prompt.confirm(s, &p).unwrap();
        assert!(matches!(
            s.instruct_review(run, "extra"),
            Err(ReviewError::FixedScope)
        ));
        assert_eq!(sent.load(Ordering::Relaxed), 0);
        s.advance_review(run).unwrap();
        s.advance_review(run).unwrap();
        assert_eq!(sent.load(Ordering::Relaxed), 1);
        s.cancel_review(run).unwrap();

        s.set_view(
            &s.tab(id).unwrap(),
            ViewState {
                anchor: 4,
                cursor: 4,
                ..ViewState::default()
            },
        )
        .unwrap();
        assert!(matches!(
            preview(s, &mut p, task, options(vec![])),
            Err(ReviewError::Agent(Failure::InvalidRange))
        ));
        let spy = Witness {
            expected_text: "",
            expected_range: 4..4,
            ..witness(&sent)
        };
        let insertion =
            CardRunOptions::new("Local", spy, CardContext::Caret, Limits::default()).unwrap();
        let caret = preview(s, &mut p, task, insertion).unwrap();
        assert!(caret.selection().is_empty());
        let next = caret.confirm(s, &p).unwrap();
        s.advance_review(next).unwrap();
        assert_eq!(sent.load(Ordering::Relaxed), 2);
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
        s.save_plan(&mut p).unwrap();
        assert_eq!(
            p.task(task).unwrap().attempts()[1].outcome(),
            Outcome::Cancelled
        );
        assert_eq!(p.task(task).unwrap().stage(), Stage::Backlog);
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"base");
}

#[test]
fn cancelled_expired_and_stale_prompts_create_neither_requests_nor_attempts() {
    let dir = Fixture::new();
    fs::write(dir.project.join("other"), "base").unwrap();
    let path = dir.project.join("file");
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let (mut p, task, id) = setup(s);
        let sent = Arc::new(AtomicUsize::new(0));
        let make = || {
            CardRunOptions::new(
                "Offline",
                witness(&sent),
                CardContext::Selection,
                Limits::default(),
            )
            .unwrap()
        };
        drop(preview(s, &mut p, task, make()).unwrap());
        let expired = CardRunOptions::new(
            "Local",
            witness(&sent),
            CardContext::Selection,
            Limits {
                elapsed: std::time::Duration::ZERO,
                ..Limits::default()
            },
        )
        .unwrap();
        let prompt = preview(s, &mut p, task, expired).unwrap();
        assert!(matches!(
            prompt.confirm(s, &p),
            Err(ReviewError::Agent(Failure::ApprovalExpired))
        ));
        let changed = preview(s, &mut p, task, make()).unwrap();
        p.task_mut(task).unwrap().set_goal("Changed").unwrap();
        assert!(matches!(
            preview(s, &mut p, task, make()),
            Err(ReviewError::SaveCardFirst)
        ));
        p.task_mut(task).unwrap().set_goal("Approved goal").unwrap();
        assert!(changed.confirm(s, &p).is_err());
        let blur = preview(s, &mut p, task, make()).unwrap();
        s.leave_review();
        assert!(blur.confirm(s, &p).is_err());
        let stale = preview(s, &mut p, task, make()).unwrap();
        let other = s.open_tab("other").unwrap();
        s.select_tab(id).unwrap();
        assert!(stale.confirm(s, &p).is_err());
        let stale = preview(s, &mut p, task, make()).unwrap();
        let original = s.tab(id).unwrap().view();
        s.set_view(&s.tab(id).unwrap(), ViewState::default())
            .unwrap();
        s.set_view(&s.tab(id).unwrap(), original).unwrap();
        assert!(stale.confirm(s, &p).is_err());
        let stale = preview(s, &mut p, task, make()).unwrap();
        let mut second = s.plan().unwrap();
        assert!(stale.confirm(s, &second).is_err());
        let replaced = preview(s, &mut p, task, make()).unwrap();
        let active = preview(s, &mut second, task, make()).unwrap();
        assert!(replaced.confirm(s, &p).is_err());
        s.save_plan(&mut p).unwrap();
        assert!(active.confirm(s, &second).is_err());
        let disk = preview(s, &mut p, task, make()).unwrap();
        fs::write(&path, "late").unwrap();
        assert!(disk.confirm(s, &p).is_err());
        assert_eq!(sent.load(Ordering::Relaxed), 0);
        assert!(s.tab_review(id).unwrap().is_none());
        assert!(s.card_reviews(&p, task).unwrap().is_empty());
        assert!(matches!(s.close_tab(other), Ok(TabClose::Closed)));
        assert!(matches!(s.close_tab(id), Ok(TabClose::Closed)));
    });
    worker.shutdown().unwrap();
    assert!(!bank(&dir, "attempts").exists());
}

fn edits(id: rustide_editor::DocumentId) -> CardRunOptions {
    options(vec![
        Part::ProposeEdit(Call {
            id: 1,
            document: id,
            revision: 0,
            range: 0..4,
            bytes: 4,
        }),
        Part::Replacement("edit".into()),
        Part::Complete,
        Part::Complete,
    ])
}

#[test]
fn a_changed_task_cannot_authorize_a_request_or_reactivate_an_old_diff() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let (mut p, task, id) = setup(s);
        let sent = Arc::new(AtomicUsize::new(0));
        let opts = CardRunOptions::new(
            "Local",
            witness(&sent),
            CardContext::Selection,
            Limits::default(),
        )
        .unwrap();
        let first = preview(s, &mut p, task, opts)
            .unwrap()
            .confirm(s, &p)
            .unwrap();
        let mut stale = s.plan().unwrap();
        p.task_mut(task).unwrap().set_goal("changed").unwrap();
        s.save_plan(&mut p).unwrap();
        assert!(s.advance_review(first).is_err());
        assert_eq!(sent.load(Ordering::Relaxed), 0);
        assert_eq!(
            p.task(task).unwrap().attempts()[0].outcome(),
            Outcome::Failed
        );

        let retry = preview(s, &mut p, task, edits(id))
            .unwrap()
            .confirm(s, &p)
            .unwrap();
        stale.task_mut(task).unwrap().set_goal("different").unwrap();
        assert!(matches!(s.save_plan(&mut stale), Err(PlanError::Stale)));
        assert!(stale.task(task).unwrap().attempts().is_empty());
        let other = p.create("Unrelated", "Different scope").unwrap();
        s.save_plan(&mut p).unwrap();
        for _ in 0..5 {
            s.advance_review(retry).unwrap();
        }
        let Event::Reviewing(proposal) = s.advance_review(retry).unwrap() else {
            panic!()
        };
        s.focus_review(s.review_panel(retry).unwrap().focus_target())
            .unwrap();
        p.task_mut(task).unwrap().rename("another").unwrap();
        s.save_plan(&mut p).unwrap();
        p.task_mut(task).unwrap().rename("Local title").unwrap();
        s.save_plan(&mut p).unwrap();
        assert!(
            s.accept_review(&s.tab(id).unwrap(), retry, proposal)
                .is_err()
        );
        assert_eq!(
            s.review_panel(retry).unwrap().state,
            State::Failed(Failure::StaleContext)
        );
        assert_eq!(s.file(id).unwrap().document().text(), "base");
        assert_eq!(p.task(task).unwrap().attempts().len(), 2);
        assert!(p.task(other).unwrap().attempts().is_empty());
        assert!(matches!(s.close_tab(id), Ok(TabClose::Closed)));
    });
    worker.shutdown().unwrap();
}

#[test]
fn recheck_the_file_before_each_request_and_reject_ambiguous_context() {
    let dir = Fixture::new();
    let file = dir.project.join("file");
    let link = dir.project.join("alias");
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let (mut p, task, id) = setup(s);
        let sent = Arc::new(AtomicUsize::new(0));
        let opts = CardRunOptions::new(
            "Local",
            witness(&sent),
            CardContext::Selection,
            Limits::default(),
        )
        .unwrap();
        let first = preview(s, &mut p, task, opts)
            .unwrap()
            .confirm(s, &p)
            .unwrap();
        fs::hard_link(&file, &link).unwrap();
        assert!(s.advance_review(first).is_err());
        assert_eq!(sent.load(Ordering::Relaxed), 0);
        assert!(preview(s, &mut p, task, edits(id)).is_err());
        fs::remove_file(link).unwrap();
        // Windows can retain the removed name until the last handle closes.
        assert!(matches!(s.close_tab(id), Ok(TabClose::Closed)));
        let id = s.open_tab("file").unwrap();
        s.set_view(
            &s.tab(id).unwrap(),
            ViewState {
                cursor: 4,
                ..ViewState::default()
            },
        )
        .unwrap();
        let retry = preview(s, &mut p, task, edits(id))
            .unwrap()
            .confirm(s, &p)
            .unwrap();
        for _ in 0..4 {
            s.advance_review(retry).unwrap();
        }
        fs::write(file, "changed").unwrap();
        assert!(s.advance_review(retry).is_err());
        let active = s.card_reviews(&p, task).unwrap()[1];
        assert_eq!(active.turns, 1);
        assert_eq!(active.state, State::Failed(Failure::StaleContext));
        assert!(s.interrupted_reviews().unwrap().is_empty());
        s.save_plan(&mut p).unwrap();
        assert!(matches!(s.close_tab(id), Ok(TabClose::Closed)));
    });
    worker.shutdown().unwrap();
}

#[test]
fn closing_and_a_stale_save_keep_the_outcome_until_a_successful_publication() {
    let dir = Fixture::new();
    fs::write(dir.project.join("other-file"), "other").unwrap();
    let mut worker = dir.worker();
    let (mut p, task, mut old) = run(&worker, |s| {
        let (mut p, task, id) = setup(s);
        let old = s.plan().unwrap();
        let other = p.create("Other", "Different").unwrap();
        s.save_plan(&mut p).unwrap();
        let first = preview(s, &mut p, task, edits(id))
            .unwrap()
            .confirm(s, &p)
            .unwrap();
        assert!(matches!(
            s.discard_card_review(first),
            Err(PlanError::ReviewUnavailable)
        ));
        assert!(matches!(
            preview(s, &mut p, other, edits(id)),
            Err(ReviewError::Active)
        ));
        let second = s.open_tab("other-file").unwrap();
        let caret = CardRunOptions::new(
            "Local",
            Scripted::new([]),
            CardContext::Caret,
            Limits::default(),
        )
        .unwrap();
        assert!(matches!(
            preview(s, &mut p, task, caret),
            Err(ReviewError::Active)
        ));
        assert!(
            !s.close(s.request_close(id).unwrap(), CloseChoice::Cancel)
                .unwrap()
        );
        assert_eq!(s.card_reviews(&p, task).unwrap()[0].state, State::Running);
        assert_eq!(s.active_tab(), Some(second));
        s.interrupt_review(first).unwrap();
        assert!(matches!(
            s.record_task_attempt(&mut p, other, first),
            Err(PlanError::ReviewUnavailable)
        ));
        assert!(matches!(s.close_tab(id), Ok(TabClose::Closed)));
        assert!(matches!(s.close_tab(second), Ok(TabClose::Closed)));
        assert!(s.review_panel(first).is_err());
        (p, task, old)
    });
    assert!(matches!(worker.shutdown(), Err(FileError::UnsavedAttempts)));
    run(&worker, move |s| {
        assert!(matches!(s.save_plan(&mut old), Err(PlanError::Stale)));
        assert!(old.task(task).unwrap().attempts().is_empty());
        let detached = s.detached_card_reviews();
        assert_eq!(detached.len(), 1);
        assert!(!detached[0].attached);
        assert_eq!(detached[0].state, State::Failed(Failure::Interrupted));
        s.save_plan(&mut p).unwrap();
        assert!(s.detached_card_reviews().is_empty());
        s.save_plan(&mut p).unwrap();
    });
    worker.shutdown().unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let p = s.plan().unwrap();
        let saved = p.task(task).unwrap().attempts();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].outcome(), Outcome::Interrupted);
        assert!(s.card_reviews(&p, task).unwrap().is_empty());
        let notices = s.interrupted_reviews().unwrap();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].attempt_number(), saved[0].number());
        s.acknowledge_interruption(&notices[0]).unwrap();
        assert!(s.active_tab().is_none());
    });
    worker.shutdown().unwrap();
}

#[test]
fn manual_history_cannot_overtake_or_steal_a_card_attempt() {
    let dir = Fixture::new();
    fs::write(dir.project.join("older"), "older").unwrap();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let earlier = s.open_tab("older").unwrap();
        let old = s
            .start_review(
                &s.tab(earlier).unwrap(),
                "old",
                Scripted::new([]),
                Limits::default(),
            )
            .unwrap();
        s.cancel_review(old).unwrap();
        let (mut p, task, id) = setup(s);
        let other = p.create("Other", "Other goal").unwrap();
        let first = preview(s, &mut p, task, edits(id))
            .unwrap()
            .confirm(s, &p)
            .unwrap();
        s.cancel_review(first).unwrap();
        assert!(matches!(
            s.record_task_attempt(&mut p, other, first),
            Err(PlanError::ReviewUnavailable)
        ));
        let unbound = s
            .start_review(
                &s.tab(id).unwrap(),
                "ordinary",
                Scripted::new([]),
                Limits::default(),
            )
            .unwrap();
        assert!(matches!(
            s.record_task_attempt(&mut p, other, unbound),
            Err(PlanError::ReviewUnavailable)
        ));
        s.cancel_review(unbound).unwrap();
        assert!(matches!(
            s.record_task_attempt(&mut p, task, unbound),
            Err(PlanError::ReviewUnavailable)
        ));
        s.save_plan(&mut p).unwrap();
        s.record_task_attempt(&mut p, task, unbound).unwrap();
        assert!(matches!(
            s.record_task_attempt(&mut p, task, old),
            Err(PlanError::Stale)
        ));
        assert!(matches!(s.close_tab(earlier), Ok(TabClose::Closed)));
        assert!(matches!(
            s.record_task_attempt(&mut p, other, unbound),
            Err(PlanError::DuplicateAttempt)
        ));
        s.save_plan(&mut p).unwrap();
        let attempts = p.task(task).unwrap().attempts();
        assert_eq!(attempts.len(), 2);
        assert!(attempts[0].number() < attempts[1].number());
        assert!(p.task(other).unwrap().attempts().is_empty());
        assert!(matches!(s.close_tab(id), Ok(TabClose::Closed)));
    });
    worker.shutdown().unwrap();
}

#[test]
fn context_and_history_have_hard_limits_and_discard_targets_one_detached_run() {
    use rustide_editor::planning::MAX_ATTEMPTS;
    let dir = Fixture::new();
    let mut worker = dir.worker();
    let (mut p, task, id) = run(&worker, |s| {
        let (mut p, task, id) = setup(s);
        assert!(matches!(
            CardRunOptions::new(
                "bad\nlabel",
                Scripted::new([]),
                CardContext::Selection,
                Limits::default()
            ),
            Err(ReviewError::InvalidDestination)
        ));
        let mut invalid = edits(id);
        invalid.include_check(0).unwrap();
        assert!(matches!(
            preview(s, &mut p, task, invalid),
            Err(ReviewError::Plan(PlanError::InvalidCheck))
        ));
        let limited = CardRunOptions::new(
            "Local",
            Scripted::new([]),
            CardContext::Selection,
            Limits {
                context_bytes: 16,
                ..Limits::default()
            },
        )
        .unwrap();
        assert!(matches!(
            preview(s, &mut p, task, limited),
            Err(ReviewError::Agent(Failure::SizeLimit))
        ));
        assert!(s.tab_review(id).unwrap().is_none());
        (p, task, id)
    });
    // Split long sequences across the bounded worker queue.
    for _ in 0..MAX_ATTEMPTS / 8 {
        p = run(&worker, move |s| {
            for _ in 0..8 {
                let next = preview(s, &mut p, task, edits(id))
                    .unwrap()
                    .confirm(s, &p)
                    .unwrap();
                s.cancel_review(next).unwrap();
            }
            p
        });
    }
    run(&worker, move |s| {
        assert!(matches!(
            preview(s, &mut p, task, edits(id)),
            Err(ReviewError::Plan(PlanError::Limit))
        ));
        let first = s.detached_card_reviews()[0].id;
        s.discard_card_review(first).unwrap();
        assert!(s.discard_card_review(first).is_err());
        let last = preview(s, &mut p, task, edits(id))
            .unwrap()
            .confirm(s, &p)
            .unwrap();
        s.cancel_review(last).unwrap();
        s.save_plan(&mut p).unwrap();
        let attempts = p.task(task).unwrap().attempts();
        assert_eq!(attempts.len(), MAX_ATTEMPTS);
        assert!(attempts.windows(2).all(|w| w[0].number() < w[1].number()));
        assert!(matches!(
            preview(s, &mut p, task, edits(id)),
            Err(ReviewError::Plan(PlanError::Limit))
        ));
        assert!(matches!(s.close_tab(id), Ok(TabClose::Closed)));
    });
    worker.shutdown().unwrap();
}

#[test]
fn an_older_attempt_log_cannot_reuse_a_published_review_identity() {
    let dir = Fixture::new();
    let attempts = earlier_attempt_bytes(&dir);
    let mut worker = dir.worker();
    let task = run(&worker, |s| {
        let (mut p, task, id) = setup(s);
        let review = preview(s, &mut p, task, edits(id))
            .unwrap()
            .confirm(s, &p)
            .unwrap();
        s.cancel_review(review).unwrap();
        s.save_plan(&mut p).unwrap();
        assert!(matches!(s.close_tab(id), Ok(TabClose::Closed)));
        task
    });
    worker.shutdown().unwrap();
    let path = bank(&dir, "attempts");
    fs::write(&path, &attempts).unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let id = s.open_tab("file").unwrap();
        s.set_view(
            &s.tab(id).unwrap(),
            ViewState {
                cursor: 4,
                ..ViewState::default()
            },
        )
        .unwrap();
        let mut p = s.plan().unwrap();
        let run = preview(s, &mut p, task, edits(id)).unwrap();
        assert!(matches!(
            run.confirm(s, &p),
            Err(ReviewError::File(FileError::InvalidJournal))
        ));
        assert!(s.tab_review(id).unwrap().is_none());
        assert!(s.interrupted_reviews().unwrap().is_empty());
        assert!(matches!(s.close_tab(id), Ok(TabClose::Closed)));
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(path).unwrap(), attempts);
}

fn earlier_attempt_bytes(dir: &Fixture) -> Vec<u8> {
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        let first = s
            .start_review(
                &s.tab(id).unwrap(),
                "Earlier",
                Scripted::new([]),
                Limits::default(),
            )
            .unwrap();
        s.cancel_review(first).unwrap();
        assert!(matches!(s.close_tab(id), Ok(TabClose::Closed)));
    });
    worker.shutdown().unwrap();
    fs::read(bank(dir, "attempts")).unwrap()
}

#[test]
fn unpublished_card_outcomes_survive_without_publishing_unsaved_board_edits() {
    let dir = Fixture::new();
    let worker = dir.worker();
    let (task, number) = run(&worker, |s| {
        let (mut p, task, id) = setup(s);
        let review = preview(s, &mut p, task, edits(id))
            .unwrap()
            .confirm(s, &p)
            .unwrap();
        s.cancel_review(review).unwrap();
        assert!(s.recovered_outcomes().unwrap().is_empty());
        assert!(matches!(s.close_tab(id), Ok(TabClose::Closed)));
        (task, review.run.attempt_number().unwrap())
    });
    // Abandon the host before the detached outcome is saved.
    let mut worker = restart(&dir, worker);
    run(&worker, move |s| {
        let mut p = s.plan().unwrap();
        let mut list = s.recovered_outcomes().unwrap();
        assert_eq!(list.len(), 1);
        let preview = list.pop().unwrap();
        assert_eq!(preview.task(), task);
        assert_eq!(preview.number(), number);
        assert_eq!(preview.outcome(), Outcome::Cancelled);
        assert!(p.task(task).unwrap().attempts().is_empty());
        s.save_plan(&mut p).unwrap();
        let stale = s.plan().unwrap();
        s.save_plan(&mut p).unwrap();
        assert!(matches!(
            s.publish_recovered_outcome(&stale, &preview),
            Err(PlanError::Stale)
        ));
        p.create("unrelated", "unsaved").unwrap();
        s.publish_recovered_outcome(&p, &preview).unwrap();
        assert!(s.discard_recovered_outcome(&preview).is_err());
        assert!(s.recovered_outcomes().unwrap().is_empty());
        let saved = s.plan().unwrap();
        assert_eq!(saved.tasks().len(), 1);
        assert_eq!(saved.task(task).unwrap().attempts()[0].number(), number);
        assert!(matches!(s.save_plan(&mut p), Err(PlanError::Stale)));
    });
    worker.shutdown().unwrap();
}

fn restart(
    dir: &Fixture,
    worker: rustide_editor::workspace::RecoveryWorker,
) -> rustide_editor::workspace::RecoveryWorker {
    use rustide_editor::workspace::RecoveryWorker;
    // Dropping the sender initiates shutdown. Wait for the store lock,
    // without asking the old worker to discard or publish its results.
    drop(worker);
    let start = std::time::Instant::now();
    loop {
        match RecoveryWorker::start(&dir.project, &dir.home) {
            Ok(next) => return next,
            Err(_) if start.elapsed() < std::time::Duration::from_secs(5) => {
                std::thread::yield_now()
            }
            Err(e) => panic!("workspace did not reopen: {e}"),
        }
    }
}

#[test]
fn pending_history_is_ordered_and_discard_only_removes_the_displayed_entry() {
    let dir = Fixture::new();
    let worker = dir.worker();
    let task = run(&worker, |s| {
        let (mut p, task, id) = setup(s);
        let first = preview(s, &mut p, task, edits(id))
            .unwrap()
            .confirm(s, &p)
            .unwrap();
        s.cancel_review(first).unwrap();
        let _second = preview(s, &mut p, task, edits(id))
            .unwrap()
            .confirm(s, &p)
            .unwrap();
        assert!(matches!(s.close_tab(id), Ok(TabClose::Closed)));
        task
    });
    let mut worker = restart(&dir, worker);
    run(&worker, move |s| {
        let mut p = s.plan().unwrap();
        let rows = s.recovered_outcomes().unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows[0].number() < rows[1].number());
        assert_eq!(rows[1].outcome(), Outcome::Cancelled);
        assert!(matches!(
            s.publish_recovered_outcome(&p, &rows[1]),
            Err(PlanError::ReviewUnavailable)
        ));
        let id = s.open_tab("file").unwrap();
        s.set_view(
            &s.tab(id).unwrap(),
            ViewState {
                anchor: 4,
                ..ViewState::default()
            },
        )
        .unwrap();
        assert!(matches!(
            preview(s, &mut p, task, edits(id)),
            Err(ReviewError::Plan(PlanError::ReviewUnavailable))
        ));
        let run = s
            .start_review(
                &s.tab(id).unwrap(),
                "unbound",
                Scripted::new([]),
                Limits::default(),
            )
            .unwrap();
        s.cancel_review(run).unwrap();
        assert!(matches!(
            s.record_task_attempt(&mut p, task, run),
            Err(PlanError::ReviewUnavailable)
        ));
        s.discard_recovered_outcome(&rows[0]).unwrap();
        assert!(s.discard_recovered_outcome(&rows[1]).is_err());
        let latest = s.recovered_outcomes().unwrap();
        assert_eq!(latest.len(), 1);
        s.publish_recovered_outcome(&p, &latest[0]).unwrap();
        assert!(matches!(s.close_tab(id), Ok(TabClose::Closed)));
        assert_eq!(
            s.plan().unwrap().task(task).unwrap().attempts()[0].number(),
            rows[1].number()
        );
    });
    worker.shutdown().unwrap();
}

#[test]
fn lost_cleanup_after_a_plan_commit_is_idempotent() {
    let dir = Fixture::new();
    let worker = dir.worker();
    let task = run(&worker, |s| {
        let (mut p, task, id) = setup(s);
        let run = preview(s, &mut p, task, edits(id))
            .unwrap()
            .confirm(s, &p)
            .unwrap();
        s.cancel_review(run).unwrap();
        task
    });
    let mut worker = restart(&dir, worker);
    let path = bank(&dir, "outcomes");
    let earlier = fs::read(&path).unwrap();
    run(&worker, |s| {
        let row = s.recovered_outcomes().unwrap().pop().unwrap();
        let p = s.plan().unwrap();
        s.publish_recovered_outcome(&p, &row).unwrap();
    });
    worker.shutdown().unwrap();
    let saved = fs::read(bank(&dir, "plan-b")).unwrap();
    let original = fs::read(bank(&dir, "plan-a")).unwrap();
    fs::write(path, earlier).unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let row = s.recovered_outcomes().unwrap().pop().unwrap();
        let p = s.plan().unwrap();
        s.publish_recovered_outcome(&p, &row).unwrap();
        assert!(s.recovered_outcomes().unwrap().is_empty());
        assert_eq!(s.plan().unwrap().task(task).unwrap().attempts().len(), 1);
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(bank(&dir, "plan-b")).unwrap(), saved);
    assert_eq!(fs::read(bank(&dir, "plan-a")).unwrap(), original);
}

#[test]
fn an_older_log_cannot_issue_a_pending_key_and_corruption_cannot_trigger_an_edit() {
    let dir = Fixture::new();
    let log = earlier_attempt_bytes(&dir);
    let worker = dir.worker();
    let task = run(&worker, |s| {
        let (mut p, task, id) = setup(s);
        let review = preview(s, &mut p, task, edits(id))
            .unwrap()
            .confirm(s, &p)
            .unwrap();
        s.cancel_review(review).unwrap();
        task
    });
    restart(&dir, worker).shutdown().unwrap();
    let attempts = bank(&dir, "attempts");
    fs::write(&attempts, &log).unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let id = s.open_tab("file").unwrap();
        // Even an ordinary tab run must not reuse an unpublished card key.
        assert!(matches!(
            s.start_review(
                &s.tab(id).unwrap(),
                "new",
                Scripted::new([]),
                Limits::default()
            ),
            Err(ReviewError::File(FileError::InvalidJournal))
        ));
        assert!(s.tab_review(id).unwrap().is_none());
        let row = s.recovered_outcomes().unwrap().pop().unwrap();
        assert_eq!(row.task(), task);
        assert!(matches!(s.close_tab(id), Ok(TabClose::Closed)));
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(&attempts).unwrap(), log);
    let path = bank(&dir, "outcomes");
    let mut bytes = fs::read(&path).unwrap();
    let half = bytes.len() / 2;
    bytes[0] ^= 1;
    bytes[half] ^= 1;
    fs::write(&path, &bytes).unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        assert!(s.recovered_outcomes().is_err());
        let p = s.plan().unwrap();
        assert!(p.task(task).unwrap().attempts().is_empty());
        let id = s.open_tab("file").unwrap();
        assert_eq!(s.file(id).unwrap().document().text(), "base");
        assert!(matches!(s.close_tab(id), Ok(TabClose::Closed)));
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn graphical_recovery_rechecks_the_saved_board_and_resolves_one_result_at_a_time() {
    use rustide_editor::workbench::{
        Input, RecoveryControl::*, RecoveryDecision::*, Target, Workbench,
    };
    let dir = Fixture::new();
    let worker = dir.worker();
    let task = run(&worker, |s| {
        let (mut p, task, id) = setup(s);
        for _ in 0..2 {
            let attempt = preview(s, &mut p, task, edits(id))
                .unwrap()
                .confirm(s, &p)
                .unwrap();
            s.cancel_review(attempt).unwrap();
        }
        assert!(s.recovered_outcomes().unwrap().is_empty());
        task
    });
    let mut worker = restart(&dir, worker);
    let file = dir.project.join("file");
    run(&worker, move |s| {
        let mut ui =
            Workbench::from_source(s.recovery_input().prepare().unwrap(), 480, 320).unwrap();
        let resolve = |s: &mut Session, ui: &mut Workbench<'_>, index, decision| {
            for control in [Row(index), Choose(decision), Confirm] {
                let event = ui
                    .capture(Input::Activate(Target::Recovery(control)))
                    .unwrap();
                ui.dispatch(event).unwrap();
            }
            let request = ui.take_tab_request().unwrap();
            let (result, next) = s.apply_source_request(request);
            ui.set_source(next.prepare().unwrap());
            result
        };
        let pending = s.recovered_outcomes().unwrap();
        assert_eq!(pending.len(), 2);
        assert!(matches!(
            resolve(s, &mut ui, 1, Publish),
            Err(FileError::UnsavedAttempts)
        ));
        let mut changed = s.plan().unwrap();
        let other = changed.create("New", "Kept").unwrap();
        s.save_plan(&mut changed).unwrap();
        assert!(matches!(
            resolve(s, &mut ui, 0, Publish),
            Err(FileError::StaleRecovery | FileError::StaleView)
        ));
        assert_eq!(s.recovered_outcomes().unwrap().len(), 2);
        assert!(s.plan().unwrap().task(task).unwrap().attempts().is_empty());
        ui.set_source(s.recovery_input().prepare().unwrap());
        for decision in [Publish, Discard] {
            resolve(s, &mut ui, 0, decision).unwrap();
        }
        let saved = s.plan().unwrap();
        assert!(saved.task(other).is_ok());
        let history = saved.task(task).unwrap().attempts();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].number(), pending[0].number());
        assert!(s.recovered_outcomes().unwrap().is_empty());
        assert!(s.active_tab().is_none());
        assert_eq!(fs::read(file).unwrap(), b"base");
    });
    worker.shutdown().unwrap();
}
