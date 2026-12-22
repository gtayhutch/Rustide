//! Explicit, synchronous operations on ordinary local files in trusted directories.
//! Run I/O off the UI thread. A staged save never authorizes its own publication.
//! No operation starts a tool, follows a final symlink or guesses an encoding.

mod explorer;
mod identity;
#[cfg(test)]
mod performance;
mod recovery;
mod session;
mod storage;

pub use explorer::{Entry, EntryKind, Explorer, Location, MAX_DIRECTORY_ENTRIES, MAX_SCAN_ENTRIES};
use identity::Anchor;
pub use identity::FileId;
pub use recovery::attempts::{InterruptedPhase, InterruptedReview};
pub use recovery::outcomes::RecoveredOutcome;
pub(crate) use recovery::plans::PlanOrigin;
pub use recovery::{RECOVERY_SLOTS, Recovery, RecoveryJournal};
pub use session::controls;
pub use session::diagram;
pub use session::review::{
    DiffKind, DiffLine, DiffRow, ResponseOptions, ResponsePrompt, ResponseStep, ResponseTurn,
    ReviewDiff, ReviewError, ReviewId, ReviewPanel,
};
pub use session::search::{
    MAX_SEARCH_BYTES, MAX_SEARCH_FILES, MAX_SEARCH_HITS, SearchHit, SearchLimit, SearchPage,
    SearchResults, SearchSource, SearchTicket,
};
pub use session::{
    CardContext, CardReview, CardRunOptions, CardRunPrompt, CheckpointState, CloseChoice,
    CloseRequest, Command, CommandResult, ComparisonRequest, ComparisonResult, FindAction,
    FindCompletion, FindTask, RecoveryWorker, Session, Tab, TabClose, ViewState,
};

use crate::{Document, Edit, EditError, Snapshot};
use std::fmt;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use storage::{DiskFile, Staged};

/// Limit for one local text file, including the UTF-8 BOM if present.
pub const MAX_FILE_BYTES: usize = 16 * 1024 * 1024;

/// Trusted platform checks for a local session. Implement these in the host,
/// never with a plug-in, project command or project-supplied recovery path.
/// Reject unknown results. Keep the selected directories stable while in use.
pub trait FileHost: Send + Sync + 'static {
    /// Provision or verify ownership, permissions and layout before each start.
    fn private_home(&self) -> Result<PathBuf, FileError>;

    /// Check metadata outside Rust's portable file APIs, including ACLs and
    /// additional streams or attributes. Called only for explicit replacement,
    /// both before staging and at commit. Never modify the selected file.
    fn check_replacement(&self, path: &Path) -> Result<(), FileError>;
}

/// Three versions for comparison. Disk bytes can include unsupported encodings.
pub struct Conflict {
    /// Last opened or successfully written version.
    pub base: Snapshot,
    /// Live editor contents when the conflict was detected.
    pub local: Snapshot,
    /// Current disk bytes, or `None` if the file disappeared.
    pub disk: Option<Vec<u8>>,
    /// Observed disk identity, including equal-content replacements.
    pub disk_id: Option<FileId>,
}

impl fmt::Debug for Conflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Conflict")
            .field("deleted", &self.disk.is_none())
            .finish_non_exhaustive()
    }
}

