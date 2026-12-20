//! Optional, fixed-size workspace metadata. Never deserialize a run, a
//! provider event, an approval, a path or an edit from the recovery store.
use super::{
    FileError, InvalidJournal, RECOVERY_SLOTS, RecoveryJournal, journal_file, named_id,
    record::crc32,
};
use crate::workspace::FileId;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::Arc;

const MAGIC: &[u8; 8] = b"RSTRUN01";
// Magic, project identity, log identity, sequence, four records and CRC.
const ENTRY: usize = 8 + 16 + 8 + 1;
const SIZE: usize = 48 + RECOVERY_SLOTS * ENTRY + 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InterruptedPhase {
    Running,
    Reviewing,
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct Entry {
    number: u64,
    file: [u8; 16],
    revision: u64,
    phase: InterruptedPhase,
}

/// An unfinished attempt with an unknown outcome. The phase is the last
/// recorded boundary. Acknowledgment only removes this notice.
pub struct InterruptedReview {
    entry: Entry,
    session: Arc<()>,
}

impl InterruptedReview {
    pub fn attempt_number(&self) -> u64 {
        self.entry.number
    }
    pub fn revision(&self) -> u64 {
        self.entry.revision
    }
    pub fn phase(&self) -> InterruptedPhase {
        self.entry.phase
    }
    /// Display hint only. A filesystem may reuse an identity after deletion.
    pub fn matches_file(&self, id: FileId) -> bool {
        self.entry.file == id.encoded()
    }
}

#[derive(Clone, Default, Eq, PartialEq)]
struct Record {
    sequence: u64,
    entries: Vec<Entry>,
}

impl Record {
    fn encode(&self, project: FileId, id: FileId) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(SIZE);
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&project.encoded());
        bytes.extend_from_slice(&id.encoded());
        bytes.extend_from_slice(&self.sequence.to_le_bytes());
        for entry in &self.entries {
            bytes.extend_from_slice(&entry.number.to_le_bytes());
            bytes.extend_from_slice(&entry.file);
            bytes.extend_from_slice(&entry.revision.to_le_bytes());
            bytes.push(match entry.phase {
                InterruptedPhase::Running => 1,
                InterruptedPhase::Reviewing => 2,
            });
        }
        bytes.resize(SIZE - 4, 0);
        bytes.extend_from_slice(&crc32(&bytes).to_le_bytes());
        bytes
    }

    fn decode(bytes: &[u8], project: FileId, id: FileId) -> Option<Self> {
        let (data, sum) = bytes.split_last_chunk::<4>()?;
        if bytes.len() != SIZE
            || crc32(data) != u32::from_le_bytes(*sum)
            || &data[..8] != MAGIC
            || data[8..24] != project.encoded()
            || data[24..40] != id.encoded()
        {
            return None;
        }
        let sequence = u64::from_le_bytes(data[40..48].try_into().ok()?);
        let mut entries = Vec::new();
        let mut last = 0;
        let (slots, []) = data[48..].as_chunks::<ENTRY>() else {
            return None;
        };
        for (index, chunk) in slots.iter().enumerate() {
            if *chunk == [0; ENTRY] {
                continue;
            }
            let number = u64::from_le_bytes(chunk[..8].try_into().ok()?);
            if index != entries.len() || number <= last || number > sequence {
                return None;
            }
            last = number;
            entries.push(Entry {
                number,
                file: chunk[8..24].try_into().ok()?,
                revision: u64::from_le_bytes(chunk[24..32].try_into().ok()?),
                phase: match chunk[32] {
                    1 => InterruptedPhase::Running,
                    2 => InterruptedPhase::Reviewing,
                    _ => return None,
                },
            });
        }
        Some(Self { sequence, entries })
    }
}

pub(super) struct Log {
    file: File,
    session: Arc<()>,
    observed: Option<Record>,
}

// Sync both copies before granting a new identity to a live attempt. A
// process exit between writes can leave one newer or torn copy. Always
// replace the damaged/older one first, preserving the last readable state.
fn read(file: &mut File, project: FileId, id: FileId) -> Result<(Record, usize), FileError> {
    if file.metadata()?.len() != (2 * SIZE) as u64 {
        return Err(InvalidJournal);
    }
    file.rewind()?;
    let mut bytes = [0; SIZE * 2];
    file.read_exact(&mut bytes)?;
    let a = Record::decode(&bytes[..SIZE], project, id);
    let b = Record::decode(&bytes[SIZE..], project, id);
    match (a, b) {
        (Some(a), Some(b)) if a == b => Ok((a, 0)),
        (Some(a), Some(b)) if a.sequence.checked_sub(b.sequence) == Some(1) => Ok((a, 1)),
        (Some(a), Some(b)) if b.sequence.checked_sub(a.sequence) == Some(1) => Ok((b, 0)),
        (Some(a), None) => Ok((a, 1)),
        (None, Some(b)) => Ok((b, 0)),
        _ => Err(InvalidJournal),
    }
}

