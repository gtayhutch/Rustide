//! Developer-owned planning content. A plan is a detached working copy.
//! Use [Session::save_plan](crate::workspace::Session::save_plan) to publish it.
//! Links and historical attempts are descriptive and carry no authority.
mod annotations;
mod board;
pub(crate) mod codec;
pub(crate) mod map;
mod service_links;
pub use annotations::{MAX_SERVICE_ANNOTATIONS, ServiceAnnotation};
pub use board::{CardFocus, CardMove, CardStatus, Completion, MoveKey, MoveResult, Position};
pub(crate) use map::MindMap;
pub use map::{
    MAX_COORDINATE, MAX_LABEL, MAX_MAP_LINKS, MAX_NODES, MapLink, MapPosition, NodeDrag, NodeId,
    NodeView, Outline, OutlineKey, OutlineRow,
};
pub use service_links::{MAX_SERVICE_LINKS, ServiceLink, ServiceOwner};

use crate::workspace::{FileError, MAX_FILE_BYTES, PlanOrigin};
use std::fmt;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

pub const MAX_TASKS: usize = 256;
pub const MAX_CHECKS: usize = 32;
pub const MAX_LINKS: usize = 32;
pub const MAX_ATTEMPTS: usize = 64;
pub const MAX_TITLE: usize = 256;
pub const MAX_TEXT: usize = 2048;
pub const MAX_PAYLOAD: usize = 1024 * 1024;
const MAX_PATH: usize = 4096;
const MAX_SPAN: usize = MAX_FILE_BYTES;

#[derive(Debug)]
pub enum PlanError {
    Storage(FileError),
    InvalidText,
    InvalidLink,
    InvalidCheck,
    InvalidDrop,
    InvalidPosition,
    InvalidService,
    InvalidServiceLink,
    InvalidMapLink,
    UnknownNode,
    NotNote,
    AlreadyMapped,
    LinkedNode,
    Limit,
    UnknownTask,
    ReviewUnavailable,
    DuplicateAttempt,
    Stale,
    UnsupportedVersion,
    MigrationRequired,
    RecoveryRequired,
    Damaged,
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Storage(_) => "Check private storage and reload the plan before retrying.",
            Self::InvalidText => "Provide nonblank text without NUL bytes.",
            Self::InvalidLink => "Select a current workspace file and a unique link.",
            Self::InvalidCheck => "Select an existing acceptance check.",
            Self::InvalidDrop => "Choose a gap between cards or either end of the column.",
            Self::InvalidPosition => "Choose a position within the map bounds.",
            Self::InvalidService => "Choose a workspace-relative Compose path and service name.",
            Self::InvalidServiceLink => {
                "Choose a new service link to add or an existing one to remove."
            }
            Self::InvalidMapLink => "Choose a distinct node and a unique labeled connection.",
            Self::UnknownNode => "Select an existing map node.",
            Self::NotNote => "Select a note. Edit a task through its card.",
            Self::AlreadyMapped => "This task already has a node on the map.",
            Self::LinkedNode => "Remove the connections before removing this node.",
            Self::Limit => "The planning limit was reached. No records were evicted.",
            Self::UnknownTask => "Select a task in this workspace.",
            Self::ReviewUnavailable => "Select a finished attempt still attached to its tab.",
            Self::DuplicateAttempt => "This attempt is already recorded.",
            Self::Stale => "The plan or workspace changed. Reload and compare before saving.",
            Self::UnsupportedVersion => "This plan format is unsupported. Preserve the original.",
            Self::MigrationRequired => "Review and migrate this plan before editing.",
            Self::RecoveryRequired => {
                "Inspect the last committed plan and confirm recovery before editing."
            }
            Self::Damaged => "The plan failed validation. Preserve both copies for recovery.",
        })
    }
}

impl std::error::Error for PlanError {}

impl From<FileError> for PlanError {
    fn from(error: FileError) -> Self {
        Self::Storage(error)
    }
}

fn validate_text(value: &str, limit: usize) -> Result<(), PlanError> {
    if value.len() > limit {
        Err(PlanError::Limit)
    } else if value.trim().is_empty() || value.contains('\0') {
        Err(PlanError::InvalidText)
    } else {
        Ok(())
    }
}

fn validate_path(path: &Path) -> Result<(), PlanError> {
    let value = path.to_str().ok_or(PlanError::InvalidLink)?;
    if value.len() > MAX_PATH
        || value.contains('\0')
        || value
            .split(std::path::is_separator)
            .any(|part| matches!(part, "" | "." | ".."))
        || !path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(PlanError::InvalidLink);
    }
    Ok(())
}

