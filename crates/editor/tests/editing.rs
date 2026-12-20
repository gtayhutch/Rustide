#![forbid(unsafe_code)]

//! Exercise the public interface a desktop view will use.

use rustide_editor::{Document, Edit, EditError};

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

#[test]
fn grouped_edits_use_original_offsets_and_round_trip_as_one_step() {
    let mut doc = Document::new(ORIGINAL);
    let before = doc.snapshot();
    doc.apply(
        &before,
        &[
            Edit::new(5..6, "שלום"),
            Edit::new(0..1, ""),
            Edit::new(1..5, "e\u{301}"),
            Edit::new(6..6, "!"),
        ],
    )
    .unwrap();
    let edited = doc.snapshot();
    assert_eq!(before.text(), ORIGINAL);
    assert_eq!(edited.text(), "e\u{301}שלום!\r\n");
    assert_eq!(before.id(), doc.id());
    assert_eq!(edited.id(), before.id());
    assert_eq!((before.revision(), edited.revision()), (0, 1));
    assert_eq!((doc.undo_depth(), doc.redo_depth()), (1, 0));

    assert!(doc.undo().unwrap());
    assert_eq!(doc.text(), ORIGINAL);
    assert_eq!(doc.revision(), 2);
    assert!(!doc.is_dirty());
    assert_eq!((doc.undo_depth(), doc.redo_depth()), (0, 1));
    assert!(doc.redo().unwrap());
    assert_eq!(doc.text(), edited.text());
    assert_eq!(doc.revision(), 3);
    assert!(doc.is_dirty());
    assert!(!doc.redo().unwrap());
    assert_eq!(doc.revision(), 3);
}

#[test]
fn disjoint_pairs_match_applying_the_rightmost_edit_first() {
    let boundaries = [0, 1, 5, 6, 7, 8];
    let ranges: Vec<_> = boundaries
        .iter()
        .enumerate()
        .flat_map(|(i, &start)| boundaries[i..].iter().map(move |&end| start..end))
        .collect();
    for left in &ranges {
        for right in ranges.iter().filter(|right| right.start >= left.end) {
            for (first, second) in [("🧭", "b"), ("", ""), ("a", "\r\n")] {
                let mut expected = ORIGINAL.to_owned();
                expected.replace_range(right.clone(), second);
                expected.replace_range(left.clone(), first);
                let changed = expected != ORIGINAL;

                let mut doc = Document::new(ORIGINAL);
                let edits = [
                    Edit::new(left.clone(), first),
                    Edit::new(right.clone(), second),
                ];
                doc.apply(&doc.snapshot(), &edits).unwrap();
                assert_eq!(doc.text(), expected);
                assert_eq!(doc.is_dirty(), changed);
                assert_eq!(doc.undo().unwrap(), changed);
                assert_eq!(doc.text(), ORIGINAL);
                assert_eq!(doc.redo().unwrap(), changed);
                assert_eq!(doc.text(), expected);
                assert_eq!(doc.revision(), if changed { 3 } else { 0 });
            }
        }
    }
}

#[test]
fn edits_are_bound_to_one_document_and_one_revision_even_after_undo() {
    let mut doc = Document::new(ORIGINAL);
    let other = Document::new(ORIGINAL);
    let stale = doc.snapshot();
    let edits = [Edit::new(0..1, "A")];
    assert_ne!(doc.id(), other.id());
    assert_eq!(
        doc.apply(&other.snapshot(), &edits),
        Err(EditError::WrongDocument)
    );
    doc.apply(&stale, &edits).unwrap();
    doc.undo().unwrap();
    assert_eq!(doc.apply(&stale, &edits), Err(EditError::StaleRevision));
    assert_eq!(doc.text(), ORIGINAL);
    assert_eq!((doc.revision(), doc.redo_depth()), (2, 1));
    assert!(doc.redo().unwrap());
    assert_eq!(doc.text(), "A🧭b\r\n");
}

#[test]
fn rejected_groups_and_no_ops_preserve_both_history_directions() {
    let mut doc = Document::new(ORIGINAL);
    doc.replace(0..1, "A").unwrap();
    doc.replace(5..6, "B").unwrap();
    doc.undo().unwrap();
    let base = doc.snapshot();

    for bad in [2..5, 5..9, 6..usize::MAX] {
        let edits = [Edit::new(0..1, "Z"), Edit::new(bad, "")];
        assert_eq!(doc.apply(&base, &edits), Err(EditError::InvalidRange));
    }
    for bad in [0..5, 1..5, 1..1, 5..8] {
        let edits = [Edit::new(bad, "new"), Edit::new(0..6, "x")];
        assert_eq!(doc.apply(&base, &edits), Err(EditError::OverlappingEdits));
    }
    doc.apply(&base, &[]).unwrap();
    doc.replace(0..1, "A").unwrap();
    doc.apply(&base, &[Edit::new(0..1, ""), Edit::new(1..1, "A")])
        .unwrap();
    assert_eq!(doc.text(), base.text());
    assert_eq!(doc.revision(), base.revision());
    assert_eq!((doc.undo_depth(), doc.redo_depth()), (1, 1));
    assert!(doc.redo().unwrap());
    assert_eq!(doc.text(), "A🧭B\r\n");
    assert!(doc.undo().unwrap());
    assert!(doc.undo().unwrap());
    assert_eq!(doc.text(), ORIGINAL);
}

#[test]
fn touching_edits_keep_insertion_order_and_a_new_branch_discards_redo() {
    let mut doc = Document::new("abc");
    let base = doc.snapshot();
    doc.apply(
        &base,
        &[
            Edit::new(1..2, ""),
            Edit::new(0..1, ""),
            Edit::new(1..1, "X"),
            Edit::new(1..1, "Y"),
            Edit::new(2..3, ""),
        ],
    )
    .unwrap();
    assert_eq!(doc.text(), "XY");
    doc.undo().unwrap();
    assert_eq!(doc.text(), "abc");
    doc.redo().unwrap();
    assert_eq!(doc.text(), "XY");
    doc.undo().unwrap();
    doc.replace(1..2, "z").unwrap();
    assert!(!doc.redo().unwrap());
    assert_eq!(doc.text(), "azc");
    doc.undo().unwrap();
    assert_eq!(doc.text(), "abc");
}

#[test]
fn save_completion_tracks_the_bytes_written_even_if_editing_continues() {
    let mut doc = Document::new("old");
    let original = doc.snapshot();
    doc.replace(0..3, "saved").unwrap();
    let written = doc.snapshot();
    doc.replace(5..5, "!").unwrap();
    doc.mark_saved(&written).unwrap();
    assert!(doc.is_dirty());
    assert_eq!(doc.revision(), 2);
    assert_eq!(doc.mark_saved(&original), Err(EditError::StaleRevision));
    let other = Document::new("saved!");
    assert_eq!(
        doc.mark_saved(&other.snapshot()),
        Err(EditError::WrongDocument)
    );
    assert!(doc.undo().unwrap());
    assert_eq!(doc.text(), "saved");
    assert_eq!(doc.revision(), 3);
    assert!(!doc.is_dirty());
    assert!(doc.redo().unwrap());
    assert!(doc.is_dirty());
    doc.replace(5..6, "").unwrap();
    assert!(!doc.is_dirty());
}
