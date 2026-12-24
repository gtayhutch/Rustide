//! A detached planning view. Only an explicit board save hands the working
//! copy to the host. Source edits and review approvals never enter this path.
pub mod diagram;
mod draw;
mod form;
mod map;

use super::{Frame, Input, Key, Target, Workbench};
use crate::planning::NodeId;
use crate::planning::{
    CardFocus, CardMove, Completion, MoveKey, MoveResult, Plan, Position, STAGES, Stage, TaskId,
};
use draw::Grid;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Control {
    Diagram,
    Pick(crate::workspace::diagram::DiagramItem),
    Evidence,
    ShowSource,
    Refresh,
    Reset,
    Open,
    Card(TaskId),
    Editor,
    Save,
    New,
    Map,
    Node(NodeId),
    Row(usize),
    Canvas,
    Link,
    Convert,
    Place,
    Center,
    ZoomIn,
    ZoomOut,
    Nudge(i8, i8),
    Pan(i8, i8),
    Field(usize),
    Create,
    Back,
    Finish,
    Confirm,
    Discard,
    Previous,
    Next,
}

impl Control {
    fn target(self) -> Target {
        Target::Command(Key::Board(self))
    }
}

pub enum Request {
    Load,
    Save(Box<Plan>),
}

pub(super) enum Screen {
    Diagram(Box<diagram::Screen>),
    Load,
    Publish(Box<Plan>, Resume),
    Waiting(Option<Resume>),
    Unavailable,
    Active(Box<Board>),
}

#[derive(Clone, Copy)]
pub(super) struct Resume {
    task: TaskId,
    map: Option<Option<NodeId>>,
}

enum Page {
    Grid,
    Convert(NodeId),
    New(form::Draft),
    Details,
    Complete(Completion),
    Leave,
}

struct Drag {
    source: CardFocus,
    origin: (u32, u32),
    moved: bool,
    gap: Option<Position>,
}

pub(super) struct Board {
    plan: Box<Plan>,
    sample: bool,
    map: Option<map::View>,
    selected: TaskId,
    page: Page,
    focus: Control,
    first: [usize; 5],
    lane: usize,
    scroll: usize,
    drag: Option<Drag>,
    dirty: bool,
    failed: bool,
}

enum Effect {
    Stay,
    Save,
    Exit,
}

