//! Trial contract for a native text control displaying an exact UTF-8 slice.
//! Only committed replacements cross this boundary. Composition stays in the view.

use rustide_editor::{Document, DocumentId, EditError, Snapshot};
use std::ops::Range;

const MAX_VIEW_BYTES: usize = 64 * 1024;
const MAX_INPUT_UNITS: usize = 4096;

#[derive(Debug, PartialEq, Eq)]
pub enum InputError {
    TooLarge,
    InvalidRange,
    MissingUnit,
    InvalidUtf16,
}

pub struct PendingEdit {
    // Once the range has been translated, retaining the entire snapshot here
    // would force copy-on-write on every keystroke.
    document: DocumentId,
    revision: u64,
    bytes: Range<usize>,
    text: String,
}

impl PendingEdit {
    pub fn apply(self, editor: &mut Document) -> Result<(), EditError> {
        if self.document != editor.id() {
            return Err(EditError::WrongDocument);
        }
        if self.revision != editor.revision() {
            return Err(EditError::StaleRevision);
        }
        editor.replace(self.bytes, &self.text)
    }
}

// Treat the interior of a CRLF pair as unaddressable, including at view edges.
fn splits_crlf(text: &str, byte: usize) -> bool {
    text[..byte].ends_with('\r') && text[byte..].starts_with('\n')
}

fn byte_offset(text: &str, mut units: usize) -> Result<usize, InputError> {
    let mut byte = 0;
    for ch in text.chars() {
        if units == 0 {
            break;
        }
        units = units
            .checked_sub(ch.len_utf16())
            .ok_or(InputError::InvalidRange)?;
        byte += ch.len_utf8();
    }
    if units != 0 || splits_crlf(text, byte) {
        return Err(InputError::InvalidRange);
    }
    Ok(byte)
}

/// `visible` is in document bytes. The selection is relative to that slice
/// in UTF-16 units. Read the immutable replacement only after checking both
/// bounds, without borrowing a mutable editor across a native call.
pub fn prepare(
    base: Snapshot,
    visible: Range<usize>,
    location: usize,
    length: usize,
    input_units: usize,
    mut read: impl FnMut(usize) -> Option<u16>,
) -> Result<PendingEdit, InputError> {
    if input_units > MAX_INPUT_UNITS || visible.len() > MAX_VIEW_BYTES {
        return Err(InputError::TooLarge);
    }
    let source = base.text();
    let view = source
        .get(visible.clone())
        .ok_or(InputError::InvalidRange)?;
    if splits_crlf(source, visible.start) || splits_crlf(source, visible.end) {
        return Err(InputError::InvalidRange);
    }
    let end = location
        .checked_add(length)
        .ok_or(InputError::InvalidRange)?;
    let start = visible.start + byte_offset(view, location)?;
    let end = visible.start + byte_offset(view, end)?;

    let mut units = Vec::with_capacity(input_units);
    for index in 0..input_units {
        units.push(read(index).ok_or(InputError::MissingUnit)?);
    }
    let text = String::from_utf16(&units).map_err(|_| InputError::InvalidUtf16)?;
    Ok(PendingEdit {
        document: base.id(),
        revision: base.revision(),
        bytes: start..end,
        text,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prepared_edit_does_not_force_a_second_full_buffer_copy() {
        let mut doc = Document::new(&"a".repeat(100_000));
        // Separate the working text from the saved snapshot first.
        doc.replace(0..1, "b").unwrap();
        let allocation = doc.text().as_ptr();
        let edit = prepare(doc.snapshot(), 0..1, 0, 1, 1, |_| Some(b'c'.into())).unwrap();
        edit.apply(&mut doc).unwrap();
        assert!(doc.text().starts_with("ca"));
        assert!(std::ptr::eq(allocation, doc.text().as_ptr()));
        assert!(doc.undo().unwrap());
        assert!(doc.text().starts_with("ba"));
    }

    #[test]
    fn exact_text_and_one_undo_for_a_scrolled_view() {
        let original = "前\r\na🧭b\r\n後";
        let mut doc = Document::new(original);
        let start = "前\r\n".len();
        let view = start..start + "a🧭b\r\n".len();
        let text = "e\u{301}\0🦀\r\n";
        let units: Vec<_> = text.encode_utf16().collect();
        prepare(doc.snapshot(), view, 1, 2, units.len(), |i| {
            units.get(i).copied()
        })
        .unwrap()
        .apply(&mut doc)
        .unwrap();
        assert_eq!(doc.text(), format!("前\r\na{text}b\r\n後"));
        assert_eq!(doc.undo_depth(), 1);
        assert_eq!(doc.undo(), Ok(true));
        assert_eq!(doc.text(), original);
        assert!(!doc.is_dirty());
    }

    #[test]
    fn reject_invalid_selections_before_reading_native_text() {
        let doc = Document::new("a🧭b\r\n");
        for (view, at, len) in [
            (0..8, 2, 0), // inside the surrogate pair
            (0..8, 1, 1),
            (0..8, 5, 0), // between CR and LF
            (0..8, 6, 1),
            (0..8, usize::MAX, 1),
            (0..8, 1, usize::MAX),
            (2..8, 0, 0), // view begins inside UTF-8
            (0..7, 0, 0),
            (7..8, 0, 0),
            (0..9, 0, 0),
        ] {
            assert!(matches!(
                prepare(doc.snapshot(), view, at, len, 1, |_| unreachable!()),
                Err(InputError::InvalidRange)
            ));
        }
    }

    #[test]
    fn refuse_truncation_lossy_decoding_and_unbounded_reads() {
        let doc = Document::new(&"x".repeat(MAX_VIEW_BYTES + 1));
        let base = doc.snapshot();
        for (bytes, units) in [
            (MAX_VIEW_BYTES + 1, 1),
            (1, MAX_INPUT_UNITS + 1),
            (1, usize::MAX),
        ] {
            assert!(matches!(
                prepare(base.clone(), 0..bytes, 0, 0, units, |_| unreachable!()),
                Err(InputError::TooLarge)
            ));
        }
        for unit in [0xd800, 0xdfff] {
            assert!(matches!(
                prepare(base.clone(), 0..1, 0, 0, 1, |_| Some(unit)),
                Err(InputError::InvalidUtf16)
            ));
        }
        assert!(matches!(
            prepare(base.clone(), 0..1, 0, 0, 2, |i| (i == 0).then_some(65)),
            Err(InputError::MissingUnit)
        ));
        let edit = prepare(
            base,
            0..MAX_VIEW_BYTES,
            MAX_VIEW_BYTES,
            0,
            MAX_INPUT_UNITS,
            |_| Some(65),
        )
        .unwrap();
        assert_eq!(edit.text.len(), MAX_INPUT_UNITS);
    }

    #[test]
    fn late_delivery_cannot_change_another_document_or_an_undone_revision() {
        let mut doc = Document::new("a🧭b\r\n");
        let base = doc.snapshot();
        let delete = || prepare(base.clone(), 0..8, 1, 2, 0, |_| unreachable!()).unwrap();
        let mut other = Document::new(doc.text());
        assert_eq!(delete().apply(&mut other), Err(EditError::WrongDocument));
        assert_eq!(other.text(), base.text());
        delete().apply(&mut doc).unwrap();
        assert_eq!(doc.text(), "ab\r\n");
        assert_eq!(doc.undo(), Ok(true));
        assert_eq!(delete().apply(&mut doc), Err(EditError::StaleRevision));
        assert_eq!(doc.text(), base.text());
        assert_eq!(doc.redo_depth(), 1);
    }
}
