//! Boundary cases that need access to the private history limits.

use super::*;

#[test]
fn oldest_inserts_expire_even_when_they_remove_zero_bytes() {
    let mut doc = Document::new("");
    for _ in 0..=MAX_EDITS {
        doc.replace(0..0, "a").unwrap();
    }
    assert_eq!(doc.undo_depth(), MAX_EDITS);
    for _ in 0..MAX_EDITS {
        assert!(doc.undo().unwrap());
    }
    assert_eq!(doc.text(), "a");
    assert!(doc.is_dirty());
}

#[test]
fn a_large_deletion_can_expire_old_history_but_must_itself_be_recoverable() {
    let mut doc = Document::new(&"a".repeat(MAX_UNDO_BYTES + 1));
    doc.replace(0..1, "b").unwrap();
    assert_eq!(
        doc.replace(0..doc.text().len(), ""),
        Err(EditError::UndoTooLarge)
    );
    assert_eq!(doc.revision(), 1);
    assert_eq!(doc.undo_depth(), 1);

    // Exactly the budget fits once the previous one-byte inverse expires.
    doc.replace(1..doc.text().len(), "").unwrap();
    assert_eq!(doc.text(), "b");
    assert_eq!(doc.undo_depth(), 1);
    assert!(doc.undo().unwrap());
    assert_eq!(doc.text().len(), MAX_UNDO_BYTES + 1);
    assert_eq!(doc.undo_bytes, 0);
}

#[test]
fn exhausted_revisions_cannot_discard_an_undo_step() {
    let mut doc = Document::new("a");
    doc.replace(0..1, "b").unwrap();
    doc.revision = u64::MAX;
    assert_eq!(doc.undo(), Err(EditError::RevisionExhausted));
    assert_eq!(doc.replace(0..1, "c"), Err(EditError::RevisionExhausted));
    assert_eq!(doc.text(), "b");
    assert_eq!(doc.undo_depth(), 1);
}
