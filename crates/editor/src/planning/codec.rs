//! Versioned planning payload. The workspace owns the outer record and checksum.
mod links;
mod map;
mod services;
use super::*;
use PlanError::{Damaged, Limit};
use std::collections::BTreeSet;

pub(crate) const CURRENT: u8 = 6;
const MAX_ORDERED_PAYLOAD: usize = MAX_PAYLOAD + MAX_TASKS;
const MAX_MAP_PAYLOAD: usize = 2 * 1024 * 1024;
const MAX_V4_PAYLOAD: usize = 4 + MAX_ORDERED_PAYLOAD + MAX_MAP_PAYLOAD;
const MAX_V5_PAYLOAD: usize = 4 + MAX_V4_PAYLOAD + services::LIMIT;
pub(crate) const MAX_PLAN_PAYLOAD: usize = MAX_V5_PAYLOAD + links::LIMIT;

pub(crate) fn payload_limit(version: u8) -> Result<usize, PlanError> {
    match version {
        1 | 2 => Ok(MAX_PAYLOAD),
        3 => Ok(MAX_ORDERED_PAYLOAD),
        4 => Ok(MAX_V4_PAYLOAD),
        5 => Ok(MAX_V5_PAYLOAD),
        CURRENT => Ok(MAX_PLAN_PAYLOAD),
        _ => Err(PlanError::UnsupportedVersion),
    }
}

// Indices in STAGES and OUTCOMES are stable wire tags.
pub(crate) const OUTCOMES: &[Outcome] = &[
    Outcome::Accepted,
    Outcome::Rejected,
    Outcome::Cancelled,
    Outcome::Interrupted,
    Outcome::Failed,
    Outcome::Paused,
    Outcome::Explained,
];

struct Writer<const MAX: usize>(Vec<u8>);

impl<const MAX: usize> Writer<MAX> {
    fn put(&mut self, bytes: &[u8]) -> Result<(), PlanError> {
        if bytes.len() > MAX - self.0.len() {
            return Err(Limit);
        }
        self.0.extend_from_slice(bytes);
        Ok(())
    }

    fn count(&mut self, n: usize) -> Result<(), PlanError> {
        self.put(&u16::try_from(n).map_err(|_| Limit)?.to_le_bytes())
    }

    fn text(&mut self, s: &str) -> Result<(), PlanError> {
        self.count(s.len())?;
        self.put(s.as_bytes())
    }

    fn tag<T: PartialEq>(&mut self, value: &T, tags: &[T]) -> Result<(), PlanError> {
        let index = tags.iter().position(|t| t == value).ok_or(Damaged)?;
        self.put(&[u8::try_from(index).map_err(|_| Limit)?])
    }
}

#[derive(Default)]
pub(crate) struct Payload {
    pub(crate) tasks: Vec<Task>,
    pub(crate) order: Vec<TaskId>,
    pub(crate) map: MindMap,
    pub(crate) annotations: Vec<ServiceAnnotation>,
    pub(crate) service_links: Vec<ServiceLink>,
}

/// V5 prefixes the unchanged v4 board and map with their combined byte
/// length. V6 adds a separate link table after the counted annotations.
pub(crate) fn encode(
    tasks: &[Task],
    order: &[TaskId],
    map: &MindMap,
    annotations: &[ServiceAnnotation],
    service_links: &[ServiceLink],
    store: [u8; 16],
) -> Result<Vec<u8>, PlanError> {
    let board = encode_board(tasks, order)?;
    let layout = map::encode(map, store, tasks)?;
    let annotations = services::encode(annotations)?;
    let links = links::encode(service_links)?;
    let v4_len = 4 + board.len() + layout.len();
    let mut payload = Vec::with_capacity(4 + v4_len + annotations.len() + links.len());
    payload.extend(u32::try_from(v4_len).map_err(|_| Limit)?.to_le_bytes());
    payload.extend(u32::try_from(board.len()).map_err(|_| Limit)?.to_le_bytes());
    payload.extend_from_slice(&board);
    payload.extend_from_slice(&layout);
    payload.extend_from_slice(&annotations);
    payload.extend_from_slice(&links);
    Ok(payload)
}

fn split_section(bytes: &[u8]) -> Result<(&[u8], &[u8]), PlanError> {
    let (length, rest) = bytes.split_first_chunk().ok_or(Damaged)?;
    rest.split_at_checked(u32::from_le_bytes(*length) as usize)
        .ok_or(Damaged)
}

