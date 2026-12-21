//! One-shot test rendezvous on the worker thread that owns this journal.
use std::cell::{Cell, RefCell};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, SyncSender};
use std::time::{Duration, Instant};

thread_local! {
    static AFTER_SYNC: Cell<Option<SyncFault>> = const { Cell::new(None) };
    static ARMED: RefCell<Option<Probe>> = const { RefCell::new(None) };
    // Stays on the session thread while the journal probe moves to its helper.
    static PROJECT: RefCell<Option<ProjectRead>> = const { RefCell::new(None) };
    static CONSUMED: Cell<Option<usize>> = const { Cell::new(None) };
    static NAVIGATION: RefCell<Option<Vec<(Stage, Instant)>>> = const { RefCell::new(None) };
    static CHECKPOINT: RefCell<Option<Vec<Instant>>> = const { RefCell::new(None) };
}

#[derive(Clone, Copy)]
pub(in crate::workspace) enum SyncFault {
    LostReply,
    Truncated,
}

pub(in crate::workspace) fn fail_next_sync(fault: SyncFault) {
    assert!(AFTER_SYNC.replace(Some(fault)).is_none());
}

pub(super) fn after_sync(file: &File) -> io::Result<()> {
    match AFTER_SYNC.take() {
        None => Ok(()),
        Some(SyncFault::LostReply) => Err(io::Error::other("simulated failure after sync")),
        Some(SyncFault::Truncated) => {
            file.set_len(1)?;
            file.sync_all()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Checkpoint {
    Reading,
    Verified,
    Decoded,
    SecondHeader,
    Encoding,
    Payload,
    Encoded,
    Writing,
    Syncing,
}

use Checkpoint::*;
// The first header and the end of sync already have rendezvous timestamps.
const STEPS: [Checkpoint; 12] = [
    Reading,
    Verified,
    Decoded,
    Reading,
    SecondHeader,
    Verified,
    Decoded,
    Encoding,
    Payload,
    Encoded,
    Writing,
    Syncing,
];

pub(in crate::workspace) fn begin_checkpoint() {
    assert!(
        CHECKPOINT
            .replace(Some(Vec::with_capacity(STEPS.len())))
            .is_none()
    );
}

pub(super) fn mark(point: Checkpoint) {
    CHECKPOINT.with_borrow_mut(|trace| {
        if let Some(times) = trace {
            assert_eq!(STEPS[times.len()], point);
            times.push(Instant::now());
        }
    });
}

pub(in crate::workspace) fn checkpoint_times() -> [Instant; STEPS.len()] {
    CHECKPOINT.take().unwrap().try_into().unwrap()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::workspace) enum Stage {
    Opened,
    Read,
    Validated,
    Compared,
    Resolved,
}

pub(in crate::workspace) fn stage(stage: Stage) {
    NAVIGATION.with_borrow_mut(|slot| {
        if let Some(times) = slot {
            assert!(times.len() < 5);
            times.push((stage, Instant::now()));
        }
    });
}

pub(in crate::workspace) fn profile_navigation<T>(run: impl FnOnce() -> T) -> (T, [Instant; 5]) {
    assert!(NAVIGATION.replace(Some(Vec::with_capacity(5))).is_none());
    let result = run();
    let trace = NAVIGATION.take().unwrap();
    let mut steps = trace.into_iter();
    use Stage::*;
    let times = [Opened, Read, Validated, Compared, Resolved].map(|expected| {
        let (actual, time) = steps.next().unwrap();
        assert_eq!(actual, expected);
        time
    });
    (result, times)
}

pub(in crate::workspace) fn consumed() -> Option<usize> {
    CONSUMED.get()
}

pub(in crate::workspace) fn progress(bytes: usize) {
    CONSUMED.set(Some(bytes));
    pause_at(Point::Read(bytes));
}

pub(in crate::workspace) const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::workspace) enum Phase {
    Validate(u64),
    Encode(u64),
    Write,
}

// Both existing generations must be read in order before constructing the
// new record. Only the write measurement splits the normal write_all call.
pub(in crate::workspace) const PHASES: [Phase; 4] = [
    Phase::Validate(1),
    Phase::Validate(2),
    Phase::Encode(3),
    Phase::Write,
];

pub(in crate::workspace) struct Probe {
    pause_at: Phase,
    seen: usize,
    event: SyncSender<Instant>,
    resume: Receiver<()>,
    pause_before_sync: bool,
    delayed: Option<SyncSender<(Instant, Instant)>>,
    decoded: Option<SyncSender<()>>,
}

// Hand the same timed observation to the validation thread and back.
pub(in crate::workspace) fn transfer(probe: Option<Probe>) -> Option<Probe> {
    ARMED.replace(probe)
}

pub(in crate::workspace) fn arm(pause_at: Phase, event: SyncSender<Instant>, resume: Receiver<()>) {
    CONSUMED.set(None);
    let probe = Probe {
        pause_at,
        seen: 0,
        event,
        resume,
        pause_before_sync: false,
        delayed: None,
        decoded: None,
    };
    assert!(ARMED.replace(Some(probe)).is_none());
}

pub(in crate::workspace) fn arm_slow_write(event: SyncSender<Instant>, resume: Receiver<()>) {
    arm(Phase::Write, event, resume);
    ARMED.with_borrow_mut(|armed| armed.as_mut().unwrap().pause_before_sync = true);
}

struct ProjectRead {
    path: PathBuf,
    edges: SyncSender<Instant>,
    resume: Receiver<()>,
    point: Point,
}

pub(in crate::workspace) const CHUNK: usize = 64 * 1024;
pub(in crate::workspace) const PREFIX: usize = 4096;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(in crate::workspace) enum Point {
    Read(usize),
    BeforeCommit,
}

pub(in crate::workspace) fn pause_at(point: Point) {
    if point == Point::BeforeCommit {
        stage(Stage::Resolved);
    }
    if PROJECT.with_borrow(|probe| probe.as_ref().is_some_and(|p| p.point == point)) {
        let read = PROJECT.take().unwrap();
        read.edges.try_send(Instant::now()).unwrap();
        read.resume.recv_timeout(TIMEOUT).unwrap();
        read.edges.try_send(Instant::now()).unwrap();
    }
}

pub(in crate::workspace) fn block_project_read(
    path: PathBuf,
    edges: SyncSender<Instant>,
    resume: Receiver<()>,
    decoded: Option<SyncSender<()>>,
    point: Point,
) {
    if let Some(decoded) = decoded {
        ARMED.with_borrow_mut(|armed| armed.as_mut().unwrap().decoded = Some(decoded));
    }
    let read = ProjectRead {
        path,
        edges,
        resume,
        point,
    };
    assert!(PROJECT.replace(Some(read)).is_none());
}

// Split a single bounded read. Keep its prefix, handle, byte limit and all
// post-read identity and content checks intact.
pub(in crate::workspace) fn project_read(
    path: &Path,
    replacing: bool,
    reader: &mut io::Take<&File>,
    bytes: &mut Vec<u8>,
) -> io::Result<()> {
    PROJECT.with_borrow(|probe| {
        if let Some(read) = probe {
            assert!(!replacing && path == read.path && bytes.is_empty());
            bytes.resize(PREFIX, 0);
            reader.read_exact(bytes)?;
        }
        Ok(())
    })
}

pub(in crate::workspace) fn slow_second_read(delayed: SyncSender<(Instant, Instant)>) {
    ARMED.with_borrow_mut(|armed| armed.as_mut().unwrap().delayed = Some(delayed));
}

pub(super) fn before_read() {
    mark(Reading);
    ARMED.with_borrow(|armed| {
        if let Some(probe) = armed
            && probe.seen == 1
            && let Some(report) = &probe.delayed
        {
            let start = Instant::now();
            std::thread::sleep(Duration::from_millis(50));
            report.try_send((start, Instant::now())).unwrap();
        }
    });
}

pub(super) fn validated() {
    ARMED.with_borrow_mut(|armed| {
        let Some(probe) = armed else { return };
        if let Some(decoded) = probe.decoded.take() {
            assert_eq!(probe.seen, 2);
            decoded.try_send(()).unwrap();
        }
        if probe.delayed.is_some() {
            eprintln!("validation_sample_end");
        }
    });
}

pub(super) fn reach(phase: Phase) {
    if phase == Phase::Validate(2) {
        mark(SecondHeader);
    }
    ARMED.with_borrow_mut(|armed| {
        if let Some(probe) = armed {
            probe.reach(phase);
        }
    });
}

pub(super) fn begin_write<'a>(
    file: &mut File,
    bytes: &'a [u8],
) -> io::Result<(&'a [u8], Option<Probe>)> {
    let Some(mut probe) = ARMED.take() else {
        return Ok((bytes, None));
    };
    assert!(bytes.starts_with(b"RSTREC01") && bytes.len() > 4096);
    let mut tail = bytes;
    if probe.pause_at == Phase::Write {
        file.write_all(&bytes[..4096])?;
        tail = &bytes[4096..];
    }
    probe.reach(Phase::Write);
    mark(Writing);
    Ok((tail, Some(probe)))
}

impl Probe {
    fn reach(&mut self, phase: Phase) {
        assert_eq!(PHASES[self.seen], phase);
        self.seen += 1;
        if phase == self.pause_at {
            if self.delayed.is_some() {
                eprintln!("validation_sample_start");
            }
            self.pause();
        }
    }

    fn pause(&self) {
        self.event.try_send(Instant::now()).unwrap();
        self.resume.recv_timeout(TIMEOUT).unwrap();
        self.event.try_send(Instant::now()).unwrap();
    }

    pub(super) fn before_sync(&self) {
        if self.pause_before_sync {
            self.pause();
        }
    }

    pub(super) fn synced(self) {
        assert_eq!(self.seen, PHASES.len());
        self.event.try_send(Instant::now()).unwrap();
    }
}
