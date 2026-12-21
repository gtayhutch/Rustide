//! Card runs retain only outcome metadata after losing their tab. Publication
//! is explicit and independent of accepting an edit or saving project files.
use super::{OpenFile, Session};
use crate::agent::{Failure, Meter, RunId, State};
use crate::planning::{Attempt, Outcome, Plan, PlanError, TaskId};
use crate::workspace::{
    FileError, RecoveredOutcome, ReviewId,
    recovery::outcomes::{MAX_PENDING, Pending},
};

/// Live or pending display information. Only an attached review still has
/// a panel. No caller-supplied copy of these fields can create an outcome.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CardReview {
    pub task: TaskId,
    pub id: ReviewId,
    pub state: State,
    pub turns: usize,
    pub meter: Meter,
    pub context_bytes: usize,
    pub revision: u64,
    pub attached: bool,
    pub published: bool,
}

pub(super) fn outcome(state: State) -> Option<Outcome> {
    Some(match state {
        State::Running | State::Reviewing => return None,
        State::Accepted => Outcome::Accepted,
        State::Rejected => Outcome::Rejected,
        State::Cancelled => Outcome::Cancelled,
        State::Explained => Outcome::Explained,
        State::Failed(Failure::Interrupted) => Outcome::Interrupted,
        State::Failed(_) => Outcome::Failed,
        State::Paused(_) => Outcome::Paused,
    })
}

impl CardReview {
    fn pending(self) -> Option<Pending> {
        if self.published {
            return None;
        }
        Some(Pending {
            task: self.task,
            key: self.id.run.attempt_key()?,
            revision: self.revision,
            outcome: outcome(self.state)?,
        })
    }
}

impl Pending {
    fn published(self, plan: &Plan) -> Result<bool, PlanError> {
        let Some((task, old)) = plan.recorded(self.key) else {
            return Ok(false);
        };
        if task != self.task || old.revision() != self.revision || old.outcome() != self.outcome {
            return Err(PlanError::DuplicateAttempt);
        }
        Ok(true)
    }
}

impl OpenFile {
    fn card_review(&self) -> Option<CardReview> {
        let binding = self.card.as_ref()?;
        let run = self.review.as_ref()?;
        Some(CardReview {
            task: binding.task.id(),
            id: ReviewId {
                document: self.file.document().id(),
                run: run.id(),
            },
            state: run.state(),
            turns: run.turns(),
            meter: run.meter(),
            context_bytes: run.context_bytes(),
            revision: run.base_revision(),
            attached: true,
            published: binding.published,
        })
    }
}

impl Session {
    pub(super) fn protect_card_result(&mut self, id: RunId) -> Result<(), FileError> {
        if let Some(entry) = self
            .open
            .iter()
            .filter_map(OpenFile::card_review)
            .find(|r| r.id.run == id)
            .and_then(CardReview::pending)
        {
            self.journal.remember_outcome(entry)?;
        }
        Ok(())
    }

    /// Inspect durable results from a previous worker. A live or detached
    /// review still belongs to this worker's regular save/discard workflow.
    pub fn recovered_outcomes(&mut self) -> Result<Vec<RecoveredOutcome>, PlanError> {
        let current = self.reviews_in_order();
        let mut previews = self.journal.outcome_previews()?;
        previews.retain(|row| !current.iter().any(|r| r.pending() == Some(row.entry)));
        Ok(previews)
    }

    /// Retry only the private result write after a storage error. No plan,
    /// review state, approval, editor text or interruption notice changes.
    pub fn retry_card_outcome(&mut self, id: ReviewId) -> Result<(), PlanError> {
        let entry = self
            .reviews_in_order()
            .into_iter()
            .find(|r| r.id == id)
            .and_then(CardReview::pending)
            .ok_or(PlanError::ReviewUnavailable)?;
        self.journal.remember_outcome(entry)?;
        Ok(())
    }

    /// Publish just this result on the exact saved board behind the supplied
    /// view. Reload after success. An interrupted cleanup can safely be retried.
    pub fn publish_recovered_outcome(
        &mut self,
        plan: &Plan,
        preview: &RecoveredOutcome,
    ) -> Result<(), PlanError> {
        self.check_plan_root()?;
        self.journal.check_outcome(preview)?;
        let entry = preview.entry;
        let mut saved = self.journal.current_board(plan)?;
        if !entry.published(&saved)? {
            for earlier in self.journal.pending_outcomes()? {
                if earlier.task == entry.task
                    && earlier.key.0 == entry.key.0
                    && earlier.key.1 < entry.key.1
                    && !earlier.published(&saved)?
                {
                    return Err(PlanError::ReviewUnavailable);
                }
            }
            saved.reserve_history(&[entry.task])?;
            saved.record(
                entry.task,
                Attempt::new(entry.key, entry.revision, entry.outcome),
            )?;
            self.journal.publish_plan(&mut saved)?;
        }
        // Never roll back a committed plan because separate cleanup failed.
        self.journal.remove_outcomes(&[entry])?;
        self.invalidate_commands();
        Ok(())
    }

    /// Explicit removal is independent of the health of the planning banks.
    /// It cannot affect a saved result, a private draft or a notice.
    pub fn discard_recovered_outcome(
        &mut self,
        preview: &RecoveredOutcome,
    ) -> Result<(), PlanError> {
        self.journal.check_outcome(preview)?;
        self.journal.remove_outcomes(&[preview.entry])?;
        Ok(())
    }

    fn reviews_in_order(&self) -> Vec<CardReview> {
        let mut reviews = self.detached_reviews.clone();
        reviews.extend(self.open.iter().filter_map(OpenFile::card_review));
        reviews.sort_unstable_by_key(|r| r.id.run.attempt_number());
        reviews
    }

