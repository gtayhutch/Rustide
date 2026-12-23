//! Graphical commands enter through the same serialized session as edits,
//! checkpoints, conflicts and review cancellation. No path-based lookup.
mod browser;
mod copies;
mod find;
mod recovery;
use super::controls::{Action, Invocation, Menu, Platform};
use super::{CloseChoice, FileError, Session, ViewState};
use crate::workbench::{SourceInput, SourceNotice, SourcePosition};
use crate::workbench::{StripBinding, TabAction, TabDecision, TabRequest, TabStrip};
use std::sync::Arc;

impl Session {
    pub fn tab_strip(&self) -> TabStrip {
        self.strip(false)
    }

    fn strip(&self, source: bool) -> TabStrip {
        let active = self
            .open
            .iter()
            .position(|item| Some(item.file.document().id()) == self.active);
        // Capture only the ordinary editing actions supported by this page.
        // Review and approval have separate lifetimes.
        let mut edits = Vec::new();
        if source && active.is_some() {
            let platform = if cfg!(target_os = "macos") {
                Platform::Mac
            } else if cfg!(windows) {
                Platform::Windows
            } else {
                Platform::Linux
            };
            if let Ok(controls) = self.controls(platform) {
                edits.extend(
                    controls
                        .menu(Menu::Edit)
                        .chain(controls.menu(Menu::Find))
                        .filter(|item| {
                            matches!(
                                item.action(),
                                Action::Undo
                                    | Action::Redo
                                    | Action::SelectAll
                                    | Action::Find
                                    | Action::Next
                                    | Action::Previous
                                    | Action::ClearFind
                                    | Action::FindInFiles
                                    | Action::NextResult
                                    | Action::PreviousResult
                            )
                        })
                        .cloned(),
                );
            }
        }
        let binding = StripBinding {
            listing: None,
            edits,
            command: self.command_epoch.clone(),
            diagram: active.and_then(|i| {
                let item = &self.open[i];
                item.diagram
                    .as_ref()?
                    .current_epoch(item.file.document().revision())
            }),
            rows: self
                .open
                .iter()
                .map(|item| self.capture_close(item))
                .collect(),
        };
        let paths = self.open.iter().map(|item| {
            item.file
                .path()
                .strip_prefix(self.explorer.root())
                .unwrap_or_else(|_| std::path::Path::new("File"))
        });
        TabStrip::bound(paths, active, binding)
    }

    /// Consume a single action. Even an inactive tab can be replaced without
    /// rotating the active command epoch. Recheck order and revisions too.
    pub fn apply_tab_request(&mut self, request: TabRequest) -> Result<(), FileError> {
        self.apply_checked(request, false)
    }

    fn apply_checked(&mut self, request: TabRequest, protect_save: bool) -> Result<(), FileError> {
        self.check_strip(&request)?;
        let binding = request.binding.ok_or(FileError::StaleView)?;
        match request.action {
            TabAction::Edit(i, action) => {
                if !matches!(action, Action::Undo | Action::Redo | Action::SelectAll) {
                    return Err(FileError::StaleView);
                }
                if self.active != Some(binding.rows.get(i).ok_or(FileError::StaleView)?.id())
                    || request.position.is_none()
                {
                    return Err(FileError::StaleView);
                }
                let item = binding
                    .edits
                    .iter()
                    .find(|item| item.action() == action && item.disabled().is_none())
                    .ok_or(FileError::StaleView)?;
                match self.invoke(item)? {
                    Invocation::Executed(_) => Ok(()),
                    _ => Err(FileError::StaleView),
                }
            }
            TabAction::Explore
            | TabAction::Results
            | TabAction::Entry(_)
            | TabAction::Recovery
            | TabAction::CompareDraft
            | TabAction::PrepareRescue
            | TabAction::Resolve(_)
            | TabAction::Compare(_)
            | TabAction::PrepareCopy(_) => Err(FileError::StaleView),
            TabAction::CreateCopy(i) => {
                self.create_copy(i, request.copy.ok_or(FileError::StaleView)?)
            }
            TabAction::Select(i) => {
                if let Some(position) = request.position {
                    let id = self.active.ok_or(FileError::StaleView)?;
                    let tab = self.tab(id)?;
                    self.set_view(
                        &tab,
                        ViewState {
                            top_byte: position.top_byte,
                            horizontal_columns: position.horizontal_columns,
                            anchor: position.anchor,
                            cursor: position.cursor,
                        },
                    )?;
                }
                self.select_tab(binding.rows[i].id())
            }
            TabAction::Navigate(i) | TabAction::Save(i) => {
                let id = binding.rows[i].id();
                if self.active != Some(id) {
                    return Err(FileError::StaleView);
                }
                let pos = request.position.ok_or(FileError::StaleView)?;
                if matches!(request.action, TabAction::Save(_)) {
                    if protect_save {
                        self.protect_dirty(i)?;
                    }
                    return self.save(id);
                }
                self.open[i].file.check_disk()?;
                self.set_view(
                    &self.tab(id)?,
                    ViewState {
                        anchor: pos.anchor,
                        cursor: pos.cursor,
                        top_byte: pos.top_byte,
                        horizontal_columns: pos.horizontal_columns,
                    },
                )
            }
            TabAction::Close(i, decision) => {
                let row = binding
                    .rows
                    .into_iter()
                    .nth(i)
                    .ok_or(FileError::StaleView)?;
                if row.has_recovery() != self.journal.owned_slot(row.id()).is_some() {
                    return Err(FileError::StaleClose);
                }
                if protect_save && decision == TabDecision::Save {
                    self.protect_dirty(i)?;
                }
                let choice = match decision {
                    TabDecision::Cancel => CloseChoice::Cancel,
                    TabDecision::Save => CloseChoice::SaveAndDiscardRecovery,
                    TabDecision::KeepRecovery => CloseChoice::KeepRecovery,
                    TabDecision::Discard => CloseChoice::Discard,
                };
                self.close(row, choice).map(|_| ())
            }
        }
    }
}

