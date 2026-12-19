#![forbid(unsafe_code)]

//! In-memory text editing shared by the desktop prototypes.

#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::fmt;
use std::ops::Range;

// Limit both the number of tiny edits and the amount of deleted text retained.
// These are prototype budgets per document, separate from the live text.
const MAX_EDITS: usize = 256;
const MAX_UNDO_BYTES: usize = 16 * 1024 * 1024;

/// A rejected operation leaves the text, history and revision untouched.
#[derive(Debug, PartialEq, Eq)]
pub enum EditError {
    /// The endpoints are unordered, outside the document or inside a code point.
    InvalidRange,
    /// Restoring this deletion would exceed the entire undo budget.
    UndoTooLarge,
    /// Advancing the counter would reuse a revision seen by an earlier view.
    RevisionExhausted,
}

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidRange => "Select a valid UTF-8 byte range within the document.",
            Self::UndoTooLarge => "This edit removes too much text to undo in one step.",
            Self::RevisionExhausted => "The document has run out of revisions.",
        })
    }
}

impl std::error::Error for EditError {}

/// The most recent inverse always addresses the current text. Applying it
/// restores the exact byte offsets used by the preceding inverse.
struct Inverse {
    inserted: Range<usize>,
    removed: Box<str>,
}

/// A UTF-8 buffer with one undo step per change and an immutable opening copy.
///
/// Positions are byte offsets. A view must translate its own display columns
/// or platform-specific offsets before calling the editor.
pub struct Document {
    text: String,
    original: Box<str>,
    revision: u64,
    history: VecDeque<Inverse>,
    undo_bytes: usize,
}

impl Document {
    /// Treat the supplied bytes as clean, preserving all line endings.
    pub fn new(text: &str) -> Self {
        Self {
            text: text.into(),
            original: text.into(),
            revision: 0,
            history: VecDeque::new(),
            undo_bytes: 0,
        }
    }

    /// Borrow the current contents without copying the whole document.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Each change advances this number, even when undo restores familiar text.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Compare bytes so typing the original text back also clears the flag.
    pub fn is_dirty(&self) -> bool {
        self.text != self.original.as_ref()
    }

    /// Number of changes still available for undo.
    pub fn undo_depth(&self) -> usize {
        self.history.len()
    }

    /// Replace a half-open byte range. Empty ranges insert and empty values
    /// delete. Identical replacements consume neither a revision nor history.
    ///
    /// Oldest entries expire first. Reject a change that cannot itself be undone.
    pub fn replace(&mut self, range: Range<usize>, value: &str) -> Result<(), EditError> {
        // The checked slice validates both endpoints before history can change.
        let removed = self
            .text
            .get(range.clone())
            .ok_or(EditError::InvalidRange)?;
        if removed == value {
            return Ok(());
        }
        if removed.len() > MAX_UNDO_BYTES {
            return Err(EditError::UndoTooLarge);
        }
        let next = self.next_revision()?;
        let inverse = Inverse {
            inserted: range.start..range.start + value.len(),
            removed: removed.into(),
        };

        self.text.replace_range(range, value);
        self.revision = next;
        self.undo_bytes += inverse.removed.len();
        self.history.push_back(inverse);
        while self.history.len() > MAX_EDITS || self.undo_bytes > MAX_UNDO_BYTES {
            let oldest = self
                .history
                .pop_front()
                .expect("an over-budget history has entries");
            self.undo_bytes -= oldest.removed.len();
        }
        Ok(())
    }

    /// Restore the most recent change. An empty history returns false and
    /// leaves the revision alone, so repeated undo at the start is harmless.
    pub fn undo(&mut self) -> Result<bool, EditError> {
        if self.history.is_empty() {
            return Ok(false);
        }
        let next = self.next_revision()?;
        let inverse = self.history.pop_back().expect("checked nonempty history");
        self.text.replace_range(inverse.inserted, &inverse.removed);
        self.undo_bytes -= inverse.removed.len();
        self.revision = next;
        Ok(true)
    }

    // Check before mutating anything, including removing an undo entry.
    fn next_revision(&self) -> Result<u64, EditError> {
        self.revision
            .checked_add(1)
            .ok_or(EditError::RevisionExhausted)
    }
}