pub(crate) fn decode(bytes: &[u8], version: u8, store: [u8; 16]) -> Result<Payload, PlanError> {
    if bytes.len() > payload_limit(version)? {
        return Err(Damaged);
    }
    if version <= 3 {
        let (tasks, order) = decode_board(bytes, version, store)?;
        return Ok(Payload {
            tasks,
            order,
            ..Payload::default()
        });
    }
    let (v4, tail) = if version == 4 {
        (bytes, &[][..])
    } else {
        split_section(bytes)?
    };
    if v4.len() > MAX_V4_PAYLOAD {
        return Err(Damaged);
    }
    let (board, layout) = split_section(v4)?;
    let (tasks, order) = decode_board(board, 3, store)?;
    let map = map::decode(layout, store, &tasks)?;
    let mut payload = Payload {
        tasks,
        order,
        map,
        ..Payload::default()
    };
    let mut input = Reader(tail);
    if version >= 5 {
        payload.annotations = services::read_annotations(&mut input)?;
    }
    if version >= 6 {
        payload.service_links = links::decode(input.0, store, &payload.tasks, &payload.map)?;
    } else if !input.0.is_empty() {
        return Err(Damaged);
    }
    Ok(payload)
}

/// V3 keeps the entire v2 task payload followed by one insertion index per
/// card. The suffix has its own budget so even a full v2 plan can migrate.
fn encode_board(tasks: &[Task], order: &[TaskId]) -> Result<Vec<u8>, PlanError> {
    if tasks.len() > MAX_TASKS || order.len() != tasks.len() {
        return Err(Damaged);
    }
    let mut bytes = encode_tasks(tasks)?;
    let start = bytes.len();
    for id in order {
        let index = id.number.checked_sub(1).ok_or(Damaged)?;
        bytes.push(u8::try_from(index).map_err(|_| Damaged)?);
    }
    // A stale or foreign ID can still have a valid insertion number.
    if expand_order(tasks, &bytes[start..])? != order {
        return Err(Damaged);
    }
    Ok(bytes)
}

fn expand_order(tasks: &[Task], indices: &[u8]) -> Result<Vec<TaskId>, PlanError> {
    let mut seen = [false; MAX_TASKS];
    let mut previous = 0;
    let mut order = Vec::with_capacity(tasks.len());
    for &index in indices {
        let index = usize::from(index);
        let task = tasks.get(index).ok_or(Damaged)?;
        let stage = STAGES
            .iter()
            .position(|s| *s == task.stage)
            .ok_or(Damaged)?;
        if seen[index] || stage < previous {
            return Err(Damaged);
        }
        seen[index] = true;
        previous = stage;
        order.push(task.id);
    }
    Ok(order)
}

fn decode_board(
    bytes: &[u8],
    version: u8,
    store: [u8; 16],
) -> Result<(Vec<Task>, Vec<TaskId>), PlanError> {
    if bytes.len() > payload_limit(version)? {
        return Err(Damaged);
    }
    if version == 3 {
        let count = Reader(bytes).count(MAX_TASKS)?;
        let end = bytes.len().checked_sub(count).ok_or(Damaged)?;
        let (content, indices) = bytes.split_at(end);
        let tasks = decode_tasks(content, 2, store)?;
        let order = expand_order(&tasks, indices)?;
        return Ok((tasks, order));
    }
    let tasks = decode_tasks(bytes, version, store)?;
    let mut order = Vec::with_capacity(tasks.len());
    for stage in STAGES {
        order.extend(tasks.iter().filter(|t| t.stage == stage).map(Task::id));
    }
    Ok((tasks, order))
}