/// A failure leaves the in-memory text and undo history available for recovery.
#[derive(Debug)]
pub enum FileError {
    /// The session rejected an edit before changing the buffer.
    Edit(EditError),
    /// A find could not start or the supplied search input was invalid.
    Find(crate::FindError),
    /// The selected file cannot be represented as a relative analysis source.
    ComposePath(crate::compose::InvalidPath),
    /// The requested operation failed before publication.
    Io(io::Error),
    /// The path is outside the supported set of ordinary local files.
    NotRegular,
    /// Input is invalid UTF-8 or contains NUL bytes.
    UnsupportedText,
    /// The file or proposed output exceeds [`MAX_FILE_BYTES`].
    TooLarge,
    /// The original is read-only.
    ReadOnly,
    /// The original bytes have changed or the file was removed.
    Conflict(Conflict),
    /// Save As requires a new name.
    DestinationExists,
    /// A different buffer, path or save generation is now active.
    StaleSave,
    /// The temporary file no longer holds the prepared bytes.
    ChangedTemporaryFile,
    /// The requested path is outside the open root or traverses a link.
    OutsideWorkspace,
    /// A bounded listing or rename search would be incomplete.
    ScanLimit,
    /// The system did not provide a usable file identity.
    IdentityUnavailable,
    /// Replacing one name would detach it from other links.
    MultipleLinks,
    /// A proposed rename no longer uniquely identifies this file.
    UnconfirmedRename,
    /// The current metadata cannot be preserved by this save strategy.
    UnsupportedMetadata,
    /// All journal slots are occupied by other documents.
    JournalFull,
    /// Interrupted attempts cannot be evicted to start another review.
    ReviewLogFull,
    /// The private journal or a record cannot be validated.
    InvalidJournal,
    /// This preview has expired or belongs to another journal.
    StaleRecovery,
    /// Only dirty documents can be checkpointed.
    CleanDocument,
    /// The selected file no longer matches the checkpoint's saved version.
    RecoveryMismatch,
    /// A private recovery home must be separate from the workspace.
    InvalidRecoveryHome,
    /// The worker's bounded request queue is full. Retain the input and retry.
    QueueFull,
    /// The recovery worker is no longer available.
    WorkerStopped,
    /// The session has a full set of open files.
    SessionFull,
    /// Another buffer in this session already owns the file.
    AlreadyOpen,
    /// The document is no longer open in this session.
    NotOpen,
    /// The close decision no longer matches the reviewed document.
    StaleClose,
    /// A view command no longer describes the active tab and selection.
    StaleView,
    /// A workspace search was cancelled, superseded or its inputs changed.
    StaleSearch,
    /// Explicit close decisions are still required before shutdown.
    FilesOpen,
    /// Closed reviews still have unpublished outcomes in the workspace.
    UnsavedAttempts,
}

impl From<io::Error> for FileError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Io(error) => return write!(f, "File operation failed ({})", error.kind()),
            Self::Edit(error) => return error.fmt(f),
            Self::Find(error) => return error.fmt(f),
            Self::NotRegular => "Choose an ordinary local file without links.",
            Self::UnsupportedText => "Only UTF-8 text without NUL bytes is supported.",
            Self::TooLarge => "The file exceeds the 16 MiB editing limit.",
            Self::JournalFull => "Review and discard a recovery before adding another document.",
            Self::ReviewLogFull => "Acknowledge an interrupted review before starting another.",
            Self::InvalidRecoveryHome => "Choose a verified private directory outside the project.",
            Self::QueueFull => "The workspace queue is full. Keep the request and retry.",
            Self::WorkerStopped => "The workspace worker is unavailable.",
            Self::SessionFull => "Close a file before opening another in this session.",
            Self::AlreadyOpen => "This file is already open.",
            Self::NotOpen => "This document is no longer open.",
            Self::StaleClose => "The file changed. Review it again before closing.",
            Self::StaleView => "The active tab or its view changed. Refresh before editing.",
            Self::StaleSearch => "This workspace search is no longer current.",
            Self::FilesOpen => "Decide how to close each file before stopping.",
            Self::UnsavedAttempts => "Save or discard pending card outcomes before stopping.",
            Self::InvalidJournal => {
                "The recovery data is invalid or unsupported. Keep the originals."
            }
            Self::StaleRecovery => "This recovery changed. Review the current checkpoint.",
            Self::CleanDocument => "Only unsaved changes need a checkpoint.",
            Self::RecoveryMismatch => {
                "The selected file differs from the saved copy. Recover to a new file."
            }
            Self::ReadOnly => "This file is read-only. Save a copy under a new name.",
            Self::OutsideWorkspace => {
                "Choose a relative path inside the open folder without links."
            }
            Self::ComposePath(error) => return error.fmt(f),
            Self::ScanLimit => "The folder search reached its limit. Choose a smaller folder.",
            Self::IdentityUnavailable => "A stable file identity is unavailable here.",
            Self::MultipleLinks => "This file has hard links. Save a copy under a new name.",
            Self::UnconfirmedRename => "The move is no longer unique. Refresh the folder.",
            Self::UnsupportedMetadata => {
                "The file metadata cannot be preserved. Save a copy under a new name."
            }
            Self::Conflict(c) if c.disk.is_none() => "The file was deleted. Save as a new file.",
            Self::Conflict(_) => "The file changed on disk. Compare versions or save a copy.",
            Self::DestinationExists => "Choose an unused file name for Save As.",
            Self::StaleSave => "This save no longer matches the open file. Prepare a new save.",
            Self::ChangedTemporaryFile => "The staged file changed. Prepare a new save.",
        })
    }
}

