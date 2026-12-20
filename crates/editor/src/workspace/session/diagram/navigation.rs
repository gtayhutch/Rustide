//! Only one level of outgoing edges is expanded, even for self-links or cycles.
use super::{Analysis, DiagramItem, DiagramView, FileError, OutlineKey};
use DiagramItem::{Dependency, Service};

#[derive(Default, Clone, Copy)]
pub(super) struct Focus {
    pub selected: Option<DiagramItem>,
    pub expanded: Option<usize>,
}

impl Focus {
    /// Rebind the selection by identity, never by the previous source order.
    /// If an edge disappears prefer its owning service over an unrelated row.
    pub fn rebind(self, old: Option<&Analysis>, new: &Analysis) -> Self {
        let service = |name: &str| new.services().iter().position(|s| s.name() == name);
        let selected = old.and_then(|facts| match self.selected? {
            Service(i) => service(facts.services()[i].name()).map(Service),
            Dependency(i) => {
                let key = facts.dependencies()[i].key();
                new.dependencies()
                    .iter()
                    .position(|d| d.key() == key)
                    .map(Dependency)
                    .or_else(|| service(key.dependent).map(Service))
            }
        });
        let expanded = old.and_then(|facts| {
            let name = facts.services()[self.expanded?].name();
            new.dependencies()
                .iter()
                .any(|d| d.dependent() == name)
                .then(|| service(name))
                .flatten()
        });
        Self {
            selected: selected.or_else(|| new.services().first().map(|_| Service(0))),
            expanded,
        }
    }

    pub fn select(mut self, view: &DiagramView, item: DiagramItem) -> Result<Self, FileError> {
        match item {
            Service(i) if i < view.nodes().len() => {}
            Dependency(i) if i < view.edges().len() => self.expanded = Some(view.edges()[i].from),
            _ => return Err(FileError::StaleView),
        }
        self.selected = Some(item);
        Ok(self)
    }

    pub fn navigate(mut self, view: &DiagramView, key: OutlineKey) -> Result<Self, FileError> {
        use OutlineKey::*;
        let Some(item) = self.selected else {
            return Ok(self);
        };
        match (key, item) {
            (Up | Down | Home | End, _) => {
                let rows = view.outline();
                let i = rows
                    .iter()
                    .position(|r| r.item == item)
                    .ok_or(FileError::StaleView)?;
                let last = rows.len() - 1;
                let index = match key {
                    Up => i.saturating_sub(1),
                    Down => (i + 1).min(last),
                    Home => 0,
                    _ => last,
                };
                return self.select(view, rows[index].item);
            }
            (Left, Dependency(i)) => self.selected = Some(Service(view.edges()[i].from)),
            (Left, Service(i)) => {
                if self.expanded == Some(i) {
                    self.expanded = None;
                }
            }
            (Right | Enter, Service(i)) => {
                if let Some(first) = view.edges().iter().position(|e| e.from == i) {
                    if self.expanded != Some(i) {
                        self.expanded = Some(i);
                    } else if key == Right {
                        self.selected = Some(Dependency(first));
                    } else {
                        self.expanded = None;
                    }
                }
            }
            (Enter | Right, Dependency(i)) => {
                if let Some(target) = view.edges()[i].target {
                    self.selected = Some(Service(target));
                    self.expanded = None;
                }
            }
        }
        Ok(self)
    }
}