pub(super) fn encode_tasks(tasks: &[Task]) -> Result<Vec<u8>, PlanError> {
    let mut out = Writer::<MAX_PAYLOAD>(Vec::new());
    out.count(tasks.len())?;
    for (index, task) in tasks.iter().enumerate() {
        // The ordinal remains part of the ID. Reordering would silently relink cards.
        if task.id.number != index as u64 + 1 || task.id.store != tasks[0].id.store {
            return Err(Damaged);
        }
        out.put(&task.id.creation.to_le_bytes())?;
        out.text(&task.title)?;
        out.text(&task.goal)?;
        out.tag(&task.stage, &STAGES)?;
        out.put(&[u8::from(task.blocker.is_some())])?;
        if let Some(reason) = &task.blocker {
            out.text(reason)?;
        }
        out.count(task.checks.len())?;
        for check in &task.checks {
            out.text(&check.text)?;
            match &check.state {
                CheckState::Pending => out.put(&[0])?,
                CheckState::Verified => out.put(&[1])?,
                CheckState::Unresolved(reason) => {
                    out.put(&[2])?;
                    out.text(reason)?;
                }
            }
        }
        out.count(task.links.len())?;
        for link in &task.links {
            out.text(link.path.to_str().ok_or(Damaged)?)?;
            out.put(&link.file)?;
            out.put(&link.revision.to_le_bytes())?;
            for offset in [link.span.start, link.span.end] {
                out.put(&u32::try_from(offset).map_err(|_| Limit)?.to_le_bytes())?;
            }
        }
        out.count(task.attempts.len())?;
        for attempt in &task.attempts {
            out.put(&attempt.log)?;
            out.put(&attempt.number.to_le_bytes())?;
            out.put(&attempt.revision.to_le_bytes())?;
            out.tag(&attempt.outcome, OUTCOMES)?;
        }
    }
    Ok(out.0)
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], PlanError> {
        let (value, rest) = self.0.split_first_chunk().ok_or(Damaged)?;
        self.0 = rest;
        Ok(*value)
    }

    fn count(&mut self, limit: usize) -> Result<usize, PlanError> {
        let n = usize::from(u16::from_le_bytes(self.take()?));
        (n <= limit).then_some(n).ok_or(Damaged)
    }

    fn byte(&mut self) -> Result<u8, PlanError> {
        Ok(self.take::<1>()?[0])
    }

    fn string(&mut self, limit: usize) -> Result<&'a str, PlanError> {
        let len = self.count(limit)?;
        let (raw, rest) = self.0.split_at_checked(len).ok_or(Damaged)?;
        self.0 = rest;
        str::from_utf8(raw).map_err(|_| Damaged)
    }

    fn text(&mut self, limit: usize) -> Result<String, PlanError> {
        let s = self.string(limit)?;
        validate_text(s, limit).map_err(|_| Damaged)?;
        Ok(s.to_owned())
    }

    fn tag<T: Copy>(&mut self, tags: &[T]) -> Result<T, PlanError> {
        tags.get(usize::from(self.byte()?)).copied().ok_or(Damaged)
    }

    fn link(&mut self) -> Result<FileLink, PlanError> {
        let path = PathBuf::from(self.string(MAX_PATH)?);
        validate_path(&path).map_err(|_| Damaged)?;
        let file = self.take()?;
        let revision = u64::from_le_bytes(self.take()?);
        let start = u32::from_le_bytes(self.take()?) as usize;
        let end = u32::from_le_bytes(self.take()?) as usize;
        if start > end || end > MAX_SPAN {
            return Err(Damaged);
        }
        Ok(FileLink {
            path,
            file,
            revision,
            span: start..end,
        })
    }
}

fn decode_tasks(bytes: &[u8], version: u8, store: [u8; 16]) -> Result<Vec<Task>, PlanError> {
    if !matches!(version, 1 | 2) {
        return Err(PlanError::UnsupportedVersion);
    }
    if bytes.len() > MAX_PAYLOAD {
        return Err(Damaged);
    }
    let mut input = Reader(bytes);
    let mut seen = BTreeSet::new();
    let mut tasks = Vec::new();
    for number in 1..=input.count(MAX_TASKS)? {
        let id = TaskId {
            store,
            number: number as u64,
            // Every migration of the same v1 card must yield the same identity.
            creation: if version == 1 {
                0
            } else {
                u64::from_le_bytes(input.take()?)
            },
        };
        let title = input.text(MAX_TITLE)?;
        let goal = input.text(MAX_TEXT)?;
        let stage = input.tag(&STAGES)?;
        let blocker = match input.byte()? {
            0 => None,
            1 => Some(input.text(MAX_TEXT)?),
            _ => return Err(Damaged),
        };
        let mut checks = Vec::new();
        for _ in 0..input.count(MAX_CHECKS)? {
            let text = input.text(MAX_TEXT)?;
            let state = match input.byte()? {
                0 => CheckState::Pending,
                1 => CheckState::Verified,
                2 if version == 2 => CheckState::Unresolved(input.text(MAX_TEXT)?),
                _ => return Err(Damaged),
            };
            checks.push(Check { text, state });
        }
        let mut links = Vec::new();
        for _ in 0..input.count(MAX_LINKS)? {
            let link = input.link()?;
            if links.contains(&link) {
                return Err(Damaged);
            }
            links.push(link);
        }
        let mut attempts = Vec::new();
        for _ in 0..input.count(MAX_ATTEMPTS)? {
            let log = input.take()?;
            let number = u64::from_le_bytes(input.take()?);
            if number == 0 || !seen.insert((log, number)) {
                return Err(Damaged);
            }
            attempts.push(Attempt {
                log,
                number,
                revision: u64::from_le_bytes(input.take()?),
                outcome: input.tag(OUTCOMES)?,
            });
        }
        tasks.push(Task {
            id,
            title,
            goal,
            stage,
            blocker,
            checks,
            links,
            attempts,
        });
    }
    if !input.0.is_empty() {
        return Err(Damaged);
    }
    Ok(tasks)
}

