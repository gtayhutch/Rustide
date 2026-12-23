//! Only ordinary keystrokes can extend a history entry. Generic edits
//! (including agent approvals) have no keyboard provenance.
use super::Group;
use std::time::Duration;

const PAUSE: Duration = Duration::from_millis(750);

/// Monotonic event times from one host clock. A queued batch keeps both
/// endpoints so a slow worker can neither invent nor erase a pause.
#[derive(Clone, Copy)]
pub struct KeyTime {
    first: Duration,
    last: Duration,
    pub(crate) boundary: bool,
}

impl From<Duration> for KeyTime {
    fn from(at: Duration) -> Self {
        Self {
            first: at,
            last: at,
            boundary: false,
        }
    }
}

impl KeyTime {
    pub(crate) fn follows(self, previous: Self) -> bool {
        !self.boundary
            && self
                .first
                .checked_sub(previous.last)
                .is_some_and(|gap| gap < PAUSE)
    }

    pub(crate) fn extend(&mut self, next: Self) {
        self.last = next.last;
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Run {
    Insert,
    Backspace,
}

#[derive(Clone, Copy)]
pub(crate) struct Keys {
    pub(crate) run: Option<Run>,
    pub(crate) time: KeyTime,
    pub(crate) before: (usize, usize),
    pub(crate) after: (usize, usize),
}

impl Group {
    // The new change has already been applied to the live text. Combine
    // the history entries only. Each keystroke still has its own revision.
    pub(crate) fn merge_keys(&mut self, next: &Self) -> bool {
        if next.bytes() > crate::MAX_HISTORY_BYTES - self.bytes() {
            return false;
        }
        let (Some(prior), Some(keys)) = (&mut self.keys, next.keys) else {
            return false;
        };
        if prior.run != keys.run || prior.after != keys.before || !keys.time.follows(prior.time) {
            return false;
        }
        let ([left], [right]) = (self.changes.as_mut_slice(), next.changes.as_slice()) else {
            return false;
        };
        match keys.run {
            // Typing over a selection starts a new run. Only a plain
            // insertion may extend it, preserving the original selection.
            Some(Run::Insert)
                if right.before.is_empty() && left.gap + left.after.len() == right.gap =>
            {
                left.after = [left.after.as_ref(), right.after.as_ref()]
                    .concat()
                    .into_boxed_str();
                self.inserted += next.inserted;
            }
            Some(Run::Backspace)
                if left.after.is_empty()
                    && right.after.is_empty()
                    && right.gap + right.before.len() == left.gap =>
            {
                left.before = [right.before.as_ref(), left.before.as_ref()]
                    .concat()
                    .into_boxed_str();
                left.gap = right.gap;
                self.removed += next.removed;
            }
            _ => return false,
        }
        prior.time.extend(keys.time);
        prior.after = keys.after;
        true
    }
}
