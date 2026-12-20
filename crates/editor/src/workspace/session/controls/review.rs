//! Focus belongs to a displayed panel, never to a provider event.
use super::{Action, Disabled, FileError, Invocation, Session, Tab};
use crate::agent::{ProposalId, State};
use crate::workspace::{DiffKind, ReviewError, ReviewId, ReviewPanel};
use std::ops::Range;

/// Build on the display side. Only the observed target and aligned row
/// ranges travel back to the worker. No proposal text is retained here.
pub struct ReviewFocus {
    tab: Tab,
    review: ReviewId,
    proposal: Option<ProposalId>,
    groups: Vec<Range<usize>>,
    selected: Option<usize>,
}

impl ReviewPanel {
    pub fn focus_target(&self) -> ReviewFocus {
        let mut groups = Vec::new();
        if let Some(diff) = &self.diff {
            let rows = diff.rows();
            for (i, row) in rows.iter().enumerate() {
                if row.kind == DiffKind::Equal {
                    continue;
                }
                match groups.last_mut() {
                    Some(Range { end, .. }) if *end == i => *end += 1,
                    _ => groups.push(i..i + 1),
                }
            }
        }
        ReviewFocus {
            tab: self.observed.clone(),
            review: self.id,
            proposal: self.diff.as_ref().map(|diff| diff.id()),
            groups,
            selected: None,
        }
    }
}

/// Scroll both panes to the same zero-based, half-open row range.
/// The position in the change list is one-based for display.
#[derive(Debug, PartialEq, Eq)]
pub struct ChangeLocation {
    pub review: ReviewId,
    pub proposal: ProposalId,
    pub rows: Range<usize>,
    pub position: usize,
    pub total: usize,
    pub wrapped: bool,
}

impl ReviewFocus {
    fn navigate(&mut self, next: bool) -> Result<ChangeLocation, FileError> {
        let proposal = self.proposal.ok_or(FileError::StaleView)?;
        let total = self.groups.len();
        let last = total.checked_sub(1).ok_or(FileError::StaleView)?;
        let (index, wrapped) = match (self.selected, next) {
            (None, true) => (0, false),
            (None, false) => (last, false),
            (Some(i), true) if i == last => (0, true),
            (Some(0), false) => (last, true),
            (Some(i), true) => (i + 1, false),
            (Some(i), false) => (i - 1, false),
        };
        self.selected = Some(index);
        Ok(ChangeLocation {
            review: self.review,
            proposal,
            rows: self.groups[index].clone(),
            position: index + 1,
            total,
            wrapped,
        })
    }
}

/// Drop to dismiss. The host must require a separate, explicit decision.
#[must_use]
pub struct ApprovalPrompt {
    tab: Tab,
    review: ReviewId,
    proposal: ProposalId,
}

impl ApprovalPrompt {
    pub fn review(&self) -> ReviewId {
        self.review
    }
    pub fn proposal(&self) -> ProposalId {
        self.proposal
    }

    pub fn confirm(self, session: &mut Session) -> Result<(), ReviewError> {
        session.accept_review(&self.tab, self.review, self.proposal)
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) struct ReviewContext {
    id: ReviewId,
    state: State,
    proposal: Option<ProposalId>,
    focused: bool,
}

impl ReviewContext {
    pub(super) fn disabled(self, action: Action) -> Option<Disabled> {
        if action == Action::ShowReview {
            return None;
        }
        if !matches!(self.state, State::Running | State::Reviewing) {
            return Some(Disabled::ReviewFinished);
        }
        if !self.focused {
            return Some(Disabled::FocusReview);
        }
        (action != Action::CancelReview && self.proposal.is_none()).then_some(Disabled::NoProposal)
    }
}

impl Session {
    pub(super) fn review_context(&self) -> Result<Option<ReviewContext>, FileError> {
        let Some(document) = self.active else {
            return Ok(None);
        };
        let Some(run) = &self.open[self.index(document)?].review else {
            return Ok(None);
        };
        let id = ReviewId {
            document,
            run: run.id(),
        };
        let proposal = run.preview().map(|p| p.id);
        Ok(Some(ReviewContext {
            id,
            state: run.state(),
            proposal,
            focused: self.review_is_focused(id, proposal),
        }))
    }

    pub(in crate::workspace::session) fn review_is_focused(
        &self,
        id: ReviewId,
        proposal: Option<ProposalId>,
    ) -> bool {
        self.review_focus.as_ref().is_some_and(|f| {
            f.review == id && f.proposal == proposal && self.current_view(&f.tab).is_ok()
        })
    }

    /// Only after the host displays this exact panel and gives it focus.
    pub fn focus_review(&mut self, target: ReviewFocus) -> Result<(), FileError> {
        self.command_target(&target.tab)?;
        let current = self.review_context()?.ok_or(FileError::StaleView)?;
        if current.id != target.review
            || current.proposal != target.proposal
            || !matches!(current.state, State::Running | State::Reviewing)
        {
            return Err(FileError::StaleView);
        }
        self.refresh_commands();
        self.review_focus = Some(target);
        Ok(())
    }

    /// Report blur, dismissal or focus transfer even if a focus event
    /// is still in flight. Restoring focus requires a fresh panel.
    pub fn leave_review(&mut self) {
        self.invalidate_commands();
    }

    pub(super) fn invoke_review(
        &mut self,
        action: Action,
        context: ReviewContext,
    ) -> Result<Invocation, FileError> {
        let id = context.id;
        match action {
            Action::NextChange | Action::PreviousChange => {
                let focus = self.review_focus.as_mut().ok_or(FileError::StaleView)?;
                let location = focus.navigate(action == Action::NextChange)?;
                self.refresh_commands();
                return Ok(Invocation::Change(location));
            }
            Action::AcceptProposal => {
                self.refresh_commands();
                return Ok(Invocation::Approval(ApprovalPrompt {
                    tab: self.tab(id.document)?,
                    review: id,
                    proposal: context.proposal.ok_or(FileError::StaleView)?,
                }));
            }
            Action::CancelReview => self.cancel_review(id).map_err(|_| FileError::StaleView)?,
            Action::RejectProposal => self
                .reject_review(id, context.proposal.ok_or(FileError::StaleView)?)
                .map_err(|_| FileError::StaleView)?,
            Action::ShowReview => {}
            _ => unreachable!("only review actions"),
        }
        self.leave_review();
        let panel = self.review_panel(id).map_err(|_| FileError::StaleView)?;
        Ok(Invocation::Review(Box::new(panel)))
    }
}
