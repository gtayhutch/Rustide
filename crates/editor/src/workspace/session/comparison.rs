//! Compare explicitly requested local snapshots. Neither starting nor finishing
//! analysis moves focus, approves a review or sends any context to a provider.
use super::{OpenFile, Session, Tab};
use crate::DocumentId;
use crate::agent::{ProposalId, RunId, State};
use crate::compose::{
    Input,
    comparison::{Comparison, Projection},
};
use crate::workspace::FileError;
use std::sync::Arc;

type ReviewStamp = (RunId, State, Option<ProposalId>);

fn review_stamp(item: &OpenFile) -> Option<ReviewStamp> {
    item.review
        .as_ref()
        .map(|run| (run.id(), run.state(), run.preview().map(|p| p.id)))
}

/// A new request replaces the previous slot, even for identical input bytes.
/// No captured document text is held by the slot.
pub(super) struct Slot {
    ticket: Arc<()>,
    generation: Arc<()>,
    review: Option<ReviewStamp>,
    completed: Option<Arc<Comparison>>,
}

impl Slot {
    fn current(&self, item: &OpenFile) -> bool {
        Arc::ptr_eq(&self.generation, &item.generation) && self.review == review_stamp(item)
    }
}

#[must_use]
pub struct ComparisonRequest {
    ticket: Arc<()>,
    saved: Input,
    live: Input,
    edit: Option<Projection>,
}

#[must_use]
pub struct ComparisonResult {
    document: DocumentId,
    ticket: Arc<()>,
    comparison: Comparison,
}

impl ComparisonRequest {
    /// Run off the UI and session threads. Drop superseded jobs to release
    /// the two shared snapshots and the bounded replacement.
    pub fn analyze(self) -> ComparisonResult {
        ComparisonResult {
            document: self.live.source().document(),
            ticket: self.ticket,
            comparison: Comparison::analyze(self.saved, self.live, self.edit),
        }
    }
}

impl Session {
    /// Capture the saved baseline and current editor contents together. Only
    /// a complete, active review may supply the optional third layer.
    pub fn request_comparison(&mut self, tab: &Tab) -> Result<ComparisonRequest, FileError> {
        let live = self.compose_input(tab)?;
        let i = self.index(tab.id())?;
        let item = &mut self.open[i];
        let saved = Input::new(live.source().path(), &item.file.document().saved)
            .map_err(FileError::ComposePath)?;
        let edit = item
            .review
            .as_ref()
            .and_then(|run| run.preview())
            .map(|preview| Projection::capture(&live, preview).ok_or(FileError::StaleView))
            .transpose()?;
        let ticket = Arc::new(());
        item.comparison = Some(Slot {
            ticket: ticket.clone(),
            generation: item.generation.clone(),
            review: review_stamp(item),
            completed: None,
        });
        Ok(ComparisonRequest {
            ticket,
            saved,
            live,
            edit,
        })
    }

    /// A result can populate only its own open tab. Recheck the binding, the
    /// exact review and on-disk baseline before making any result visible.
    pub fn finish_comparison(
        &mut self,
        result: ComparisonResult,
    ) -> Result<Arc<Comparison>, FileError> {
        let i = self.index(result.document)?;
        let item = &mut self.open[i];
        let slot = item.comparison.as_ref().ok_or(FileError::StaleView)?;
        if !Arc::ptr_eq(&slot.ticket, &result.ticket) || !slot.current(item) {
            return Err(FileError::StaleView);
        }
        item.file.check_disk()?;
        let panel = Arc::new(result.comparison);
        item.comparison
            .as_mut()
            .ok_or(FileError::StaleView)?
            .completed = Some(panel.clone());
        Ok(panel)
    }

    /// Explicitly revalidate before redisplaying an existing panel. A retained
    /// Arc alone is historical data and carries no navigation or edit authority.
    pub fn comparison(&mut self, tab: &Tab) -> Result<Arc<Comparison>, FileError> {
        let i = self.command_target(tab)?;
        let item = &mut self.open[i];
        let panel = item
            .comparison
            .as_ref()
            .filter(|slot| slot.current(item))
            .and_then(|slot| slot.completed.as_ref())
            .ok_or(FileError::StaleView)?;
        if let Err(error) = item.file.check_disk() {
            item.comparison = None;
            return Err(error);
        }
        Ok(panel.clone())
    }
}
