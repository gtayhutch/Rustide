//! One explicit offline attempt per open document. All decisions go through
//! the session worker. Display snapshots carry no executable actions.
mod attempt;
mod diff;
mod disclosure;
mod scheduler;
pub use diff::{DiffKind, DiffLine, DiffRow, ReviewDiff};
pub use disclosure::{ResponseOptions, ResponsePrompt};
pub(super) use scheduler::Schedule;
pub use scheduler::{ResponseStep, ResponseTurn};

use super::{OpenFile, Session, Tab, card_run::Binding};
use crate::agent::edit_failure;
use crate::agent::{
    Change, Event, Failure, Limits, Meter, ProposalId, Provider, Run, RunId, State,
};
use crate::planning::{Plan, PlanError, Task, TaskId};
use crate::workspace::{FileError, InterruptedPhase, InterruptedReview};
use crate::{Direction, DocumentId, Group};
use std::fmt;

use crate::agent::responses;
pub(super) use attempt::TabRun;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReviewId {
    pub document: DocumentId,
    pub run: RunId,
}

/// A bounded snapshot for the host. Treat display text and diff as private.
pub struct ReviewPanel {
    pub(super) observed: Tab,
    pub id: ReviewId,
    /// Host-owned association for display, independent of the provider.
    pub task: Option<TaskId>,
    pub state: State,
    pub turns: usize,
    pub meter: Meter,
    pub context_bytes: usize,
    pub changes: Vec<Change>,
    pub text: String,
    pub diff: Option<ReviewDiff>,
}

#[derive(Debug)]
pub enum ReviewError {
    Response(responses::Error),
    Ineligible,
    ResponsesClosed,
    Plan(PlanError),
    SaveCardFirst,
    FixedScope,
    InvalidDestination,
    AcceptedHistoryPending(FileError),
    File(FileError),
    Agent(Failure),
    Active,
    Stale,
}

impl From<responses::Error> for ReviewError {
    fn from(value: responses::Error) -> Self {
        Self::Response(value)
    }
}

impl From<PlanError> for ReviewError {
    fn from(value: PlanError) -> Self {
        Self::Plan(value)
    }
}

impl From<FileError> for ReviewError {
    fn from(value: FileError) -> Self {
        Self::File(value)
    }
}

impl From<Failure> for ReviewError {
    fn from(value: Failure) -> Self {
        Self::Agent(value)
    }
}

impl fmt::Display for ReviewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Response(error) => error.fmt(f),
            Self::Ineligible => f.write_str("The active file is not eligible for disclosure."),
            Self::ResponsesClosed => {
                f.write_str("Responses delivery has shut down for this session.")
            }
            Self::Plan(error) => error.fmt(f),
            Self::SaveCardFirst => f.write_str("Save the selected card before requesting a run."),
            Self::FixedScope => f.write_str("Start a new review to change the approved context."),
            Self::InvalidDestination => f.write_str("Choose a named offline provider."),
            Self::AcceptedHistoryPending(_) => f.write_str("The edit was applied. Keep this session open and retry saving the private card outcome."),
            Self::File(error) => error.fmt(f),
            Self::Agent(error) => error.fmt(f),
            Self::Active => f.write_str("Finish or cancel the current review first."),
            Self::Stale => f.write_str("This review no longer belongs to the selected tab."),
        }
    }
}

impl std::error::Error for ReviewError {}

impl OpenFile {
    pub(super) fn active_review(&self) -> Option<RunId> {
        self.review
            .as_ref()
            .filter(|r| matches!(r.state(), State::Running | State::Reviewing))
            .map(|r| r.id())
    }

    fn run(&self, id: ReviewId) -> Result<&TabRun, ReviewError> {
        self.review
            .as_ref()
            .filter(|r| r.id() == id.run)
            .ok_or(ReviewError::Stale)
    }
}

impl Session {
    /// Inert notices only. Opening or acknowledging one never opens a file,
    /// restores a provider or recreates a pending approval.
    pub fn interrupted_reviews(&mut self) -> Result<Vec<InterruptedReview>, FileError> {
        let mut notices = self.journal.notices()?;
        notices.retain(|notice| !self.attempt_is_live(notice.attempt_number()));
        Ok(notices)
    }

    fn attempt_is_live(&self, number: u64) -> bool {
        self.open
            .iter()
            .filter_map(OpenFile::active_review)
            .any(|id| id.attempt_number() == Some(number))
    }

