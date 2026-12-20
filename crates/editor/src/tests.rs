//! Boundary cases that need access to the private history limits.

use super::*;

#[test]
fn oldest_inserts_expire_even_when_they_remove_zero_bytes() {
    let mut doc = Document::new("");
    for _ in 0..=MAX_GROUPS {
        doc.replace(0..0, "a").unwrap();
    }
    assert_eq!(doc.undo_depth(), MAX_GROUPS);
    for _ in 0..MAX_GROUPS {
        assert!(doc.undo().unwrap());
    }
    assert_eq!(doc.text(), "a");
    assert!(doc.is_dirty());
}

#[test]
fn a_large_deletion_can_expire_old_history_but_must_itself_be_recoverable() {
    let mut doc = Document::new(&"a".repeat(MAX_HISTORY_BYTES + 1));
    doc.replace(0..1, "b").unwrap();
    assert_eq!(
        doc.replace(0..doc.text().len(), ""),
        Err(EditError::UndoTooLarge)
    );
    assert_eq!(doc.revision(), 1);
    assert_eq!(doc.undo_depth(), 1);

    // Exactly the budget fits once the previous replacement expires.
    doc.replace(1..doc.text().len(), "").unwrap();
    assert_eq!(doc.text(), "b");
    assert_eq!(doc.undo_depth(), 1);
    assert!(doc.undo().unwrap());
    assert_eq!(doc.text().len(), MAX_HISTORY_BYTES + 1);
    assert_eq!(doc.undo_depth(), 0);
    assert_eq!(doc.redo_depth(), 1);
    assert_eq!(doc.history_bytes, MAX_HISTORY_BYTES);
    doc.replace(0..1, "c").unwrap();
    assert_eq!(doc.history_bytes, 2);
    assert_eq!(doc.redo_depth(), 0);
}

#[test]
fn too_many_operations_cannot_discard_redo() {
    let mut doc = Document::new("");
    let mut edits: Vec<_> = (0..MAX_GROUP_EDITS).map(|_| Edit::new(0..0, "x")).collect();
    doc.apply(&doc.snapshot(), &edits).unwrap();
    assert_eq!(doc.text().len(), MAX_GROUP_EDITS);
    assert!(doc.undo().unwrap());
    edits.push(Edit::new(0..0, "y"));
    assert_eq!(
        doc.apply(&doc.snapshot(), &edits),
        Err(EditError::TooManyEdits)
    );
    assert_eq!((doc.text(), doc.revision()), ("", 2));
    assert!(doc.redo().unwrap());
    assert_eq!(doc.text(), "x".repeat(MAX_GROUP_EDITS));
}

#[test]
fn inserted_bytes_count_across_the_whole_group_before_commit() {
    let mut doc = Document::new("a");
    doc.replace(0..1, "b").unwrap();
    doc.undo().unwrap();
    let chunk = "x".repeat(MAX_HISTORY_BYTES / 2 + 1);
    let edits = [Edit::new(0..0, &chunk), Edit::new(1..1, &chunk)];
    assert_eq!(
        doc.apply(&doc.snapshot(), &edits),
        Err(EditError::UndoTooLarge)
    );
    assert_eq!((doc.text(), doc.revision(), doc.history_bytes), ("a", 2, 2));
    assert!(doc.redo().unwrap());
    assert_eq!(doc.text(), "b");
}

#[test]
fn exhausted_revisions_cannot_discard_either_direction() {
    let mut doc = Document::new("a");
    doc.replace(0..1, "b").unwrap();
    doc.mark_saved(&doc.snapshot()).unwrap();
    doc.replace(0..1, "c").unwrap();
    doc.undo().unwrap();
    doc.current.revision = u64::MAX;
    assert_eq!(doc.undo(), Err(EditError::RevisionExhausted));
    assert_eq!(doc.redo(), Err(EditError::RevisionExhausted));
    assert_eq!(doc.replace(0..1, "c"), Err(EditError::RevisionExhausted));
    let edits = [Edit::new(0..0, "x"), Edit::new(1..1, "y")];
    assert_eq!(
        doc.apply(&doc.snapshot(), &edits),
        Err(EditError::RevisionExhausted)
    );
    doc.replace(0..1, "b").unwrap();
    assert_eq!(doc.text(), "b");
    assert!(!doc.is_dirty());
    assert_eq!((doc.undo_depth(), doc.redo_depth()), (1, 1));
}
