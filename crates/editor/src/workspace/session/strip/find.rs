//! Match only in the exact open document that supplied the menu and caret.
use super::{
    Action, FileError, Session, SourceInput, SourceNotice, TabAction, TabRequest, ViewState,
};
use crate::FindError;
use crate::workspace::{Command, FindAction};
use std::ops::Range;

impl Session {
    /// Like apply_editor_request, with a host check for selections that cannot
    /// be represented by the native caret. Runs on the session worker.
    pub fn apply_editor_command(
        &mut self,
        request: TabRequest,
        selectable: impl FnOnce(&str, Range<usize>) -> bool,
    ) -> (Result<(), FileError>, SourceInput) {
        if matches!(
            request.action(),
            TabAction::Explore
                | TabAction::Entry(_)
                | TabAction::Results
                | TabAction::Edit(_, Action::NextResult | Action::PreviousResult)
        ) {
            return self.browse(request, selectable);
        }
        let TabAction::Edit(
            i,
            action @ (Action::Find | Action::Next | Action::Previous | Action::ClearFind),
        ) = request.action()
        else {
            return self.apply_editor_request(request);
        };
        let result = (|| {
            self.check_strip(&request)?;
            let binding = request.binding.ok_or(FileError::StaleView)?;
            let id = binding.rows.get(i).ok_or(FileError::StaleView)?.id();
            if self.active != Some(id)
                || !binding
                    .edits
                    .iter()
                    .any(|item| item.action() == action && item.disabled().is_none())
            {
                return Err(FileError::StaleView);
            }
            let pos = request.position.ok_or(FileError::StaleView)?;
            // Navigation between edits lives on the window thread. Bind the
            // command to that view only after checking the original receipt.
            self.set_view(
                &self.tab(id)?,
                ViewState {
                    anchor: pos.anchor,
                    cursor: pos.cursor,
                    top_byte: pos.top_byte,
                    horizontal_columns: pos.horizontal_columns,
                },
            )?;
            let tab = self.tab(id)?;
            let direction = match action {
                Action::Find => FindAction::Start(request.query.ok_or(FileError::StaleView)?),
                Action::Next => FindAction::Next,
                Action::Previous => FindAction::Previous,
                Action::ClearFind => {
                    let _ = self.dispatch(&tab, Command::ClearFind)?;
                    return Ok(None);
                }
                _ => return Err(FileError::StaleView),
            };
            let completion = self
                .prepare_find(&tab, direction)?
                .run_checked(selectable)
                .map_err(FileError::Find)?;
            Ok(Some(match self.finish_find(completion)? {
                Some(hit) => SourceNotice::Found {
                    wrapped: hit.wrapped,
                },
                None => SourceNotice::NotFound,
            }))
        })();
        let mut input = self.source_input();
        input.notice = match &result {
            Ok(notice) => *notice,
            Err(FileError::Find(FindError::InvalidSelection)) => {
                Some(SourceNotice::MatchUnavailable)
            }
            Err(FileError::StaleView) => Some(SourceNotice::Stale),
            Err(_) => Some(SourceNotice::Failed),
        };
        input.reveal = matches!(input.notice, Some(SourceNotice::Found { .. }));
        (result.map(|_| ()), input)
    }
}
