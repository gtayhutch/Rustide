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
