//! Host-independent Compose workbench. Render one frame, capture input
//! against that frame before queuing, then dispatch it on the owning view.
//! Recreate the workbench when the source or session binding changes.
//! This module never opens a file, runs a command or applies an edit.

mod frame;
mod layout;
mod pane;
mod surface;
pub use frame::{Font, Frame, Item, Label, Rect, Tile};
pub use pane::{Pane, PaneLayout};
pub use surface::{PaintAttempt, PaintResult};

use crate::compose::{Analysis, Evidence};
#[cfg(feature = "local-files")]
use crate::workspace::diagram::{DiagramBinding, DiagramItem, DiagramStatus, DiagramView};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Size,
    Buffer,
    Empty,
    Stale,
    Hidden,
    Inactive,
    Unpresented,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Size => "The surface dimensions are outside the workbench limits.",
            Self::Buffer => "The pixel buffer does not match the current surface.",
            Self::Empty => "This Compose analysis has no services.",
            Self::Stale => "The workbench view changed. Refresh before trying again.",
            Self::Hidden => "This item is outside the visible page.",
            Self::Inactive => "The workbench cannot accept input while inactive.",
            Self::Unpresented => "Wait for a complete repaint of the current view.",
        })
    }
}

impl std::error::Error for Error {}

/// Indices into one immutable analysis. Never route a bare index across views.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Service(usize),
    Declaration,
    Dependency(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Tab,
    BackTab,
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    Enter,
    Escape,
}

/// Coordinates are physical pixels relative to the top-left corner. Hosts
/// must treat negative coordinates as outside, never clamp to the first row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    Press {
        x: u32,
        y: u32,
    },
    Release {
        x: u32,
        y: u32,
    },
    Cancel,
    /// Whole rows over the pane at (x, y). Positive moves toward the end.
    Scroll {
        x: u32,
        y: u32,
        rows: i32,
    },
    Key(Key),
    /// Invoke a currently visible semantic item.
    Activate(Target),
}

/// One event tied to the visible controls at ingress. Consumed on dispatch.
#[must_use]
pub struct Pending {
    epoch: Arc<()>,
    input: Input,
}

/// An exact source request. The session rechecks the original view, disk
/// and revision before navigation. In-memory hosts can use Evidence::resolve.
#[must_use]
pub struct Reveal {
    evidence: Evidence,
    #[cfg(feature = "local-files")]
    pub(crate) binding: Option<DiagramBinding>,
}

impl Reveal {
    pub fn evidence(&self) -> &Evidence {
        &self.evidence
    }
}

pub struct Workbench<'a> {
    facts: &'a Analysis,
    #[cfg(feature = "local-files")]
    binding: Option<DiagramBinding>,
    selected: usize,
    // Absolute dependency indices in source order, for this service only.
    links: Vec<usize>,
    // None is the service list, 0 the declaration, 1.. the outgoing links.
    detail: Option<usize>,
    pressed: Option<Target>,
    active: bool,
    suspended: bool,
    frame: Frame,
}

impl<'a> Workbench<'a> {
    pub fn new(facts: &'a Analysis, width: u32, height: u32) -> Result<Self, Error> {
        Self::open(facts, 0, width, height)
    }

    fn open(facts: &'a Analysis, selected: usize, width: u32, height: u32) -> Result<Self, Error> {
        if facts.services().get(selected).is_none() {
            return Err(Error::Empty);
        }
        let mut ui = Self {
            facts,
            #[cfg(feature = "local-files")]
            binding: None,
            selected,
            links: Vec::new(),
            detail: None,
            pressed: None,
            active: true,
            suspended: false,
            frame: Frame::new(width, height)?,
        };
        ui.frame
            .pane_mut(Pane::Services)
            .fit(facts.services().len(), 0);
        ui.select(selected);
        ui.show_focus();
        ui.refresh();
        Ok(ui)
    }

    #[cfg(feature = "local-files")]
    pub fn from_diagram(view: &'a DiagramView, width: u32, height: u32) -> Result<Self, Error> {
        if view.status() != DiagramStatus::Current {
            return Err(Error::Stale);
        }
        let facts = view.analysis().ok_or(Error::Stale)?;
        let selected = match view.selected() {
            Some(DiagramItem::Service(i)) => i,
            Some(DiagramItem::Dependency(i)) => view.edges()[i].from,
            None => 0,
        };
        let mut ui = Self::open(facts, selected, width, height)?;
        ui.binding = Some(view.binding());
        if let Some(DiagramItem::Dependency(i)) = view.selected() {
            ui.detail = ui.links.iter().position(|&index| index == i).map(|n| n + 1);
            ui.show_focus();
            ui.refresh();
        }
        Ok(ui)
    }

    pub fn frame(&self) -> &Frame {
        &self.frame
    }

    pub fn capture(&self, input: Input) -> Result<Pending, Error> {
        self.frame.capture(input)
    }

