//! Opt-in, serialized work on one trusted local workspace.
//! Only the host submits operations. Opening a folder never starts this service.

mod card_history;
mod card_run;
mod commands;
mod comparison;
pub mod controls;
pub mod diagram;
mod home;
mod planning;
pub mod review;
pub(super) mod search;
mod strip;
mod tabs;
mod typing;
mod worker;

use super::{
    Explorer, FileBuffer, FileError, PendingSave, RECOVERY_SLOTS, Recovery, RecoveryJournal,
};
use crate::{Direction, DocumentId, Edit, EditError, Snapshot};
pub use card_history::CardReview;
pub use card_run::{CardContext, CardRunOptions, CardRunPrompt};
pub use commands::{Command, CommandResult, FindAction, FindCompletion, FindTask};
pub use comparison::{ComparisonRequest, ComparisonResult};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
pub use tabs::{Tab, TabClose, ViewState};
pub use worker::RecoveryWorker;

const IDLE: Duration = Duration::from_secs(1);
const MAX_DELAY: Duration = Duration::from_secs(5);

/// Last observed protection of the *live* revision. Keep Recovery rechecks
/// the draft before close. Clean files can still have older checkpoints
/// awaiting an explicit close or discard decision.
#[derive(Debug)]
pub enum CheckpointState<'a> {
    Clean,
    Pending,
    Protected,
    Failed(&'a FileError),
}

enum State {
    Clean,
    Pending { first: Instant, due: Instant },
    Protected,
    Failed(FileError),
}

impl State {
    fn edited(&mut self, dirty: bool, now: Instant) {
        if !dirty {
            *self = Self::Clean;
            return;
        }
        let first = match self {
            Self::Pending { first, .. } => *first,
            _ => now,
        };
        *self = Self::Pending {
            first,
            due: (now + IDLE).min(first + MAX_DELAY),
        };
    }

    fn due(&self) -> Option<Instant> {
        match self {
            Self::Pending { due, .. } => Some(*due),
            _ => None,
        }
    }
}

/// A decision applies only to the exact document and save binding reviewed.
pub struct CloseRequest {
    id: DocumentId,
    pub(crate) generation: Arc<()>,
    dirty: bool,
    has_recovery: bool,
}

