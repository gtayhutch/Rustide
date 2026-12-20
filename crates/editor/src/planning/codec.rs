//! Versioned planning payload. The workspace owns the outer record and checksum.
use super::*;
use PlanError::{Damaged, Limit};
use std::collections::BTreeSet;

// Indices are stable wire tags, independent of enum declaration order.
const STAGES: &[Stage] = &[
    Stage::Backlog,
    Stage::Ready,
    Stage::InProgress,
    Stage::Review,
    Stage::Done,
];
const OUTCOMES: &[Outcome] = &[
    Outcome::Accepted,
    Outcome::Rejected,
    Outcome::Cancelled,
    Outcome::Interrupted,
    Outcome::Failed,
    Outcome::Paused,
    Outcome::Explained,
];

struct Writer(Vec<u8>);

impl Writer {
    fn put(&mut self, bytes: &[u8]) -> Result<(), PlanError> {
        if bytes.len() > MAX_PAYLOAD - self.0.len() {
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

pub(crate) fn encode(tasks: &[Task]) -> Result<Vec<u8>, PlanError> {
    let mut out = Writer(Vec::new());
    out.count(tasks.len())?;
    for (index, task) in tasks.iter().enumerate() {
        // The ordinal remains part of the ID. Reordering would silently relink cards.
        if task.id.number != index as u64 + 1 || task.id.store != tasks[0].id.store {
            return Err(Damaged);
        }
        out.put(&task.id.creation.to_le_bytes())?;
        out.text(&task.title)?;
        out.text(&task.goal)?;
        out.tag(&task.stage, STAGES)?;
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

pub(crate) fn decode(bytes: &[u8], version: u8, store: [u8; 16]) -> Result<Vec<Task>, PlanError> {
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
        let stage = input.tag(STAGES)?;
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
    fn a_known_v1_payload_migrates_without_changing_identity_or_check_status() {
        let tasks = decode(V1, 1, STORE).unwrap();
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
        let bytes = encode(&tasks).unwrap();
        assert_eq!(bytes, [&V1[..2], &[0; 8], &V1[2..]].concat());
        assert!(decode(&bytes, 2, STORE).unwrap() == tasks);
        assert!(matches!(
            decode(&bytes, 3, STORE),
            Err(PlanError::UnsupportedVersion)
        ));
    }

    #[test]
    fn creation_distinguishes_v2_tasks_with_the_same_workspace_and_number() {
        let mut tasks = decode(V1, 1, STORE).unwrap();
        tasks[0].id.creation = 0x0807_0605_0403_0201;
        let bytes = encode(&tasks).unwrap();
        assert_eq!(bytes[2..10], [1, 2, 3, 4, 5, 6, 7, 8]);
        let first = decode(&bytes, 2, STORE).unwrap();
        tasks[0].id.creation += 1;
        let second = decode(&encode(&tasks).unwrap(), 2, STORE).unwrap();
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
        let tasks = decode(&bytes, 1, STORE).unwrap();
        assert!(matches!(encode(&tasks), Err(Limit)));
        assert_eq!(tasks.len(), 256);
        assert!(tasks == decode(&bytes, 1, STORE).unwrap());
    }

    #[test]
    fn complete_v2_records_preserve_utf8_and_reject_every_partial_read() {
        let mut tasks = decode(V1, 1, STORE).unwrap();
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
        let mut bytes = encode(&tasks).unwrap();
        let loaded = decode(&bytes, 2, STORE).unwrap();
        assert!(loaded == tasks);
        assert_eq!(encode(&loaded).unwrap(), bytes);
        // A v1 reader must refuse the new check tag even without the creation field.
        let legacy = [&bytes[..2], &bytes[10..]].concat();
        assert!(matches!(decode(&legacy, 1, STORE), Err(Damaged)));
        for end in 0..bytes.len() {
            assert!(matches!(
                decode(&bytes[..end], 2, STORE),
                Err(PlanError::Damaged)
            ));
        }
        bytes.push(0);
        assert!(matches!(decode(&bytes, 2, STORE), Err(PlanError::Damaged)));
    }

    #[test]
    fn reject_invalid_lengths_text_tags_and_collection_counts() {
        for offset in [1, 3, 4, 8, 9, 11, 15, 21, 23] {
            let mut bytes = V1.to_vec();
            bytes[offset] = 0xff;
            assert!(matches!(decode(&bytes, 1, STORE), Err(Damaged)));
        }
        let mut bytes = V1.to_vec();
        bytes[7] = 0;
        assert!(matches!(decode(&bytes, 1, STORE), Err(Damaged)));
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
            decode(&bytes, 1, STORE)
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
            decode(&bytes, 1, STORE)
        };
        let mut tasks = payload(2, 1, 1).unwrap();
        assert_eq!(tasks[1].id.number(), 2);
        tasks.swap(0, 1);
        assert!(matches!(encode(&tasks), Err(Damaged)));
        assert!(matches!(payload(1, 1, 1), Err(Damaged)));
        assert!(matches!(payload(2, 0, 0), Err(Damaged)));
        assert!(matches!(payload(2, 1, 7), Err(Damaged)));
    }

    #[test]
    fn a_full_mebibyte_round_trips_but_one_extra_title_byte_is_refused() {
        let mut tasks = Vec::new();
        for number in 1..=8 {
            let mut task = decode(V1, 1, STORE).unwrap().pop().unwrap();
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
        let spare = MAX_PAYLOAD - encode(&tasks).unwrap().len();
        tasks[0].checks[0].text = "x".repeat(1 + spare);
        let mut bytes = encode(&tasks).unwrap();
        assert_eq!(bytes.len(), MAX_PAYLOAD);
        assert!(decode(&bytes, 2, STORE).unwrap() == tasks);

        tasks[0].rename("TT").unwrap();
        assert!(matches!(encode(&tasks), Err(Limit)));
        bytes[10] = 2;
        bytes.insert(12, b'T');
        assert!(matches!(decode(&bytes, 2, STORE), Err(Damaged)));
    }
}
