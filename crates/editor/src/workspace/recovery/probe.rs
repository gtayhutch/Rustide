//! One-shot test rendezvous on the worker thread that owns this journal.
use std::cell::RefCell;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, SyncSender};
use std::time::{Duration, Instant};

thread_local! {
    static ARMED: RefCell<Option<Probe>> = const { RefCell::new(None) };
    // Stays on the session thread while the journal probe moves to its helper.
    static PROJECT: RefCell<Option<ProjectRead>> = const { RefCell::new(None) };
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
    delayed: Option<SyncSender<(Instant, Instant)>>,
    decoded: Option<SyncSender<()>>,
}

// Hand the same timed observation to the validation thread and back.
pub(in crate::workspace) fn transfer(probe: Option<Probe>) -> Option<Probe> {
    ARMED.replace(probe)
}

pub(in crate::workspace) fn arm(pause_at: Phase, event: SyncSender<Instant>, resume: Receiver<()>) {
    let probe = Probe {
        pause_at,
        seen: 0,
        event,
        resume,
        delayed: None,
        decoded: None,
    };
    assert!(ARMED.replace(Some(probe)).is_none());
}

struct ProjectRead {
    path: PathBuf,
    edges: SyncSender<Instant>,
    resume: Receiver<()>,
}

pub(in crate::workspace) fn block_project_read(
    path: PathBuf,
    edges: SyncSender<Instant>,
    resume: Receiver<()>,
    decoded: SyncSender<()>,
) {
    ARMED.with_borrow_mut(|armed| armed.as_mut().unwrap().decoded = Some(decoded));
    let read = ProjectRead {
        path,
        edges,
        resume,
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
    if let Some(read) = PROJECT.take() {
        assert!(!replacing && path == read.path && bytes.is_empty());
        bytes.resize(4096, 0);
        reader.read_exact(bytes)?;
        read.edges.try_send(Instant::now()).unwrap();
        read.resume.recv_timeout(TIMEOUT).unwrap();
        read.edges.try_send(Instant::now()).unwrap();
    }
    Ok(())
}

pub(in crate::workspace) fn slow_second_read(delayed: SyncSender<(Instant, Instant)>) {
    ARMED.with_borrow_mut(|armed| armed.as_mut().unwrap().delayed = Some(delayed));
}

pub(super) fn before_read() {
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
            self.event.try_send(Instant::now()).unwrap();
            self.resume.recv_timeout(TIMEOUT).unwrap();
            self.event.try_send(Instant::now()).unwrap();
        }
    }

    pub(super) fn synced(self) {
        assert_eq!(self.seen, PHASES.len());
        self.event.try_send(Instant::now()).unwrap();
    }
}