    /// Minimize or failed layout suspends input immediately. The previous
    /// dimensions remain available until a valid resize resumes presentation.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), Error> {
        self.pressed = None;
        let result = self.frame.resize(width, height);
        self.suspended = result.is_err();
        if !self.suspended {
            self.show_focus();
        }
        self.refresh();
        result
    }

    /// Call on focus transitions even when the visible selection is unchanged.
    pub fn set_active(&mut self, active: bool) {
        self.active = active;
        self.pressed = None;
        self.refresh();
    }

    fn select(&mut self, index: usize) {
        self.detail = None;
        let same = self.selected == index;
        self.selected = index;
        let name = self.facts.services()[index].name();
        self.links.clear();
        self.links.extend(
            self.facts
                .dependencies()
                .iter()
                .enumerate()
                .filter_map(|(i, d)| (d.dependent() == name).then_some(i)),
        );
        let pane = self.frame.pane_mut(Pane::Dependencies);
        pane.fit(
            self.links.len(),
            if same { pane.visible().start } else { 0 },
        );
    }

    fn show_focus(&mut self) {
        match self.detail {
            None => self.frame.pane_mut(Pane::Services).reveal(self.selected),
            Some(0) => (),
            Some(n) => self.frame.pane_mut(Pane::Dependencies).reveal(n - 1),
        }
    }

    fn focus(&self) -> Target {
        match self.detail {
            None => Target::Service(self.selected),
            Some(0) => Target::Declaration,
            Some(n) => Target::Dependency(self.links[n - 1]),
        }
    }

    fn refresh(&mut self) {
        let focus = (self.active && !self.suspended).then(|| self.focus());
        self.frame.reset(focus);
        layout::draw(self);
    }

    /// Dispatch in arrival order. Press only arms capture, allowing an
    /// already queued release on the same frame. A second press cancels it.
    /// Redraw, capture loss and blur retire the old frame's pending actions.
    pub fn dispatch(&mut self, pending: Pending) -> Result<Option<Reveal>, Error> {
        if !Arc::ptr_eq(&self.frame.epoch, &pending.epoch) {
            return Err(Error::Stale);
        }
        let held = self.pressed.take();
        let reveal = match pending.input {
            Input::Cancel => None,
            Input::Scroll { x, y, rows } => {
                if let Some(pane) = self
                    .frame
                    .panes
                    .iter_mut()
                    .find(|p| p.bounds().contains(x, y))
                {
                    pane.scroll(rows);
                }
                None
            }
            Input::Press { x, y } => {
                if held.is_none()
                    && let Some(id) = self.frame.hit(x, y)
                {
                    self.pressed = Some(id);
                    return Ok(None);
                }
                None
            }
            Input::Release { x, y } => held
                .filter(|&id| self.frame.hit(x, y) == Some(id))
                .and_then(|id| self.activate(id)),
            Input::Activate(id) => self.activate(id),
            Input::Key(key) => {
                let result = self.key(key);
                self.show_focus();
                result
            }
        };
        self.refresh();
        Ok(reveal)
    }

    fn activate(&mut self, id: Target) -> Option<Reveal> {
        let evidence = match id {
            Target::Service(i) => {
                self.select(i);
                return None;
            }
            Target::Declaration => {
                self.detail = Some(0);
                self.facts.services()[self.selected].declaration()
            }
            Target::Dependency(i) => {
                self.detail = Some(1 + self.links.iter().position(|&item| item == i)?);
                self.facts.dependencies()[i].target_source()
            }
        };
        Some(Reveal {
            evidence: evidence.clone(),
            #[cfg(feature = "local-files")]
            binding: self.binding.clone(),
        })
    }

    fn key(&mut self, key: Key) -> Option<Reveal> {
        use Key::*;
        match key {
            Enter if self.frame.focus().is_none() => return None,
            Enter => {
                return self.activate(if self.detail.is_none() {
                    Target::Declaration
                } else {
                    self.focus()
                });
            }
            Escape => self.detail = None,
            Tab | BackTab => self.detail = self.detail.is_none().then_some(0),
            Up | Down | Home | End | PageUp | PageDown => {
                let (at, last, pane) = match self.detail {
                    Some(n) => (n, self.links.len(), Pane::Dependencies),
                    None => (
                        self.selected,
                        self.facts.services().len() - 1,
                        Pane::Services,
                    ),
                };
                let viewport = self.frame.pane_mut(pane);
                let next = match key {
                    Up => at.saturating_sub(1),
                    Down if self.detail == Some(0) && last > 0 => viewport.visible().start + 1,
                    Down => (at + 1).min(last),
                    Home => {
                        viewport.fit(viewport.total(), 0);
                        0
                    }
                    PageUp if self.detail == Some(0) => {
                        viewport.fit(viewport.total(), 0);
                        0
                    }
                    PageUp if self.detail == Some(1) && viewport.visible().start == 0 => 0,
                    PageUp | PageDown => {
                        let pinned = usize::from(self.detail.is_some());
                        viewport
                            .page(at.checked_sub(pinned), key == PageDown)
                            .map_or(0, |i| i + pinned)
                    }
                    _ => last,
                };
                if self.detail.is_some() {
                    self.detail = Some(next)
                } else {
                    self.select(next)
                }
            }
        }
        None
    }
}