/// Stable after a successful save. Numbering is local to a private workspace store.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct TaskId {
    store: [u8; 16],
    number: u64,
    creation: u64,
}

// Two detached drafts can allocate the same ordinal before either is saved.
// Separate their IDs even if an old draft outlives its worker. V1 reserves
// zero. A randomized starting point reduces cross-process collisions. This
// value never grants access and is not an authentication token.
fn next_creation() -> Result<u64, PlanError> {
    use std::hash::{BuildHasher, RandomState};
    use std::sync::LazyLock;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: LazyLock<AtomicU64> = LazyLock::new(|| {
        AtomicU64::new(1 + (RandomState::new().hash_one(std::process::id()) >> 1))
    });
    NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .map_err(|_| PlanError::Limit)
}

impl TaskId {
    pub(crate) fn creation(self) -> u64 {
        self.creation
    }

    pub(crate) fn from_record(store: [u8; 16], number: u64, creation: u64) -> Option<Self> {
        (1..=MAX_TASKS as u64).contains(&number).then_some(Self {
            store,
            number,
            creation,
        })
    }

    pub fn number(self) -> u64 {
        self.number
    }
}

impl fmt::Debug for TaskId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("TaskId").field(&self.number).finish()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Stage {
    Backlog,
    Ready,
    InProgress,
    Review,
    Done,
}

/// The fixed column order. Rows within each column are developer controlled.
pub const STAGES: [Stage; 5] = [
    Stage::Backlog,
    Stage::Ready,
    Stage::InProgress,
    Stage::Review,
    Stage::Done,
];

#[derive(Eq, PartialEq)]
pub enum CheckState {
    Pending,
    Verified,
    Unresolved(String),
}

impl fmt::Debug for CheckState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Pending => "Pending",
            Self::Verified => "Verified",
            Self::Unresolved(_) => "Unresolved",
        })
    }
}

#[derive(Eq, PartialEq)]
pub struct Check {
    text: String,
    state: CheckState,
}

impl Check {
    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn state(&self) -> &CheckState {
        &self.state
    }
}

/// Only a filesystem identity hint. The saved span and revision are historical.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinkStatus {
    MatchesIdentity,
    Unresolved,
}

#[derive(Eq, PartialEq)]
pub struct FileLink {
    path: PathBuf,
    file: [u8; 16],
    revision: u64,
    span: Range<usize>,
}

impl FileLink {
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn span(&self) -> Range<usize> {
        self.span.clone()
    }
    pub(crate) fn matches(&self, file: [u8; 16]) -> bool {
        self.file == file
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    Accepted,
    Rejected,
    Cancelled,
    Interrupted,
    Failed,
    Paused,
    Explained,
}

#[derive(Eq, PartialEq)]
pub struct Attempt {
    log: [u8; 16],
    number: u64,
    revision: u64,
    outcome: Outcome,
}

impl Attempt {
    pub(crate) fn new((log, number): ([u8; 16], u64), revision: u64, outcome: Outcome) -> Self {
        Self {
            log,
            number,
            revision,
            outcome,
        }
    }

    pub fn number(&self) -> u64 {
        self.number
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn outcome(&self) -> Outcome {
        self.outcome
    }
}

#[derive(Eq, PartialEq)]
pub struct Task {
    id: TaskId,
    title: String,
    goal: String,
    stage: Stage,
    blocker: Option<String>,
    checks: Vec<Check>,
    links: Vec<FileLink>,
    attempts: Vec<Attempt>,
}

impl Task {
    /// A previous attempt may have been saved while its retry was running.
    /// All other changes require a fresh scope decision.
    pub(crate) fn matches_run(&self, approved: &Task) -> bool {
        let Self {
            id,
            title,
            goal,
            stage,
            blocker,
            checks,
            links,
            attempts: _,
        } = self;
        *id == approved.id
            && *title == approved.title
            && *goal == approved.goal
            && *stage == approved.stage
            && *blocker == approved.blocker
            && *checks == approved.checks
            && *links == approved.links
    }

    pub fn id(&self) -> TaskId {
        self.id
    }
    pub fn title(&self) -> &str {
        &self.title
    }
    pub fn goal(&self) -> &str {
        &self.goal
    }
    pub fn stage(&self) -> Stage {
        self.stage
    }
    pub fn blocker(&self) -> Option<&str> {
        self.blocker.as_deref()
    }
    pub fn checks(&self) -> &[Check] {
        &self.checks
    }
    pub fn links(&self) -> &[FileLink] {
        &self.links
    }
    pub fn attempts(&self) -> &[Attempt] {
        &self.attempts
    }
}

/// Edit card content without replacing a task, swapping its identity or
/// bypassing the board's completion decision.
pub struct TaskEdit<'a>(&'a mut Task);

impl std::ops::Deref for TaskEdit<'_> {
    type Target = Task;
    fn deref(&self) -> &Task {
        self.0
    }
}

