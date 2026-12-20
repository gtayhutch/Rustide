//! Exact UTF-8 search over an immutable document. No match list or text copies.

use crate::Snapshot;
use std::fmt;
use std::ops::Range;
use std::sync::Arc;

/// Maximum size of one literal, measured before allocation.
pub const MAX_FIND_QUERY_BYTES: usize = 4096;
/// Refuse an oversized live buffer instead of silently searching a prefix.
pub const MAX_FIND_DOCUMENT_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FindError {
    EmptyQuery,
    QueryTooLong,
    DocumentTooLarge,
    InvalidSelection,
    NoQuery,
}

impl fmt::Display for FindError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::EmptyQuery => "Enter text to find or clear the search.",
            Self::QueryTooLong => "Find accepts at most 4,096 UTF-8 bytes.",
            Self::DocumentTooLarge => "Find supports documents of up to 16 MiB.",
            Self::InvalidSelection => "Use a selection on UTF-8 boundaries in this snapshot.",
            Self::NoQuery => "Start a search in this tab first.",
        })
    }
}

impl std::error::Error for FindError {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FindDirection {
    /// Include a match at the start of the current selection.
    FromSelection,
    Next,
    Previous,
}

/// Half-open UTF-8 range in the searched snapshot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FindMatch {
    pub range: Range<usize>,
    /// The search crossed the end or beginning of the document.
    pub wrapped: bool,
}

/// A bounded, nonempty literal. It may contain private text.
#[derive(Clone)]
pub struct FindQuery(Arc<str>);

impl FindQuery {
    pub fn new(text: &str) -> Result<Self, FindError> {
        if text.is_empty() {
            return Err(FindError::EmptyQuery);
        }
        if text.len() > MAX_FIND_QUERY_BYTES {
            return Err(FindError::QueryTooLong);
        }
        Ok(Self(Arc::from(text)))
    }

    pub fn text(&self) -> &str {
        &self.0
    }

    /// Find one case-sensitive literal without normalizing text or newlines.
    /// Supply the ordered selection bounds. A selected hit advances by one
    /// scalar at its near edge so overlapping occurrences remain reachable.
    pub fn search(
        &self,
        snapshot: &Snapshot,
        selection: Range<usize>,
        direction: FindDirection,
    ) -> Result<Option<FindMatch>, FindError> {
        let text = snapshot.text();
        if text.len() > MAX_FIND_DOCUMENT_BYTES {
            return Err(FindError::DocumentTooLarge);
        }
        let selected = text
            .get(selection.clone())
            .ok_or(FindError::InvalidSelection)?;
        let needle = self.text();
        let current = selected == needle;
        let hit = if direction == FindDirection::Previous {
            let end = if current {
                // The query is nonempty and both endpoints are checked.
                text.floor_char_boundary(selection.end - 1)
            } else {
                selection.start
            };
            text[..end]
                .rfind(needle)
                .map(|i| (i, false))
                .or_else(|| text.rfind(needle).map(|i| (i, true)))
        } else {
            let start = match direction {
                FindDirection::FromSelection => selection.start,
                _ if current => text.ceil_char_boundary(selection.start + 1),
                _ => selection.end,
            };
            text[start..]
                .find(needle)
                .map(|i| (start + i, false))
                .or_else(|| text.find(needle).map(|i| (i, true)))
        };
        Ok(hit.map(|(start, wrapped)| FindMatch {
            range: start..start + needle.len(),
            wrapped,
        }))
    }
}