impl std::error::Error for FileError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Edit(error) => Some(error),
            Self::Find(error) => Some(error),
            _ => None,
        }
    }
}

fn validate(text: &str) -> Result<(), FileError> {
    if text.len() > MAX_FILE_BYTES {
        return Err(FileError::TooLarge);
    }
    if text.as_bytes().contains(&0) {
        return Err(FileError::UnsupportedText);
    }
    Ok(())
}

/// One explicit file binding. Editing is independent of save and never writes.
pub struct FileBuffer {
    path: PathBuf,
    anchor: Anchor,
    workspace: Option<Explorer>,
    document: Document,
}

impl FileBuffer {
    /// Open existing UTF-8 text exactly as stored, including all line endings.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, FileError> {
        Self::open_with(path.as_ref(), DiskFile::read)
    }

    fn open_with(
        path: &Path,
        read: impl FnOnce(&Path) -> Result<DiskFile, FileError>,
    ) -> Result<Self, FileError> {
        let path = storage::file_path(path)?;
        let disk = read(&path)?;
        let text = std::str::from_utf8(&disk.bytes).map_err(|_| FileError::UnsupportedText)?;
        validate(text)?;
        Ok(Self {
            anchor: disk.anchor(&path)?,
            workspace: None,
            path,
            document: Document::new(text),
        })
    }

    /// Absolute path bound at open or the most recent successful Save As.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The disk object bound at open or after the last successful publication.
    pub fn file_id(&self) -> FileId {
        self.anchor.id
    }

    /// Inspect the document without allowing callers to change the saved marker.
    pub fn document(&self) -> &Document {
        &self.document
    }

    /// Apply a checked edit group against the indicated snapshot.
    pub fn apply(&mut self, base: &Snapshot, edits: &[Edit<'_>]) -> Result<(), EditError> {
        self.document.apply(base, edits)
    }

    /// Edit one UTF-8 byte range in the current buffer.
    pub fn replace(&mut self, range: Range<usize>, text: &str) -> Result<(), EditError> {
        self.document.replace(range, text)
    }

    /// Undo one group without touching disk.
    pub fn undo(&mut self) -> Result<bool, EditError> {
        self.document.undo()
    }

    /// Redo one group without touching disk.
    pub fn redo(&mut self) -> Result<bool, EditError> {
        self.document.redo()
    }

    fn compare(&self, observed: Result<DiskFile, FileError>) -> Result<DiskFile, FileError> {
        let (disk, disk_id) = match observed {
            Ok(file) => {
                file.observe_links(&self.anchor);
                if file.id == self.file_id() && file.bytes == self.document.saved.text().as_bytes()
                {
                    #[cfg(test)]
                    recovery::probe::stage(recovery::probe::Stage::Compared);
                    return Ok(file);
                }
                (Some(file.bytes), Some(file.id))
            }
            Err(FileError::Io(e)) if e.kind() == io::ErrorKind::NotFound => (None, None),
            Err(e) => return Err(e),
        };
        Err(FileError::Conflict(Conflict {
            base: self.document.saved.clone(),
            local: self.document.snapshot(),
            disk,
            disk_id,
        }))
    }

    fn check_workspace(&self, path: &Path) -> Result<(), FileError> {
        if let Some(workspace) = &self.workspace {
            workspace.validate_path(path)?;
        }
        Ok(())
    }

    fn check_host(&self) -> Result<(), FileError> {
        if let Some(workspace) = &self.workspace
            && let Some(host) = &workspace.host
        {
            workspace.validate_path(&self.path)?;
            host.check_replacement(&self.path)?;
        }
        Ok(())
    }

    /// Check for external changes, even if the editor has no pending edits.
    pub fn check_disk(&self) -> Result<(), FileError> {
        self.check_disk_with(DiskFile::read)
    }

    fn check_disk_with(
        &self,
        read: impl FnOnce(&Path) -> Result<DiskFile, FileError>,
    ) -> Result<(), FileError> {
        self.check_workspace(&self.path)?;
        self.compare(read(&self.path)).map(drop)
    }

    /// Write and sync the current snapshot to an exclusively created sibling.
    /// For standalone files the caller must first verify replacement eligibility,
    /// including ACLs and streams. Hosted sessions perform that check here.
    /// The original remains untouched until [`PendingSave::commit`].
    pub fn prepare_save(&self) -> Result<PendingSave, FileError> {
        self.check_workspace(&self.path)?;
        let written = self.document.snapshot();
        validate(written.text())?;
        let metadata = self
            .compare(DiskFile::read(&self.path))?
            .check_replacement(self)?;
        self.check_host()?;
        self.check_workspace(&self.path)?;
        let staged = Staged::write(&self.path, written.text())?;
        Ok(PendingSave {
            metadata,
            path: self.path.clone(),
            id: self.file_id(),
            base: self.document.saved.clone(),
            written,
            staged,
        })
    }

    /// Save the current revision after checking the on-disk baseline.
    pub fn save(&mut self) -> Result<(), FileError> {
        if !self.document.is_dirty() {
            self.check_disk()?;
            self.document.end_typing();
            return Ok(());
        }
        self.prepare_save()?.commit(self)
    }

    /// Publish to an unused name without overwriting any existing destination.
    /// Only success rebinds this document. The original path is never written.
    /// For a workspace buffer, choose a destination inside its pinned root.
    pub fn save_as(&mut self, path: impl AsRef<Path>) -> Result<(), FileError> {
        let path = storage::file_path(path.as_ref())?;
        self.check_workspace(&path)?;
        let written = self.document.snapshot();
        validate(written.text())?;
        self.anchor = Staged::write(&path, written.text())?.publish_new(
            &path,
            written.text(),
            self.workspace.as_ref(),
        )?;
        self.path = path;
        self.document.set_saved(written);
        Ok(())
    }
}