impl TaskEdit<'_> {
    pub fn rename(&mut self, title: &str) -> Result<(), PlanError> {
        validate_text(title, MAX_TITLE)?;
        self.0.title = title.to_owned();
        Ok(())
    }

    pub fn set_goal(&mut self, goal: &str) -> Result<(), PlanError> {
        validate_text(goal, MAX_TEXT)?;
        self.0.goal = goal.to_owned();
        Ok(())
    }

    pub fn set_blocker(&mut self, reason: Option<&str>) -> Result<(), PlanError> {
        if let Some(text) = reason {
            validate_text(text, MAX_TEXT)?;
        }
        self.0.blocker = reason.map(str::to_owned);
        Ok(())
    }

    pub fn add_check(&mut self, text: &str) -> Result<(), PlanError> {
        validate_text(text, MAX_TEXT)?;
        if self.0.checks.len() >= MAX_CHECKS {
            return Err(PlanError::Limit);
        }
        self.0.checks.push(Check {
            text: text.to_owned(),
            state: CheckState::Pending,
        });
        Ok(())
    }

    /// Verification applies only to the wording the developer reviewed.
    pub fn edit_check(&mut self, index: usize, text: &str) -> Result<(), PlanError> {
        validate_text(text, MAX_TEXT)?;
        let check = self
            .0
            .checks
            .get_mut(index)
            .ok_or(PlanError::InvalidCheck)?;
        if check.text != text {
            check.text = text.to_owned();
            check.state = CheckState::Pending;
        }
        Ok(())
    }

    pub fn remove_check(&mut self, index: usize) -> Result<(), PlanError> {
        if index >= self.0.checks.len() {
            return Err(PlanError::InvalidCheck);
        }
        self.0.checks.remove(index);
        Ok(())
    }

    pub fn set_check(&mut self, index: usize, state: CheckState) -> Result<(), PlanError> {
        if let CheckState::Unresolved(reason) = &state {
            validate_text(reason, MAX_TEXT)?;
        }
        self.0
            .checks
            .get_mut(index)
            .ok_or(PlanError::InvalidCheck)?
            .state = state;
        Ok(())
    }

    pub fn unlink(&mut self, index: usize) -> Result<(), PlanError> {
        if index >= self.0.links.len() {
            return Err(PlanError::InvalidLink);
        }
        self.0.links.remove(index);
        Ok(())
    }

    pub(crate) fn link(
        &mut self,
        path: &Path,
        file: [u8; 16],
        revision: u64,
        span: Range<usize>,
    ) -> Result<(), PlanError> {
        validate_path(path)?;
        if span.start > span.end || span.end > MAX_SPAN {
            return Err(PlanError::InvalidLink);
        }
        if self.0.links.len() >= MAX_LINKS {
            return Err(PlanError::Limit);
        }
        let link = FileLink {
            path: path.to_owned(),
            file,
            revision,
            span,
        };
        if self.0.links.contains(&link) {
            return Err(PlanError::InvalidLink);
        }
        self.0.links.push(link);
        Ok(())
    }
}

pub struct Plan {
    pub(crate) origin: PlanOrigin,
    pub(crate) tasks: Vec<Task>,
    pub(crate) order: Vec<TaskId>,
    pub(crate) map: MindMap,
    pub(crate) annotations: Vec<ServiceAnnotation>,
    pub(crate) service_links: Vec<ServiceLink>,
    pub(crate) board_epoch: Arc<()>,
}

impl Plan {
    pub fn tasks(&self) -> &[Task] {
        &self.tasks
    }
    pub fn needs_migration(&self) -> bool {
        self.origin.version < codec::CURRENT
    }
    pub fn has_interrupted_write(&self) -> bool {
        self.origin.interrupted
    }
    pub fn generation(&self) -> u64 {
        self.origin.generation
    }

    pub(crate) fn editable(&self) -> Result<(), PlanError> {
        if self.needs_migration() {
            Err(PlanError::MigrationRequired)
        } else if self.has_interrupted_write() {
            Err(PlanError::RecoveryRequired)
        } else {
            Ok(())
        }
    }

    pub fn task(&self, id: TaskId) -> Result<&Task, PlanError> {
        self.tasks
            .iter()
            .find(|task| task.id == id)
            .ok_or(PlanError::UnknownTask)
    }