impl Workbench<'_> {
    pub fn board_open(&self) -> bool {
        self.board.is_some()
    }

    pub fn board_request(&mut self) -> Option<Request> {
        let screen = self.board.as_mut()?;
        match screen {
            Screen::Load => {
                *screen = Screen::Waiting(None);
                Some(Request::Load)
            }
            Screen::Publish(_, id) => {
                let id = *id;
                let Screen::Publish(plan, _) = self.board.replace(Screen::Waiting(Some(id)))?
                else {
                    return None;
                };
                Some(Request::Save(plan))
            }
            _ => None,
        }
    }

    /// The coordinator serializes one job at a time. On a refused publish
    /// it returns the working copy for inspection, never an automatic retry.
    pub fn board_reply(&mut self, plan: Option<Box<Plan>>, failed: bool, sample: bool) {
        let Some(Screen::Waiting(previous)) = self.board else {
            return;
        };
        self.board = Some(match plan {
            Some(plan) if !plan.tasks().is_empty() => {
                let selected = previous
                    .map(|r| r.task)
                    .filter(|&id| plan.task(id).is_ok())
                    .unwrap_or_else(|| {
                        STAGES
                            .iter()
                            .flat_map(|&s| plan.column(s))
                            .next()
                            .unwrap_or(&plan.tasks()[0])
                            .id()
                    });
                let mut b = Box::new(Board {
                    plan,
                    sample,
                    map: None,
                    selected,
                    page: Page::Grid,
                    focus: Control::Card(selected),
                    first: [0; 5],
                    lane: 0,
                    scroll: 0,
                    drag: None,
                    dirty: failed,
                    failed,
                });
                if let Some(id) = previous.and_then(|r| r.map) {
                    b.open_map(id, self.frame.size());
                }
                Screen::Active(b)
            }
            _ => Screen::Unavailable,
        });
        self.refresh();
    }

    pub(super) fn cancel_board_action(&mut self) -> bool {
        if let Some(Screen::Diagram(d)) = &mut self.board {
            d.cancel();
            return true;
        }
        let Some(Screen::Active(board)) = &mut self.board else {
            return false;
        };
        board.cancel();
        true
    }

    /// Dirty planning state has its own decision before the editor can close.
    pub fn board_allows_close(&mut self) -> bool {
        match &mut self.board {
            Some(Screen::Diagram(d)) => {
                let ok = d.close();
                self.pressed = None;
                self.refresh();
                return ok;
            }
            Some(Screen::Active(board)) if matches!(board.page, Page::New(_)) => {
                if let Page::New(draft) = &mut board.page {
                    draft.message = "Finish or cancel this form before closing.";
                }
                self.pressed = None;
                self.refresh();
                return false;
            }
            Some(Screen::Active(board)) if board.dirty => {
                board.leave();
                self.pressed = None;
                self.refresh();
                return false;
            }
            Some(Screen::Load | Screen::Publish(..) | Screen::Waiting(_)) => return false,
            None => return true,
            _ => {}
        }
        self.board = None;
        self.pressed = None;
        self.refresh();
        true
    }

    pub fn board_motion(&mut self, point: Option<(u32, u32)>) -> bool {
        if point.is_none() && self.board.is_some() {
            self.pressed = None;
        }
        if let Some(Screen::Diagram(d)) = &mut self.board {
            let changed = d.motion(
                self.frame.size(),
                point.filter(|_| self.frame.stamp().is_ok()),
            );
            if changed {
                self.refresh();
            }
            return changed;
        }
        let Some(Screen::Active(board)) = &mut self.board else {
            return false;
        };
        if board.drag.is_none() && !board.map_dragging() {
            return false;
        }
        if let Some(p) = point.filter(|_| self.frame.stamp().is_ok()) {
            if board.map_dragging() {
                board.map_motion(self.frame.size(), p);
            } else {
                board.motion(self.frame.size(), p);
            }
        } else {
            board.cancel();
        }
        self.refresh();
        true
    }

    pub(super) fn board_input(&mut self, input: Input, held: Option<Target>) {
        if let Some(Screen::Diagram(d)) = &mut self.board {
            self.pressed = d.input(&self.frame, input, held);
            if self.pressed.is_none() {
                self.refresh();
            }
            return;
        }
        let action = match input {
            Input::Press { x, y } => {
                let target = self.frame.hit(x, y);
                if let Some(Screen::Active(board)) = &mut self.board
                    && let Some(Target::Command(Key::Board(c))) = target
                    && matches!(c, Control::Card(_) | Control::Node(_) | Control::Canvas)
                {
                    if let Control::Card(id) = c {
                        board.press(id, (x, y));
                    } else {
                        board.map_press(c, (x, y));
                    }
                    self.refresh();
                } else if held.is_none() {
                    self.pressed = target;
                }
                return;
            }
            Input::Release { x, y } => {
                if let Some(Screen::Active(board)) = &mut self.board
                    && (board.drag.is_some() || board.map_dragging())
                {
                    if board.map_dragging() {
                        board.map_release(self.frame.size(), (x, y));
                    } else {
                        board.release(&self.frame, (x, y));
                    }
                    self.refresh();
                    return;
                }
                held.filter(|&id| self.frame.hit(x, y) == Some(id))
            }
            Input::Activate(id) => Some(id),
            Input::Key(Key::Enter) => self.frame.focus(),
            Input::Key(Key::Escape) => Some(Control::Back.target()),
            _ => None,
        };
        let choice = match action {
            Some(Target::Command(Key::Board(c))) => Some(c),
            _ => None,
        };
        match &mut self.board {
            Some(Screen::Unavailable)
                if matches!(choice, Some(Control::Back | Control::Editor)) =>
            {
                self.board = None
            }
            Some(Screen::Active(board)) => match board.input(input, choice, self.frame.size()) {
                Effect::Stay => {}
                Effect::Exit => self.board = None,
                Effect::Save => {
                    if let Some(Screen::Active(board)) = self.board.take() {
                        let resume = Resume {
                            task: board.selected,
                            map: board.map.as_ref().map(|m| m.selected(&board.plan)),
                        };
                        self.board = Some(Screen::Publish(board.plan, resume));
                    }
                }
            },
            _ => {}
        }
        self.refresh();
    }
}

