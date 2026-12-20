//! One-shot test rendezvous on the worker thread that owns this journal.
use std::cell::RefCell;
use std::fs::File;
use std::io::{self, Write};
use std::sync::mpsc::{Receiver, SyncSender};
use std::time::{Duration, Instant};

thread_local! {
    static ARMED: RefCell<Option<Probe>> = const { RefCell::new(None) };
}

pub(in crate::workspace) const TIMEOUT: Duration = Duration::from_secs(30);

pub(super) struct Probe {
    event: SyncSender<Instant>,
    resume: Receiver<()>,
}

pub(in crate::workspace) fn arm(event: SyncSender<Instant>, resume: Receiver<()>) {
    assert!(ARMED.replace(Some(Probe { event, resume })).is_none());
}

pub(super) fn after_prefix<'a>(
    file: &mut File,
    bytes: &'a [u8],
) -> io::Result<(&'a [u8], Option<Probe>)> {
    let Some(probe) = ARMED.take() else {
        return Ok((bytes, None));
    };
    assert!(bytes.starts_with(b"RSTREC01") && bytes.len() > 4096);
    let (head, tail) = bytes.split_at(4096);
    file.write_all(head)?;
    probe.event.send(Instant::now()).unwrap();
    probe.resume.recv_timeout(TIMEOUT).unwrap();
    probe.event.send(Instant::now()).unwrap();
    Ok((tail, Some(probe)))
}

impl Probe {
    pub(super) fn synced(self) {
        self.event.send(Instant::now()).unwrap();
    }
}
