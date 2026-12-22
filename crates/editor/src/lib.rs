#![forbid(unsafe_code)]

//! In-memory text editing. The `local-files` feature adds the workspace API.
//!
//! All offsets are UTF-8 byte offsets. Translate display columns and protocol
//! positions before submitting a group of edits against a snapshot.

pub mod agent;
pub mod compose;
mod find;
mod line_diff;
#[cfg(feature = "local-files")]
pub mod planning;
#[cfg(test)]
mod tests;
mod transaction;
pub mod workbench;
#[cfg(feature = "local-files")]
pub mod workspace;

pub use find::{
    FindDirection, FindError, FindMatch, FindQuery, MAX_FIND_DOCUMENT_BYTES, MAX_FIND_QUERY_BYTES,
};

use std::collections::VecDeque;
use std::fmt;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use transaction::{Direction, Group};

// Both sides of a replacement count toward the shared undo and redo budget.
const MAX_GROUPS: usize = 256;
const MAX_GROUP_EDITS: usize = 1024;
const MAX_HISTORY_BYTES: usize = 16 * 1024 * 1024;

/// A rejected operation leaves the text, history and revision untouched.
#[derive(Debug, PartialEq, Eq)]
pub enum EditError {
    /// The snapshot belongs to a different document.
    WrongDocument,
    /// An edit was based on an old revision or a newer save already completed.
    StaleRevision,
    /// The endpoints are unordered, outside the document or inside a code point.
    InvalidRange,
    /// Two replacements overlap, or an insertion is inside a replacement.
    OverlappingEdits,
    /// The number of operations exceeds the per-group limit.
    TooManyEdits,
    /// Keeping the entire group reversible would exceed the history budget.
    UndoTooLarge,
    /// Advancing the counter would reuse a revision seen by an earlier view.
    RevisionExhausted,
}

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::WrongDocument => "The snapshot belongs to another document.",
            Self::StaleRevision => "This revision is out of date. Refresh the snapshot.",
            Self::InvalidRange => "Select a valid UTF-8 byte range within the document.",
            Self::OverlappingEdits => "Edit ranges must not overlap.",
            Self::TooManyEdits => "There are too many edits in one group.",
            Self::UndoTooLarge => "This edit would exceed the undo and redo budget.",
            Self::RevisionExhausted => "The document has run out of revisions.",
        })
    }
}

impl std::error::Error for EditError {}

/// Identity of one open document, independent of its contents or file path.
/// IDs are local to the process and cannot be used to reopen a file.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct DocumentId(u64);

/// An immutable, cheaply cloned view that remains valid across later changes.
#[derive(Clone)]
pub struct Snapshot {
    id: DocumentId,
    revision: u64,
    text: Arc<String>,
}

impl Snapshot {
    /// The document that produced this snapshot.
    pub fn id(&self) -> DocumentId {
        self.id
    }

    /// Revision of the captured text.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// The exact captured UTF-8 contents, including any BOM and line endings.
    pub fn text(&self) -> &str {
        &self.text
    }
}

/// One replacement in the original coordinates of a transaction.
pub struct Edit<'a> {
    range: Range<usize>,
    replacement: &'a str,
}

impl<'a> Edit<'a> {
    /// Empty ranges insert and empty replacement strings delete.
    pub fn new(range: Range<usize>, replacement: &'a str) -> Self {
        Self { range, replacement }
    }
}

/// A UTF-8 buffer with a saved content baseline and bounded, reversible edits.
pub struct Document {
    current: Snapshot,
    saved: Snapshot,
    history: VecDeque<Group>,
    // Entries before the cursor are applied. Later entries can be redone.
    cursor: usize,
    history_bytes: usize,
}