#[cfg(test)]
mod tests {
    use super::*;

    const STORE: [u8; 16] = [1; 16];
    // A v1 task in progress, no blocker, two checks, no links or attempts.
    const V1: &[u8] = b"\x01\0\x01\0T\x01\0G\x02\0\x02\0\x01\0A\0\x01\0B\x01\0\0\0\0";

    #[test]
    fn v3_keeps_task_bytes_in_insertion_order_and_validates_the_board_permutation() {
        let mut legacy = 3u16.to_le_bytes().to_vec();
        for stage in [0, 1, 0] {
            let start = legacy.len();
            legacy.extend(&V1[2..]);
            legacy[start + 6] = stage;
        }
        let (tasks, fallback) = decode_board(&legacy, 1, STORE).unwrap();
        let [first, second, third] = [tasks[0].id, tasks[1].id, tasks[2].id];
        assert_eq!(fallback, [first, third, second]);
        let v2 = encode_tasks(&tasks).unwrap();
        assert_eq!(decode_board(&v2, 2, STORE).unwrap().1, fallback);
        let order = [third, first, second];
        let bytes = encode_board(&tasks, &order).unwrap();
        assert_eq!(bytes, [&v2[..], &[2, 0, 1]].concat());
        let (loaded, restored) = decode_board(&bytes, 3, STORE).unwrap();
        assert!(loaded == tasks);
        assert_eq!(restored, order);

        // Missing, extra, duplicate, out-of-range and mixed-stage positions.
        for indices in [
            &[2, 0][..],
            &[2, 0, 1, 0],
            &[0, 0, 1],
            &[0, 3, 1],
            &[0, 1, 2],
        ] {
            let corrupt = [&v2[..], indices].concat();
            assert!(matches!(decode_board(&corrupt, 3, STORE), Err(Damaged)));
        }
        let wrong = TaskId {
            store: [2; 16],
            ..first
        };
        for invalid in [
            [first, second, third],
            [third, third, second],
            [wrong, third, second],
        ] {
            assert!(matches!(encode_board(&tasks, &invalid), Err(Damaged)));
        }
        assert!(matches!(encode_board(&tasks, &order[..2]), Err(Damaged)));
    }

    #[test]
    fn all_256_indices_fit_even_when_previous_task_content_fills_one_mebibyte() {
        // Each v2 task occupies 4096 bytes, less the two-byte count on the first.
        let mut tasks = Vec::new();
        for number in 1..=256 {
            let mut task = decode_tasks(V1, 1, STORE).unwrap().pop().unwrap();
            task.id.number = number;
            task.goal = "x".repeat(MAX_TEXT);
            task.checks[0].text = "y".repeat(if number == 1 { 2018 } else { 2020 });
            tasks.push(task);
        }
        let v2 = encode_tasks(&tasks).unwrap();
        assert_eq!(v2.len(), MAX_PAYLOAD);
        let (original, mut order) = decode_board(&v2, 2, STORE).unwrap();
        order.reverse();
        let mut bytes = encode_board(&original, &order).unwrap();
        assert_eq!(bytes.len(), MAX_PAYLOAD + 256);
        assert_eq!(&bytes[..MAX_PAYLOAD], &v2);
        assert_eq!(bytes[MAX_PAYLOAD], 255);
        let (loaded, actual) = decode_board(&bytes, 3, STORE).unwrap();
        assert!(loaded == tasks);
        assert_eq!(actual, order);
        bytes.push(0);
        assert!(matches!(decode_board(&bytes, 3, STORE), Err(Damaged)));
    }

