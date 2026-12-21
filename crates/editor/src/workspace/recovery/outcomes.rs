//! Durable, unpublished card results. No document paths, contents, turn
//! receipts, credentials or executable review handles belong in this file.
use super::{
    FileError, Info, InvalidJournal, RecoveryJournal, attempts::read_pair, journal_file, named_id,
    record::crc32, write_synced,
};
use crate::planning::{Outcome, TaskId, codec::OUTCOMES};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::Arc;

pub(in crate::workspace) const MAX_PENDING: usize = 64;
const MAGIC: &[u8; 8] = b"RSTOUT01";
const ENTRY: usize = 8 + 8 + 16 + 8 + 8 + 1;
const SIZE: usize = 64 + MAX_PENDING * ENTRY + 4;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::workspace) struct Pending {
    pub task: TaskId,
    pub key: ([u8; 16], u64),
    pub revision: u64,
    pub outcome: Outcome,
}

/// A private history preview, valid only for this worker and log generation.
/// No field can authorize an editor action or recreate a provider request.
pub struct RecoveredOutcome {
    pub(in crate::workspace) entry: Pending,
    token: Arc<()>,
}

impl RecoveredOutcome {
    pub fn task(&self) -> TaskId {
        self.entry.task
    }
    pub fn number(&self) -> u64 {
        self.entry.key.1
    }
    pub fn revision(&self) -> u64 {
        self.entry.revision
    }
    pub fn outcome(&self) -> Outcome {
        self.entry.outcome
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
struct Record {
    generation: u64,
    entries: Vec<Pending>,
}

#[derive(Clone, Copy)]
struct Binding {
    project: [u8; 16],
    store: [u8; 16],
    file: [u8; 16],
}

impl Record {
    fn encode(&self, binding: Binding) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(SIZE);
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&binding.project);
        bytes.extend_from_slice(&binding.store);
        bytes.extend_from_slice(&binding.file);
        bytes.extend_from_slice(&self.generation.to_le_bytes());
        for entry in &self.entries {
            bytes.extend_from_slice(&entry.task.number().to_le_bytes());
            bytes.extend_from_slice(&entry.task.creation().to_le_bytes());
            bytes.extend_from_slice(&entry.key.0);
            bytes.extend_from_slice(&entry.key.1.to_le_bytes());
            bytes.extend_from_slice(&entry.revision.to_le_bytes());
            bytes.push(
                OUTCOMES
                    .iter()
                    .position(|o| *o == entry.outcome)
                    .expect("known outcome") as u8,
            );
        }
        bytes.resize(SIZE - 4, 0);
        bytes.extend_from_slice(&crc32(&bytes).to_le_bytes());
        bytes
    }

    fn copy(bytes: &[u8], binding: Binding) -> Result<Option<Self>, FileError> {
        if bytes.len() != SIZE {
            return Ok(None);
        }
        let (body, checksum) = bytes.split_last_chunk::<4>().ok_or(InvalidJournal)?;
        if crc32(body) != u32::from_le_bytes(*checksum) {
            return Ok(None);
        }
        // A checksummed incompatible copy is never a torn local write.
        Self::decode(body, binding).map(Some).ok_or(InvalidJournal)
    }

    fn decode(data: &[u8], binding: Binding) -> Option<Self> {
        if &data[..8] != MAGIC
            || data[8..24] != binding.project
            || data[24..40] != binding.store
            || data[40..56] != binding.file
        {
            return None;
        }
        let generation = u64::from_le_bytes(data[56..64].try_into().ok()?);
        let mut entries = Vec::<Pending>::new();
        let (slots, []) = data[64..].as_chunks::<ENTRY>() else {
            return None;
        };
        for (i, slot) in slots.iter().enumerate() {
            if *slot == [0; ENTRY] {
                continue;
            }
            let key = (
                slot[16..32].try_into().ok()?,
                u64::from_le_bytes(slot[32..40].try_into().ok()?),
            );
            if i != entries.len()
                || generation == 0
                || key.1 == 0
                || entries.last().is_some_and(|e| e.key >= key)
            {
                return None;
            }
            entries.push(Pending {
                task: TaskId::from_record(
                    binding.store,
                    u64::from_le_bytes(slot[..8].try_into().ok()?),
                    u64::from_le_bytes(slot[8..16].try_into().ok()?),
                )?,
                key,
                revision: u64::from_le_bytes(slot[40..48].try_into().ok()?),
                outcome: *OUTCOMES.get(slot[48] as usize)?,
            });
        }
        Some(Self {
            generation,
            entries,
        })
    }
}

