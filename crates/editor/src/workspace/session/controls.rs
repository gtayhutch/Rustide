//! Toolkit-independent menu, command palette and shortcut snapshots.
//! Send the selected item back to the session. Never resolve an old row
//! number against a new menu or execute text entered in the filter.

mod palette;
mod review;
mod shortcuts;

use super::review::ReviewPanel;
pub use palette::{MAX_FILTER_BYTES, Palette, PaletteError, PaletteEvent, PaletteKey};
use review::ReviewContext;
pub use review::{ApprovalPrompt, ChangeLocation, ReviewFocus};
pub use shortcuts::{InputContext, Key, Platform, Shortcut};

use super::search::Destination;
use super::{Command, CommandResult, FindAction, OpenFile, Session, Tab};
use crate::workspace::{FileError, MAX_FILE_BYTES, SearchResults, SearchTicket};
use crate::{FindQuery, MAX_FIND_DOCUMENT_BYTES};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Menu {
    File,
    Edit,
    Find,
    Review,
    View,
}

impl Menu {
    pub const ALL: [Self; 5] = [Self::File, Self::Edit, Self::Find, Self::Review, Self::View];

    pub fn label(self) -> &'static str {
        match self {
            Self::File => "File",
            Self::Edit => "Edit",
            Self::Find => "Find",
            Self::Review => "Review",
            Self::View => "View",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Action {
    Save,
    CloseTab,
    Undo,
    Redo,
    SelectAll,
    Find,
    Next,
    Previous,
    ClearFind,
    FindInFiles,
    NextResult,
    PreviousResult,
    ShowReview,
    NextChange,
    PreviousChange,
    AcceptProposal,
    RejectProposal,
    CancelReview,
    ShowPalette,
}

// This order is also the keyboard traversal order before filtering.
const ACTIONS: &[(Menu, Action, &str)] = &[
    (Menu::File, Action::Save, "Save"),
    (Menu::File, Action::CloseTab, "Close Tab"),
    (Menu::Edit, Action::Undo, "Undo"),
    (Menu::Edit, Action::Redo, "Redo"),
    (Menu::Edit, Action::SelectAll, "Select All"),
    (Menu::Find, Action::Find, "Find…"),
    (Menu::Find, Action::Next, "Find Next"),
    (Menu::Find, Action::Previous, "Find Previous"),
    (Menu::Find, Action::ClearFind, "Clear Find"),
    (Menu::Find, Action::FindInFiles, "Find in Files…"),
    (Menu::Find, Action::NextResult, "Next Workspace Result"),
    (
        Menu::Find,
        Action::PreviousResult,
        "Previous Workspace Result",
    ),
    (Menu::Review, Action::ShowReview, "Show Agent Review"),
    (Menu::Review, Action::NextChange, "Next Change"),
    (Menu::Review, Action::PreviousChange, "Previous Change"),
    (Menu::Review, Action::AcceptProposal, "Accept Proposal…"),
    (Menu::Review, Action::RejectProposal, "Reject Proposal"),
    (Menu::Review, Action::CancelReview, "Cancel Review"),
    (Menu::View, Action::ShowPalette, "Command Palette…"),
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Disabled {
    NoTab,
    NoReview,
    FocusReview,
    NoProposal,
    ReviewFinished,
    Clean,
    NoUndo,
    NoRedo,
    NoQuery,
    NoResults,
    TooLargeToSave,
    TooLargeToFind,
    EmptyDocument,
}

impl Disabled {
    pub fn reason(self) -> &'static str {
        match self {
            Self::NoTab => "Open a document first.",
            Self::NoReview => "Start a review in this tab first.",
            Self::FocusReview => "Focus the current review first.",
            Self::NoProposal => "Wait for a complete proposal.",
            Self::ReviewFinished => "This review has finished.",
            Self::Clean => "All changes are saved.",
            Self::NoUndo => "There is nothing to undo.",
            Self::NoRedo => "There is nothing to redo.",
            Self::NoQuery => "Start a search in this tab first.",
            Self::NoResults => "Find a match in the workspace first.",
            Self::TooLargeToSave => "Reduce the document to 16 MiB or less before saving.",
            Self::TooLargeToFind => "Find supports documents of up to 16 MiB.",
            Self::EmptyDocument => "The document is empty.",
        }
    }
}

impl Action {
    fn disabled(
        self,
        file: Option<&OpenFile>,
        has_results: bool,
        review: Option<ReviewContext>,
    ) -> Option<Disabled> {
        match self {
            Self::ShowPalette | Self::FindInFiles => return None,
            Self::NextResult | Self::PreviousResult => {
                return (!has_results).then_some(Disabled::NoResults);
            }
            _ => {}
        }
        let Some(file) = file else {
            return Some(Disabled::NoTab);
        };
        let doc = file.file.document();
        match self {
            Self::ShowReview
            | Self::NextChange
            | Self::PreviousChange
            | Self::AcceptProposal
            | Self::RejectProposal
            | Self::CancelReview => match review {
                Some(context) => context.disabled(self),
                None => Some(Disabled::NoReview),
            },
            Self::Save if doc.text().len() > MAX_FILE_BYTES => Some(Disabled::TooLargeToSave),
            Self::Save if !doc.is_dirty() => Some(Disabled::Clean),
            Self::Undo if doc.undo_depth() == 0 => Some(Disabled::NoUndo),
            Self::Redo if doc.redo_depth() == 0 => Some(Disabled::NoRedo),
            Self::SelectAll if doc.text().is_empty() => Some(Disabled::EmptyDocument),
            Self::Next | Self::Previous | Self::ClearFind if file.query.is_none() => {
                Some(Disabled::NoQuery)
            }
            Self::Find | Self::Next | Self::Previous
                if doc.text().len() > MAX_FIND_DOCUMENT_BYTES =>
            {
                Some(Disabled::TooLargeToFind)
            }
            _ => None,
        }
    }
}

/// One observed menu, shortcut or palette choice. The target is private so
/// a delayed event cannot be rebound to another file.
#[derive(Clone)]
pub struct CommandItem {
    action: Action,
    menu: Menu,
    label: &'static str,
    platform: Platform,
    disabled: Option<Disabled>,
    context: Arc<Context>,
}

// Workspace commands also work before the first tab opens. A fresh epoch
// distinguishes that state from another session or a later empty workbench.
struct Context {
    epoch: Arc<()>,
    tab: Option<Tab>,
    review: Option<ReviewContext>,
}

impl Context {
    fn check(&self, session: &Session) -> Result<(), FileError> {
        if !Arc::ptr_eq(&self.epoch, &session.command_epoch) {
            return Err(FileError::StaleView);
        }
        if let Some(tab) = &self.tab {
            session.command_target(tab)?;
        }
        Ok(())
    }
}

impl CommandItem {
    pub fn action(&self) -> Action {
        self.action
    }
    pub fn menu(&self) -> Menu {
        self.menu
    }
    pub fn label(&self) -> &'static str {
        self.label
    }
    pub fn shortcut(&self) -> Shortcut {
        self.platform.binding(self.action)
    }
    pub fn disabled(&self) -> Option<Disabled> {
        self.disabled
    }
}

/// Owned presentation data, detached from the worker and bounded by ACTIONS.
pub struct Controls {
    items: Vec<CommandItem>,
    context: Arc<Context>,
}

impl Controls {
    pub fn menu(&self, menu: Menu) -> impl Iterator<Item = &CommandItem> {
        self.items.iter().filter(move |item| item.menu == menu)
    }

