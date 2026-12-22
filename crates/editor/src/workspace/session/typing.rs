//! Input carries a document and a one-use view identity, never a cached Tab.
use super::{FileError, Session, ViewState};
use crate::workbench::{TypingInput, TypingRequest};
use crate::{Direction, Edit, Group};
use std::sync::Arc;

impl Session {
    pub fn typing_input(&self) -> Result<TypingInput, FileError> {
        let id = self.active_tab().ok_or(FileError::NotOpen)?;
        let item = &self.open[self.index(id)?];
        Ok(TypingInput {
            update: None,
            page: self.source_input(),
            generation: item.generation.clone(),
            command: self.command_epoch.clone(),
        })
    }

    /// Resolve the live tab here, after all earlier worker requests.
    pub fn apply_typing(&mut self, request: TypingRequest) -> Result<TypingInput, FileError> {
        let tab = self.tab(request.id)?;
        let i = self.command_target(&tab)?;
        if tab.revision() != request.revision
            || !Arc::ptr_eq(&self.command_epoch, &request.command)
            || !Arc::ptr_eq(&self.open[i].generation, &request.generation)
        {
            return Err(FileError::StaleView);
        }
        let view = ViewState {
            anchor: request.anchor,
            cursor: request.cursor,
            top_byte: request.top,
            horizontal_columns: 0,
        };
        if let Some(direction) = request.history {
            let moved = match direction {
                Direction::Backward => self.undo(tab.id())?,
                Direction::Forward => self.redo(tab.id())?,
            };
            if !moved {
                self.open[i].view = view;
            }
        } else {
            let doc = &mut self.open[i].file.document;
            let edit = Edit::new(request.range, &request.text);
            let mut group = Group::prepare(doc.text(), &[edit]).map_err(FileError::Edit)?;
            group.keys = Some(request.keys);
            doc.apply_group(group).map_err(FileError::Edit)?;
            // The pane planned the selection for just this delta. Remapping
            // it through the entire merged group would count old keys twice.
            if doc.revision() != request.revision {
                self.changed(i);
                self.invalidate_search();
            }
            self.open[i].view = view;
        }
        self.invalidate_commands();
        let mut input = self.typing_input()?;
        input.update = request.update;
        Ok(input)
    }
}
