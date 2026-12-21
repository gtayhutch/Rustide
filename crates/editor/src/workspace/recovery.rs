//! Explicit checkpoints for a private, host-selected directory outside the project.
//! Each slot owns two files. Only the older generation is reused on checkpoint.
pub(super) mod attempts;
mod checkpoint;
pub(super) mod outcomes;
pub(super) mod plans;
#[cfg(test)]
pub(super) mod probe;
mod record;
#[cfg(test)]
mod validation;

use super::identity::{Anchor, Info};
use super::{FileBuffer, FileError, MAX_FILE_BYTES, Staged, storage, validate};
use crate::{DocumentId, EditError, Snapshot};
use FileError::InvalidJournal;
use record::Record;
use std::fs::{self, File};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Number of documents covered by one workspace journal. Never evict a slot.
pub const RECOVERY_SLOTS: usize = 4;
const EMPTY: &[u8] = b"vacant01";

/// A read-only preview. Its stored path is a label, never permission to read or write.
pub struct Recovery {
    slot: usize,
    token: Arc<()>,
    record: Record,
    damaged: bool,
}

impl Recovery {
    pub(super) fn identifies(&self, id: super::FileId) -> bool {
        self.record.id == id.encoded()
    }

    /// Path when the checkpoint was captured. Treat it as untrusted display data.
    pub fn original_path(&self) -> &Path {
        &self.record.path
    }

    /// Last saved bytes as understood by the interrupted editor.
    pub fn saved_text(&self) -> &str {
        &self.record.saved
    }

    /// Unsaved bytes to preview.
    pub fn text(&self) -> &str {
        &self.record.local
    }

    /// The other generation failed validation. This preview may be older.
    pub fn has_damage(&self) -> bool {
        self.damaged
    }

    /// Explicitly rescue the preview to an unused name, even if the source is gone.
    /// This leaves the checkpoint intact.
    pub fn save_as(&self, destination: impl AsRef<Path>) -> Result<(), FileError> {
        let path = storage::file_path(destination.as_ref())?;
        Staged::write(&path, self.text())?.publish_new(&path, self.text(), None)?;
        Ok(())
    }
}

/// One private, plaintext journal. Keep it on a trusted local volume.
/// The host chooses when to checkpoint dirty buffers, off the UI thread.
pub struct RecoveryJournal {
    root: PathBuf,
    directory: Anchor,
    // Only the session service verifies and selects the private parent.
    home: Option<(Anchor, super::FileId)>,
    attempts: Option<attempts::Log>,
    outcomes: Option<outcomes::Log>,
    // Detached planning snapshots expire on worker restart.
    plan_session: Arc<()>,
    last_plan_generation: u64,
    slots: Vec<Slot>,
    // Drop the exclusive lock last, after closing all payload handles.
    lock: JournalLock,
}

struct JournalLock {
    file: File,
}

#[cfg(unix)]
impl Drop for JournalLock {
    fn drop(&mut self) {
        // A concurrent child launch can retain a duplicate until exec.
        // Release our lock here. Closing the file remains the fallback.
        let _ = self.file.unlock();
    }
}

impl RecoveryJournal {
    pub(super) fn owned_slot(&self, id: DocumentId) -> Option<usize> {
        self.slots.iter().position(|slot| slot.owner == Some(id))
    }

    pub(super) fn owner(&self, preview: &Recovery) -> Option<DocumentId> {
        self.slots[preview.slot].owner
    }