    pub fn palette(&self) -> Palette {
        Palette::new(&self.items)
    }
}

/// Find needs input before the shared command can run. Drop to cancel.
pub struct FindPrompt {
    target: Tab,
    initial: Option<FindQuery>,
}

impl FindPrompt {
    pub fn initial(&self) -> Option<&str> {
        self.initial.as_ref().map(FindQuery::text)
    }

    pub fn submit(
        self,
        session: &mut Session,
        query: FindQuery,
    ) -> Result<CommandResult, FileError> {
        session.dispatch(&self.target, Command::Find(FindAction::Start(query)))
    }
}

/// The prompt is valid for its originating workbench only. Drop to dismiss.
pub struct WorkspacePrompt(Arc<Context>);

impl WorkspacePrompt {
    pub fn submit(self, session: &mut Session, text: &str) -> Result<SearchTicket, FileError> {
        self.0.check(session)?;
        session.search_workspace(text)
    }
}

#[must_use = "Handle prompt, palette, disabled and close outcomes"]
pub enum Invocation {
    Executed(CommandResult),
    Disabled(Disabled),
    FindInput(FindPrompt),
    WorkspaceInput(WorkspacePrompt),
    Palette(Palette),
    Review(Box<ReviewPanel>),
    Change(ChangeLocation),
    Approval(ApprovalPrompt),
}

impl Session {
    fn control_context(&self) -> Result<Arc<Context>, FileError> {
        Ok(Arc::new(Context {
            epoch: self.command_epoch.clone(),
            review: self.review_context()?,
            tab: self.active.map(|id| self.tab(id)).transpose()?,
        }))
    }

