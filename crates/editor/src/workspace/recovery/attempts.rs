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

    fn read_copy(bytes: &[u8], project: FileId, id: FileId) -> Result<Option<Self>, FileError> {
        if bytes.len() != SIZE {
            return Ok(None);
        }
        let (data, sum) = bytes.split_last_chunk::<4>().ok_or(InvalidJournal)?;
        if crc32(data) != u32::from_le_bytes(*sum) {
            return Ok(None);
        }
        // A complete, checksummed foreign or unsupported record is not a
        // torn write. Never authorize overwriting it via its sibling.
        Self::decode(data, project, id)
            .map(Some)
            .ok_or(InvalidJournal)
    }

    fn decode(data: &[u8], project: FileId, id: FileId) -> Option<Self> {
        if &data[..8] != MAGIC || data[8..24] != project.encoded() || data[24..40] != id.encoded() {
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
fn read(
    file: &mut (impl Read + Seek),
    project: FileId,
    id: FileId,
) -> Result<(Record, usize), FileError> {
    read_pair::<SIZE, _>(
        file,
        |bytes| Record::read_copy(bytes, project, id),
        |r| r.sequence,
    )
}

pub(super) fn read_pair<const N: usize, T: Eq>(
    file: &mut (impl Read + Seek),
    decode: impl Fn(&[u8]) -> Result<Option<T>, FileError>,
    sequence: impl Fn(&T) -> u64,
) -> Result<(T, usize), FileError> {
    file.rewind()?;
    let mut bytes = Vec::with_capacity(2 * N + 1);
    file.take((2 * N + 1) as u64).read_to_end(&mut bytes)?;
    if !(N..=2 * N).contains(&bytes.len()) {
        return Err(InvalidJournal);
    }
    let a = decode(&bytes[..N])?;
    let b = decode(&bytes[N..])?;
    match (a, b) {
        (Some(a), Some(b)) if a == b => Ok((a, 0)),
        (Some(a), Some(b)) if sequence(&a).checked_sub(sequence(&b)) == Some(1) => Ok((a, 1)),
        (Some(a), Some(b)) if sequence(&b).checked_sub(sequence(&a)) == Some(1) => Ok((b, 0)),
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
        change: impl FnOnce(&mut Record, &Arc<()>, FileId) -> Result<T, FileError>,
    ) -> Result<(FileId, T), FileError> {
        self.update_with(create, change, |file, bytes| {
            file.write_all(bytes)?;
            file.sync_all()
        })
    }

    fn update_with<T>(
        &mut self,
        create: bool,
        change: impl FnOnce(&mut Record, &Arc<()>, FileId) -> Result<T, FileError>,
        mut write_copy: impl FnMut(&mut File, &[u8]) -> io::Result<()>,
    ) -> Result<(FileId, T), FileError> {
        let (mut record, first, id) = self.attempts(create)?.ok_or(InvalidJournal)?;
        let log = self.attempts.as_ref().ok_or(InvalidJournal)?;
        record.sequence = record.sequence.checked_add(1).ok_or(InvalidJournal)?;
        let result = change(&mut record, &log.session, id)?;
        let bytes = record.encode(self.home.as_ref().ok_or(InvalidJournal)?.1, id);
        let path = self.root.join("attempts");
        for index in [first, 1 - first] {
            self.check_binding()?;
            let log = self.attempts.as_mut().ok_or(InvalidJournal)?;
            if named_id(&path, &log.file)? != id {
                return Err(InvalidJournal);
            }
            log.file.seek(SeekFrom::Start((index * SIZE) as u64))?;
            write_copy(&mut log.file, &bytes)?;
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
        fresh: impl FnOnce([u8; 16], u64) -> bool,
    ) -> Result<(FileId, u64), FileError> {
        let pending = self.pending_outcomes()?;
        self.update(true, |record, _, id| {
            if record.entries.len() >= RECOVERY_SLOTS {
                return Err(FileError::ReviewLogFull);
            }
            let number = record.sequence;
            // The plan may still have a newer sequence after an older
            // copy of this log was restored between sessions.
            if !fresh(id.encoded(), number)
                || pending
                    .iter()
                    .any(|entry| entry.key.0 == id.encoded() && entry.key.1 >= number)
            {
                return Err(InvalidJournal);
            }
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
        self.update(false, |record, _, _| {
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
        self.update(false, |record, session, _| {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> FileId {
        let file = File::open(std::env::current_exe().unwrap()).unwrap();
        super::super::Info::of(&file).unwrap().id
    }

    #[test]
    fn restart_at_every_byte_of_creation_and_both_overwrites() {
        let id = identity();
        let recover = |bytes: &[u8]| read(&mut io::Cursor::new(bytes), id, id);
        let mut old = Record::default();
        let empty = old.encode(id, id).repeat(2);
        for len in 0..=empty.len() {
            let result = recover(&empty[..len]);
            if len < SIZE {
                assert!(matches!(result, Err(InvalidJournal)));
            } else {
                let (record, first) = result.unwrap();
                assert!(record == old);
                assert_eq!(first, usize::from(len < empty.len()));
            }
        }

        let entry = |number, phase| Entry {
            number,
            phase,
            revision: 18,
            file: id.encoded(),
        };
        let other = entry(1, InterruptedPhase::Running);
        let running = entry(2, InterruptedPhase::Running);
        let ready = entry(2, InterruptedPhase::Reviewing);
        for entries in [
            vec![other],
            vec![other, running],
            vec![other, ready],
            vec![ready],
            vec![],
        ] {
            let next = Record {
                sequence: old.sequence + 1,
                entries,
            };
            let before = old.encode(id, id);
            let after = next.encode(id, id);
            // Simulate a short overwrite, including the unwritten old tail.
            // After the first sync even a torn second write must retain next.
            for first in [0, 1] {
                let mut image = before.repeat(2);
                for index in [first, 1 - first] {
                    for count in 0..=SIZE {
                        let offset = index * SIZE;
                        image[offset..offset + count].copy_from_slice(&after[..count]);
                        let (found, repair) = recover(&image).unwrap();
                        if index == first && image[offset..offset + SIZE] != after {
                            assert!(found == old);
                        } else {
                            assert!(found == next);
                        }
                        if image[..SIZE] != image[SIZE..] {
                            let preserved = (1 - repair) * SIZE;
                            assert_eq!(image[preserved..preserved + SIZE], found.encode(id, id));
                        }
                    }
                }
            }
            old = next;
        }
    }

    #[test]
    fn a_short_overwrite_can_leave_a_complete_new_record() {
        let id = identity();
        let entry = |number, revision| Entry {
            number,
            file: [0; 16],
            revision,
            phase: InterruptedPhase::Running,
        };
        // These two fixtures have different checksums with an identical
        // last byte, independent of the common project and log header.
        let before = Record {
            sequence: 1,
            entries: vec![entry(1, 17)],
        }
        .encode(id, id);
        let next = Record {
            sequence: 2,
            entries: vec![entry(1, 17), entry(2, 176)],
        };
        let after = next.encode(id, id);
        let mut image = before.repeat(2);
        image[..SIZE - 1].copy_from_slice(&after[..SIZE - 1]);
        assert_eq!(&image[..SIZE], after);
        let (record, repair) = read(&mut io::Cursor::new(image), id, id).unwrap();
        assert!(record == next);
        assert_eq!(repair, 1);
    }

    #[test]
    fn a_failed_write_never_returns_a_live_attempt_even_if_one_copy_survives() {
        use crate::workspace::Anchor;
        let temp = std::env::temp_dir();
        #[cfg(unix)]
        let temp = temp.canonicalize().unwrap();
        let parent = temp.join(format!("rustide-attempts-{}", std::process::id()));
        let builder = &mut fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&parent).unwrap();
        let project = identity();
        let bind = |journal: RecoveryJournal| {
            journal
                .bind_home(Anchor::open(&parent).unwrap(), project)
                .unwrap()
        };
        for failed in [1, 2] {
            for written in [0, 48, SIZE - 1, SIZE] {
                let store = parent.join(format!("{failed}-{written}"));
                let mut journal = bind(RecoveryJournal::create(&store).unwrap());
                let (_, other) = journal.start_attempt(project, 17, |_, _| true).unwrap();
                let (prior, _, id) = journal.attempts(false).unwrap().unwrap();
                let before = prior.encode(project, id);
                let mut published = false;
                let mut writes = 0;
                let result = journal.update_with(
                    true,
                    |record, _, _| {
                        record.entries.push(Entry {
                            number: record.sequence,
                            file: project.encoded(),
                            revision: 18,
                            phase: InterruptedPhase::Running,
                        });
                        Ok(record.sequence)
                    },
                    |file, bytes| {
                        writes += 1;
                        if writes == failed {
                            file.write_all(&bytes[..written])?;
                            // The untouched suffix may already match, even
                            // when the write stopped one checksum byte early.
                            published = failed == 2 || before[written..] == bytes[written..];
                            return Err(io::Error::other("injected write or sync failure"));
                        }
                        file.write_all(bytes)?;
                        file.sync_all()
                    },
                );
                assert!(matches!(result, Err(FileError::Io(_))));
                assert_eq!(writes, failed);
                if published {
                    // The live worker cannot silently adopt an uncertain result.
                    assert!(matches!(journal.notices(), Err(InvalidJournal)));
                }
                drop(journal);
                let mut reopened = bind(RecoveryJournal::open(&store).unwrap());
                let notices = reopened.notices().unwrap();
                assert_eq!(notices.len(), 1 + usize::from(published));
                assert_eq!(notices[0].attempt_number(), other);
                let (_, fresh) = reopened.start_attempt(project, 19, |_, _| true).unwrap();
                assert!(notices.iter().all(|n| n.attempt_number() < fresh));
                drop(reopened);
                let bytes = fs::read(store.join("attempts")).unwrap();
                assert_eq!(bytes[..SIZE], bytes[SIZE..]);
            }
        }
        fs::remove_dir_all(parent).unwrap();
    }

    #[test]
    fn a_valid_sibling_cannot_authorize_overwriting_an_incompatible_record() {
        let id = identity();
        let valid = Record::default().encode(id, id);
        for index in [0, 8, 24, 48] {
            let mut incompatible = valid.clone();
            incompatible[index] ^= 1;
            let sum = crc32(&incompatible[..SIZE - 4]);
            incompatible[SIZE - 4..].copy_from_slice(&sum.to_le_bytes());
            for image in [
                [&valid[..], &incompatible[..]],
                [&incompatible[..], &valid[..]],
            ] {
                assert!(matches!(
                    read(&mut io::Cursor::new(image.concat()), id, id),
                    Err(InvalidJournal)
                ));
            }
        }
    }
}