    #[test]
    fn a_known_v1_payload_migrates_without_changing_identity_or_check_status() {
        let tasks = decode_tasks(V1, 1, STORE).unwrap();
        assert_eq!(tasks.len(), 1);
        let task = &tasks[0];
        assert_eq!(
            task.id,
            TaskId {
                store: STORE,
                number: 1,
                creation: 0,
            }
        );
        assert_eq!(task.stage, Stage::InProgress);
        assert_eq!(task.checks[0].state, CheckState::Pending);
        assert_eq!(task.checks[1].state, CheckState::Verified);
        let bytes = encode_tasks(&tasks).unwrap();
        assert_eq!(bytes, [&V1[..2], &[0; 8], &V1[2..]].concat());
        assert!(decode_tasks(&bytes, 2, STORE).unwrap() == tasks);
        assert!(matches!(
            decode(&bytes, CURRENT + 1, STORE),
            Err(PlanError::UnsupportedVersion)
        ));
    }

    #[test]
    fn creation_distinguishes_v2_tasks_with_the_same_workspace_and_number() {
        let mut tasks = decode_tasks(V1, 1, STORE).unwrap();
        tasks[0].id.creation = 0x0807_0605_0403_0201;
        let bytes = encode_tasks(&tasks).unwrap();
        assert_eq!(bytes[2..10], [1, 2, 3, 4, 5, 6, 7, 8]);
        let first = decode_tasks(&bytes, 2, STORE).unwrap();
        tasks[0].id.creation += 1;
        let second = decode_tasks(&encode_tasks(&tasks).unwrap(), 2, STORE).unwrap();
        assert_eq!(first[0].id.number(), second[0].id.number());
        assert_ne!(first[0].id, second[0].id);
    }

    #[test]
    fn migration_refuses_growth_beyond_the_limit_without_losing_a_task() {
        // Each v1 task occupies 4095 bytes. Its v2 identity adds eight more.
        let mut bytes = 256u16.to_le_bytes().to_vec();
        for _ in 0..256 {
            bytes.extend([1, 0, b'T']);
            bytes.extend(2048u16.to_le_bytes());
            bytes.extend([b'g'; 2048]);
            bytes.extend([0, 0, 1, 0]);
            bytes.extend(2031u16.to_le_bytes());
            bytes.extend([b'c'; 2031]);
            bytes.extend([0; 5]);
        }
        assert_eq!(bytes.len(), 2 + 256 * 4095);
        let tasks = decode_tasks(&bytes, 1, STORE).unwrap();
        assert!(matches!(encode_tasks(&tasks), Err(Limit)));
        assert_eq!(tasks.len(), 256);
        assert!(tasks == decode_tasks(&bytes, 1, STORE).unwrap());
    }

    #[test]
    fn complete_v2_records_preserve_utf8_and_reject_every_partial_read() {
        let mut tasks = decode_tasks(V1, 1, STORE).unwrap();
        let task = &mut tasks[0];
        task.blocker = Some("Waiting for café".into());
        task.checks[0].state = CheckState::Unresolved("再確認".into());
        task.links.push(FileLink {
            path: "compose.yaml".into(),
            file: [2; 16],
            revision: 42,
            span: 10..MAX_SPAN,
        });
        task.attempts.push(Attempt {
            log: [3; 16],
            number: u64::MAX,
            revision: 41,
            outcome: Outcome::Explained,
        });
        let mut bytes = encode_tasks(&tasks).unwrap();
        let loaded = decode_tasks(&bytes, 2, STORE).unwrap();
        assert!(loaded == tasks);
        assert_eq!(encode_tasks(&loaded).unwrap(), bytes);
        // A v1 reader must refuse the new check tag even without the creation field.
        let legacy = [&bytes[..2], &bytes[10..]].concat();
        assert!(matches!(decode_tasks(&legacy, 1, STORE), Err(Damaged)));
        for end in 0..bytes.len() {
            assert!(matches!(
                decode_tasks(&bytes[..end], 2, STORE),
                Err(PlanError::Damaged)
            ));
        }
        bytes.push(0);
        assert!(matches!(
            decode_tasks(&bytes, 2, STORE),
            Err(PlanError::Damaged)
        ));
    }