pub(super) struct Log {
    file: File,
    observed: Option<Record>,
    // After an I/O error either our previous record or this exact update
    // may be visible. No other change is valid under the workspace lock.
    attempted: Option<Record>,
    token: Arc<()>,
}

impl RecoveryJournal {
    fn outcome_log(&mut self, create: bool) -> Result<Option<(Record, usize, Binding)>, FileError> {
        self.check_binding()?;
        let project = self.home.as_ref().ok_or(InvalidJournal)?.1.encoded();
        let store = Info::of(&self.lock.file)?.id.encoded();
        let path = self.root.join("outcomes");
        if self.outcomes.is_none() {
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
            let id = named_id(&path, &file)?.encoded();
            if new {
                let blank = Record::default().encode(Binding {
                    project,
                    store,
                    file: id,
                });
                write_synced(&mut file, &blank.repeat(2))?;
            }
            self.outcomes = Some(Log {
                file,
                observed: None,
                attempted: None,
                token: Arc::new(()),
            });
        }
        let log = self.outcomes.as_mut().ok_or(InvalidJournal)?;
        let binding = Binding {
            project,
            store,
            file: named_id(&path, &log.file)?.encoded(),
        };
        let (record, first) = read_pair::<SIZE, _>(
            &mut log.file,
            |b| Record::copy(b, binding),
            |r| r.generation,
        )?;
        if log.observed.as_ref().is_some_and(|old| old != &record)
            && log.attempted.as_ref() != Some(&record)
        {
            return Err(InvalidJournal);
        }
        if log.attempted.is_some() {
            // Never use an uncertain write as a completed decision on
            // the strength of a cached read after a failed sync.
            log.file.sync_all()?;
            log.attempted = None;
        }
        log.observed = Some(record.clone());
        self.check_binding()?;
        Ok(Some((record, first, binding)))
    }

    pub(in crate::workspace) fn pending_outcomes(&mut self) -> Result<Vec<Pending>, FileError> {
        Ok(self
            .outcome_log(false)?
            .map_or_else(Vec::new, |(r, _, _)| r.entries))
    }

    pub(in crate::workspace) fn outcome_previews(
        &mut self,
    ) -> Result<Vec<RecoveredOutcome>, FileError> {
        let entries = self.pending_outcomes()?;
        let Some(log) = &self.outcomes else {
            return Ok(Vec::new());
        };
        Ok(entries
            .into_iter()
            .map(|entry| RecoveredOutcome {
                entry,
                token: log.token.clone(),
            })
            .collect())
    }

    pub(in crate::workspace) fn check_outcome(
        &mut self,
        preview: &RecoveredOutcome,
    ) -> Result<(), FileError> {
        let entries = self.pending_outcomes()?;
        if !self
            .outcomes
            .as_ref()
            .is_some_and(|log| Arc::ptr_eq(&log.token, &preview.token))
            || !entries.contains(&preview.entry)
        {
            return Err(FileError::StaleRecovery);
        }
        Ok(())
    }

    // Create the empty log before releasing a card request. A failed
    // initialization must never strand a completed decision.
    pub(in crate::workspace) fn prepare_outcomes(&mut self) -> Result<(), FileError> {
        self.outcome_log(true).map(drop)
    }