/// A prepared snapshot bound to its document and last saved revision.
/// Drop to cancel. Removal of the temporary name is best effort.
#[must_use = "commit this save or drop it to cancel"]
pub struct PendingSave {
    metadata: std::fs::Metadata,
    path: PathBuf,
    id: FileId,
    base: Snapshot,
    written: Snapshot,
    staged: Staged,
}

impl PendingSave {
    /// Recheck the baseline and supported metadata after staging. Later edits
    /// remain in the editor. Keep the directory stable through publication.
    pub fn commit(self, file: &mut FileBuffer) -> Result<(), FileError> {
        if file.document.id() != self.base.id()
            || file.file_id() != self.id
            || file.path != self.path
            || file.document.saved.revision() != self.base.revision()
        {
            return Err(FileError::StaleSave);
        }
        file.check_workspace(&self.path)?;
        self.staged.verify(self.written.text())?;
        let disk = file.compare(DiskFile::for_replacement(&self.path))?;
        file.check_host()?;
        file.anchor = match self
            .staged
            .replace(file, &disk, self.written.text(), &self.metadata)
        {
            Err(FileError::StaleSave) => {
                // Surface a late external edit through the normal comparison
                // workflow. Even if the bytes changed back, require a retry.
                drop(disk);
                file.check_disk()?;
                return Err(FileError::StaleSave);
            }
            result => result?,
        };
        // All fallible checks precede publication. Identity and save order
        // were checked above, and we have exclusive access to this binding.
        file.document.set_saved(self.written);
        Ok(())
    }
}