    /// Create an entirely new store below a trusted, user-private parent.
    /// On Windows the new directory inherits its parent's ACL.
    pub fn create(directory: impl AsRef<Path>) -> Result<Self, FileError> {
        let root = storage::local_path(directory.as_ref())?;
        let builder = &mut fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&root)?;
        Self::load(&root, true)
    }

    /// Open an existing store without consulting any recorded project paths.
    pub fn open(directory: impl AsRef<Path>) -> Result<Self, FileError> {
        Self::load(&storage::local_path(directory.as_ref())?, false)
    }

    fn load(root: &Path, create: bool) -> Result<Self, FileError> {
        let meta = fs::symlink_metadata(root)?;
        check_private(&meta)?;
        if !meta.is_dir() {
            return Err(InvalidJournal);
        }
        let directory = Anchor::open(root)?;
        if directory.id != Info::at(root, &meta)?.id {
            return Err(InvalidJournal);
        }
        let lock = journal_file(&root.join("journal"), create)?;
        lock.try_lock().map_err(io::Error::from)?;
        let lock = JournalLock { file: lock };
        // Pin every pre-created file to the store. A missing or substituted
        // file must never become an output merely because its name matches.
        let mut slots = Vec::with_capacity(RECOVERY_SLOTS);
        for index in 0..RECOVERY_SLOTS {
            let bank = |suffix| -> Result<File, FileError> {
                let mut f = journal_file(&root.join(format!("{index}{suffix}")), create)?;
                if create {
                    write_synced(&mut f, EMPTY)?;
                }
                Ok(f)
            };
            slots.push(Slot {
                banks: [bank('a')?, bank('b')?],
                owner: None,
                token: Arc::new(()),
            });
        }
        let mut journal = Self {
            root: root.to_owned(),
            directory,
            home: None,
            attempts: None,
            outcomes: None,
            plan_session: Arc::new(()),
            last_plan_generation: 0,
            slots,
            lock,
        };
        if create {
            let header = journal.named_header()?;
            write_synced(&mut journal.lock.file, &header)?;
        }
        journal.check_binding()?;
        Ok(journal)
    }

    pub(super) fn bind_home(
        mut self,
        home: Anchor,
        project: super::FileId,
    ) -> Result<Self, FileError> {
        self.home = Some((home, project));
        self.check_binding()?;
        Ok(self)
    }

    // A held file can still be writable after its name has moved. Restart
    // requires the whole header and every named bank, even unused ones.
    fn check_binding(&mut self) -> Result<(), FileError> {
        let expected = self.named_header().map_err(|_| InvalidJournal)?;
        self.lock.file.rewind()?;
        let mut found = Vec::new();
        (&self.lock.file)
            .take(expected.len() as u64 + 1)
            .read_to_end(&mut found)?;
        if found != expected {
            return Err(InvalidJournal);
        }
        Ok(())
    }

    fn named_header(&self) -> Result<Vec<u8>, FileError> {
        storage::check_parents(&self.root)?;
        if let Some((home, _)) = &self.home {
            let path = self.root.parent().ok_or(InvalidJournal)?;
            let meta = fs::symlink_metadata(path)?;
            check_private(&meta)?;
            if !meta.is_dir() || Info::at(path, &meta)?.id != home.id {
                return Err(InvalidJournal);
            }
        }
        let meta = fs::symlink_metadata(&self.root)?;
        check_private(&meta)?;
        if !meta.is_dir() || Info::at(&self.root, &meta)?.id != self.directory.id {
            return Err(InvalidJournal);
        }
        let named = |name: &str, file: &File| named_id(&self.root.join(name), file);
        named("journal", &self.lock.file)?;
        let mut expected = b"Rustide-journal-01".to_vec();
        for (index, slot) in self.slots.iter().enumerate() {
            for (suffix, file) in ['a', 'b'].into_iter().zip(&slot.banks) {
                expected.extend_from_slice(&named(&format!("{index}{suffix}"), file)?.encoded());
            }
        }
        Ok(expected)
    }

    /// Re-read the exact draft before dropping the last live copy.
    pub(super) fn verify_checkpoint(&mut self, file: &FileBuffer) -> Result<(), FileError> {
        self.verify_text(file, file.document.text())
    }

    fn verify_text(&mut self, file: &FileBuffer, local: &str) -> Result<(), FileError> {
        let index = self.owned_slot(file.document.id()).ok_or(InvalidJournal)?;
        self.check_binding()?;
        // Compare while decoding. Avoid retaining both banks' text in
        // addition to the live document, staged edit and read buffer.
        let saved = file.document.saved.text();
        let (_, draft, _) = self.slots[index]
            .latest_with(|text| (text == saved, text == local))?
            .ok_or(InvalidJournal)?;
        if draft.id != file.file_id().encoded()
            || draft.path.as_os_str() != file.path().as_os_str()
            || !draft.saved.0
            || !draft.local.1
        {
            return Err(InvalidJournal);
        }
        self.check_binding()
    }

    /// Sync one dirty document to its current slot or a vacant slot. A new
    /// process cannot take over a previous document's slot by opening its path.
    pub fn checkpoint(&mut self, file: &FileBuffer) -> Result<usize, FileError> {
        self.checkpoint_text(file, file.document.text())
    }

    /// A confirmed edit must survive losing the process before the next
    /// timer. Leave any older recovery alone if the edit restores disk text.
    pub(super) fn protect_edit(
        &mut self,
        file: &FileBuffer,
        candidate: &Snapshot,
    ) -> Result<(), FileError> {
        if candidate.text() == file.document.saved.text() {
            return Ok(());
        }
        self.checkpoint_text(file, candidate.text())?;
        self.verify_text(file, candidate.text())
    }

    fn checkpoint_text(&mut self, file: &FileBuffer, local: &str) -> Result<usize, FileError> {
        if local == file.document.saved.text() {
            return Err(FileError::CleanDocument);
        }
        self.check_binding()?;
        let owner = file.document.id();
        let index = match self.owned_slot(owner) {
            Some(index) => index,
            None => {
                let mut vacant = None;
                for (i, s) in self.slots.iter_mut().enumerate() {
                    if s.owner.is_none() && s.vacant()? {
                        vacant = Some(i);
                        break;
                    }
                }
                vacant.ok_or(FileError::JournalFull)?
            }
        };
        let (target, generation) = self.slots[index].next_write()?;
        self.publish_checkpoint(file, local, index, target, generation)
    }

    fn publish_checkpoint(
        &mut self,
        file: &FileBuffer,
        local: &str,
        index: usize,
        target: usize,
        generation: u64,
    ) -> Result<usize, FileError> {
        let bytes = record::encode_text(file, local, generation)?;
        self.check_binding()?;
        let slot = &mut self.slots[index];
        // Even an I/O failure may have changed the inactive bank.
        slot.token = Arc::new(());
        slot.owner = Some(file.document.id());
        write_synced_with(&mut slot.banks[target], &bytes, checkpoint::write)?;
        self.check_binding()?;
        Ok(index)
    }

    /// Inspect one slot in `0..RECOVERY_SLOTS`. Every file must still belong
    /// to the store. Damaged records block only their own slot and never count
    /// as vacant.
    pub fn inspect(&mut self, index: usize) -> Result<Option<Recovery>, FileError> {
        self.check_binding()?;
        let slot = self.slots.get_mut(index).ok_or(InvalidJournal)?;
        Ok(slot.latest()?.map(|(_, record, damaged)| Recovery {
            slot: index,
            token: slot.token.clone(),
            record,
            damaged,
        }))
    }

    /// Explicitly open the selected original and restore unsaved text in memory.
    /// A new identity or different bytes require review and recovery to a copy.
    pub fn restore(
        &mut self,
        preview: &Recovery,
        selected: impl AsRef<Path>,
    ) -> Result<FileBuffer, FileError> {
        self.reviewed(preview)?;
        let path = storage::file_path(selected.as_ref())?;
        if path.as_os_str() != preview.original_path().as_os_str() {
            return Err(FileError::RecoveryMismatch);
        }
        let mut file = FileBuffer::open(path)?;
        if file.file_id().encoded() != preview.record.id
            || file.document.text() != preview.saved_text()
        {
            return Err(FileError::RecoveryMismatch);
        }
        // Exclude shared text from the history budget. Bytes can match part
        // of a code point at either end, so trim only complete characters.
        let doc = &mut file.document;
        let saved = doc.text();
        let local = preview.text();
        let prefix = saved
            .bytes()
            .zip(local.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        let start = saved.floor_char_boundary(prefix);
        let suffix = saved[start..]
            .bytes()
            .rev()
            .zip(local[start..].bytes().rev())
            .take_while(|(a, b)| a == b)
            .count();
        let end = saved.ceil_char_boundary(saved.len() - suffix);
        let new_end = local.len() - (saved.len() - end);
        match doc.replace(start..end, &local[start..new_end]) {
            Ok(()) => {}
            // Two valid files can differ by more than a single undo group.
            // The freshly opened document has no edits or history to lose.
            Err(EditError::UndoTooLarge) => {
                doc.current = Snapshot {
                    id: doc.id(),
                    revision: 1,
                    text: Arc::new(local.to_owned()),
                };
            }
            Err(_) => return Err(InvalidJournal),
        }
        self.finish_restore(preview, file)
    }

    fn finish_restore(
        &mut self,
        preview: &Recovery,
        file: FileBuffer,
    ) -> Result<FileBuffer, FileError> {
        // Preparing a large undo group can take time. Only mark the new
        // document protected while both halves of the comparison still hold.
        file.check_disk()?;
        let (slot, _) = self.reviewed(preview)?;
        slot.owner = Some(file.document.id());
        Ok(file)
    }

    /// Explicitly forget exactly the reviewed checkpoint. Clear the older
    /// bank first so interruption cannot resurrect an older edit.
    pub fn discard(&mut self, preview: &Recovery) -> Result<(), FileError> {
        let (slot, i) = self.reviewed(preview)?;
        slot.token = Arc::new(());
        write_synced(&mut slot.banks[1 - i], EMPTY)?;
        self.finish_discard(preview, i)
    }

    fn finish_discard(&mut self, preview: &Recovery, i: usize) -> Result<(), FileError> {
        self.check_binding()?;
        // Syncing the older bank may take time. Do not erase different
        // bytes just because the names and file identities still match.
        let slot = &mut self.slots[preview.slot];
        if !matches!(read_bank(&mut slot.banks[1 - i])?, Bank::Empty)
            || !matches!(read_bank(&mut slot.banks[i])?, Bank::Valid(r) if r == preview.record)
        {
            return Err(FileError::StaleRecovery);
        }
        self.check_binding()?;
        write_synced(&mut self.slots[preview.slot].banks[i], EMPTY)?;
        self.check_binding()?;
        if !self.slots[preview.slot].vacant()? {
            return Err(FileError::StaleRecovery);
        }
        self.slots[preview.slot].owner = None;
        Ok(())
    }

    pub(super) fn check_preview(&mut self, preview: &Recovery) -> Result<(), FileError> {
        self.reviewed(preview).map(|_| ())
    }

    fn reviewed(&mut self, preview: &Recovery) -> Result<(&mut Slot, usize), FileError> {
        self.check_binding()?;
        let slot = &mut self.slots[preview.slot];
        if Arc::ptr_eq(&preview.token, &slot.token)
            && let Some((i, record, damaged)) = slot.latest()?
            && record == preview.record
            && damaged == preview.damaged
        {
            return Ok((slot, i));
        }
        Err(FileError::StaleRecovery)
    }
}

