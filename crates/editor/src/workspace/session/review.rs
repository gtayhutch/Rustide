//! One explicit offline attempt per open document. All decisions go through
//! the session worker. Display snapshots carry no executable actions.
mod diff;
pub use diff::{DiffKind, DiffLine, DiffRow, ReviewDiff};

use super::{OpenFile, Session, Tab};
use crate::agent::{
    Change, Event, Failure, Limits, Meter, ProposalId, Provider, Run, RunId, State,
};
use crate::workspace::FileError;
use crate::{Direction, DocumentId};
use std::fmt;

pub(super) type TabRun = Run<Box<dyn Provider + Send>>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReviewId {
    pub document: DocumentId,
    pub run: RunId,
}

/// A bounded snapshot for the host. Treat display text and diff as private.
pub struct ReviewPanel {
    pub(super) observed: Tab,
    pub id: ReviewId,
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
    File(FileError),
    Agent(Failure),
    Active,
    Stale,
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
            Self::File(error) => error.fmt(f),
            Self::Agent(error) => error.fmt(f),
            Self::Active => f.write_str("Finish or cancel the current review first."),
            Self::Stale => f.write_str("This review no longer belongs to the selected tab."),
        }
    }
}

impl std::error::Error for ReviewError {}

impl OpenFile {
    fn run(&self, id: ReviewId) -> Result<&TabRun, ReviewError> {
        self.review
            .as_ref()
            .filter(|r| r.id() == id.run)
            .ok_or(ReviewError::Stale)
    }

    // A conflict carries the original, live and external bytes back to the
    // host. An unreadable binding also retires this attempt without saving.
    fn check_review_disk(&mut self) -> Result<(), ReviewError> {
        if let Err(error) = self.file.check_disk() {
            if let Some(run) = &mut self.review {
                run.invalidate();
            }
            return Err(error.into());
        }
        Ok(())
    }
}

impl Session {
    /// Capture exactly the selection that the developer saw. The trusted
    /// offline adapter must bound each operation so the worker can yield.
    pub fn start_review(
        &mut self,
        tab: &Tab,
        goal: &str,
        provider: impl Provider + Send + 'static,
        limits: Limits,
    ) -> Result<ReviewId, ReviewError> {
        let i = self.command_target(tab)?;
        let item = &mut self.open[i];
        if item
            .review
            .as_ref()
            .is_some_and(|r| matches!(r.state(), State::Running | State::Reviewing))
        {
            return Err(ReviewError::Active);
        }
        let view = tab.view();
        let range = view.anchor.min(view.cursor)..view.anchor.max(view.cursor);
        let run = TabRun::start_limited(
            &item.file.document().snapshot(),
            range,
            goal,
            Box::new(provider),
            limits,
        )?;
        item.file.check_disk()?;
        let id = ReviewId {
            document: tab.id(),
            run: run.id(),
        };
        item.review = Some(run);
        Ok(id)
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

    pub fn review_panel(&self, id: ReviewId) -> Result<ReviewPanel, ReviewError> {
        let run = self.open[self.index(id.document)?].run(id)?;
        Ok(ReviewPanel {
            observed: self.tab(id.document)?,
            id,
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
        Ok(self.review_mut(id)?.instruct(text)?)
    }

    /// One request or fragment per operation. Never activates the tab.
    pub fn advance_review(&mut self, id: ReviewId) -> Result<Event, ReviewError> {
        let base = self.file(id.document)?.document().snapshot();
        let event = self.review_mut(id)?.advance(&base)?;
        if matches!(event, Event::Reviewing(_)) {
            let i = self.index(id.document)?;
            self.open[i].check_review_disk()?;
        }
        Ok(event)
    }

    pub fn cancel_review(&mut self, id: ReviewId) -> Result<(), ReviewError> {
        self.review_mut(id)?.cancel();
        Ok(())
    }

    pub fn reject_review(&mut self, id: ReviewId, proposal: ProposalId) -> Result<(), ReviewError> {
        Ok(self.review_mut(id)?.reject(proposal)?)
    }

    /// Explicit host approval must name the focused tab, run and exact proposal.
    /// Selection changes cannot redirect the captured edit. Save separately.
    pub fn accept_review(
        &mut self,
        tab: &Tab,
        id: ReviewId,
        proposal: ProposalId,
    ) -> Result<(), ReviewError> {
        if tab.id() != id.document {
            return Err(ReviewError::Stale);
        }
        let i = self.command_target(tab)?;
        self.open[i].run(id)?.reviewed(proposal)?;
        if !self.review_is_focused(id, Some(proposal)) {
            return Err(ReviewError::Stale);
        }
        self.invalidate_commands();
        let item = &mut self.open[i];
        item.check_review_disk()?;
        let run = item.review.as_mut().ok_or(ReviewError::Stale)?;
        run.accept(proposal, &mut item.file.document)?;
        self.record_edit(i, Direction::Forward);
        Ok(())
    }
}
