//! Card runs retain only outcome metadata after losing their tab. Publication
//! is explicit and independent of accepting an edit or saving project files.
use super::{OpenFile, Session};
use crate::agent::{Failure, Meter, State};
use crate::planning::{Attempt, Outcome, Plan, PlanError, TaskId};
use crate::workspace::ReviewId;

const MAX_PENDING: usize = 64;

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
        let before = self.detached_reviews.len();
        self.detached_reviews.retain(|r| r.id != id);
        if self.detached_reviews.len() == before {
            return Err(PlanError::ReviewUnavailable);
        }
        Ok(())
    }

    pub(super) fn has_pending_review(&self, task: TaskId) -> bool {
        self.reviews_in_order()
            .iter()
            .any(|r| r.task == task && !r.published)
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
        mut pending: Vec<CardReview>,
        plan: &Plan,
        next: Option<TaskId>,
    ) -> Result<Vec<(TaskId, Attempt)>, PlanError> {
        pending.retain(|r| !r.published);
        if pending.len() + usize::from(next.is_some()) > MAX_PENDING {
            return Err(PlanError::Limit);
        }
        let mut reserve = Vec::new();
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

    pub(super) fn reserve_card_attempt(&self, plan: &Plan, task: TaskId) -> Result<(), PlanError> {
        Self::pending_attempts(self.reviews_in_order(), plan, Some(task)).map(|_| ())
    }

    pub(super) fn publish_card_reviews(&mut self, plan: &mut Plan) -> Result<(), PlanError> {
        // A committed change to the approved task ends its live run, even
        // if the next save reverts that change. Stage the failure atomically
        // with the edit. A failed save must not cancel a valid run.
        let mut pending = self.reviews_in_order();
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
        let additions = Self::pending_attempts(pending, plan, None)?;
        plan.publish_with_attempts(additions, |p| self.journal.publish_plan(p))?;
        for i in stale {
            self.retire_active(i);
            if let Some(run) = &mut self.open[i].review {
                run.invalidate_context();
            }
        }
        self.detached_reviews.clear();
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
