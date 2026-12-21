use super::{Action, CommandItem};
pub use crate::workbench::picker::MAX_FILTER_BYTES;
use crate::workbench::picker::{Choice, Picker};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PaletteError {
    FilterTooLong,
    Closed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PaletteKey {
    Up,
    Down,
    Enter,
    Escape,
}

#[must_use = "Send a chosen item to Session::invoke"]
pub enum PaletteEvent {
    Open,
    Dismissed,
    Chosen(CommandItem),
}

impl Choice for CommandItem {
    fn labels(&self) -> (&str, &str) {
        (self.menu.label(), self.label)
    }
    fn enabled(&self) -> bool {
        self.disabled.is_none()
    }
}

/// Transient host-side picker. Filtering never dispatches a command,
/// searches workspace text or stores query history.
pub struct Palette {
    picker: Picker<CommandItem>,
    closed: bool,
}

impl Palette {
    pub(super) fn new(items: &[CommandItem]) -> Self {
        let items = items
            .iter()
            .filter(|item| item.action != Action::ShowPalette)
            .cloned()
            .collect();
        Self {
            picker: Picker::new(items),
            closed: false,
        }
    }

    /// Invalid input clears prior choices so Enter cannot run one.
    pub fn set_filter(&mut self, text: &str) -> Result<(), PaletteError> {
        if self.closed {
            return Err(PaletteError::Closed);
        }
        self.picker
            .filter(text)
            .then_some(())
            .ok_or(PaletteError::FilterTooLong)
    }

    pub fn rows(&self) -> impl ExactSizeIterator<Item = &CommandItem> {
        self.picker.rows()
    }

    pub fn selected(&self) -> Option<usize> {
        self.picker.selected().filter(|_| !self.closed)
    }

    pub fn handle(&mut self, key: PaletteKey) -> PaletteEvent {
        if self.closed || key == PaletteKey::Escape {
            self.closed = true;
            return PaletteEvent::Dismissed;
        }
        if key == PaletteKey::Enter {
            let Some(item) = self.picker.current() else {
                return PaletteEvent::Open;
            };
            self.closed = true;
            return PaletteEvent::Chosen(item.clone());
        }
        self.picker.step(key == PaletteKey::Down);
        PaletteEvent::Open
    }
}
