//! Graphical commands enter through the same serialized session as edits,
//! checkpoints, conflicts and review cancellation. No path-based lookup.
use super::{CloseChoice, FileError, Session};
use crate::workbench::{StripBinding, TabAction, TabDecision, TabRequest, TabStrip};
use std::sync::Arc;

impl Session {
    pub fn tab_strip(&self) -> TabStrip {
        let active = self
            .open
            .iter()
            .position(|item| Some(item.file.document().id()) == self.active);
        let binding = StripBinding {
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
        let binding = request.binding.ok_or(FileError::StaleView)?;
        if !Arc::ptr_eq(&binding.command, &self.command_epoch)
            || binding.rows.len() != self.open.len()
            || binding.rows.iter().zip(&self.open).any(|(row, item)| {
                row.id() != item.file.document().id()
                    || !Arc::ptr_eq(&row.generation, &item.generation)
            })
        {
            return Err(FileError::StaleView);
        }
        match request.action {
            TabAction::Select(i) => self.select_tab(binding.rows[i].id()),
            TabAction::Close(i, decision) => {
                let row = binding
                    .rows
                    .into_iter()
                    .nth(i)
                    .ok_or(FileError::StaleView)?;
                if row.has_recovery() != self.journal.owned_slot(row.id()).is_some() {
                    return Err(FileError::StaleClose);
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
