//! Host-independent Compose workbench. Render one frame, capture input
//! against that frame before queuing, then dispatch it on the owning view.
//! Recreate the workbench when the source or session binding changes.
//! This module never opens a file, runs a command or applies an edit.

#[cfg(feature = "local-files")]
pub mod board;
#[cfg(feature = "local-files")]
mod canvas;
mod divider;
mod frame;
mod layout;
mod palette;
mod pane;
pub(crate) mod picker;
pub(crate) mod recovery;
pub mod review;
pub use recovery::{RecoveryControl, RecoveryDecision};
mod source;
mod surface;
mod tabs;
mod theme;
#[cfg(feature = "local-files")]
pub use crate::transaction::typing::KeyTime;
pub use divider::Divider;
pub use frame::{Font, Frame, FrameStamp, Item, Label, Rect, Tile, Viewport};
pub use pane::{Pane, PaneLayout};
pub use picker::MAX_FILTER_BYTES;
pub use source::FileControl;
pub use source::caret::{
    CaretCommand, CaretStop, MAX_LINE_BYTES, PointAction, SourceMetrics, SourceRow,
};
#[cfg(feature = "local-files")]
pub use source::typing::{
    ClipboardCommand, ClipboardTarget, Preedit, Typing, TypingInput, TypingQueue, TypingRequest,
    TypingStatus,
};
#[cfg(feature = "local-files")]
pub(crate) use source::{CopyDestination, CopyPlan, FileViewInput};
pub use source::{SourceInput, SourceNotice, SourcePage, SourcePosition};
pub use surface::{PaintAttempt, PaintResult, PaintWatch};
#[cfg(feature = "local-files")]
pub(crate) use tabs::{Listing, StripBinding};
pub use tabs::{TabAction, TabDecision, TabRequest, TabStrip};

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
    Dragging,
    InvalidTabs,
    SourceLimit,
    InvalidSelection,
    InvalidDestination,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidDestination => "The copy name cannot be displayed in full.",
            Self::Size => "The surface dimensions are outside the workbench limits.",
            Self::Buffer => "The pixel buffer does not match the current surface.",
            Self::Empty => "This Compose analysis has no services.",
            Self::Stale => "The workbench view changed. Refresh before trying again.",
            Self::Hidden => "This item is outside the visible page.",
            Self::Inactive => "The workbench cannot accept input while inactive.",
            Self::Unpresented => "Wait for a complete repaint of the current view.",
            Self::Dragging => "Finish or cancel the divider drag first.",
            Self::InvalidTabs => "Choose an active tab from at most four files.",
            Self::SourceLimit => "The source pane supports up to 16 MiB.",
            Self::InvalidSelection => "Choose UTF-8 boundaries within the captured source.",
        })
    }
}

impl std::error::Error for Error {}

/// Indices into one displayed frame. Never route a bare index across views.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Recovery(RecoveryControl),
    Palette,
    Filter,
    DismissPalette,
    Command(Key),
    Service(usize),
    Declaration,
    Dependency(usize),
    Tab(usize),
    CloseTab(usize),
    Decision(TabDecision),
    /// UTF-8 byte offset of the first byte in the displayed physical line.
    SourceLine(usize),
    File(FileControl),
    Save,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    #[cfg(feature = "local-files")]
    Board(board::Control),
    Agent(review::Choice),
    /// F1 or Primary+Shift+P. Send only the initial press, as for Enter.
    ShowPalette,
    FileMenu,
    EditMenu,
    FindMenu,
    Explorer,
    FindInFiles,
    Results,
    NextResult,
    PreviousResult,
    Entry(usize),
    Find,
    FindNext,
    FindPrevious,
    ClearFind,
    Recovery,
    Backspace,
    Undo,
    Redo,
    SelectAll,
    /// Ctrl+Tab, in displayed order.
    NextTab,
    /// Ctrl+Shift+Tab, in reverse displayed order.
    PreviousTab,
    /// Primary+W. A window close request is a separate host operation.
    CloseTab,
    /// Primary+S in the source pane.
    Save,
    Compare,
    SaveCopy,
    NextChange,
    PreviousChange,
    Left,
    Right,
    Tab,
    BackTab,
    Up,
    Down,
    PageUp,
    PageDown,
    /// Shift+Left in the explorer.
    ResizeLeft,
    /// Shift+Right in the explorer.
    ResizeRight,
    /// Shift+Home in the explorer.
    ResetDivider,
    Home,
    End,
    Enter,
    Escape,
}