    pub fn acknowledge_interruption(
        &mut self,
        notice: &InterruptedReview,
    ) -> Result<(), FileError> {
        let number = notice.attempt_number();
        if self.attempt_is_live(number) {
            return Err(FileError::StaleRecovery);
        }
        self.journal.retire_attempt(number, Some(notice))
    }

    /// Check after each operation. A failed history write leaves its live
    /// result for explicit save. A failed cleanup may leave extra metadata.
    pub fn take_review_cleanup_error(&mut self) -> Option<FileError> {
        self.review_cleanup_error.take()
    }

    fn retire(&mut self, id: RunId) {
        if let Err(error) = self.protect_card_result(id) {
            self.review_cleanup_error = Some(error);
            return;
        }
        self.clear_attempt(id);
    }

    // Interrupted results have history too, but the interruption notice
    // remains independent until explicitly acknowledged.
    fn keep_interrupted(&mut self, id: RunId) {
        if let Err(error) = self.protect_card_result(id) {
            self.review_cleanup_error = Some(error);
        }
    }

    fn clear_attempt(&mut self, id: RunId) {
        if let Some(item) = self
            .open
            .iter_mut()
            .find(|item| item.review.as_ref().is_some_and(|run| run.id() == id))
        {
            item.comparison = None;
        }
        if let Some(number) = id.attempt_number()
            && let Err(error) = self.journal.retire_attempt(number, None)
        {
            self.review_cleanup_error = Some(error);
        }
    }

    pub(super) fn retire_active(&mut self, i: usize) {
        if let Some(id) = self.open[i].active_review() {
            // The same plan transaction has already recorded the failure.
            self.clear_attempt(id);
        }
    }

    pub(super) fn cancel_for_close(&mut self, i: usize) {
        if let Some(id) = self.open[i].active_review() {
            if let Some(run) = &mut self.open[i].review {
                run.cancel()
            }
            self.retire(id);
        }
    }

    pub(super) fn changed(&mut self, i: usize) {
        let active = self.open[i].active_review();
        if let Some(run) = &mut self.open[i].review {
            run.invalidate();
        }
        if let Some(id) = active {
            self.retire(id);
        }
        self.open[i].refresh_checkpoint();
    }

    /// Capture exactly the selection that the developer saw. The trusted
    /// offline adapter must bound each operation so the worker can yield.
    pub fn start_review(
        &mut self,
        tab: &Tab,
        goal: &str,
        provider: impl Provider + Send + 'static,
        limits: Limits,
    ) -> Result<ReviewId, ReviewError> {
        self.begin_review(tab, goal, Box::new(provider), limits, None)
    }

    pub(super) fn begin_review(
        &mut self,
        tab: &Tab,
        goal: &str,
        provider: Box<dyn Provider + Send>,
        limits: Limits,
        card: Option<(&Plan, Task)>,
    ) -> Result<ReviewId, ReviewError> {
        let i = self.command_target(tab)?;
        let item = &mut self.open[i];
        if item.active_review().is_some() {
            return Err(ReviewError::Active);
        }
        let view = tab.view();
        let range = view.anchor.min(view.cursor)..view.anchor.max(view.cursor);
        let run = Run::start_limited(
            &item.file.document().snapshot(),
            range,
            goal,
            provider,
            limits,
        )?;
        if card.is_some() {
            item.check_context_file()?;
            self.journal.prepare_outcomes()?;
        } else {
            item.file.check_disk()?;
        }
        let (store, number) =
            self.journal
                .start_attempt(item.file.file_id(), tab.revision(), |log, number| {
                    card.as_ref()
                        .is_none_or(|(plan, _)| plan.fresh_attempt(log, number))
                })?;
        let run = run.bind_attempt(store.encoded(), number);
        Ok(self.attach_review(i, TabRun::Script(Box::new(run)), card.map(|(_, task)| task)))
    }

    fn attach_review(&mut self, i: usize, run: TabRun, task: Option<Task>) -> ReviewId {
        let id = ReviewId {
            document: self.open[i].file.document().id(),
            run: run.id(),
        };
        self.detach_card_review(i);
        self.open[i].comparison = None;
        self.open[i].review = Some(run);
        self.open[i].card = task.map(|task| Binding {
            task,
            published: false,
        });
        id
    }

    /// Recover the current panel identity after returning to a tab.
    pub fn tab_review(&self, document: DocumentId) -> Result<Option<ReviewId>, FileError> {
        Ok(self.open[self.index(document)?]
            .review
            .as_ref()
            .map(|r| ReviewId {
                document,
                run: r.id(),
            }))
    }