impl Board {
    fn grid(&mut self) {
        self.page = Page::Grid;
        self.focus = Control::Card(self.selected);
        self.scroll = 0;
    }

    fn cancel(&mut self) {
        if let Some(map) = &mut self.map {
            map.cancel(&mut self.plan);
            if let Page::New(draft) = &mut self.page
                && draft.link
            {
                draft.message = "Link cancelled. Cancel this form and select the source again.";
            }
        } else {
            self.plan.cancel_board_action();
        }
        self.drag = None;
        if matches!(
            self.page,
            Page::Complete(_) | Page::Leave | Page::Convert(_)
        ) {
            self.grid();
        }
    }

    fn leave(&mut self) {
        self.cancel();
        self.page = Page::Leave;
        self.focus = Control::Back;
    }

    fn details(&mut self) {
        self.page = Page::Details;
        self.focus = Control::Back;
        self.scroll = 0;
    }

    fn select(&mut self, id: TaskId) {
        self.cancel();
        self.selected = id;
        self.grid();
    }

    fn cycle(&mut self, back: bool) {
        if matches!(self.page, Page::Grid) {
            let ids: Vec<_> = STAGES
                .iter()
                .flat_map(|&s| self.plan.column(s).map(|t| t.id()))
                .collect();
            if let Some(at) = ids.iter().position(|&id| id == self.selected) {
                self.select(ids[(at + if back { ids.len() - 1 } else { 1 }) % ids.len()]);
            }
        } else {
            let next = match self.page {
                Page::Complete(_) => Control::Confirm,
                Page::Leave => Control::Discard,
                Page::Details if self.can_finish() => Control::Finish,
                _ => Control::Back,
            };
            self.focus = if self.focus == Control::Back {
                next
            } else {
                Control::Back
            };
        }
    }

    fn can_finish(&self) -> bool {
        !self.failed
            && self
                .plan
                .task(self.selected)
                .is_ok_and(|t| t.stage() != Stage::Done)
    }

    fn move_card(&mut self, command: CardMove) {
        match self.plan.move_card(command) {
            Ok(MoveResult::Moved(_)) => {
                self.dirty = true;
                self.grid();
            }
            Ok(MoveResult::ConfirmCompletion(prompt)) => {
                self.page = Page::Complete(prompt);
                self.focus = Control::Back;
                self.scroll = 0;
            }
            _ => self.cancel(),
        }
    }

    fn press(&mut self, id: TaskId, origin: (u32, u32)) {
        if !matches!(self.page, Page::Grid) {
            return;
        }
        self.select(id);
        if let Ok(source) = self.plan.focus_card(id) {
            self.drag = Some(Drag {
                source,
                origin,
                moved: false,
                gap: None,
            });
        }
    }

    fn motion(&mut self, size: (u32, u32), p: (u32, u32)) {
        let layout = Grid::new(self, size);
        let Some(d) = &mut self.drag else { return };
        d.moved |= d.origin.0.abs_diff(p.0).max(d.origin.1.abs_diff(p.1)) >= 5;
        d.gap = if d.moved && !self.failed {
            layout.gap(&self.plan, &self.first, p)
        } else {
            None
        };
    }

    fn release(&mut self, frame: &Frame, p: (u32, u32)) {
        self.motion(frame.size(), p);
        let Some(d) = self.drag.take() else { return };
        if let Some(to) = d.gap {
            self.move_card(d.source.drop_at(to.stage, to.row));
        } else {
            self.cancel();
            if !d.moved && frame.hit(p.0, p.1) == Some(Control::Card(self.selected).target()) {
                self.details();
            }
        }
    }