struct Slot {
    banks: [File; 2],
    owner: Option<DocumentId>,
    token: Arc<()>,
}

impl Slot {
    // Validate both records as for inspection. Only the generation and
    // bank number are needed here, so retain no copies of either text.
    fn next_write(&mut self) -> Result<(usize, u64), FileError> {
        Ok(match self.latest_with(|_| ())? {
            Some((i, previous, _)) => (
                1 - i,
                previous.generation.checked_add(1).ok_or(InvalidJournal)?,
            ),
            None => (0, 1),
        })
    }

    fn vacant(&mut self) -> Result<bool, FileError> {
        for f in &mut self.banks {
            if f.metadata()?.len() != EMPTY.len() as u64 || !matches!(read_bank(f)?, Bank::Empty) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn latest(&mut self) -> Result<Option<(usize, Record, bool)>, FileError> {
        self.latest_with(str::to_owned)
    }

    fn latest_with<T>(
        &mut self,
        retain: impl Fn(&str) -> T,
    ) -> Result<Option<(usize, Record<T>, bool)>, FileError> {
        use Bank::{Damaged, Empty, Valid};
        let [a, b] = &mut self.banks;
        let mut scratch = Vec::new();
        let a = read_bank_with(a, &mut scratch, &retain)?;
        let b = read_bank_with(b, &mut scratch, &retain)?;
        #[cfg(test)]
        probe::validated();
        match (a, b) {
            (Empty, Empty) => Ok(None),
            (Valid(a), Valid(b)) if a.generation > b.generation => Ok(Some((0, a, false))),
            (Valid(a), Valid(b)) if b.generation > a.generation => Ok(Some((1, b, false))),
            (Valid(r), Empty) => Ok(Some((0, r, false))),
            (Empty, Valid(r)) => Ok(Some((1, r, false))),
            (Valid(r), Damaged) => Ok(Some((0, r, true))),
            (Damaged, Valid(r)) => Ok(Some((1, r, true))),
            _ => Err(InvalidJournal),
        }
    }
}

enum Bank<T = String> {
    Empty,
    Damaged,
    Valid(Record<T>),
}

fn read_bank(file: &mut File) -> Result<Bank, FileError> {
    read_bank_with(file, &mut Vec::new(), str::to_owned)
}

// Reuse one bounded buffer across the pair. Avoid geometric growth and
// expose only the current length if the second bank is smaller.
fn prepare_read(data: &mut Vec<u8>, len: usize) {
    if data.is_empty() {
        *data = vec![0; len];
    } else {
        data.reserve_exact(len.saturating_sub(data.len()));
        data.resize(len, 0);
    }
}

fn read_bank_with<T>(
    file: &mut File,
    data: &mut Vec<u8>,
    retain: impl Fn(&str) -> T,
) -> Result<Bank<T>, FileError> {
    let len = file.metadata()?.len();
    if len > record::LIMIT as u64 {
        return Ok(Bank::Damaged);
    }
    file.rewind()?;
    prepare_read(data, len as usize);
    #[cfg(test)]
    probe::before_read();
    file.read_exact(data)?;
    if file.metadata()?.len() != len {
        return Err(InvalidJournal);
    }
    Ok(if data.as_slice() == EMPTY {
        Bank::Empty
    } else {
        record::decode(data, retain).map_or(Bank::Damaged, Bank::Valid)
    })
}

fn write_synced(file: &mut File, bytes: &[u8]) -> Result<(), FileError> {
    write_synced_with(file, bytes, |file, bytes, _| file.write_all(bytes))
}

fn write_synced_with(
    file: &mut File,
    bytes: &[u8],
    write: impl FnOnce(&mut File, &[u8], u64) -> io::Result<()>,
) -> Result<(), FileError> {
    let meta = file.metadata()?;
    check_private(&meta)?;
    if Info::of(file)?.links != 1 {
        return Err(InvalidJournal);
    }
    file.rewind()?;
    let length = bytes.len() as u64;
    #[cfg(test)]
    let (bytes, probe) = probe::begin_write(file, bytes)?;
    // A test probe may already have written a prefix at this point.
    let remaining = meta.len().saturating_sub(length - bytes.len() as u64);
    write(file, bytes, remaining)?;
    file.set_len(length)?;
    #[cfg(test)]
    probe::mark(probe::Checkpoint::Syncing);
    #[cfg(test)]
    if let Some(probe) = &probe {
        probe.before_sync();
    }
    file.sync_all()?;
    #[cfg(test)]
    probe::after_sync(file)?;
    #[cfg(test)]
    if let Some(probe) = probe {
        probe.synced();
    }
    Ok(())
}

pub(super) fn check_private(meta: &fs::Metadata) -> Result<(), FileError> {
    if storage::is_link(meta) {
        return Err(InvalidJournal);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Recovery must still be able to enumerate the store and reopen
        // every file for reading and writing after the held handles close.
        let mode = meta.permissions().mode();
        let required = if meta.is_dir() { 0o700 } else { 0o600 };
        if mode & 0o7777 != required {
            return Err(InvalidJournal);
        }
    }
    Ok(())
}

fn named_id(path: &Path, file: &File) -> Result<super::FileId, FileError> {
    let meta = fs::symlink_metadata(path)?;
    check_private(&meta)?;
    if !meta.is_file() || meta.permissions().readonly() {
        return Err(InvalidJournal);
    }
    let info = Info::at(path, &meta)?;
    if info.links != 1 || info.id != Info::of(file)?.id {
        return Err(InvalidJournal);
    }
    Ok(info.id)
}

fn journal_file(path: &Path, create: bool) -> Result<File, FileError> {
    if !create {
        let meta = fs::symlink_metadata(path)?;
        check_private(&meta)?;
        if !meta.is_file() {
            return Err(InvalidJournal);
        }
    }
    let mut options = File::options();
    options.read(true).write(true).create_new(create);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0).custom_flags(0x0020_0000);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let f = options.open(path)?;
    let meta = f.metadata()?;
    check_private(&meta)?;
    if !meta.is_file() || Info::of(&f)?.links != 1 {
        return Err(InvalidJournal);
    }
    Ok(f)
}

#[cfg(all(test, unix))]
#[test]
fn reopening_after_drop_does_not_wait_for_a_duplicated_descriptor() {
    let root = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("rustide-reopen-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let store = root.join("private");
    let journal = RecoveryJournal::create(&store).unwrap();
    // Model a descriptor briefly inherited by an unrelated child before exec.
    let inherited = journal.lock.file.try_clone().unwrap();
    assert!(
        matches!(RecoveryJournal::open(&store), Err(FileError::Io(e)) if e.kind() == io::ErrorKind::WouldBlock)
    );
    drop(journal);
    let reopened = RecoveryJournal::open(&store);
    drop(inherited);
    if reopened.is_ok() {
        assert!(RecoveryJournal::open(&store).is_err());
    }
    let result = reopened.map(drop);
    fs::remove_dir_all(root).unwrap();
    result.unwrap();
}

#[test]
fn a_checkpoint_rechecks_the_text_even_with_valid_checksums() {
    let root = std::env::temp_dir();
    #[cfg(unix)]
    let root = root.canonicalize().unwrap();
    let root = root.join(format!("rustide-bank-text-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let path = root.join("file");
    fs::write(&path, "base").unwrap();
    let mut file = FileBuffer::open(&path).unwrap();
    let mut journal = RecoveryJournal::create(root.join("private")).unwrap();
    file.replace(0..4, "one").unwrap();
    journal.checkpoint(&file).unwrap();
    file.replace(0..3, "second").unwrap();
    journal.checkpoint(&file).unwrap();
    let damaged = |file: &FileBuffer, offset: usize, byte: u8| {
        let mut data = record::encode(file, 99).unwrap();
        let end = data.len() - 4;
        data[end - offset] = byte;
        let sum = record::crc32(&data[..end]);
        data[end..].copy_from_slice(&sum.to_le_bytes());
        data
    };
    let bad_local = damaged(&file, 1, 0xff);
    write_synced(&mut journal.slots[0].banks[1], &bad_local).unwrap();
    // Recovery must ignore the higher generation with invalid UTF-8.
    // Make bank B shorter than A so the next scan also tests shrinking.
    file.replace(0..6, "3").unwrap();
    journal.checkpoint(&file).unwrap();
    let preview = journal.inspect(0).unwrap().unwrap();
    assert_eq!(preview.record.generation, 2);
    assert_eq!(preview.text(), "3");
    assert!(!preview.has_damage());

    let bad_saved = damaged(&file, file.document.text().len() + 1, 0);
    write_synced(&mut journal.slots[0].banks[0], &bad_saved).unwrap();
    write_synced(&mut journal.slots[0].banks[1], &bad_local).unwrap();
    assert!(matches!(journal.checkpoint(&file), Err(InvalidJournal)));
    for (bank, expected) in journal.slots[0]
        .banks
        .iter_mut()
        .zip([bad_saved, bad_local])
    {
        bank.rewind().unwrap();
        let mut bytes = Vec::new();
        bank.read_to_end(&mut bytes).unwrap();
        assert!(bytes == expected);
    }
    drop((file, journal));
    fs::remove_dir_all(root).unwrap();
}

// Repeat warm reads on the actual bank handles. Separate text ownership
// from decoding so the cost of retaining the two previews is visible.
#[cfg(test)]
fn profile_bank_reads(slot: &mut Slot, draft: &FileBuffer) {
    use std::time::{Duration, Instant};

    let [mut allocate, mut read, mut decode, mut copy] = [Duration::ZERO; 4];
    let mut data = Vec::new();
    for (file, generation) in slot.banks.iter_mut().zip([3, 2]) {
        let len = file.metadata().unwrap().len();
        assert!(len <= record::LIMIT as u64);
        file.rewind().unwrap();
        let start = Instant::now();
        prepare_read(&mut data, len as usize);
        allocate += start.elapsed();
        let start = Instant::now();
        file.read_exact(&mut data).unwrap();
        read += start.elapsed();
        assert_eq!(file.metadata().unwrap().len(), len);
        let start = Instant::now();
        let record = record::decode(&data, |text| text).unwrap();
        decode += start.elapsed();
        let start = Instant::now();
        let saved = std::hint::black_box(record.saved.to_owned());
        let local = std::hint::black_box(record.local.to_owned());
        copy += start.elapsed();
        assert_eq!(record.generation, generation);
        assert!(saved == record.saved && local == record.local);
        assert!(saved == draft.document.saved.text());
        if generation == 3 {
            assert!(local == draft.document.text());
        }
    }
    eprintln!(
        "prepare_us={} read_us={} decode_us={} copy_us={}",
        allocate.as_micros(),
        read.as_micros(),
        decode.as_micros(),
        copy.as_micros()
    );
}

// Time the real third checkpoint, then repeat its expensive stages separately
// on warm files. The stage samples overlap and are not a breakdown by sum.
#[test]
fn large_checkpoint_stages() {
    use std::time::Instant;

    let size = if cfg!(debug_assertions) {
        64 * 1024
    } else {
        MAX_FILE_BYTES
    };
    let root = std::env::temp_dir();
    #[cfg(unix)]
    let root = root.canonicalize().unwrap();
    let root = root.join(format!("rustide-stages-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let path = root.join("file");
    fs::write(&path, vec![b'x'; size]).unwrap();
    let mut file = FileBuffer::open(&path).unwrap();
    let store = root.join("private");
    let mut journal = RecoveryJournal::create(&store).unwrap();
    for mark in ["1", "2"] {
        file.replace(0..1, mark).unwrap();
        assert_eq!(journal.checkpoint(&file).unwrap(), 0);
    }
    file.replace(0..1, "3").unwrap();
    let start = Instant::now();
    assert_eq!(journal.checkpoint(&file).unwrap(), 0);
    let checkpoint = start.elapsed();

    let start = Instant::now();
    let slot = &mut journal.slots[0];
    let (bank, latest, damaged) = slot.latest_with(|_| ()).unwrap().unwrap();
    let validation = start.elapsed();
    assert_eq!((bank, latest.generation, damaged), (0, 3, false));
    profile_bank_reads(slot, &file);

    let start = Instant::now();
    let bytes = record::encode(&file, 3).unwrap();
    let encode = start.elapsed();
    let (body, sum) = bytes.split_last_chunk().unwrap();
    let start = Instant::now();
    let checksum = record::crc32(body);
    let crc = start.elapsed();
    assert_eq!(checksum, u32::from_le_bytes(*sum));
    // Time a full rewrite as a reference, including checks, truncation and sync.
    let start = Instant::now();
    write_synced(&mut slot.banks[bank], &bytes).unwrap();
    let write = start.elapsed();
    drop(bytes);
    drop(journal);
    let mut reopened = RecoveryJournal::open(&store).unwrap();
    let preview = reopened.inspect(0).unwrap().unwrap();
    assert!(!preview.has_damage());
    assert!(preview.saved_text() == file.document.saved.text());
    assert!(preview.text() == file.document.text());
    drop((file, reopened));
    fs::remove_dir_all(root).unwrap();
    eprintln!(
        "bytes={size} checkpoint_us={} validate_both_us={} encode_us={} crc_us={} write_sync_us={}",
        checkpoint.as_micros(),
        validation.as_micros(),
        encode.as_micros(),
        crc.as_micros(),
        write.as_micros()
    );
}

#[test]
fn restore_rechecks_the_disk_and_draft_before_claiming_the_slot() {
    let root = std::env::temp_dir();
    #[cfg(unix)]
    let root = root.canonicalize().unwrap();
    let root = root.join(format!("rustide-restore-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let path = root.join("draft");
    fs::write(&path, "base").unwrap();
    let prepared = || {
        let mut file = FileBuffer::open(&path).unwrap();
        file.replace(0..4, "mine").unwrap();
        file
    };
    let store = root.join("private");
    let mut journal = RecoveryJournal::create(&store).unwrap();
    let index = journal.checkpoint(&prepared()).unwrap();
    drop(journal);
    let mut journal = RecoveryJournal::open(&store).unwrap();
    let preview = journal.inspect(index).unwrap().unwrap();

    // Change the original after reading the baseline for the undo group.
    let file = prepared();
    fs::write(&path, "disk").unwrap();
    let disk = journal.finish_restore(&preview, file);
    let after_disk = journal.owner(&preview);
    fs::write(&path, "base").unwrap();

    // A same-size, valid replacement can also arrive in the same bank.
    let file = prepared();
    let mut other = prepared();
    other.replace(0..4, "next").unwrap();
    let (slot, i) = journal.reviewed(&preview).unwrap();
    write_synced(&mut slot.banks[i], &record::encode(&other, 1).unwrap()).unwrap();
    let draft = journal.finish_restore(&preview, file);
    let after_draft = journal.owner(&preview);
    let current = journal.inspect(index).unwrap().unwrap();
    drop((journal, other));
    fs::remove_dir_all(root).unwrap();
    assert!(matches!(disk, Err(FileError::Conflict(_))));
    assert!(matches!(draft, Err(FileError::StaleRecovery)));
    assert!(after_disk.is_none() && after_draft.is_none());
    assert_eq!(current.text(), "next");
}

#[test]
fn discard_preserves_a_changed_draft_after_clearing_the_older_bank() {
    let root = std::env::temp_dir();
    #[cfg(unix)]
    let root = root.canonicalize().unwrap();
    let root = root.join(format!("rustide-discard-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let path = root.join("draft");
    fs::write(&path, "base").unwrap();
    let mut file = FileBuffer::open(&path).unwrap();
    let mut journal = RecoveryJournal::create(root.join("private")).unwrap();
    file.replace(0..4, "mine").unwrap();
    let index = journal.checkpoint(&file).unwrap();
    let preview = journal.inspect(index).unwrap().unwrap();
    let (slot, i) = journal.reviewed(&preview).unwrap();
    write_synced(&mut slot.banks[1 - i], EMPTY).unwrap();
    // Simulate another complete write in the gap between the two syncs.
    file.replace(0..4, "next").unwrap();
    write_synced(&mut slot.banks[i], &record::encode(&file, 1).unwrap()).unwrap();
    let result = journal.finish_discard(&preview, i);
    let current = journal.inspect(index).unwrap();
    drop(journal);
    drop(file);
    fs::remove_dir_all(root).unwrap();
    assert!(matches!(result, Err(FileError::StaleRecovery)));
    assert_eq!(current.unwrap().text(), "next");
}