    /// Poll the bound attempt without copying streamed text or proposal bytes.
    /// Acceptance may already have advanced the document beyond this revision.
    pub fn review_status(&self, id: ReviewId) -> Result<crate::agent::RunStatus, ReviewError> {
        let run = self.open[self.index(id.document)?].run(id)?;
        Ok(crate::agent::RunStatus {
            id: run.id(),
            document: id.document,
            revision: run.base_revision(),
            state: run.state(),
        })
    }

    pub fn review_panel(&self, id: ReviewId) -> Result<ReviewPanel, ReviewError> {
        let item = &self.open[self.index(id.document)?];
        let run = item.run(id)?;
        Ok(ReviewPanel {
            observed: self.tab(id.document)?,
            id,
            task: item.card.as_ref().map(|card| card.task.id()),
            state: run.state(),
            turns: run.turns(),
            meter: run.meter(),
            context_bytes: run.context_bytes(),
            changes: run.changes().to_vec(),
            text: run.text().to_owned(),
            diff: run.preview().map(ReviewDiff::capture),
        })
    }

    fn review_mut(&mut self, id: ReviewId) -> Result<&mut TabRun, ReviewError> {
        let i = self.index(id.document)?;
        self.open[i]
            .review
            .as_mut()
            .filter(|run| run.id() == id.run)
            .ok_or(ReviewError::Stale)
    }

    pub fn instruct_review(&mut self, id: ReviewId, text: &str) -> Result<(), ReviewError> {
        let item = &self.open[self.index(id.document)?];
        item.run(id)?;
        if item.card.is_some() {
            return Err(ReviewError::FixedScope);
        }
        Ok(self.review_mut(id)?.scripted()?.instruct(text)?)
    }

    // A card run may use the original tab APIs. Enforce its scope on those
    // paths too, including the exact moment a provider can receive data.
    fn verify_inputs(&mut self, i: usize, id: ReviewId) -> Result<(), ReviewError> {
        let result = if self.open[i].card.is_some() {
            self.check_card_scope(i)
        } else if matches!(self.open[i].review, Some(TabRun::Response(_))) {
            self.open[i].check_context_file()
        } else {
            self.open[i].file.check_disk().map_err(ReviewError::from)
        };
        if let Err(error) = result {
            if self.open[i].card.is_some() {
                self.review_mut(id)?.invalidate_context();
            } else {
                self.review_mut(id)?.invalidate();
            }
            self.retire(id.run);
            return Err(error);
        }
        Ok(())
    }

    fn verify_attempt(
        &mut self,
        i: usize,
        id: ReviewId,
        phase: InterruptedPhase,
    ) -> Result<(), ReviewError> {
        let file = &self.open[i].file;
        if !self.journal.notices()?.iter().any(|r| {
            Some(r.attempt_number()) == id.run.attempt_number()
                && r.phase() == phase
                && r.revision() == file.document().revision()
                && r.matches_file(file.file_id())
        }) {
            return Err(ReviewError::Stale);
        }
        Ok(())
    }

    /// One request or fragment per operation. Never activates the tab.
    pub fn advance_review(&mut self, id: ReviewId) -> Result<Event, ReviewError> {
        let i = self.index(id.document)?;
        // Recheck once per outbound turn, never for individual text fragments.
        if self.review_mut(id)?.scripted()?.needs_request() {
            if let Err(error) = self.verify_attempt(i, id, InterruptedPhase::Running) {
                self.review_mut(id)?.interrupt();
                self.open[i].comparison = None;
                self.keep_interrupted(id.run);
                return Err(error);
            }
            if self.open[i].card.is_some() {
                self.verify_inputs(i, id)?;
            }
        }
        let base = self.open[i].file.document().snapshot();
        let result = self.review_mut(id)?.scripted()?.advance(&base);
        self.record_event(i, id, result)
    }

    fn record_event(
        &mut self,
        i: usize,
        id: ReviewId,
        result: Result<Event, Failure>,
    ) -> Result<Event, ReviewError> {
        let event = match result {
            Ok(event) => event,
            Err(reason) => {
                if reason == Failure::Interrupted {
                    self.keep_interrupted(id.run);
                } else if reason != Failure::NotRunning {
                    self.retire(id.run);
                }
                return Err(reason.into());
            }
        };
        if matches!(event, Event::Reviewing(_)) {
            self.open[i].comparison = None;
            if let Err(error) = self.verify_attempt(i, id, InterruptedPhase::Running) {
                self.review_mut(id)?.interrupt();
                self.keep_interrupted(id.run);
                return Err(error);
            }
            self.verify_inputs(i, id)?;
            let number = id.run.attempt_number().ok_or(ReviewError::Stale)?;
            if let Err(error) = self.journal.mark_reviewing(number) {
                self.review_mut(id)?.interrupt();
                self.keep_interrupted(id.run);
                return Err(error.into());
            }
        } else if self.open[i].active_review().is_none() {
            self.retire(id.run);
        }
        Ok(event)
    }

