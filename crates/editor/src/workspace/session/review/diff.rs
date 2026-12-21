//! Compare only the exact proposal slice. Row numbers are one-based within
//! that slice. Neither surrounding edits nor unrelated disk text are included.
use crate::agent::{Preview, ProposalId};
use std::ops::Range;

pub use crate::line_diff::{DiffKind, DiffLine, DiffRow};

pub struct ReviewDiff {
    id: ProposalId,
    revision: u64,
    range: Range<usize>,
    before: String,
    after: String,
}

impl ReviewDiff {
    pub(super) fn capture(value: Preview<'_>) -> Self {
        Self {
            id: value.id,
            revision: value.revision,
            range: value.range,
            before: value.before.to_owned(),
            after: value.after.to_owned(),
        }
    }
}

impl ReviewDiff {
    pub fn id(&self) -> ProposalId {
        self.id
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn range(&self) -> Range<usize> {
        self.range.clone()
    }
    pub fn before(&self) -> &str {
        &self.before
    }
    pub fn after(&self) -> &str {
        &self.after
    }

    /// Build on the display side, outside the workspace worker. Preserve
    /// matching ends even when the middle exceeds the alignment work limit.
    pub fn rows(&self) -> Vec<DiffRow<'_>> {
        crate::line_diff::review_rows(&self.before, &self.after)
    }
}