    /// Attached runs and unsaved detached outcomes, in attempt order.
    /// After detachment and publication use the task's persisted attempts.
    pub fn card_reviews(&self, plan: &Plan, task: TaskId) -> Result<Vec<CardReview>, PlanError> {
        self.journal.check_plan_session(plan)?;
        plan.task(task)?;
        let mut reviews = self.reviews_in_order();
        reviews.retain(|r| r.task == task);
        Ok(reviews)
    }

    /// Even if a damaged plan cannot open, the host can show unsaved
    /// outcomes after closing their tabs and before normal shutdown.
    pub fn detached_card_reviews(&self) -> &[CardReview] {
        &self.detached_reviews
    }

    /// Explicitly forget just this unpublished outcome. Never changes a plan.
    pub fn discard_card_review(&mut self, id: ReviewId) -> Result<(), PlanError> {
        let i = self
            .detached_reviews
            .iter()
            .position(|r| r.id == id)
            .ok_or(PlanError::ReviewUnavailable)?;
        let entry = self.detached_reviews[i]
            .pending()
            .ok_or(PlanError::ReviewUnavailable)?;
        self.journal.remove_outcomes(&[entry])?;
        self.detached_reviews.remove(i);
        Ok(())
    }

    pub(super) fn has_pending_review(&mut self, task: TaskId) -> Result<bool, PlanError> {
        Ok(self
            .reviews_in_order()
            .iter()
            .any(|r| r.task == task && !r.published)
            || self
                .journal
                .pending_outcomes()?
                .iter()
                .any(|entry| entry.task == task))
    }

    /// On close, retire the active journal entry before calling this hook.
    /// A retry can only displace an already finished run.
    pub(super) fn detach_card_review(&mut self, i: usize) {
        let item = &mut self.open[i];
        if item.card.is_none() {
            return;
        }
        if let Some(run) = &mut item.review {
            run.cancel();
        }
        if let Some(mut review) = item.card_review()
            && !review.published
        {
            review.attached = false;
            self.detached_reviews.push(review);
        }
        item.card = None;
    }

    /// Include active runs in both budgets. Only terminal runs can be appended.
    fn pending_attempts(
        &mut self,
        mut pending: Vec<CardReview>,
        plan: &Plan,
        next: Option<TaskId>,
    ) -> Result<Vec<(TaskId, Attempt)>, PlanError> {
        pending.retain(|r| !r.published);
        let recovered = self.recovered_outcomes()?;
        if pending.len() + recovered.len() + usize::from(next.is_some()) > MAX_PENDING {
            return Err(PlanError::Limit);
        }
        let mut reserve = Vec::new();
        // Account for earlier sessions in both budgets without silently
        // publishing them. Resolve older outcomes on the same card first.
        for row in recovered {
            if !row.entry.published(plan)? {
                if Some(row.task()) == next {
                    return Err(PlanError::ReviewUnavailable);
                }
                reserve.push(row.task());
            }
        }
        let mut additions = Vec::new();
        for review in pending {
            let key = review
                .id
                .run
                .attempt_key()
                .ok_or(PlanError::ReviewUnavailable)?;
            let result = outcome(review.state);
            // A write may have committed before the final sync or reread failed.
            // On explicit retry, only an exact match counts as already published.
            if let Some((task, old)) = plan.recorded(key) {
                if task != review.task
                    || old.revision() != review.revision
                    || Some(old.outcome()) != result
                {
                    return Err(PlanError::DuplicateAttempt);
                }
                continue;
            }
            reserve.push(review.task);
            if let Some(result) = result {
                additions.push((review.task, Attempt::new(key, review.revision, result)));
            }
        }
        reserve.extend(next);
        plan.reserve_history(&reserve)?;
        Ok(additions)
    }

    pub(super) fn reserve_card_attempt(
        &mut self,
        plan: &Plan,
        task: TaskId,
    ) -> Result<(), PlanError> {
        self.pending_attempts(self.reviews_in_order(), plan, Some(task))
            .map(|_| ())
    }

    pub(super) fn publish_card_reviews(&mut self, plan: &mut Plan) -> Result<(), PlanError> {
        // A committed change to the approved task ends its live run, even
        // if the next save reverts that change. Stage the failure atomically
        // with the edit. A failed save must not cancel a valid run.
        let mut pending = self.reviews_in_order();
        let finished: Vec<_> = pending
            .iter()
            .copied()
            .filter_map(CardReview::pending)
            .collect();
        let mut stale = Vec::new();
        for review in &mut pending {
            if outcome(review.state).is_none() {
                let i = self
                    .index(review.id.document)
                    .map_err(|_| PlanError::Stale)?;
                let binding = self.open[i].card.as_ref().ok_or(PlanError::Stale)?;
                if !plan.task(review.task)?.matches_run(&binding.task) {
                    review.state = State::Failed(Failure::StaleContext);
                    stale.push(i);
                }
            }
        }
        let additions = self.pending_attempts(pending, plan, None)?;
        plan.publish_with_attempts(additions, |p| self.journal.publish_plan(p))?;
        for i in stale {
            self.retire_active(i);
            if let Some(run) = &mut self.open[i].review {
                run.invalidate_context();
            }
        }
        self.detached_reviews.clear();
        if let Err(error) = self.journal.remove_outcomes(&finished) {
            self.review_cleanup_error = Some(error);
        }
        for item in &mut self.open {
            if let (Some(binding), Some(run)) = (&mut item.card, &item.review)
                && outcome(run.state()).is_some()
            {
                binding.published = true;
            }
        }
        Ok(())
    }
}