/// Coordinates are logical units relative to the top-left corner. Hosts use
/// Viewport::logical_point for hits and never clamp outside points to a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    /// One committed character for the filter or draft path. The host owns
    /// composition. Do not synthesize commands from text or repeat Enter.
    Text(char),
    Press {
        x: u32,
        y: u32,
    },
    /// Signed horizontal position during pointer capture. Outside a
    /// divider drag, movement alone does not disturb a pressed control.
    Move {
        x: i32,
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
    /// Signed fractions over the source body. 120 units advance one row.
    SourceWheel {
        x: u32,
        y: u32,
        units: i32,
    },
    Key(Key),
    /// Invoke a currently visible semantic item.
    Activate(Target),
}

/// One event tied to the visible controls at ingress. Consumed on dispatch.
#[must_use]
pub struct Pending {
    epoch: Arc<()>,
    event: Event,
}

enum Event {
    Input(Input),
    Selection { anchor: usize, cursor: usize },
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
    #[cfg(feature = "local-files")]
    board: Option<board::Screen>,
    agent: Option<Box<review::Screen>>,
    agent_choice: Option<review::Choice>,
    palette: Option<palette::Palette>,
    center: Option<recovery::Center>,
    facts: Option<&'a Analysis>,
    tabs: tabs::Tabs,
    source: Option<source::SourcePane>,
    #[cfg(feature = "local-files")]
    binding: Option<DiagramBinding>,
    selected: usize,
    // Absolute dependency indices in source order, for this service only.
    links: Vec<usize>,
    // None is the service list, 0 the declaration, 1.. the outgoing links.
    detail: Option<usize>,
    pressed: Option<Target>,
    preferred: Option<u32>,
    drag: Option<divider::Drag>,
    in_flight: Option<Arc<()>>,
    active: bool,
    suspended: bool,
    frame: Frame,
}

impl<'a> Workbench<'a> {
    pub fn new(facts: &'a Analysis, width: u32, height: u32) -> Result<Self, Error> {
        Self::open(Some(facts), 0, width, height)
    }

    fn open(
        facts: Option<&'a Analysis>,
        selected: usize,
        width: u32,
        height: u32,
    ) -> Result<Self, Error> {
        if facts.is_some_and(|a| a.services().get(selected).is_none()) {
            return Err(Error::Empty);
        }
        let mut ui = Self {
            #[cfg(feature = "local-files")]
            board: None,
            agent: None,
            agent_choice: None,
            palette: None,
            center: None,
            facts,
            tabs: tabs::Tabs::Absent,
            source: None,
            #[cfg(feature = "local-files")]
            binding: None,
            selected,
            links: Vec::new(),
            detail: None,
            pressed: None,
            preferred: None,
            drag: None,
            in_flight: None,
            active: true,
            suspended: false,
            frame: Frame::new(width, height)?,
        };
        if let Some(facts) = facts {
            ui.frame
                .pane_mut(Pane::Services)
                .fit(facts.services().len(), 0);
            ui.select(selected);
            ui.show_focus();
        }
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
        let mut ui = Self::open(Some(facts), selected, width, height)?;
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
        if let Some(drag) = &self.drag {
            if !Self::drag_input(input) {
                return Err(Error::Dragging);
            }
            return Ok(Pending {
                epoch: drag.epoch.clone(),
                event: Event::Input(input),
            });
        }
        self.frame.capture(input)
    }

    fn drag_input(input: Input) -> bool {
        matches!(
            input,
            Input::Move { .. }
                | Input::Release { .. }
                | Input::Cancel
                | Input::Key(Key::Escape)
                | Input::Press { .. }
                | Input::Scroll { .. }
        )
    }