    pub fn task_mut(&mut self, id: TaskId) -> Result<TaskEdit<'_>, PlanError> {
        self.editable()?;
        let task = self
            .tasks
            .iter_mut()
            .find(|task| task.id == id)
            .ok_or(PlanError::UnknownTask)?;
        self.board_epoch = Arc::new(());
        Ok(TaskEdit(task))
    }

    /// IDs use insertion order. Moving a card must never reorder this list.
    pub fn create(&mut self, title: &str, goal: &str) -> Result<TaskId, PlanError> {
        self.insert_task(title, goal, false)
    }

    fn insert_task(
        &mut self,
        title: &str,
        goal: &str,
        converting: bool,
    ) -> Result<TaskId, PlanError> {
        self.editable()?;
        validate_text(title, MAX_TITLE)?;
        validate_text(goal, MAX_TEXT)?;
        if self.tasks.len() >= MAX_TASKS {
            return Err(PlanError::Limit);
        }
        let id = TaskId {
            store: self.origin.store,
            number: self.tasks.len() as u64 + 1,
            creation: next_creation()?,
        };
        let row = self.column(Stage::Backlog).len();
        self.tasks.push(Task {
            id,
            title: title.to_owned(),
            goal: goal.to_owned(),
            stage: Stage::Backlog,
            blocker: None,
            checks: Vec::new(),
            links: Vec::new(),
            attempts: Vec::new(),
        });
        // A converted note moves into the smaller task budget. Refuse before
        // changing its contents, board order or any outstanding selection.
        if converting && let Err(error) = codec::encode_tasks(&self.tasks) {
            self.tasks.pop();
            return Err(error);
        }
        self.order.insert(row, id);
        self.cancel_board_action();
        Ok(id)
    }

    pub(crate) fn fresh_attempt(&self, log: [u8; 16], number: u64) -> bool {
        self.tasks
            .iter()
            .flat_map(|t| &t.attempts)
            .all(|a| a.log != log || a.number < number)
    }

    pub(crate) fn recorded(&self, key: ([u8; 16], u64)) -> Option<(TaskId, &Attempt)> {
        self.tasks.iter().find_map(|task| {
            task.attempts
                .iter()
                .find(|a| (a.log, a.number) == key)
                .map(|a| (task.id, a))
        })
    }

    /// The count already occupies two bytes. Each additional attempt encodes
    /// the log identity, number, input revision and one outcome tag.
    pub(crate) fn reserve_history(&self, ids: &[TaskId]) -> Result<(), PlanError> {
        const ATTEMPT_BYTES: usize = 16 + 8 + 8 + 1;
        if ids.is_empty() {
            return Ok(());
        }
        let mut counts = [0; MAX_TASKS];
        for &id in ids {
            let task = self.task(id).map_err(|_| PlanError::Stale)?;
            let count = &mut counts[id.number as usize - 1];
            *count += 1;
            if task.attempts.len() + *count > MAX_ATTEMPTS {
                return Err(PlanError::Limit);
            }
        }
        if ids.len() > (MAX_PAYLOAD - codec::encode_tasks(&self.tasks)?.len()) / ATTEMPT_BYTES {
            return Err(PlanError::Limit);
        }
        Ok(())
    }

    pub(crate) fn record(&mut self, id: TaskId, attempt: Attempt) -> Result<(), PlanError> {
        if self.recorded((attempt.log, attempt.number)).is_some() {
            return Err(PlanError::DuplicateAttempt);
        }
        if self
            .task(id)?
            .attempts
            .iter()
            .any(|a| a.log == attempt.log && a.number > attempt.number)
        {
            return Err(PlanError::Stale);
        }
        let task = self.task_mut(id)?.0;
        if task.attempts.len() >= MAX_ATTEMPTS {
            return Err(PlanError::Limit);
        }
        task.attempts.push(attempt);
        Ok(())
    }

    /// Stage new outcomes for this publication only. A failed publication
    /// leaves the caller's edits, prior history and outstanding focus intact.
    pub(crate) fn publish_with_attempts(
        &mut self,
        additions: Vec<(TaskId, Attempt)>,
        publish: impl FnOnce(&mut Plan) -> Result<(), PlanError>,
    ) -> Result<(), PlanError> {
        if additions.is_empty() {
            return publish(self);
        }
        let lengths: Vec<_> = self.tasks.iter().map(|task| task.attempts.len()).collect();
        let epoch = self.board_epoch.clone();
        let result = additions
            .into_iter()
            .try_for_each(|(id, attempt)| self.record(id, attempt))
            .and_then(|()| publish(self));
        if result.is_err() {
            for (task, len) in self.tasks.iter_mut().zip(lengths) {
                task.attempts.truncate(len);
            }
            self.board_epoch = epoch;
        }
        result
    }
}
