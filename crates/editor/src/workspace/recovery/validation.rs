//! Test-only handoff. The helper sees a single pair of banks and no editor
//! text. The session holds the original handles and exclusive journal lock.
use super::{DocumentId, FileBuffer, FileError, InvalidJournal, RecoveryJournal, Slot};
use crate::workspace::FileId;
use std::path::PathBuf;
use std::sync::Arc;

struct Binding {
    index: usize,
    token: Arc<()>,
    document: DocumentId,
    revision: u64,
    disk: FileId,
    path: PathBuf,
}

pub(in crate::workspace) struct Reader {
    pair: Slot,
    binding: Binding,
}

pub(in crate::workspace) struct Validated {
    binding: Binding,
    target: usize,
    generation: u64,
}

impl RecoveryJournal {
    pub(in crate::workspace) fn reader(&mut self, file: &FileBuffer) -> Result<Reader, FileError> {
        if !file.document().is_dirty() {
            return Err(FileError::CleanDocument);
        }
        self.check_binding()?;
        let document = file.document().id();
        let index = self.owned_slot(document).ok_or(InvalidJournal)?;
        let slot = &self.slots[index];
        // Duplicates share offsets. Only the helper accesses these files
        // until it has joined and dropped both handles.
        let [a, b] = &slot.banks;
        Ok(Reader {
            pair: Slot {
                banks: [a.try_clone()?, b.try_clone()?],
                owner: slot.owner,
                token: slot.token.clone(),
            },
            binding: Binding {
                index,
                token: slot.token.clone(),
                document,
                revision: file.document().revision(),
                disk: file.file_id(),
                path: file.path().to_owned(),
            },
        })
    }
}

impl Reader {
    pub(in crate::workspace) fn validate(mut self) -> Result<Validated, FileError> {
        let (target, generation) = self.pair.next_write()?;
        Ok(Validated {
            binding: self.binding,
            target,
            generation,
        })
    }
}

impl Validated {
    pub(in crate::workspace) fn publish(
        self,
        journal: &mut RecoveryJournal,
        file: &FileBuffer,
    ) -> Result<usize, FileError> {
        let b = self.binding;
        if file.document().id() != b.document
            || file.document().revision() != b.revision
            || !file.document().is_dirty()
            || file.file_id() != b.disk
            || file.path().as_os_str() != b.path.as_os_str()
            || journal.owned_slot(b.document) != Some(b.index)
            || !Arc::ptr_eq(&journal.slots[b.index].token, &b.token)
        {
            return Err(InvalidJournal);
        }
        journal.check_binding()?;
        journal.publish_checkpoint(
            file,
            file.document().text(),
            b.index,
            self.target,
            self.generation,
        )
    }
}