impl CloseRequest {
    /// The original target, even if another tab now has focus.
    pub fn id(&self) -> DocumentId {
        self.id
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }
    pub fn has_recovery(&self) -> bool {
        self.has_recovery
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CloseChoice {
    /// Keep this buffer and its timer running.
    Cancel,
    /// Sync dirty text before closing. Keep any existing recovery for review.
    KeepRecovery,
    /// Perform a conflict-checked save, then retire this buffer's recovery.
    SaveAndDiscardRecovery,
    /// Drop local changes and this buffer's own recovery without writing the project.
    Discard,
}

struct OpenFile {
    file: FileBuffer,
    diagram: Option<diagram::Diagram>,
    comparison: Option<comparison::Slot>,
    review: Option<review::TabRun>,
    card: Option<card_run::Binding>,
    view: ViewState,
    query: Option<crate::FindQuery>,
    state: State,
    generation: Arc<()>,
}

impl OpenFile {
    // Retry and a verified clean save refresh command state without
    // replacing the file binding or changing the reviewed revision.
    fn refresh_checkpoint(&mut self) {
        self.comparison = None;
        self.generation = Arc::new(());
        self.state
            .edited(self.file.document().is_dirty(), Instant::now());
    }
}

/// State owned by one recovery worker. All mutations, including save
/// completions, pass through here so a queued timer never holds stale text.
pub struct Session {
    explorer: Explorer,
    journal: RecoveryJournal,
    open: Vec<OpenFile>,
    active: Option<DocumentId>,
    command_epoch: Arc<()>,
    review_focus: Option<controls::ReviewFocus>,
    review_cleanup_error: Option<FileError>,
    responses: review::Schedule,
    detached_reviews: Vec<CardReview>,
    pending_find: Option<Arc<()>>,
    search: Option<search::Worker>,
}

impl Session {
    fn new(project: &Path, verified_home: &Path) -> Result<Self, FileError> {
        let explorer = Explorer::open(project)?;
        let journal = home::open(&explorer, verified_home)?;
        Ok(Self {
            explorer,
            journal,
            open: Vec::new(),
            active: None,
            command_epoch: Arc::new(()),
            review_focus: None,
            review_cleanup_error: None,
            responses: review::Schedule::default(),
            detached_reviews: Vec::new(),
            pending_find: None,
            search: None,
        })
    }

    fn index(&self, id: DocumentId) -> Result<usize, FileError> {
        self.open
            .iter()
            .position(|f| f.file.document().id() == id)
            .ok_or(FileError::NotOpen)
    }

    fn check_available(&self, path: &Path, except: Option<DocumentId>) -> Result<(), FileError> {
        if self.open.iter().any(|f| {
            let bound = f.file.path();
            Some(f.file.document().id()) != except
                && (bound == path
                    || (cfg!(windows) && bound.as_os_str().eq_ignore_ascii_case(path.as_os_str())))
        }) {
            return Err(FileError::AlreadyOpen);
        }
        Ok(())
    }

    fn check_room(&self, path: &Path) -> Result<(), FileError> {
        self.check_available(path, None)?;
        if self.open.len() >= RECOVERY_SLOTS {
            return Err(FileError::SessionFull);
        }
        Ok(())
    }

    fn attach(&mut self, file: FileBuffer, state: State) -> DocumentId {
        self.invalidate_search();
        self.push_tab(file, state)
    }

    // Navigation may retain the current page only after verifying the file
    // against the exact bytes and identity that supplied its results.
    fn push_tab(&mut self, mut file: FileBuffer, state: State) -> DocumentId {
        // Keep the original root alive for disk opens and journal restores.
        file.workspace = Some(self.explorer.clone());
        let id = file.document().id();
        self.open.push(OpenFile {
            file,
            diagram: None,
            comparison: None,
            review: None,
            card: None,
            view: ViewState::default(),
            query: None,
            state,
            generation: Arc::new(()),
        });
        self.activate(Some(id));
        id
    }

    /// Explicitly choose disk contents. Detached checkpoints stay available.
    pub fn open_disk(&mut self, relative: impl AsRef<Path>) -> Result<DocumentId, FileError> {
        let path = self.explorer.resolve(relative.as_ref(), false)?;
        self.attach_disk(path)
    }

    fn attach_disk(&mut self, path: PathBuf) -> Result<DocumentId, FileError> {
        self.check_room(&path)?;
        let file = FileBuffer::open(path)?;
        if self.open.iter().any(|f| f.file.file_id() == file.file_id()) {
            return Err(FileError::AlreadyOpen);
        }
        Ok(self.attach(file, State::Clean))
    }

    /// Preview an individual slot without opening its recorded path.
    pub fn inspect(&mut self, index: usize) -> Result<Option<Recovery>, FileError> {
        self.journal.inspect(index)
    }

    fn detached(&self, preview: &Recovery) -> Result<(), FileError> {
        if self
            .journal
            .owner(preview)
            .is_some_and(|id| self.index(id).is_ok())
        {
            return Err(FileError::AlreadyOpen);
        }
        Ok(())
    }

    /// Explicitly forget a detached recovery. Open files require a close decision.
    pub fn discard(&mut self, preview: &Recovery) -> Result<(), FileError> {
        self.detached(preview)?;
        self.journal.discard(preview)
    }

    /// Choose the reviewed recovery instead of the selected file's disk text.
    /// The disk baseline is checked again. No write to the original occurs.
    pub fn restore(
        &mut self,
        preview: &Recovery,
        relative: impl AsRef<Path>,
    ) -> Result<DocumentId, FileError> {
        self.detached(preview)?;
        let path = self.explorer.resolve(relative.as_ref(), false)?;
        self.check_room(&path)?;
        if self
            .open
            .iter()
            .any(|f| preview.identifies(f.file.file_id()))
        {
            return Err(FileError::AlreadyOpen);
        }
        let file = self.journal.restore(preview, path)?;
        Ok(self.attach(file, State::Protected))
    }

    pub fn file(&self, id: DocumentId) -> Result<&FileBuffer, FileError> {
        Ok(&self.open[self.index(id)?].file)
    }

    pub fn status(&self, id: DocumentId) -> Result<CheckpointState<'_>, FileError> {
        Ok(match &self.open[self.index(id)?].state {
            State::Clean => CheckpointState::Clean,
            State::Pending { .. } => CheckpointState::Pending,
            State::Protected => CheckpointState::Protected,
            State::Failed(error) => CheckpointState::Failed(error),
        })
    }

    fn edit<T>(
        &mut self,
        id: DocumentId,
        direction: Direction,
        change: impl FnOnce(&mut FileBuffer) -> Result<T, EditError>,
    ) -> Result<T, FileError> {
        let i = self.index(id)?;
        let item = &mut self.open[i];
        let before = item.file.document().revision();
        let result = change(&mut item.file).map_err(FileError::Edit)?;
        if before != item.file.document().revision() {
            self.record_edit(i, direction);
        }
        Ok(result)
    }

    fn record_edit(&mut self, i: usize, direction: Direction) {
        let item = &mut self.open[i];
        item.view.remap(item.file.document(), direction);
        self.changed(i);
        self.invalidate_search();
    }

    /// Apply a versioned edit group. Rejected and no-op edits leave the timer alone.
    pub fn apply(&mut self, base: &Snapshot, edits: &[Edit<'_>]) -> Result<(), FileError> {
        self.edit(base.id(), Direction::Forward, |file| {
            file.apply(base, edits)
        })
    }

    pub fn replace(
        &mut self,
        id: DocumentId,
        range: Range<usize>,
        text: &str,
    ) -> Result<(), FileError> {
        self.edit(id, Direction::Forward, |file| file.replace(range, text))
    }

    pub fn undo(&mut self, id: DocumentId) -> Result<bool, FileError> {
        self.edit(id, Direction::Backward, FileBuffer::undo)
    }

    pub fn redo(&mut self, id: DocumentId) -> Result<bool, FileError> {
        self.edit(id, Direction::Forward, FileBuffer::redo)
    }

    /// Finish a previously prepared save. Newer edits retain their own deadline.
    pub fn commit(&mut self, id: DocumentId, save: PendingSave) -> Result<(), FileError> {
        let i = self.index(id)?;
        save.commit(&mut self.open[i].file)?;
        self.changed(i);
        self.invalidate_search();
        Ok(())
    }

    pub fn save(&mut self, id: DocumentId) -> Result<(), FileError> {
        let i = self.index(id)?;
        let item = &mut self.open[i];
        let original = item.file.file_id();
        item.file.save()?;
        if item.file.file_id() == original {
            item.refresh_checkpoint();
        } else {
            self.changed(i);
        }
        self.invalidate_search();
        Ok(())
    }

    pub fn save_as(&mut self, id: DocumentId, relative: impl AsRef<Path>) -> Result<(), FileError> {
        let i = self.index(id)?;
        let path = self.explorer.resolve(relative.as_ref(), false)?;
        self.check_available(&path, None)?;
        self.open[i].file.save_as(path)?;
        self.open[i].diagram = None;
        self.changed(i);
        self.invalidate_search();
        Ok(())
    }

    pub fn follow_rename(
        &mut self,
        id: DocumentId,
        relative: impl AsRef<Path>,
    ) -> Result<(), FileError> {
        let i = self.index(id)?;
        let relative = relative.as_ref();
        let path = self.explorer.resolve(relative, false)?;
        self.check_available(&path, Some(id))?;
        self.explorer
            .follow_rename(&mut self.open[i].file, relative)?;
        self.open[i].diagram = None;
        self.changed(i);
        self.invalidate_search();
        Ok(())
    }

    pub fn request_close(&self, id: DocumentId) -> Result<CloseRequest, FileError> {
        let item = &self.open[self.index(id)?];
        Ok(self.capture_close(item))
    }

    fn capture_close(&self, item: &OpenFile) -> CloseRequest {
        let id = item.file.document().id();
        CloseRequest {
            id,
            generation: item.generation.clone(),
            dirty: item.file.document().is_dirty(),
            has_recovery: self.journal.owned_slot(id).is_some(),
        }
    }

    fn protect_dirty(&mut self, i: usize) -> Result<(), FileError> {
        let item = &mut self.open[i];
        if item.file.document().is_dirty() {
            if !matches!(item.state, State::Protected) {
                self.journal.checkpoint(&item.file)?;
            }
            if let Err(error) = self.journal.verify_checkpoint(&item.file) {
                item.state = State::Failed(FileError::InvalidJournal);
                return Err(error);
            }
            item.state = State::Protected;
        }
        Ok(())
    }

    /// Returns false on cancellation. On any failure the live buffer stays open.
    /// A successful project save is still authoritative if journal cleanup fails.
    pub fn close(&mut self, request: CloseRequest, choice: CloseChoice) -> Result<bool, FileError> {
        let i = self.index(request.id)?;
        if choice == CloseChoice::Cancel {
            return Ok(false);
        }
        if !Arc::ptr_eq(&self.open[i].generation, &request.generation) {
            return Err(FileError::StaleClose);
        }
        if choice == CloseChoice::KeepRecovery {
            self.protect_dirty(i)?;
        } else {
            if choice == CloseChoice::SaveAndDiscardRecovery {
                self.save(request.id)?;
            }
            if let Some(slot) = self.journal.owned_slot(request.id)
                && let Some(preview) = self.journal.inspect(slot)?
            {
                self.journal.discard(&preview)?;
            }
        }
        self.cancel_for_close(i);
        self.detach_card_review(i);
        self.remove_tab(i);
        Ok(true)
    }

    /// Retry after a surfaced checkpoint failure, without changing project files.
    pub fn retry(&mut self, id: DocumentId) -> Result<(), FileError> {
        let i = self.index(id)?;
        if matches!(self.open[i].state, State::Failed(_)) {
            self.open[i].refresh_checkpoint();
        }
        Ok(())
    }

    fn next_checkpoint(&self) -> Option<(Instant, usize)> {
        self.open
            .iter()
            .enumerate()
            .filter_map(|(i, item)| item.state.due().map(|due| (due, i)))
            .min()
    }

    fn due(&self) -> Option<Instant> {
        self.next_checkpoint().map(|(due, _)| due)
    }

    fn service(&mut self, now: Instant) {
        // Give one queued host operation a chance between complete writes.
        // Re-evaluate live deadlines and text each time, in deadline order.
        if let Some((due, i)) = self.next_checkpoint()
            && due <= now
        {
            let item = &mut self.open[i];
            item.state = match self.journal.checkpoint(&item.file) {
                Ok(_) => State::Protected,
                Err(error) => State::Failed(error),
            };
        }
    }
}

#[test]
fn continuous_typing_has_a_deadline_and_clean_cancels() {
    let start = Instant::now();
    let mut state = State::Clean;
    for tick in 0..=49 {
        let now = start + Duration::from_millis(tick * 100);
        state.edited(true, now);
        assert_eq!(state.due(), Some((now + IDLE).min(start + MAX_DELAY)));
    }
    state.edited(false, start + MAX_DELAY);
    assert!(state.due().is_none());
}