    /// End dispatch and retain the last durable phase for explicit review.
    pub fn interrupt_review(&mut self, id: ReviewId) -> Result<(), ReviewError> {
        let run = self.review_mut(id)?;
        if !matches!(run.state(), State::Running | State::Reviewing) {
            return Err(ReviewError::Stale);
        }
        run.interrupt();
        self.keep_interrupted(id.run);
        let i = self.index(id.document)?;
        self.open[i].comparison = None;
        Ok(())
    }

    pub fn cancel_review(&mut self, id: ReviewId) -> Result<(), ReviewError> {
        let run = self.review_mut(id)?;
        if matches!(run.state(), State::Running | State::Reviewing) {
            run.cancel();
            self.retire(id.run);
        }
        Ok(())
    }

    pub fn reject_review(&mut self, id: ReviewId, proposal: ProposalId) -> Result<(), ReviewError> {
        self.review_mut(id)?.reject(proposal)?;
        self.retire(id.run);
        Ok(())
    }

    /// Explicit host approval must name the focused tab, run and exact proposal.
    /// Protect dirty text before publishing the edit. Save separately.
    pub fn accept_review(
        &mut self,
        tab: &Tab,
        id: ReviewId,
        proposal: ProposalId,
    ) -> Result<(), ReviewError> {
        if tab.id() != id.document {
            return Err(ReviewError::Stale);
        }
        // A pending prompt also has an obsolete tab after a manual edit.
        // Preserve the more specific refusal for this exact retired run.
        let run = self.open[self.index(id.document)?].run(id)?;
        if run.state() == State::Failed(Failure::StaleDocument) {
            return Err(Failure::StaleDocument.into());
        }
        let i = self.command_target(tab)?;
        run.reviewed(proposal)?;
        if !self.review_is_focused(id, Some(proposal)) {
            return Err(ReviewError::Stale);
        }
        self.invalidate_commands();
        self.verify_attempt(i, id, InterruptedPhase::Reviewing)?;
        self.verify_inputs(i, id)?;
        if self.open[i].card.is_some() {
            self.journal.prepare_outcomes()?;
        }
        let item = &mut self.open[i];
        let run = item.review.as_mut().ok_or(ReviewError::Stale)?;
        let mut recovery_error = None;
        let result = run.accept(proposal, |base, edit| {
            // Permission has been claimed for this exact replacement. Stage
            // the revision without disturbing live text, undo or redo.
            let doc = item.file.document();
            doc.check_base(base).map_err(edit_failure)?;
            let group = Group::prepare(doc.text(), &[edit]).map_err(edit_failure)?;
            let mut candidate = doc.snapshot();
            if !group
                .apply(&mut candidate, Direction::Forward)
                .map_err(edit_failure)?
            {
                return Err(Failure::NoChange);
            }
            if let Err(error) = self.journal.protect_edit(&item.file, &candidate) {
                recovery_error = Some(error);
                return Err(Failure::RecoveryFailed);
            }
            item.file.document.current = candidate;
            item.file.document.record_group(group);
            Ok(())
        });
        if let Some(error) = recovery_error {
            // A failed sync or readback can still leave a new draft. Require
            // a fresh close decision without resetting a pending timer.
            item.generation = std::sync::Arc::new(());
            if matches!(item.state, super::State::Protected) {
                item.state = super::State::Failed(FileError::InvalidJournal);
            }
            self.retire(id.run);
            return Err(error.into());
        }
        if let Err(reason) = result {
            self.retire(id.run);
            return Err(reason.into());
        }
        self.record_edit(i, Direction::Forward);
        if self.open[i].file.document().is_dirty() {
            self.open[i].state = super::State::Protected;
        }
        // The approved edit is already protected. Never turn a lost history
        // acknowledgment into a conflicting Failed outcome or replay the edit.
        self.protect_card_result(id.run)
            .map_err(ReviewError::AcceptedHistoryPending)?;
        self.clear_attempt(id.run);
        Ok(())
    }
}
