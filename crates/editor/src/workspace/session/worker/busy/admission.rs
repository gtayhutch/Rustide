//! All producers share this gate before the worker starts validating.
//! Only nonblocking queue operations run under the lock.
use super::super::Command;
use super::{
    Admission, DocumentId, FileError, RecoveryWorker, SearchResults, Session, State, overlap,
};
use std::sync::{
    Barrier, Mutex,
    mpsc::{Receiver, sync_channel},
};
use std::time::Instant;

#[derive(Default)]
struct Window {
    queued: usize,
    early: Option<overlap::Sender>,
}

pub(super) struct Host<'a> {
    worker: &'a mut RecoveryWorker,
    window: Mutex<Window>,
}

impl<'a> Host<'a> {
    pub(super) fn new(worker: &'a mut RecoveryWorker) -> Self {
        Self {
            worker,
            window: Mutex::default(),
        }
    }

    pub(super) fn offer(&self, port: overlap::Sender) {
        let mut window = self.window.lock().unwrap();
        // No ordinary work can retire between setup and the paused bank
        // read. Earlier accepted commands still own their queue positions.
        if window.queued == 0 {
            window.early = Some(port);
        }
    }

    fn enqueue<T: Send + 'static>(
        &self,
        run: impl FnOnce(&mut Session, usize) -> T + Send + 'static,
    ) -> Result<Receiver<T>, FileError> {
        let mut window = self.window.lock().unwrap();
        let ordinal = window.queued;
        let reply = self.worker.submit(move |s| run(s, ordinal))?;
        window.queued += 1;
        window.early = None;
        Ok(reply)
    }

    pub(super) fn submit<T: Send + 'static>(
        &self,
        run: impl FnOnce(&mut Session) -> T + Send + 'static,
    ) -> Result<Receiver<T>, FileError> {
        self.enqueue(move |s, _| run(s))
    }

    pub(super) fn stop(&self) -> Receiver<Result<(), FileError>> {
        let mut window = self.window.lock().unwrap();
        let (reply, status) = sync_channel(1);
        self.worker.commands.try_send(Command::Stop(reply)).unwrap();
        window.queued += 1;
        window.early = None;
        status
    }

    pub(super) fn navigate(&self, id: DocumentId, results: SearchResults) -> Admission {
        let mut window = self.window.lock().unwrap();
        let mut nav = overlap::Navigation { results, row: 0 };
        if let Some(port) = window.early.take() {
            match port.admit(nav) {
                Ok(reply) => return Ok(reply),
                Err(late) => nav = late,
            }
        }
        let reply = self.worker.submit(move |s| nav.run(s, id))?;
        window.queued += 1;
        Ok(reply)
    }

    pub(super) fn backlog(&self, id: DocumentId, edit: bool) -> Vec<Receiver<()>> {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let barrier = Barrier::new(3);
        let executed = Arc::new(AtomicUsize::new(0));
        std::thread::scope(|scope| {
            let producers: Vec<_> = (0..3)
                .map(|_| {
                    scope.spawn(|| {
                        let counter = executed.clone();
                        barrier.wait();
                        self.enqueue(move |s, ordinal| {
                            assert_eq!(counter.fetch_add(1, Ordering::Relaxed), ordinal);
                            if edit {
                                let mark = (4 + ordinal).to_string();
                                s.replace(id, 0..1, &mark).unwrap();
                                let due = Instant::now();
                                s.open[0].state = State::Pending { first: due, due };
                            }
                        })
                        .unwrap()
                    })
                })
                .collect();
            producers.into_iter().map(|p| p.join().unwrap()).collect()
        })
    }
}