    fn input(&mut self, input: Input, choice: Option<Control>, size: (u32, u32)) -> Effect {
        use Control::*;
        if self.drag.is_some() || self.map_dragging() || input == Input::Cancel {
            self.cancel();
            return Effect::Stay;
        }
        if matches!(self.page, Page::New(_)) {
            self.form_input(input, choice, size);
            return Effect::Stay;
        }
        if self.map.is_some() && matches!(self.page, Page::Grid | Page::Convert(_)) {
            return self.map_input(input, choice, size);
        }
        if matches!(self.page, Page::Grid)
            && (choice == Some(Map) || input == Input::Key(Key::Board(Map)))
        {
            let id = self
                .plan
                .nodes()
                .find(|n| n.task == Some(self.selected))
                .map(|n| n.id);
            self.open_map(id, size);
            return Effect::Stay;
        }
        if matches!(self.page, Page::Grid)
            && !self.failed
            && (choice == Some(New) || input == Input::Key(Key::Board(New)))
        {
            self.cancel();
            self.page = Page::New(form::Draft::default());
            self.focus = Field(0);
            return Effect::Stay;
        }
        if let Input::Key(Key::Tab | Key::BackTab) = input {
            self.cycle(input == Input::Key(Key::BackTab));
            return Effect::Stay;
        }
        if matches!(self.page, Page::Grid) && matches!(choice, Some(Previous | Next)) {
            self.cycle(choice == Some(Previous));
            return Effect::Stay;
        }
        if matches!(choice, Some(Editor | Back)) {
            if !matches!(self.page, Page::Grid) {
                self.cancel();
                self.grid();
            } else if self.dirty {
                self.leave();
            } else {
                return Effect::Exit;
            }
            return Effect::Stay;
        }
        if matches!(self.page, Page::Leave) {
            return if choice == Some(Discard) {
                Effect::Exit
            } else {
                Effect::Stay
            };
        }
        if let Some(delta) = match input {
            Input::SourceWheel { units, .. } if units != 0 => Some(units.signum() * 3),
            Input::Key(Key::PageUp) => Some(-5),
            Input::Key(Key::PageDown) => Some(5),
            _ if choice == Some(Previous) => Some(-5),
            _ if choice == Some(Next) => Some(5),
            _ => None,
        } {
            if matches!(self.page, Page::Grid) {
                let Ok(pos) = self.plan.position(self.selected) else {
                    return Effect::Stay;
                };
                let stage = if let Input::SourceWheel { x, y, .. } = input {
                    Grid::new(self, size).lane_at(x, y).unwrap_or(pos.stage)
                } else {
                    pos.stage
                };
                let row = if stage == pos.stage {
                    pos.row
                } else {
                    self.first[stage as usize]
                };
                let n = row
                    .saturating_add_signed(delta as isize)
                    .min(self.plan.column(stage).len().saturating_sub(1));
                let id = self.plan.column(stage).nth(n).map(|t| t.id());
                if let Some(id) = id {
                    self.select(id);
                }
            } else {
                self.scroll = self.scroll.saturating_add_signed(delta as isize);
            }
            return Effect::Stay;
        }
        if !matches!(self.page, Page::Grid) {
            match (choice, &self.page) {
                (Some(Finish), Page::Details) if self.can_finish() => {
                    if let Ok(focus) = self.plan.focus_card(self.selected) {
                        let end = self.plan.column(Stage::Done).len();
                        self.move_card(focus.drop_at(Stage::Done, end));
                    }
                }
                (Some(Confirm), Page::Complete(_)) => {
                    if let Page::Complete(prompt) = std::mem::replace(&mut self.page, Page::Grid) {
                        if prompt
                            .task(&self.plan)
                            .is_ok_and(|t| t.id() == self.selected)
                            && prompt.confirm(&mut self.plan).is_ok()
                        {
                            self.dirty = true;
                        }
                        self.grid();
                    }
                }
                _ => {}
            }
            return Effect::Stay;
        }
        if let Some(Card(id)) = choice {
            self.select(id);
            self.details();
        } else if !self.failed {
            if choice == Some(Save) || input == Input::Key(Key::Save) {
                if self.dirty || self.sample {
                    self.cancel();
                    return Effect::Save;
                }
            } else if let Input::Key(key) = input {
                let key = match key {
                    Key::Up => MoveKey::Up,
                    Key::Down => MoveKey::Down,
                    Key::Left => MoveKey::Left,
                    Key::Right => MoveKey::Right,
                    Key::Home => MoveKey::Home,
                    Key::End => MoveKey::End,
                    _ => return Effect::Stay,
                };
                if let Ok(focus) = self.plan.focus_card(self.selected) {
                    self.move_card(focus.key(key));
                }
            }
        }
        Effect::Stay
    }
}
