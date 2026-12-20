//! Two optional files under the private workspace lock. Prepare and verify
//! only the inactive bank. A separate final byte publishes the new snapshot.
use super::{
    FileError, Info, RecoveryJournal, journal_file, named_id, record::crc32, write_synced,
};
use crate::planning::{
    Plan, PlanError, Task,
    codec::{self, CURRENT, Payload},
};
use PlanError::{Damaged, Stale};
use std::fs::{self, File};
use std::io::{self, Read, Seek, Write};
use std::path::Path;
use std::sync::Arc;

#[cfg(test)]
mod tests;

const NAMES: [&str; 2] = ["plan-a", "plan-b"];
const MAGIC: &[u8; 7] = b"RSTPLAN";
const STAGING: u8 = 0;
const COMMITTED: u8 = 1;
// Marker, magic, version, three identities, slot, generation and CRC.
const OVERHEAD: usize = 1 + MAGIC.len() + 1 + 3 * 16 + 1 + 8 + 4;
const LIMIT: usize = codec::MAX_PLAN_PAYLOAD + OVERHEAD;

impl From<io::Error> for PlanError {
    fn from(value: io::Error) -> Self {
        Self::Storage(FileError::Io(value))
    }
}

#[derive(PartialEq)]
struct Image {
    id: [u8; 16],
    bytes: Vec<u8>,
}

pub(crate) struct PlanOrigin {
    pub(crate) store: [u8; 16],
    pub(crate) version: u8,
    pub(crate) generation: u64,
    pub(crate) interrupted: bool,
    session: Arc<()>,
    images: [Option<Image>; 2],
}

struct Record {
    generation: u64,
    version: u8,
    payload: Payload,
}

fn capture(path: &Path, file: &mut File) -> Result<Image, PlanError> {
    let id = named_id(path, file)?.encoded();
    file.rewind()?;
    let mut bytes = Vec::new();
    file.take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > LIMIT
        || file.metadata()?.len() != bytes.len() as u64
        || named_id(path, file)?.encoded() != id
    {
        return Err(Damaged);
    }
    Ok(Image { id, bytes })
}

fn read(path: &Path) -> Result<Option<Image>, PlanError> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
        Ok(_) => Ok(Some(capture(path, &mut journal_file(path, false)?)?)),
    }
}

struct Binding {
    project: [u8; 16],
    store: [u8; 16],
}

impl Binding {
    fn header(&self, id: [u8; 16], slot: usize, version: u8) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(MAGIC);
        bytes.push(version);
        bytes.extend_from_slice(&self.project);
        bytes.extend_from_slice(&self.store);
        bytes.extend_from_slice(&id);
        bytes.push(slot as u8);
        bytes
    }

    fn prepare(
        &self,
        id: [u8; 16],
        slot: usize,
        generation: u64,
        version: u8,
        payload: &[u8],
    ) -> Image {
        let mut bytes = vec![STAGING];
        bytes.extend_from_slice(&self.header(id, slot, version));
        bytes.extend_from_slice(&generation.to_le_bytes());
        bytes.extend_from_slice(payload);
        bytes.extend_from_slice(&crc32(&bytes[1..]).to_le_bytes());
        Image { id, bytes }
    }

    fn inspect(&self, slot: usize, image: &Image) -> Result<Option<Record>, PlanError> {
        let Some((&marker, bytes)) = image.bytes.split_first() else {
            return Ok(None);
        };
        let version = bytes.get(MAGIC.len()).copied().unwrap_or(CURRENT);
        if image.bytes.len() > codec::payload_limit(version)? + OVERHEAD {
            return Err(Damaged);
        }
        let header = self.header(image.id, slot, version);
        if marker == STAGING && (header.starts_with(bytes) || bytes.starts_with(&header)) {
            return Ok(None);
        }
        let (body, sum) = bytes.split_last_chunk::<4>().ok_or(Damaged)?;
        if marker != COMMITTED || crc32(body) != u32::from_le_bytes(*sum) {
            return Err(Damaged);
        }
        let fields = body.strip_prefix(header.as_slice()).ok_or(Damaged)?;
        let (generation, payload) = fields.split_first_chunk::<8>().ok_or(Damaged)?;
        let generation = u64::from_le_bytes(*generation);
        if generation == 0 || (generation - 1) % 2 != slot as u64 {
            return Err(Damaged);
        }
        Ok(Some(Record {
            generation,
            version,
            payload: codec::decode(payload, version, self.store)?,
        }))
    }
}

impl RecoveryJournal {
    fn plan_binding(&mut self) -> Result<Binding, PlanError> {
        self.check_binding()?;
        Ok(Binding {
            project: self.home.as_ref().ok_or(Stale)?.1.encoded(),
            store: Info::of(&self.lock.file)?.id.encoded(),
        })
    }

    pub(in crate::workspace) fn check_plan_session(&self, plan: &Plan) -> Result<(), PlanError> {
        if !Arc::ptr_eq(&self.plan_session, &plan.origin.session) {
            return Err(Stale);
        }
        Ok(())
    }

    /// A run prompt must refer to the same committed banks as its working copy.
    pub(in crate::workspace) fn current_board(&mut self, plan: &Plan) -> Result<Plan, PlanError> {
        self.check_plan_session(plan)?;
        let saved = self.read_plan()?;
        saved.editable()?;
        if saved.origin.images != plan.origin.images {
            return Err(Stale);
        }
        Ok(saved)
    }