    pub(in crate::workspace) fn remember_outcome(
        &mut self,
        entry: Pending,
    ) -> Result<(), FileError> {
        self.update_outcomes(
            |entries| match entries.binary_search_by_key(&entry.key, |e| e.key) {
                Ok(i) if entries[i] == entry => Ok(false),
                Ok(_) => Err(InvalidJournal),
                Err(_) if entries.len() >= MAX_PENDING => Err(InvalidJournal),
                Err(i) => {
                    entries.insert(i, entry);
                    Ok(true)
                }
            },
        )
    }

    pub(in crate::workspace) fn remove_outcomes(
        &mut self,
        remove: &[Pending],
    ) -> Result<(), FileError> {
        if remove.is_empty() {
            return Ok(());
        }
        self.update_outcomes(|entries| {
            let before = entries.len();
            // A failed terminal write may have left only a live result.
            // Never clear a conflicting result with the same attempt key.
            for entry in remove {
                if let Ok(i) = entries.binary_search_by_key(&entry.key, |e| e.key) {
                    if entries[i] != *entry {
                        return Err(InvalidJournal);
                    }
                    entries.remove(i);
                }
            }
            Ok(entries.len() != before)
        })
    }

    fn update_outcomes(
        &mut self,
        change: impl FnOnce(&mut Vec<Pending>) -> Result<bool, FileError>,
    ) -> Result<(), FileError> {
        let (mut record, first, binding) = self.outcome_log(false)?.ok_or(InvalidJournal)?;
        if !change(&mut record.entries)? {
            return Ok(());
        }
        record.generation = record.generation.checked_add(1).ok_or(InvalidJournal)?;
        let bytes = record.encode(binding);
        if Record::copy(&bytes, binding)?.as_ref() != Some(&record) {
            return Err(InvalidJournal);
        }
        let path = self.root.join("outcomes");
        let log = self.outcomes.as_mut().ok_or(InvalidJournal)?;
        log.attempted = Some(record.clone());
        log.token = Arc::new(());
        for slot in [first, 1 - first] {
            self.check_binding()?;
            let log = self.outcomes.as_mut().ok_or(InvalidJournal)?;
            if named_id(&path, &log.file)?.encoded() != binding.file {
                return Err(InvalidJournal);
            }
            let offset = SeekFrom::Start((slot * SIZE) as u64);
            log.file.seek(offset)?;
            #[cfg(test)]
            fault::before_write(&mut log.file, &bytes)?;
            log.file.write_all(&bytes)?;
            log.file.sync_all()?;
            #[cfg(test)]
            fault::after_sync()?;
            log.file.seek(offset)?;
            let mut verified = [0; SIZE];
            log.file.read_exact(&mut verified)?;
            if verified[..] != bytes {
                return Err(InvalidJournal);
            }
        }
        let log = self.outcomes.as_mut().ok_or(InvalidJournal)?;
        log.observed = Some(record);
        log.attempted = None;
        self.outcome_log(false)?;
        Ok(())
    }
}

#[cfg(test)]
pub(in crate::workspace) mod fault {
    use super::*;
    use std::cell::Cell;

    thread_local! {
        static LOSE_REPLY: Cell<Option<bool>> = const { Cell::new(None) };
    }

    pub(in crate::workspace) fn arm(after_sync: bool) {
        assert!(LOSE_REPLY.replace(Some(after_sync)).is_none());
    }

    pub(super) fn before_write(file: &mut File, bytes: &[u8]) -> io::Result<()> {
        if LOSE_REPLY.get() == Some(false) {
            LOSE_REPLY.set(None);
            file.write_all(&bytes[..SIZE / 2])?;
            return Err(io::Error::other("incomplete outcome write"));
        }
        Ok(())
    }

    pub(super) fn after_sync() -> io::Result<()> {
        if LOSE_REPLY.take() == Some(true) {
            return Err(io::Error::other("lost outcome acknowledgment"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
