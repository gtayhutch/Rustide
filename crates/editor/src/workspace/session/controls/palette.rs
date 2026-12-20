use super::{Action, CommandItem};

/// Filters search fixed command and menu labels only.
pub const MAX_FILTER_BYTES: usize = 128;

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

/// Transient host-side picker. Results stay in menu order. Filtering never
/// dispatches a command, searches workspace text or stores query history.
pub struct Palette {
    items: Vec<CommandItem>,
    visible: Vec<usize>,
    selected: Option<usize>,
    closed: bool,
}

impl Palette {
    pub(super) fn new(items: &[CommandItem]) -> Self {
        let items: Vec<_> = items
            .iter()
            .filter(|item| item.action != Action::ShowPalette)
            .cloned()
            .collect();
        // Enter alone on a newly opened picker must never save or close a file.
        Self {
            visible: (0..items.len()).collect(),
            items,
            selected: None,
            closed: false,
        }
    }

    /// Every whitespace-separated token must occur in the command label or
    /// category. Invalid input clears prior choices so Enter cannot run one.
    pub fn set_filter(&mut self, text: &str) -> Result<(), PaletteError> {
        if self.closed {
            return Err(PaletteError::Closed);
        }
        self.selected = None;
        self.visible.clear();
        if text.len() > MAX_FILTER_BYTES {
            return Err(PaletteError::FilterTooLong);
        }
        let filter = text.trim().to_ascii_lowercase();
        for (i, item) in self.items.iter().enumerate() {
            let label = item.label.to_ascii_lowercase();
            let menu = item.menu.label().to_ascii_lowercase();
            if filter
                .split_whitespace()
                .all(|word| label.contains(word) || menu.contains(word))
            {
                if !filter.is_empty() && self.selected.is_none() && item.disabled.is_none() {
                    self.selected = Some(self.visible.len());
                }
                self.visible.push(i);
            }
        }
        Ok(())
    }

    pub fn rows(&self) -> impl ExactSizeIterator<Item = &CommandItem> {
        self.visible.iter().map(|&i| &self.items[i])
    }

    /// Position in the filtered rows. Disabled choices are never selected.
    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    /// The adapter should send these keys only while the palette owns focus.
    pub fn handle(&mut self, key: PaletteKey) -> PaletteEvent {
        if self.closed {
            return PaletteEvent::Dismissed;
        }
        if key == PaletteKey::Escape {
            self.closed = true;
            self.selected = None;
            return PaletteEvent::Dismissed;
        }
        if key == PaletteKey::Enter {
            let Some(pos) = self.selected.take() else {
                return PaletteEvent::Open;
            };
            self.closed = true;
            return PaletteEvent::Chosen(self.items[self.visible[pos]].clone());
        }
        let n = self.visible.len();
        if n == 0 {
            return PaletteEvent::Open;
        }
        let mut pos = self
            .selected
            .unwrap_or(if key == PaletteKey::Down { n - 1 } else { 0 });
        for _ in 0..n {
            pos = if key == PaletteKey::Down {
                (pos + 1) % n
            } else {
                (pos + n - 1) % n
            };
            if self.items[self.visible[pos]].disabled.is_none() {
                self.selected = Some(pos);
                break;
            }
        }
        PaletteEvent::Open
    }
}
