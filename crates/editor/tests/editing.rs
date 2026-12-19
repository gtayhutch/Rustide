#![forbid(unsafe_code)]

//! Exercise the public interface a desktop view will use.

use rustide_editor::{Document, EditError};

// The compass occupies four bytes. Keep CRLF explicit so a Git checkout
// cannot accidentally change the bytes this test is intended to preserve.
const ORIGINAL: &str = "a🧭b\r\n";

#[test]
fn edits_of_different_widths_undo_in_reverse_order() {
    // Preserve a byte order mark, a decomposed accent and right-to-left text.
    let original = "\u{feff}e\u{301} שלום\r\n";
    let mut doc = Document::new(original);
    doc.replace(3..6, "é").unwrap();
    doc.replace(3..3, "🧭").unwrap();
    let end = doc.text().len();
    doc.replace(end - 2..end, "").unwrap();
    assert_eq!(doc.text(), "\u{feff}🧭é שלום");

    for expected in ["\u{feff}🧭é שלום\r\n", "\u{feff}é שלום\r\n", original] {
        assert!(doc.undo().unwrap());
        assert_eq!(doc.text(), expected);
    }
    assert!(!doc.undo().unwrap());
    assert_eq!(doc.revision(), 6);
    assert!(!doc.is_dirty());
}

#[test]
fn bad_offsets_and_identical_edits_preserve_existing_history() {
    let mut doc = Document::new(ORIGINAL);
    doc.replace(0..1, "A").unwrap();
    let (left, right) = (1, 5);
    for range in [right..left, 0..2, 3..3, 0..9, 9..9, 0..usize::MAX] {
        assert_eq!(doc.replace(range, ""), Err(EditError::InvalidRange));
    }
    doc.replace(1..5, "🧭").unwrap();
    doc.replace(8..8, "").unwrap();
    assert_eq!(doc.text(), "A🧭b\r\n");
    assert_eq!(doc.revision(), 1);
    assert_eq!(doc.undo_depth(), 1);
    assert!(doc.undo().unwrap());
    assert_eq!(doc.text(), ORIGINAL);
}

#[test]
fn restoring_the_original_by_typing_is_also_clean() {
    let mut doc = Document::new("");
    doc.replace(0..0, "abc").unwrap();
    doc.replace(0..3, "").unwrap();
    assert!(!doc.is_dirty());
    assert!(doc.undo().unwrap());
    assert!(doc.is_dirty());
}

#[test]
fn undo_restores_all_eight_bytes_at_a_new_revision() {
    let mut doc = Document::new(ORIGINAL);
    let initial = doc.revision();
    assert_eq!(doc.text().len(), 8);
    assert!(!doc.is_dirty());

    doc.replace(1..5, "X").unwrap();
    let edited = doc.revision();
    assert!(edited > initial);
    assert_eq!(doc.text(), "aXb\r\n");
    assert!(doc.is_dirty());
    assert_eq!(doc.undo_depth(), 1);

    // A view holding the pre-edit revision must still refresh after undo.
    assert!(doc.undo().unwrap());
    assert!(doc.revision() > edited);
    assert_eq!(doc.text().as_bytes(), ORIGINAL.as_bytes());
    assert!(!doc.is_dirty());
    assert_eq!(doc.undo_depth(), 0);
}

#[test]
fn rejecting_a_split_compass_leaves_no_trace() {
    let mut doc = Document::new(ORIGINAL);
    let before = doc.revision();
    assert_eq!(doc.replace(2..5, "X"), Err(EditError::InvalidRange));
    assert_eq!(doc.text(), ORIGINAL);
    assert_eq!(doc.revision(), before);
    assert_eq!(doc.undo_depth(), 0);
    assert!(!doc.is_dirty());
}