    /// Minimize or failed layout suspends input immediately. The previous
    /// dimensions remain available until a valid resize resumes presentation.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), Error> {
        self.resize_scaled(width, height, 1.0)
    }

    /// Update physical client dimensions and logical layout as one revision.
    pub fn resize_scaled(&mut self, width: u32, height: u32, scale: f64) -> Result<(), Error> {
        #[cfg(feature = "local-files")]
        self.cancel_board_action();
        self.cancel_resolution();
        self.palette = None;
        self.cancel_copy();
        self.reset_wheel();
        self.pressed = None;
        self.cancel_drag();
        let result = self.frame.resize(width, height, scale, self.preferred);
        self.suspended = result.is_err();
        if self.suspended {
            self.tabs.dismiss();
        }
        if !self.suspended && self.facts.is_some() {
            self.show_focus();
        }
        if !self.suspended
            && let Some(source) = &mut self.source
        {
            source.fit(self.frame.size());
        }
        self.refresh();
        result
    }

    /// Call on focus transitions even when the visible selection is unchanged.
    pub fn set_active(&mut self, active: bool) {
        #[cfg(feature = "local-files")]
        self.cancel_board_action();
        self.reset_wheel();
        self.cancel_drag();
        self.active = active;
        if !active {
            #[cfg(feature = "local-files")]
            self.cancel_composition();
            self.cancel_resolution();
            self.palette = None;
            self.cancel_copy();
            self.tabs.dismiss();
        }
        self.pressed = None;
        self.refresh();
    }

    fn select(&mut self, index: usize) {
        let Some(facts) = self.facts else { return };
        self.detail = None;
        let same = self.selected == index;
        self.selected = index;
        let name = facts.services()[index].name();
        self.links.clear();
        self.links.extend(
            facts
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
        self.draw_content();
        self.draw_focus();
    }

    fn draw_content(&mut self) {
        #[cfg(feature = "local-files")]
        if let Some(board) = &mut self.board {
            board.draw(&mut self.frame, self.active && !self.suspended);
            return;
        }
        if let Some(screen) = &self.agent {
            self.frame
                .reset((self.active && !self.suspended).then(|| screen.focus()));
            screen.draw(&mut self.frame);
            return;
        }
        if let Some(center) = &self.center {
            self.frame
                .reset((self.active && !self.suspended).then_some(center.focus_target()));
            center.draw(&mut self.frame);
            return;
        }
        if let Some(palette) = &self.palette {
            self.frame
                .reset((self.active && !self.suspended).then_some(palette.focus()));
            palette.draw(&mut self.frame);
            return;
        }
        let focus = if self.active && !self.suspended {
            let body = self
                .source
                .as_ref()
                .map(|s| s.focus())
                .or_else(|| self.facts.map(|_| self.focus()));
            self.tabs.focus(body)
        } else {
            None
        };
        self.frame.reset(focus);
        layout::draw(self);
    }

    /// Dispatch in arrival order. A row press keeps the current frame.
    /// A divider press takes exclusive capture with its own lifetime.
    /// Only that gesture can span redraws. A second press cancels it.
    pub fn dispatch(&mut self, pending: Pending) -> Result<Option<Reveal>, Error> {
        if let Some(drag) = &self.drag {
            let Event::Input(input) = pending.event else {
                return Err(Error::Stale);
            };
            if !Self::drag_input(input) || !Arc::ptr_eq(&drag.epoch, &pending.epoch) {
                return Err(Error::Stale);
            }
            self.drag_event(input);
            return Ok(None);
        }
        if !Arc::ptr_eq(&self.frame.epoch, &pending.epoch) {
            return Err(Error::Stale);
        }
        let input = match pending.event {
            Event::Selection { anchor, cursor } => {
                self.apply_source_selection(anchor, cursor)?;
                return Ok(None);
            }
            Event::Input(input) => input,
        };
        let held = self.pressed.take();
        #[cfg(feature = "local-files")]
        if self.board.is_some() {
            self.board_input(input, held);
            return Ok(None);
        }
        if self.agent.is_some() {
            self.review_input(input, held);
            return Ok(None);
        }
        if !matches!(input, Input::SourceWheel { .. } | Input::Move { .. }) {
            self.reset_wheel();
        }
        if self.center.is_some() {
            self.recovery_input(input, held);
            return Ok(None);
        }
        if self.palette.is_some() {
            return Ok(self.palette_input(input, held));
        }
        let reveal = match input {
            Input::Text(_) => return Err(Error::Hidden),
            Input::Move { .. } => {
                self.pressed = held;
                return Ok(None);
            }
            Input::Cancel => {
                self.cancel_copy();
                self.tabs.dismiss();
                None
            }
            Input::SourceWheel { x, y, units } => {
                if !self.tabs.has_prompt()
                    && let Some(source) = &mut self.source
                    && source.wheel(self.frame.size(), x, y, units)
                {
                    self.refresh();
                }
                return Ok(None);
            }
            Input::Scroll { x, y, rows } => {
                if !self.tabs.has_prompt()
                    && let Some(source) = &mut self.source
                {
                    source.scroll(self.frame.size(), x, y, rows);
                    self.refresh();
                    return Ok(None);
                }
                if self.frame.keyboard_pane().is_none() {
                    return Ok(None);
                }
                // The wider grab band is for presses. Preserve both panes'
                // wheel regions right up to the separator itself.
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
                if held.is_none() && self.frame.hit_divider(x, y) {
                    self.start_drag(x);
                    return Ok(None);
                }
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
            Input::Key(key) => self.key(key),
        };
        self.refresh();
        Ok(reveal)
    }

    fn activate(&mut self, id: Target) -> Option<Reveal> {
        let evidence = match id {
            #[cfg(feature = "local-files")]
            Target::Command(key @ Key::Board(_)) => return self.key(key),
            Target::Recovery(_) => return self.key(Key::Recovery),
            Target::Palette => return self.key(Key::ShowPalette),
            Target::Command(
                key @ (Key::Agent(_)
                | Key::FileMenu
                | Key::EditMenu
                | Key::FindMenu
                | Key::Explorer
                | Key::FindInFiles
                | Key::Results),
            ) => {
                return self.key(key);
            }
            Target::Filter | Target::Command(_) | Target::DismissPalette => return None,
            Target::Service(i) => {
                self.select(i);
                return None;
            }
            Target::Declaration => {
                self.detail = Some(0);
                self.facts?.services()[self.selected].declaration()
            }
            Target::Dependency(i) => {
                self.detail = Some(1 + self.links.iter().position(|&item| item == i)?);
                self.facts?.dependencies()[i].target_source()
            }
            Target::File(control) => {
                self.source
                    .as_mut()?
                    .control(control, &mut self.tabs, self.frame.size());
                return None;
            }
            Target::SourceLine(at) => {
                self.source.as_mut()?.go_to(at, self.frame.size());
                return None;
            }
            Target::Tab(_) | Target::CloseTab(_) | Target::Decision(_) | Target::Save => {
                self.tabs.activate(id);
                return None;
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
        #[cfg(feature = "local-files")]
        if let Board(choice) = key {
            if self.frame.source_focused() && self.is_typing_view() {
                match choice {
                    board::Control::Open => self.board = Some(board::Screen::Load),
                    board::Control::Diagram => self.open_diagram(),
                    _ => {}
                }
            }
            return None;
        }
        if let Agent(choice) = key {
            if choice == review::Choice::Open
                && self.frame.source_focused()
                && self.source.as_ref().is_some_and(|s| s.editor())
            {
                self.agent_choice = Some(choice);
            }
            return None;
        }
        if matches!(
            key,
            ShowPalette | FileMenu | EditMenu | FindMenu | Find | FindInFiles
        ) {
            self.open_palette(key);
            return None;
        }
        if self.can_recover() && (key == Recovery || (key == Enter && self.tabs.count() == 0)) {
            self.tabs.submit(TabAction::Recovery);
            return None;
        }
        if !self.tabs.has_prompt()
            && let Some(source) = &mut self.source
            && source.file_key(key, &mut self.tabs, self.frame.size())
        {
            return None;
        }
        if self.tabs.handle_key(key) {
            return None;
        }
        #[cfg(feature = "local-files")]
        if self.source.as_ref().is_some_and(|s| s.editor()) && matches!(key, Explorer | Results) {
            self.tabs.submit(if key == Explorer {
                TabAction::Explore
            } else {
                TabAction::Results
            });
            return None;
        }
        #[cfg(feature = "local-files")]
        if key == Escape
            && self.source_notice().is_none()
            && self.source.as_ref().is_some_and(|s| s.editor())
            && self.tabs.editor_key(ClearFind, None)
        {
            return None;
        }
        if let Some(source) = &mut self.source {
            #[cfg(feature = "local-files")]
            if (source.editor() || matches!(key, Undo | Redo | SelectAll))
                && self.tabs.editor_key(key, None)
            {
                return None;
            }
            if key == Save && source.dirty {
                self.tabs.activate(Target::Save);
            } else if source.key(key, self.frame.size()) {
                self.tabs.navigate();
            }
            return None;
        }
        let facts = self.facts?;
        match key {
            #[cfg(feature = "local-files")]
            Board(_) => return None,
            Agent(_) | Explorer | FindInFiles | Results | NextResult | PreviousResult
            | Entry(_) | FileMenu | EditMenu | FindMenu | Find | FindNext | FindPrevious
            | ClearFind | Recovery | ShowPalette | Backspace | Undo | Redo | SelectAll
            | NextTab | PreviousTab | CloseTab | Save | Left | Right | Compare | SaveCopy
            | NextChange | PreviousChange => {
                return None;
            }
            ResizeLeft | ResizeRight | ResetDivider => {
                self.resize_key(key);
                return None;
            }
            Enter if self.frame.focus().is_none() => (),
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
                    None => (self.selected, facts.services().len() - 1, Pane::Services),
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
        self.show_focus();
        None
    }
}
