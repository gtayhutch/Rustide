//! Validation and replay of one history entry in either direction.

use super::{Edit, EditError, MAX_GROUP_EDITS, MAX_HISTORY_BYTES, Snapshot};
use std::sync::Arc;

#[cfg(feature = "local-files")]
pub(crate) mod typing;

#[derive(Clone, Copy)]
pub(super) enum Direction {
    Forward,
    Backward,
}

struct Change {
    // The unchanged bytes between replacements are identical in both
    // directions, even when earlier replacements change length.
    gap: usize,
    before: Box<str>,
    after: Box<str>,
}

impl Change {
    fn sides(&self, direction: &Direction) -> (&str, &str) {
        match direction {
            Direction::Forward => (&self.before, &self.after),
            Direction::Backward => (&self.after, &self.before),
        }
    }
}

pub(super) struct Group {
    #[cfg(feature = "local-files")]
    pub(crate) keys: Option<typing::Keys>,
    changes: Vec<Change>,
    removed: usize,
    inserted: usize,
}

#[cfg(feature = "local-files")]
impl super::Document {
    // Only valid immediately after an edit that advanced the revision.
    // The history cursor has crossed the group in the given direction.
    pub(super) fn applied_group(&self, direction: &Direction) -> &Group {
        match direction {
            Direction::Forward => &self.history[self.cursor - 1],
            Direction::Backward => &self.history[self.cursor],
        }
    }
}

impl Group {
    /// Translate a checked byte boundary through this exact history group.
    /// A right-biased position follows insertions at the same offset. A
    /// left-biased position stays before them, as for a scroll anchor.
    #[cfg(feature = "local-files")]
    pub(super) fn map_offset(&self, pos: usize, direction: &Direction, right: bool) -> usize {
        let (mut old, mut new) = (0, 0);
        for change in &self.changes {
            let start = old + change.gap;
            if pos < start || (pos == start && !right) {
                break;
            }
            let (from, to) = change.sides(direction);
            old = start + from.len();
            new += change.gap;
            if pos < old {
                return if right { new + to.len() } else { new };
            }
            new += to.len();
        }
        new + (pos - old)
    }

    pub(super) fn bytes(&self) -> usize {
        self.removed + self.inserted
    }

    pub(super) fn prepare(text: &str, edits: &[Edit<'_>]) -> Result<Self, EditError> {
        if edits.len() > MAX_GROUP_EDITS {
            return Err(EditError::TooManyEdits);
        }
        // Stable ordering keeps insertions at the same position in input order.
        let mut ordered: Vec<_> = edits.iter().collect();
        ordered.sort_by_key(|edit| (edit.range.start, edit.range.end));

        let mut group = Self {
            #[cfg(feature = "local-files")]
            keys: None,
            changes: Vec::new(),
            removed: 0,
            inserted: 0,
        };
        let mut checked_end = 0;
        let mut changed_end = 0;
        for edit in ordered {
            let before = text
                .get(edit.range.clone())
                .ok_or(EditError::InvalidRange)?;
            if edit.range.start < checked_end {
                return Err(EditError::OverlappingEdits);
            }
            checked_end = edit.range.end;
            if before == edit.replacement {
                continue;
            }

            // Enforce the aggregate limit before copying either string.
            let remaining = MAX_HISTORY_BYTES - group.bytes();
            if before.len() > remaining || edit.replacement.len() > remaining - before.len() {
                return Err(EditError::UndoTooLarge);
            }
            group.removed += before.len();
            group.inserted += edit.replacement.len();
            group.changes.push(Change {
                gap: edit.range.start - changed_end,
                before: before.into(),
                after: edit.replacement.into(),
            });
            changed_end = edit.range.end;
        }
        Ok(group)
    }

    pub(super) fn apply(
        &self,
        current: &mut Snapshot,
        direction: Direction,
    ) -> Result<bool, EditError> {
        let next = current
            .revision
            .checked_add(1)
            .ok_or(EditError::RevisionExhausted);
        match self.changes.as_slice() {
            [] => return Ok(false),
            [change] => {
                // Preserve in-place typing when no snapshot shares the buffer.
                let revision = next?;
                let (from, to) = change.sides(&direction);
                let range = change.gap..change.gap + from.len();
                Arc::make_mut(&mut current.text).replace_range(range, to);
                current.revision = revision;
            }
            changes => {
                // One pass avoids shifting the suffix once for every edit.
                let (removed, inserted) = match direction {
                    Direction::Forward => (self.removed, self.inserted),
                    Direction::Backward => (self.inserted, self.removed),
                };
                let mut result = String::with_capacity(current.text.len() - removed + inserted);
                let mut offset = 0;
                for change in changes {
                    let (from, to) = change.sides(&direction);
                    let start = offset + change.gap;
                    result.push_str(&current.text[offset..start]);
                    result.push_str(to);
                    offset = start + from.len();
                }
                result.push_str(&current.text[offset..]);
                // Different operations can cancel each other within one group.
                if result == *current.text {
                    return Ok(false);
                }
                current.revision = next?;
                current.text = Arc::new(result);
            }
        }
        Ok(true)
    }
}
