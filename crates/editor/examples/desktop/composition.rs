//! Offline model of a single control. Marked text stays in the control.
//! Only the final replacement may change the editor, at most once.

use crate::native::{self, InputError, PendingEdit};
use rustide_editor::{Document, DocumentId, EditError, Snapshot};
use std::ops::Range;
use std::rc::{Rc, Weak};

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Expired,
    Input(InputError),
    Edit(EditError),
}

#[derive(Default)]
pub struct View {
    // Only the view keeps the session alive. Neither the reader nor a
    // delayed commit keeps a closed or superseded session valid.
    active: Option<Rc<()>>,
}

pub struct Composition {
    session: Weak<()>,
    document: DocumentId,
    revision: u64,
    visible: Range<usize>,
    location: usize,
    length: usize,
}

pub struct Commit {
    session: Weak<()>,
    edit: PendingEdit,
}

impl View {
    /// Bind the displayed slice and original UTF-16 selection before marking.
    pub fn begin(
        &mut self,
        doc: &Document,
        visible: Range<usize>,
        location: usize,
        length: usize,
    ) -> Composition {
        let session = self.active.insert(Rc::new(()));
        Composition {
            session: Rc::downgrade(session),
            document: doc.id(),
            revision: doc.revision(),
            visible,
            location,
            length,
        }
    }

    /// The host must invalidate the binding on blur, selection change,
    /// replacement of the visible slice or cancellation.
    pub fn cancel(&mut self) {
        self.active = None;
    }

    pub fn apply(&mut self, commit: Commit, doc: &mut Document) -> Result<(), Error> {
        let active = self.active.as_ref().ok_or(Error::Expired)?;
        if !commit.session.ptr_eq(&Rc::downgrade(active)) {
            return Err(Error::Expired);
        }
        self.cancel();
        commit.edit.apply(doc).map_err(Error::Edit)
    }
}

impl Composition {
    /// Consume the original session, without borrowing the view or a
    /// mutable document while acquiring the final replacement.
    pub fn finish(
        self,
        base: Snapshot,
        units: usize,
        mut read: impl FnMut(usize) -> Option<u16>,
    ) -> Result<Commit, Error> {
        let live = || self.session.strong_count() != 0;
        if !live() {
            return Err(Error::Expired);
        }
        if base.id() != self.document {
            return Err(Error::Edit(EditError::WrongDocument));
        }
        if base.revision() != self.revision {
            return Err(Error::Edit(EditError::StaleRevision));
        }
        let edit = native::prepare(base, self.visible, self.location, self.length, units, |i| {
            if live() { read(i) } else { None }
        });
        // A read can itself dispatch a cancellation, even on the last unit.
        if !live() {
            return Err(Error::Expired);
        }
        Ok(Commit {
            session: self.session,
            edit: edit.map_err(Error::Input)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_or_closed_views_stop_reads_even_during_the_last_unit() {
        let doc = Document::new("ab");
        let mut view = View::default();
        let closed = view.begin(&doc, 0..2, 0, 1);
        drop(view);
        assert!(matches!(
            closed.finish(doc.snapshot(), 1, |_| unreachable!()),
            Err(Error::Expired)
        ));

        for count in [1, 2] {
            let mut view = View::default();
            let session = view.begin(&doc, 0..2, 0, 1);
            let result = session.finish(doc.snapshot(), count, |index| {
                assert_eq!(index, 0);
                view.cancel();
                Some(65)
            });
            assert!(matches!(result, Err(Error::Expired)));
        }
        assert_eq!((doc.revision(), doc.undo_depth()), (0, 0));
    }

    #[test]
    fn two_views_of_one_document_cannot_accept_each_others_commits() {
        let mut doc = Document::new("ab");
        let mut first = View::default();
        let mut second = View::default();
        let superseded = first.begin(&doc, 0..2, 0, 1);
        let current = first.begin(&doc, 0..2, 1, 1);
        let other = second.begin(&doc, 0..2, 0, 1);
        assert!(matches!(
            superseded.finish(doc.snapshot(), 1, |_| unreachable!()),
            Err(Error::Expired)
        ));
        let misplaced = current.finish(doc.snapshot(), 1, |_| Some(65)).unwrap();
        assert_eq!(second.apply(misplaced, &mut doc), Err(Error::Expired));
        let edit = other.finish(doc.snapshot(), 1, |_| Some(66)).unwrap();
        second.apply(edit, &mut doc).unwrap();
        assert_eq!(doc.text(), "Bb");
        assert_eq!(doc.undo_depth(), 1);
    }

    #[test]
    fn identity_and_revision_must_match_at_acquisition_and_delivery() {
        let mut doc = Document::new("ab");
        let other = Document::new("ab");
        let mut view = View::default();
        let begin = |view: &mut View, doc: &Document| view.begin(doc, 0..2, 0, 1);
        assert!(matches!(
            begin(&mut view, &doc).finish(other.snapshot(), 1, |_| unreachable!()),
            Err(Error::Edit(EditError::WrongDocument))
        ));
        let stale = begin(&mut view, &doc);
        doc.replace(0..1, "x").unwrap();
        doc.undo().unwrap();
        assert!(matches!(
            stale.finish(doc.snapshot(), 1, |_| unreachable!()),
            Err(Error::Edit(EditError::StaleRevision))
        ));
        let late = begin(&mut view, &doc)
            .finish(doc.snapshot(), 1, |_| {
                doc.redo().unwrap();
                doc.undo().unwrap();
                Some(65)
            })
            .unwrap();
        assert_eq!(
            view.apply(late, &mut doc),
            Err(Error::Edit(EditError::StaleRevision))
        );
        assert_eq!(doc.text(), "ab");
        assert_eq!((doc.undo_depth(), doc.redo_depth()), (0, 1));
    }

    #[test]
    fn exact_multiline_commit_limit_preserves_surrounding_line_endings_and_history() {
        let original = "前\na🧭\r\nb\n後\r";
        let mut doc = Document::new(original);
        let mut view = View::default();
        let visible = "前\n".len()..original.len() - 1;
        for count in [4097, 4098, usize::MAX] {
            let session = view.begin(&doc, visible.clone(), 1, 5);
            assert!(matches!(
                session.finish(doc.snapshot(), count, |_| unreachable!()),
                Err(Error::Input(InputError::TooLarge))
            ));
        }
        assert_eq!((doc.revision(), doc.undo_depth()), (0, 0));
        let replacement = format!("e\u{301}\r\n{}", "🧭".repeat(2046));
        let units: Vec<_> = replacement.encode_utf16().collect();
        assert_eq!(units.len(), 4096);
        let commit = view
            .begin(&doc, visible, 1, 5)
            .finish(doc.snapshot(), units.len(), |i| units.get(i).copied())
            .unwrap();
        view.apply(commit, &mut doc).unwrap();
        let edited = format!("前\na{replacement}\n後\r");
        assert_eq!(doc.text(), edited);
        assert_eq!(doc.undo_depth(), 1);
        assert_eq!(doc.undo(), Ok(true));
        assert_eq!(doc.text(), original);
        assert!(!doc.is_dirty());
        assert_eq!(doc.redo(), Ok(true));
        assert_eq!(doc.text(), edited);
    }
}
