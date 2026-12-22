//! Offline workbench commands. Each open file supplies exactly one tab,
//! including files attached by recovery. No separate text or dirty flag.

use super::{CloseChoice, CloseRequest, OpenFile, Session};
use crate::workspace::FileError;
use crate::{Direction, Document, DocumentId, EditError};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// One directed selection and a logical viewport. Byte positions must be
/// UTF-8 boundaries. Layout, wrapping and pixel conversion belong to the UI.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ViewState {
    /// Fixed end of the selection. Equal to `cursor` for a caret.
    pub anchor: usize,
    /// Moving end. May be before the anchor.
    pub cursor: usize,
    /// Byte anchored at the start of the first visible row.
    pub top_byte: usize,
    /// Horizontal scroll in display columns.
    pub horizontal_columns: u32,
}

impl ViewState {
    pub(super) fn remap(&mut self, document: &Document, direction: Direction) {
        let group = document.applied_group(&direction);
        if let Some(keys) = group.keys {
            (self.anchor, self.cursor) = match direction {
                Direction::Forward => keys.after,
                Direction::Backward => keys.before,
            };
        } else {
            self.anchor = group.map_offset(self.anchor, &direction, true);
            self.cursor = group.map_offset(self.cursor, &direction, true);
        }
        self.top_byte = group.map_offset(self.top_byte, &direction, false);
    }
}

/// A small, immutable view of a tab. Refresh after switching or changing it.
/// The path is for display. Input targets the document ID and observed state.
#[derive(Clone)]
pub struct Tab {
    id: DocumentId,
    revision: u64,
    path: PathBuf,
    view: ViewState,
    dirty: bool,
    generation: Arc<()>,
    pub(super) command_epoch: Arc<()>,
}

impl Tab {
    fn capture(item: &OpenFile, command_epoch: &Arc<()>) -> Self {
        let doc = item.file.document();
        Self {
            id: doc.id(),
            revision: doc.revision(),
            path: item.file.path().to_owned(),
            view: item.view,
            dirty: doc.is_dirty(),
            generation: item.generation.clone(),
            command_epoch: command_epoch.clone(),
        }
    }

    pub fn id(&self) -> DocumentId {
        self.id
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn view(&self) -> ViewState {
        self.view
    }
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }
}

/// The host must present a decision before retiring dirty text or a recovery.
#[must_use = "A tab may still be open and require a close decision"]
pub enum TabClose {
    Closed,
    NeedsDecision(CloseRequest),
}

impl Session {
    /// Stable opening order. New and restored documents append at the end.
    pub fn tabs(&self) -> impl ExactSizeIterator<Item = Tab> + '_ {
        self.open
            .iter()
            .map(|item| Tab::capture(item, &self.command_epoch))
    }

    pub fn tab(&self, id: DocumentId) -> Result<Tab, FileError> {
        Ok(Tab::capture(
            &self.open[self.index(id)?],
            &self.command_epoch,
        ))
    }

    pub fn active_tab(&self) -> Option<DocumentId> {
        self.active
    }

    /// Focus an already bound path without reloading it. New paths follow
    /// the normal disk-open checks, including duplicate physical identities.
    pub fn open_tab(&mut self, relative: impl AsRef<Path>) -> Result<DocumentId, FileError> {
        let relative = relative.as_ref();
        let path = self.explorer.resolve(relative, false)?;
        if let Some(item) = self.open.iter().find(|item| item.file.path() == path) {
            let id = item.file.document().id();
            self.activate(Some(id));
            return Ok(id);
        }
        self.attach_disk(path)
    }

    /// Select by stable ID, never by a potentially stale strip index.
    pub fn select_tab(&mut self, id: DocumentId) -> Result<(), FileError> {
        self.index(id)?;
        self.activate(Some(id));
        Ok(())
    }

    pub(super) fn activate(&mut self, id: Option<DocumentId>) {
        if self.active != id {
            if let Some(previous) = self.active
                && let Ok(i) = self.index(previous)
            {
                self.open[i].file.document.end_typing();
            }
            self.active = id;
            self.invalidate_commands();
        }
    }

    pub(super) fn current_view(&self, tab: &Tab) -> Result<usize, FileError> {
        let i = self.index(tab.id)?;
        let item = &self.open[i];
        if self.active != Some(tab.id)
            || !Arc::ptr_eq(&item.generation, &tab.generation)
            || item.view != tab.view
        {
            return Err(FileError::StaleView);
        }
        Ok(i)
    }

    /// Capture the active buffer, including unsaved changes, for explicit
    /// off-worker analysis. No file read, interpolation or tool invocation.
    pub fn compose_input(&self, tab: &Tab) -> Result<crate::compose::Input, FileError> {
        let item = &self.open[self.command_target(tab)?];
        let path = item
            .file
            .path()
            .strip_prefix(self.explorer.root())
            .map_err(|_| FileError::OutsideWorkspace)?;
        crate::compose::Input::new(path, &item.file.document().snapshot())
            .map_err(FileError::ComposePath)
    }

    /// Reject invalid or stale input without changing selection or scroll.
    pub fn set_view(&mut self, tab: &Tab, view: ViewState) -> Result<(), FileError> {
        let i = self.current_view(tab)?;
        let text = self.open[i].file.document().text();
        if ![view.anchor, view.cursor, view.top_byte]
            .into_iter()
            .all(|pos| text.is_char_boundary(pos))
        {
            return Err(FileError::Edit(EditError::InvalidRange));
        }
        if self.open[i].view != view {
            if tab.view.anchor != view.anchor || tab.view.cursor != view.cursor {
                self.open[i].file.document.end_typing();
            }
            self.open[i].view = view;
            self.invalidate_commands();
        }
        Ok(())
    }

    /// Replace the current selection as one undo group. Collapse the caret
    /// after the replacement, including when the selected text was unchanged.
    pub fn replace_selection(&mut self, tab: &Tab, text: &str) -> Result<(), FileError> {
        let i = self.current_view(tab)?;
        let ViewState { anchor, cursor, .. } = tab.view;
        let start = anchor.min(cursor);
        self.replace(tab.id, start..anchor.max(cursor), text)?;
        let view = &mut self.open[i].view;
        view.cursor = start + text.len();
        view.anchor = view.cursor;
        self.invalidate_commands();
        Ok(())
    }

    /// A clean tab with an older checkpoint still requires explicit review.
    /// Pass the returned request and the user's choice to [`Session::close`].
    pub fn close_tab(&mut self, id: DocumentId) -> Result<TabClose, FileError> {
        let request = self.request_close(id)?;
        if request.is_dirty() || request.has_recovery() {
            return Ok(TabClose::NeedsDecision(request));
        }
        self.close(request, CloseChoice::KeepRecovery)?;
        Ok(TabClose::Closed)
    }

    pub(super) fn remove_tab(&mut self, index: usize) {
        self.invalidate_search();
        let removed = self.open.remove(index);
        if self.active == Some(removed.file.document().id()) {
            let next = self
                .open
                .get(index)
                .or_else(|| self.open.last())
                .map(|item| item.file.document().id());
            self.activate(next);
        }
    }
}