impl Session {
    /// Capture the active buffer explicitly. No file read or text scan.
    pub fn source_input(&self) -> SourceInput {
        let file = self
            .open
            .iter()
            .find(|item| Some(item.file.document().id()) == self.active)
            .map(|item| {
                let view = item.view;
                (
                    item.file.document().snapshot(),
                    SourcePosition {
                        anchor: view.anchor,
                        cursor: view.cursor,
                        top_byte: view.top_byte,
                        horizontal_columns: view.horizontal_columns,
                    },
                )
            });
        SourceInput {
            center: None,
            extra: None,
            reveal: false,
            strip: self.strip(true),
            file,
            notice: None,
        }
    }

    /// Validate the exact diagram action before capturing source text.
    pub fn reveal_source(
        &mut self,
        view: &super::diagram::DiagramView,
        request: crate::workbench::Reveal,
    ) -> Result<SourceInput, FileError> {
        self.reveal_workbench(view, request)?;
        let mut source = self.source_input();
        source.reveal = true;
        Ok(source)
    }

    /// Return the authoritative snapshot even on refusal. Keep detailed
    /// errors with the caller. Only a typed, redacted summary is displayed.
    pub fn apply_source_request(
        &mut self,
        request: TabRequest,
    ) -> (Result<(), FileError>, SourceInput) {
        self.source_action(request, false)
    }

    /// Write and read back the current draft before either route to a
    /// replacement, even when the idle checkpoint hasn't fallen due.
    pub fn apply_editor_request(
        &mut self,
        request: TabRequest,
    ) -> (Result<(), FileError>, SourceInput) {
        self.source_action(request, true)
    }

    fn source_action(
        &mut self,
        request: TabRequest,
        protect_save: bool,
    ) -> (Result<(), FileError>, SourceInput) {
        use SourceNotice::*;
        let action = request.action();
        if matches!(
            action,
            TabAction::Recovery
                | TabAction::CompareDraft
                | TabAction::PrepareRescue
                | TabAction::Resolve(_)
        ) {
            return self.recovery_request(request);
        }
        let previous = self.active;
        let position = request.position;
        let mut extra = None;
        let result = match action {
            TabAction::Compare(_) | TabAction::PrepareCopy(_) => {
                self.file_view(request, None).map(|v| extra = Some(v))
            }
            _ => self.apply_checked(request, protect_save),
        };
        let mut update = self.source_input();
        update.extra = extra;
        update.reveal = matches!(action, TabAction::Edit(..)) && result.is_ok();
        // Preserve the preview across a checked save or a background close.
        // Stale or unverified navigation returns the actual editor selection.
        if previous == self.active
            && !matches!(
                action,
                TabAction::Navigate(_) | TabAction::Select(_) | TabAction::Edit(..)
            )
            && !matches!(result, Err(FileError::StaleView | FileError::StaleClose))
            && let (Some(position), Some((_, view))) = (position, &mut update.file)
        {
            *view = position;
        }
        update.notice = match (&result, action) {
            (Ok(()), TabAction::Save(_)) => Some(Saved),
            (Ok(()), TabAction::CreateCopy(_)) => Some(Copied),
            (Ok(()), _) => None,
            (Err(FileError::StaleView | FileError::StaleClose), _) => Some(Stale),
            (Err(FileError::DestinationExists | FileError::AlreadyOpen), _) => {
                Some(DestinationTaken)
            }
            (Err(_), TabAction::PrepareCopy(_) | TabAction::CreateCopy(_)) => Some(CopyFailed),
            (Err(_), TabAction::Compare(_)) => Some(ComparisonFailed),
            (Err(_), TabAction::Navigate(_)) => Some(NavigationFailed),
            (
                Err(FileError::Conflict(conflict)),
                TabAction::Save(i) | TabAction::Close(i, TabDecision::Save),
            ) => Some(Conflict {
                tab: i + 1,
                missing: conflict.disk.is_none(),
            }),
            (Err(_), _) => Some(Failed),
        };
        (result, update)
    }
}