    #[test]
    fn reject_invalid_lengths_text_tags_and_collection_counts() {
        for offset in [1, 3, 4, 8, 9, 11, 15, 21, 23] {
            let mut bytes = V1.to_vec();
            bytes[offset] = 0xff;
            assert!(matches!(decode_tasks(&bytes, 1, STORE), Err(Damaged)));
        }
        let mut bytes = V1.to_vec();
        bytes[7] = 0;
        assert!(matches!(decode_tasks(&bytes, 1, STORE), Err(Damaged)));
    }

    #[test]
    fn links_must_be_relative_unique_and_bounded() {
        let payload = |path: &str, start: u32, end: u32, count: u16| {
            let mut bytes = V1[..20].to_vec();
            bytes.extend(count.to_le_bytes());
            for _ in 0..count {
                bytes.extend((path.len() as u16).to_le_bytes());
                bytes.extend(path.as_bytes());
                bytes.extend([1; 16]);
                bytes.extend(42u64.to_le_bytes());
                bytes.extend(start.to_le_bytes());
                bytes.extend(end.to_le_bytes());
            }
            bytes.extend(0u16.to_le_bytes());
            decode_tasks(&bytes, 1, STORE)
        };
        assert!(payload("file", 0, 0, 1).is_ok());
        for malformed in [
            payload("../file", 0, 1, 1),
            payload("file", 2, 1, 1),
            payload("file", 0, MAX_SPAN as u32 + 1, 1),
            payload("file", 0, 1, 2),
        ] {
            assert!(matches!(malformed, Err(Damaged)));
        }
    }

    #[test]
    fn attempt_identity_includes_the_log_and_is_unique_across_tasks() {
        let payload = |log: u8, number: u64, outcome: u8| {
            let mut bytes = 2u16.to_le_bytes().to_vec();
            for (log, number, outcome) in [(1, 1, 0), (log, number, outcome)] {
                bytes.extend(&V1[2..22]);
                bytes.extend(1u16.to_le_bytes());
                bytes.extend([log; 16]);
                bytes.extend(number.to_le_bytes());
                bytes.extend(0u64.to_le_bytes());
                bytes.push(outcome);
            }
            decode_tasks(&bytes, 1, STORE)
        };
        let mut tasks = payload(2, 1, 1).unwrap();
        assert_eq!(tasks[1].id.number(), 2);
        tasks.swap(0, 1);
        assert!(matches!(encode_tasks(&tasks), Err(Damaged)));
        assert!(matches!(payload(1, 1, 1), Err(Damaged)));
        assert!(matches!(payload(2, 0, 0), Err(Damaged)));
        assert!(matches!(payload(2, 1, 7), Err(Damaged)));
    }

    #[test]
    fn a_full_mebibyte_round_trips_but_one_extra_title_byte_is_refused() {
        let mut tasks = Vec::new();
        for number in 1..=8 {
            let mut task = decode_tasks(V1, 1, STORE).unwrap().pop().unwrap();
            task.id.number = number;
            task.checks = (0..MAX_CHECKS)
                .map(|_| Check {
                    text: "x".repeat(MAX_TEXT),
                    state: CheckState::Unresolved("y".repeat(MAX_TEXT)),
                })
                .collect();
            tasks.push(task);
        }
        // Adjust one field to land exactly on the aggregate limit.
        tasks[0].checks[0].text = "x".into();
        let spare = MAX_PAYLOAD - encode_tasks(&tasks).unwrap().len();
        tasks[0].checks[0].text = "x".repeat(1 + spare);
        let mut bytes = encode_tasks(&tasks).unwrap();
        assert_eq!(bytes.len(), MAX_PAYLOAD);
        assert!(decode_tasks(&bytes, 2, STORE).unwrap() == tasks);

        tasks[0].title = "TT".into();
        assert!(matches!(encode_tasks(&tasks), Err(Limit)));
        bytes[10] = 2;
        bytes.insert(12, b'T');
        assert!(matches!(decode_tasks(&bytes, 2, STORE), Err(Damaged)));
    }
}