    pub(in crate::workspace) fn read_plan(&mut self) -> Result<Plan, PlanError> {
        let binding = self.plan_binding()?;
        let images = [
            read(&self.root.join(NAMES[0]))?,
            read(&self.root.join(NAMES[1]))?,
        ];
        // The first publication always targets A. Subsequent publications
        // reuse both files and never remove either, even during staging.
        if images[0].is_none() && images[1].is_some() {
            return Err(Damaged);
        }
        let mut records = Vec::new();
        let mut interrupted = false;
        for (slot, image) in images.iter().enumerate() {
            if let Some(image) = image {
                match binding.inspect(slot, image)? {
                    Some(record) => records.push(record),
                    None if !interrupted => interrupted = true,
                    None => return Err(Damaged),
                }
            }
        }
        records.sort_by_key(|r| r.generation);
        let latest = records.pop().unwrap_or(Record {
            generation: 0,
            version: CURRENT,
            payload: Payload::default(),
        });
        if latest.generation < self.last_plan_generation
            || (latest.generation > 1 && images[1].is_none())
        {
            return Err(Damaged);
        }
        if let Some(previous) = records.pop()
            && (latest.generation - previous.generation != 1
                || latest.version < previous.version
                || !preserves_history(&previous.payload.tasks, &latest.payload.tasks))
        {
            return Err(Damaged);
        }
        self.check_binding()?;
        self.last_plan_generation = latest.generation;
        Ok(Plan {
            origin: PlanOrigin {
                store: binding.store,
                version: latest.version,
                generation: latest.generation,
                session: self.plan_session.clone(),
                images,
                interrupted,
            },
            tasks: latest.payload.tasks,
            order: latest.payload.order,
            map: latest.payload.map,
            annotations: latest.payload.annotations,
            service_links: latest.payload.service_links,
            board_epoch: Arc::new(()),
        })
    }

    pub(in crate::workspace) fn publish_plan(&mut self, plan: &mut Plan) -> Result<(), PlanError> {
        self.publish_with(plan, write_synced)
    }

    fn publish_with(
        &mut self,
        plan: &mut Plan,
        stage: impl FnOnce(&mut File, &[u8]) -> Result<(), FileError>,
    ) -> Result<(), PlanError> {
        self.check_plan_session(plan)?;
        let binding = self.plan_binding()?;
        let generation = plan
            .origin
            .generation
            .checked_add(1)
            .ok_or(PlanError::Limit)?;
        let slot = (plan.origin.generation % 2) as usize;
        let target = self.root.join(NAMES[slot]);
        let source = self.root.join(NAMES[1 - slot]);
        let payload = codec::encode(
            &plan.tasks,
            &plan.order,
            &plan.map,
            &plan.annotations,
            &plan.service_links,
            binding.store,
        )?;
        // Recheck stable IDs and all bounds before touching either file.
        let decoded = codec::decode(&payload, CURRENT, binding.store)?;
        if decoded.tasks != plan.tasks
            || decoded.order != plan.order
            || decoded.map != plan.map
            || decoded.annotations != plan.annotations
            || decoded.service_links != plan.service_links
        {
            return Err(Damaged);
        }
        drop(decoded);
        let current = self.read_plan()?;
        if current.origin.images != plan.origin.images {
            return Err(Stale);
        }
        if !preserves_history(&current.tasks, &plan.tasks) {
            return Err(Stale);
        }

        let old = &plan.origin.images[slot];
        let mut file = journal_file(&target, old.is_none())?;
        self.check_binding()?;
        if let Some(previous) = old
            && capture(&target, &mut file)? != *previous
        {
            return Err(Stale);
        }
        let id = named_id(&target, &file)?.encoded();
        let mut prepared = binding.prepare(id, slot, generation, CURRENT, &payload);
        // Truncation makes even a one-byte partial overwrite unambiguous.
        // The previous committed generation is always in the other bank.
        file.set_len(0)?;
        stage(&mut file, &prepared.bytes)?;
        self.check_binding()?;
        if read(&source)? != plan.origin.images[1 - slot]
            || capture(&target, &mut file)? != prepared
        {
            return Err(Stale);
        }
        self.check_binding()?;
        file.rewind()?;
        file.write_all(&[COMMITTED])?;
        file.sync_all()?;
        prepared.bytes[0] = COMMITTED;
        if capture(&target, &mut file)? != prepared
            || read(&source)? != plan.origin.images[1 - slot]
        {
            return Err(Stale);
        }
        self.check_binding()?;
        plan.origin.images[slot] = Some(prepared);
        plan.origin.generation = generation;
        plan.origin.version = CURRENT;
        plan.origin.interrupted = false;
        plan.board_epoch = Arc::new(());
        self.last_plan_generation = generation;
        Ok(())
    }
}

// IDs are positional and past outcomes are append-only. Reordering a board
// belongs in a separate view. It must never renumber tasks or erase attempts.
fn preserves_history(before: &[Task], after: &[Task]) -> bool {
    before.len() <= after.len()
        && before
            .iter()
            .zip(after)
            .all(|(old, new)| old.id() == new.id() && new.attempts().starts_with(old.attempts()))
}
