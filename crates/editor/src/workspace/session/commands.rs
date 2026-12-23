//! Shared workbench commands. Adapters supply typed actions and the tab
//! they observed. There is no string evaluation or project-defined dispatch.

use super::{Session, Tab, TabClose, ViewState};
use crate::workspace::FileError;
use crate::{DocumentId, FindDirection, FindError, FindMatch, FindQuery, Snapshot};
use std::sync::Arc;

/// An explicit literal search or navigation using the tab's last query.
pub enum FindAction {
    Start(FindQuery),
    Next,
    Previous,
}

/// Menu, shortcut and palette adapters can submit the same action.
pub enum Command {
    Find(FindAction),
    ClearFind,
    SelectAll,
    Undo,
    Redo,
    Save,
    CloseTab,
}

#[must_use = "Inspect the command result, including any pending close decision"]
pub enum CommandResult {
    /// Reveal the selected range in this tab and highlight the workspace row.
    SearchHit {
        id: DocumentId,
        index: usize,
    },
    /// A match requests that the host reveal the selected range.
    Find(Option<FindMatch>),
    FindCleared,
    SelectedAll,
    /// Whether an undo or redo group was applied.
    History(bool),
    Saved,
    Close(TabClose),
}

struct Request {
    tab: Tab,
    query: FindQuery,
    ticket: Arc<()>,
}

/// Immutable work that can leave the session worker. Dropping a task
/// abandons the request without moving the selection.
pub struct FindTask {
    request: Request,
    snapshot: Snapshot,
    direction: FindDirection,
}

/// Only the task that searched the snapshot can construct its completion.
pub struct FindCompletion {
    request: Request,
    hit: Option<FindMatch>,
}

impl FindTask {
    /// Scan the captured snapshot. No filesystem or session access.
    pub fn run(self) -> Result<FindCompletion, FindError> {
        self.run_checked(|_, _| true)
    }

    /// The graphical host has stricter caret boundaries than a UTF-8
    /// document. Reject an unrepresentable hit before publishing it.
    pub(super) fn run_checked(
        self,
        selectable: impl FnOnce(&str, std::ops::Range<usize>) -> bool,
    ) -> Result<FindCompletion, FindError> {
        let view = self.request.tab.view();
        let bounds = view.anchor.min(view.cursor)..view.anchor.max(view.cursor);
        let hit = self
            .request
            .query
            .search(&self.snapshot, bounds, self.direction)?;
        if let Some(found) = &hit
            && !selectable(self.snapshot.text(), found.range.clone())
        {
            return Err(FindError::InvalidSelection);
        }
        Ok(FindCompletion {
            request: self.request,
            hit,
        })
    }
}

impl Session {
    pub(super) fn invalidate_commands(&mut self) {
        self.review_focus = None;
        self.refresh_commands();
    }

    pub(super) fn refresh_commands(&mut self) {
        self.responses.dismiss_prompt();
        self.command_epoch = Arc::new(());
        self.pending_find = None;
    }

    pub(super) fn command_target(&self, tab: &Tab) -> Result<usize, FileError> {
        let i = self.current_view(tab)?;
        if !Arc::ptr_eq(&self.command_epoch, &tab.command_epoch) {
            return Err(FileError::StaleView);
        }
        Ok(i)
    }

    /// Dispatch one action for the observed, active tab. Refresh the tab
    /// after each action. Close decisions still require [`Session::close`].
    pub fn dispatch(&mut self, tab: &Tab, command: Command) -> Result<CommandResult, FileError> {
        let i = self.command_target(tab)?;
        Ok(match command {
            Command::Find(action) => {
                let task = self.start_search(tab, i, action)?;
                CommandResult::Find(self.finish_find(task.run().map_err(FileError::Find)?)?)
            }
            Command::ClearFind => {
                self.open[i].query = None;
                self.invalidate_commands();
                CommandResult::FindCleared
            }
            Command::SelectAll => {
                let cursor = self.open[i].file.document().text().len();
                self.set_view(
                    tab,
                    ViewState {
                        anchor: 0,
                        cursor,
                        ..tab.view()
                    },
                )?;
                CommandResult::SelectedAll
            }
            Command::Undo => CommandResult::History(self.undo(tab.id())?),
            Command::Redo => CommandResult::History(self.redo(tab.id())?),
            Command::Save => {
                self.save(tab.id())?;
                CommandResult::Saved
            }
            Command::CloseTab => CommandResult::Close(self.close_tab(tab.id())?),
        })
    }

    /// The last completed query for this open document. Never checkpointed.
    pub fn find_query(&self, id: DocumentId) -> Result<Option<&FindQuery>, FileError> {
        Ok(self.open[self.index(id)?].query.as_ref())
    }

    /// Split the find command for a host running the scan off the worker.
    /// Only the latest request can take effect. Bound outstanding jobs at
    /// the host and drop superseded work to release its captured snapshot.
    pub fn prepare_find(&mut self, tab: &Tab, action: FindAction) -> Result<FindTask, FileError> {
        let i = self.command_target(tab)?;
        self.start_search(tab, i, action)
    }

    fn start_search(
        &mut self,
        tab: &Tab,
        i: usize,
        action: FindAction,
    ) -> Result<FindTask, FileError> {
        let item = &self.open[i];
        let previous = || {
            item.query
                .clone()
                .ok_or(FileError::Find(FindError::NoQuery))
        };
        let (query, direction) = match action {
            FindAction::Start(query) => (query, FindDirection::FromSelection),
            FindAction::Next => (previous()?, FindDirection::Next),
            FindAction::Previous => (previous()?, FindDirection::Previous),
        };
        let ticket = Arc::new(());
        self.pending_find = Some(ticket.clone());
        Ok(FindTask {
            request: Request {
                tab: tab.clone(),
                query,
                ticket,
            },
            snapshot: item.file.document().snapshot(),
            direction,
        })
    }

    /// Revalidate the exact view, binding, focus and latest request before
    /// applying either a match or a miss. A miss preserves the selection.
    pub fn finish_find(&mut self, result: FindCompletion) -> Result<Option<FindMatch>, FileError> {
        let Request { tab, query, ticket } = result.request;
        let i = self.command_target(&tab)?;
        if !self
            .pending_find
            .as_ref()
            .is_some_and(|latest| Arc::ptr_eq(latest, &ticket))
        {
            return Err(FileError::StaleView);
        }
        let item = &mut self.open[i];
        item.query = Some(query);
        if let Some(hit) = &result.hit {
            item.file.document.end_typing();
            item.view.anchor = hit.range.start;
            item.view.cursor = hit.range.end;
        }
        self.invalidate_commands();
        Ok(result.hit)
    }
}