impl RecoveryJournal {
    fn attempts(&mut self, create: bool) -> Result<Option<(Record, usize, FileId)>, FileError> {
        self.check_binding()?;
        let project = self.home.as_ref().ok_or(InvalidJournal)?.1;
        let path = self.root.join("attempts");
        if self.attempts.is_none() {
            let new = match fs::symlink_metadata(&path) {
                Ok(_) => false,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    if !create {
                        return Ok(None);
                    }
                    true
                }
                Err(e) => return Err(e.into()),
            };
            let mut file = journal_file(&path, new)?;
            self.check_binding()?;
            let id = named_id(&path, &file)?;
            if new {
                let empty = Record::default().encode(project, id);
                super::write_synced(&mut file, &empty.repeat(2))?;
            }
            self.attempts = Some(Log {
                file,
                session: Arc::new(()),
                observed: None,
            });
        }
        let log = self.attempts.as_mut().ok_or(InvalidJournal)?;
        let id = named_id(&path, &log.file)?;
        let (record, first) = read(&mut log.file, project, id)?;
        if log.observed.as_ref().is_some_and(|old| old != &record) {
            return Err(InvalidJournal);
        }
        log.observed = Some(record.clone());
        self.check_binding()?;
        Ok(Some((record, first, id)))
    }

    fn update<T>(
        &mut self,
        create: bool,
        change: impl FnOnce(&mut Record, &Arc<()>) -> Result<T, FileError>,
    ) -> Result<(FileId, T), FileError> {
        let (mut record, first, id) = self.attempts(create)?.ok_or(InvalidJournal)?;
        let log = self.attempts.as_ref().ok_or(InvalidJournal)?;
        record.sequence = record.sequence.checked_add(1).ok_or(InvalidJournal)?;
        let result = change(&mut record, &log.session)?;
        let bytes = record.encode(self.home.as_ref().ok_or(InvalidJournal)?.1, id);
        let path = self.root.join("attempts");
        for index in [first, 1 - first] {
            self.check_binding()?;
            let log = self.attempts.as_mut().ok_or(InvalidJournal)?;
            if named_id(&path, &log.file)? != id {
                return Err(InvalidJournal);
            }
            log.file.seek(SeekFrom::Start((index * SIZE) as u64))?;
            log.file.write_all(&bytes)?;
            log.file.sync_all()?;
            log.file.seek(SeekFrom::Start((index * SIZE) as u64))?;
            let mut found = [0; SIZE];
            log.file.read_exact(&mut found)?;
            if found[..] != bytes {
                return Err(InvalidJournal);
            }
        }
        self.attempts.as_mut().ok_or(InvalidJournal)?.observed = Some(record);
        self.attempts(false)?;
        Ok((id, result))
    }

    pub(in crate::workspace) fn start_attempt(
        &mut self,
        file: FileId,
        revision: u64,
    ) -> Result<(FileId, u64), FileError> {
        self.update(true, |record, _| {
            if record.entries.len() >= RECOVERY_SLOTS {
                return Err(FileError::ReviewLogFull);
            }
            let number = record.sequence;
            record.entries.push(Entry {
                number,
                file: file.encoded(),
                revision,
                phase: InterruptedPhase::Running,
            });
            Ok(number)
        })
    }

    pub(in crate::workspace) fn mark_reviewing(&mut self, number: u64) -> Result<(), FileError> {
        self.update(false, |record, _| {
            let entry = record
                .entries
                .iter_mut()
                .find(|e| e.number == number && e.phase == InterruptedPhase::Running)
                .ok_or(InvalidJournal)?;
            entry.phase = InterruptedPhase::Reviewing;
            Ok(())
        })?;
        Ok(())
    }

    pub(in crate::workspace) fn notices(&mut self) -> Result<Vec<InterruptedReview>, FileError> {
        let Some((record, _, _)) = self.attempts(false)? else {
            return Ok(Vec::new());
        };
        let log = self.attempts.as_ref().ok_or(InvalidJournal)?;
        Ok(record
            .entries
            .into_iter()
            .map(|entry| InterruptedReview {
                entry,
                session: log.session.clone(),
            })
            .collect())
    }

    pub(in crate::workspace) fn retire_attempt(
        &mut self,
        number: u64,
        notice: Option<&InterruptedReview>,
    ) -> Result<(), FileError> {
        self.update(false, |record, session| {
            let i = record
                .entries
                .iter()
                .position(|entry| entry.number == number)
                .ok_or(FileError::StaleRecovery)?;
            if let Some(notice) = notice
                && (!Arc::ptr_eq(session, &notice.session) || notice.entry != record.entries[i])
            {
                return Err(FileError::StaleRecovery);
            }
            record.entries.remove(i);
            Ok(())
        })?;
        Ok(())
    }
}