impl Document {
    /// Treat the supplied bytes as clean, preserving all line endings.
    ///
    /// # Panics
    ///
    /// Panics if the process has exhausted its 64-bit document ID space.
    pub fn new(text: &str) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_ID
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .expect("document ID space exhausted");
        let current = Snapshot {
            id: DocumentId(id),
            revision: 0,
            text: Arc::new(text.to_owned()),
        };
        Self {
            saved: current.clone(),
            current,
            history: VecDeque::new(),
            cursor: 0,
            history_bytes: 0,
        }
    }

    /// The stable identity shared by all snapshots of this document.
    pub fn id(&self) -> DocumentId {
        self.current.id()
    }

    /// Capture the current text, identity and revision without copying the bytes.
    pub fn snapshot(&self) -> Snapshot {
        self.current.clone()
    }

    /// Borrow the current contents without creating a snapshot.
    pub fn text(&self) -> &str {
        self.current.text()
    }

    /// Each change advances this number, even when undo restores familiar text.
    pub fn revision(&self) -> u64 {
        self.current.revision()
    }

    /// Compare bytes so typing the saved text back also clears the flag.
    pub fn is_dirty(&self) -> bool {
        self.current.text != self.saved.text
    }

    /// Record the exact snapshot written by a successful, serialized save.
    /// A newer edit stays dirty if its bytes differ. No I/O occurs here.
    pub fn mark_saved(&mut self, written: &Snapshot) -> Result<(), EditError> {
        if written.id() != self.id() {
            return Err(EditError::WrongDocument);
        }
        if written.revision() < self.saved.revision() {
            return Err(EditError::StaleRevision);
        }
        self.set_saved(written.clone());
        Ok(())
    }

    fn set_saved(&mut self, written: Snapshot) {
        self.end_typing();
        self.saved = written;
    }

    fn end_typing(&mut self) {
        #[cfg(feature = "local-files")]
        if let Some(index) = self.cursor.checked_sub(1)
            && let Some(keys) = self.history[index].keys.as_mut()
        {
            keys.run = None;
        }
    }

    /// Number of groups still available for undo.
    pub fn undo_depth(&self) -> usize {
        self.cursor
    }

    /// Number of groups still available for redo.
    pub fn redo_depth(&self) -> usize {
        self.history.len() - self.cursor
    }

    /// Replace a half-open byte range in the current text as one undo step.
    /// Use [`Self::apply`] for edits prepared from a captured view.
    pub fn replace(&mut self, range: Range<usize>, value: &str) -> Result<(), EditError> {
        self.apply_current(&[Edit::new(range, value)])
    }

    /// Apply a group atomically as one revision and one undo step.
    ///
    /// Ranges refer to `base` and may arrive in any order. Adjacent edits
    /// are allowed. Insertions at a boundary retain input order and precede
    /// a replacement starting there. A no-op preserves redo and the revision.
    ///
    /// Submit at most 1,024 edits. History holds up to 256 groups sharing
    /// 16 MiB of removed and inserted text. A group that cannot fit on its
    /// own fails without evicting any history.
    pub fn apply(&mut self, base: &Snapshot, edits: &[Edit<'_>]) -> Result<(), EditError> {
        self.check_base(base)?;
        self.apply_current(edits)
    }

    fn check_base(&self, base: &Snapshot) -> Result<(), EditError> {
        if base.id() != self.id() {
            return Err(EditError::WrongDocument);
        }
        if base.revision() != self.revision() {
            return Err(EditError::StaleRevision);
        }
        Ok(())
    }

    fn apply_current(&mut self, edits: &[Edit<'_>]) -> Result<(), EditError> {
        let group = Group::prepare(self.text(), edits)?;
        self.apply_group(group)
    }

    fn apply_group(&mut self, group: Group) -> Result<(), EditError> {
        if !group.apply(&mut self.current, Direction::Forward)? {
            self.end_typing();
            return Ok(());
        }
        self.record_group(group);
        Ok(())
    }

    fn record_group(&mut self, group: Group) {
        for discarded in self.history.drain(self.cursor..) {
            self.history_bytes -= discarded.bytes();
        }
        self.history_bytes += group.bytes();
        #[cfg(feature = "local-files")]
        let merged = self
            .history
            .back_mut()
            .is_some_and(|last| last.merge_keys(&group));
        #[cfg(not(feature = "local-files"))]
        let merged = false;
        if !merged {
            self.history.push_back(group);
        }
        while self.history.len() > MAX_GROUPS || self.history_bytes > MAX_HISTORY_BYTES {
            let oldest = self.history.pop_front().expect("over-budget history");
            self.history_bytes -= oldest.bytes();
        }
        self.cursor = self.history.len();
    }

    /// Undo one group. Returns false without advancing an empty history.
    pub fn undo(&mut self) -> Result<bool, EditError> {
        let Some(index) = self.cursor.checked_sub(1) else {
            return Ok(false);
        };
        self.history[index].apply(&mut self.current, Direction::Backward)?;
        self.cursor = index;
        self.end_typing();
        Ok(true)
    }

    /// Reapply one undone group. A new edit discards the redo branch.
    pub fn redo(&mut self) -> Result<bool, EditError> {
        let Some(group) = self.history.get(self.cursor) else {
            self.end_typing();
            return Ok(false);
        };
        group.apply(&mut self.current, Direction::Forward)?;
        self.cursor += 1;
        self.end_typing();
        Ok(true)
    }
}