    /// A click belongs to its observed page and view, never to a new list.
    pub fn open_search_result(
        &mut self,
        controls: &Controls,
        results: &SearchResults,
        index: usize,
    ) -> Result<CommandResult, FileError> {
        results.page()?;
        controls.context.check(self)?;
        self.navigate_search(Destination::Row(results, index))
    }

    /// Capture once on the worker for all three entry points. Refresh after
    /// each action, focus change, edit, save or find completion.
    pub fn controls(&self, platform: Platform) -> Result<Controls, FileError> {
        let context = self.control_context()?;
        let has_results = self.has_search_hits();
        let file = self
            .active
            .map(|id| self.index(id))
            .transpose()?
            .map(|i| &self.open[i]);
        let items = ACTIONS
            .iter()
            .map(|&(menu, action, label)| CommandItem {
                action,
                menu,
                label,
                platform,
                disabled: action.disabled(file, has_results, context.review),
                context: context.clone(),
            })
            .collect();
        Ok(Controls { items, context })
    }

    /// Revalidate the observed tab before issuing any editor command.
    pub fn invoke(&mut self, item: &CommandItem) -> Result<Invocation, FileError> {
        if item.action == Action::ShowPalette {
            item.context.check(self)?;
            return Ok(Invocation::Palette(self.controls(item.platform)?.palette()));
        }
        if item.action == Action::FindInFiles {
            item.context.check(self)?;
            self.invalidate_commands();
            return Ok(Invocation::WorkspaceInput(WorkspacePrompt(
                self.control_context()?,
            )));
        }
        if matches!(item.action, Action::NextResult | Action::PreviousResult) {
            item.context.check(self)?;
            if item.disabled.is_some() || !self.has_search_hits() {
                return Ok(Invocation::Disabled(Disabled::NoResults));
            }
            let dest = if item.action == Action::NextResult {
                Destination::Next
            } else {
                Destination::Previous
            };
            return self.navigate_search(dest).map(Invocation::Executed);
        }
        let Some(tab) = &item.context.tab else {
            return Ok(Invocation::Disabled(Disabled::NoTab));
        };
        let i = self.command_target(tab)?;
        let review = self.review_context()?;
        if item.menu == Menu::Review && item.context.review != review {
            return Err(FileError::StaleView);
        }
        if let Some(reason) = item.action.disabled(Some(&self.open[i]), false, review) {
            return Ok(Invocation::Disabled(reason));
        }
        let command = match item.action {
            Action::Find => {
                // A newer prompt supersedes an earlier prompt or pending scan.
                self.invalidate_commands();
                return Ok(Invocation::FindInput(FindPrompt {
                    target: self.tab(tab.id())?,
                    initial: self.open[i].query.clone(),
                }));
            }
            Action::Next => Command::Find(FindAction::Next),
            Action::Previous => Command::Find(FindAction::Previous),
            Action::ClearFind => Command::ClearFind,
            Action::SelectAll => Command::SelectAll,
            Action::Undo => Command::Undo,
            Action::Redo => Command::Redo,
            Action::Save => Command::Save,
            Action::CloseTab => Command::CloseTab,
            Action::ShowReview
            | Action::NextChange
            | Action::PreviousChange
            | Action::AcceptProposal
            | Action::RejectProposal
            | Action::CancelReview => {
                return self.invoke_review(item.action, review.ok_or(FileError::StaleView)?);
            }
            Action::ShowPalette
            | Action::FindInFiles
            | Action::NextResult
            | Action::PreviousResult => unreachable!("handled before tab commands"),
        };
        self.dispatch(tab, command).map(Invocation::Executed)
    }
}
