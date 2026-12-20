//! Display order is a permutation of stable task IDs, grouped by stage.
//! Keyboard and pointer input both resolve to a final row before mutation.
use super::{CheckState, Outcome, Plan, PlanError, STAGES, Stage, Task, TaskId};
use std::ops::Range;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Position {
    pub stage: Stage,
    /// Zero-based row within the stage.
    pub row: usize,
}

/// Board movement keys after the host has resolved its shortcuts.
/// Ordinary text input and navigation belong to the focused control.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MoveKey {
    Up,
    Down,
    Home,
    End,
    Left,
    Right,
}

/// Summary for a board card or completion decision. Check details and
/// blocker reasons stay on the task and never enter diagnostics.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CardStatus {
    pub stage: Stage,
    pub blocked: bool,
    pub pending: usize,
    pub verified: usize,
    pub unresolved: usize,
    /// Most recently attached outcome, independent of the developer's stage.
    pub last_outcome: Option<Outcome>,
}

impl Task {
    pub fn card_status(&self) -> CardStatus {
        let mut status = CardStatus {
            stage: self.stage,
            blocked: self.blocker.is_some(),
            pending: 0,
            verified: 0,
            unresolved: 0,
            last_outcome: self.attempts.last().map(|a| a.outcome()),
        };
        for check in &self.checks {
            match check.state() {
                CheckState::Pending => status.pending += 1,
                CheckState::Verified => status.verified += 1,
                CheckState::Unresolved(_) => status.unresolved += 1,
            }
        }
        status
    }
}

/// Capture at keyboard focus or pointer press. Dropping it cancels the gesture.
#[must_use]
pub struct CardFocus {
    id: TaskId,
    epoch: Arc<()>,
}

impl CardFocus {
    pub(crate) fn task_id(&self, plan: &Plan) -> Result<TaskId, PlanError> {
        self.validate(plan)?;
        Ok(self.id)
    }

    pub fn key(self, key: MoveKey) -> CardMove {
        CardMove {
            focus: self,
            target: Target::Keyboard(key),
        }
    }

    /// A gap in the displayed column before taking the dragged card out.
    /// Zero precedes the first card. The column length appends.
    pub fn drop_at(self, stage: Stage, gap: usize) -> CardMove {
        CardMove {
            focus: self,
            target: Target::Pointer { stage, gap },
        }
    }

    fn validate(&self, plan: &Plan) -> Result<(), PlanError> {
        if !Arc::ptr_eq(&self.epoch, &plan.board_epoch) {
            return Err(PlanError::Stale);
        }
        plan.editable()
    }
}

enum Target {
    Keyboard(MoveKey),
    Pointer { stage: Stage, gap: usize },
}

#[must_use]
pub struct CardMove {
    focus: CardFocus,
    target: Target,
}

#[must_use]
pub enum MoveResult {
    Unchanged(Position),
    Moved(Position),
    ConfirmCompletion(Completion),
}

/// No move has happened yet. Show the task, including unresolved checks,
/// and require a separate developer decision. Drop to decline.
#[must_use]
pub struct Completion {
    focus: CardFocus,
    destination: Position,
}

impl Completion {
    pub fn task<'a>(&self, plan: &'a Plan) -> Result<&'a Task, PlanError> {
        self.focus.validate(plan)?;
        plan.task(self.focus.id)
    }

    pub fn destination(&self) -> Position {
        self.destination
    }

    pub fn confirm(self, plan: &mut Plan) -> Result<Position, PlanError> {
        self.focus.validate(plan)?;
        plan.relocate(self.focus.id, self.destination)
    }
}

impl Plan {
    // The codec checks the permutation, stage grouping and stable ordinals
    // before constructing a Plan. Only create and relocate modify that order.
    fn rows(&self, stage: Stage) -> Range<usize> {
        let stage_of = |id: &TaskId| self.tasks[id.number as usize - 1].stage;
        self.order.partition_point(|id| stage_of(id) < stage)
            ..self.order.partition_point(|id| stage_of(id) <= stage)
    }

    /// Cards in display order. The insertion order in Plan::tasks stays fixed.
    pub fn column(
        &self,
        stage: Stage,
    ) -> impl ExactSizeIterator<Item = &Task> + DoubleEndedIterator {
        self.order[self.rows(stage)]
            .iter()
            .map(|id| &self.tasks[id.number as usize - 1])
    }

    pub fn position(&self, id: TaskId) -> Result<Position, PlanError> {
        let stage = self.task(id)?.stage;
        let row = self
            .column(stage)
            .position(|task| task.id == id)
            .ok_or(PlanError::Damaged)?;
        Ok(Position { stage, row })
    }

    /// Focus is exclusive to one working copy. Reacquire it after an edit,
    /// a publication or a gesture. A new focus retires any outstanding prompt.
    pub fn focus_card(&mut self, id: TaskId) -> Result<CardFocus, PlanError> {
        self.editable()?;
        self.task(id)?;
        self.cancel_board_action();
        Ok(CardFocus {
            id,
            epoch: self.board_epoch.clone(),
        })
    }

    /// Call on Escape, loss of focus or pointer capture, or dismissal. This
    /// also retires outline selections, pending connections and map gestures.
    pub fn cancel_board_action(&mut self) {
        self.board_epoch = Arc::new(());
    }

    pub fn move_card(&mut self, command: CardMove) -> Result<MoveResult, PlanError> {
        command.focus.validate(self)?;
        let id = command.focus.id;
        let from = self.position(id)?;
        let to = match command.target {
            Target::Keyboard(key) => self.key_destination(from, key),
            Target::Pointer { stage, gap } => {
                if gap > self.rows(stage).len() {
                    return Err(PlanError::InvalidDrop);
                }
                // Either side of the source denotes its current position.
                let row = gap - usize::from(stage == from.stage && gap > from.row);
                Position { stage, row }
            }
        };
        if from == to {
            return Ok(MoveResult::Unchanged(from));
        }
        if to.stage == Stage::Done && from.stage != Stage::Done {
            return Ok(MoveResult::ConfirmCompletion(Completion {
                focus: command.focus,
                destination: to,
            }));
        }
        self.relocate(id, to).map(MoveResult::Moved)
    }

    fn key_destination(&self, from: Position, key: MoveKey) -> Position {
        let last = self.rows(from.stage).len() - 1;
        let row = match key {
            MoveKey::Up => from.row.saturating_sub(1),
            MoveKey::Down => (from.row + 1).min(last),
            MoveKey::Home => 0,
            MoveKey::End => last,
            MoveKey::Left | MoveKey::Right => {
                let column = from.stage as usize;
                let next = if key == MoveKey::Left {
                    column.saturating_sub(1)
                } else {
                    (column + 1).min(STAGES.len() - 1)
                };
                let stage = STAGES[next];
                return Position {
                    stage,
                    row: from.row.min(self.rows(stage).len()),
                };
            }
        };
        Position { row, ..from }
    }

    fn relocate(&mut self, id: TaskId, to: Position) -> Result<Position, PlanError> {
        let source = self
            .order
            .iter()
            .position(|&item| item == id)
            .ok_or(PlanError::UnknownTask)?;
        let rows = self.rows(to.stage);
        let capacity = rows.len() - usize::from(rows.contains(&source));
        if to.row > capacity {
            return Err(PlanError::InvalidDrop);
        }
        // Removing from an earlier column shifts the target column left.
        let index = rows.start - usize::from(source < rows.start) + to.row;
        self.order.remove(source);
        self.order.insert(index, id);
        self.tasks[id.number as usize - 1].stage = to.stage;
        self.cancel_board_action();
        Ok(to)
    }
}
