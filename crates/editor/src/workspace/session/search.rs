//! One opt-in workspace scanner per session. The recovery worker never waits
//! for a result. Only shutdown joins the scanner.
mod navigation;
mod scan;
pub(super) use navigation::Destination;

use super::{Explorer, FileError, Session};
use crate::workspace::{FileId, identity::Anchor};
use crate::{DocumentId, FindQuery, Snapshot};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

/// Bound the number of disk identities held by one search.
pub const MAX_SEARCH_FILES: usize = 64;
pub const MAX_SEARCH_HITS: usize = 1024;
pub const MAX_SEARCH_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SearchSource {
    /// Document identity and revision, including unsaved edits.
    Open(DocumentId, u64),
    /// A point-in-time observation. Recheck the file before navigating.
    Disk(FileId),
}

/// Positions use original UTF-8 bytes. Paths and text stay out of diagnostics.
pub struct SearchHit {
    pub path: Arc<Path>,
    pub source: SearchSource,
    pub range: Range<usize>,
    /// One-based, counting LF (including the LF in CRLF).
    pub line: usize,
    /// One-based UTF-8 byte column, not a display column.
    pub byte_column: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SearchLimit {
    Hits,
    Bytes,
    Entries,
    Files,
}

#[derive(Default)]
pub struct SearchPage {
    pub hits: Vec<SearchHit>,
    pub searched_files: usize,
    /// Includes excluded directory roots, links, unsupported and unreadable files.
    pub skipped_entries: usize,
    /// A bounded prefix cannot establish absence of further matches.
    pub limit: Option<SearchLimit>,
}

// One copy per matching disk file. The anchor prevents immediate identity
// reuse after deletion. Neither file handles nor bytes go to the view.
struct DiskMatch {
    anchor: Anchor,
    bytes: Vec<u8>,
}

struct Matches {
    page: Arc<SearchPage>,
    disk: Vec<DiskMatch>,
    query: FindQuery,
}

type Reply = Result<Matches, FileError>;

enum Delivery {
    Pending(Receiver<Reply>),
    Ready(Arc<Matches>),
    Finished,
}

// Every request has its own identity, even when two queries are identical.
// Retiring a request drops any queued page, including a late error.
struct Request {
    cancelled: AtomicBool,
    delivery: Mutex<Delivery>,
}

impl Request {
    fn check(&self) -> Result<(), FileError> {
        if self.cancelled.load(Ordering::Acquire) {
            Err(FileError::StaleSearch)
        } else {
            Ok(())
        }
    }

    fn cancel(&self) {
        let mut delivery = self.delivery.lock().unwrap_or_else(|e| e.into_inner());
        self.cancelled.store(true, Ordering::Release);
        *delivery = Delivery::Finished;
    }

    fn matches(&self) -> Result<Arc<Matches>, FileError> {
        let state = self.delivery.lock().map_err(|_| FileError::WorkerStopped)?;
        match &*state {
            Delivery::Ready(matches) => Ok(matches.clone()),
            _ => Err(FileError::StaleSearch),
        }
    }
}

/// Poll outside the recovery queue. A new query or document change retires
/// this ticket, including a result already delivered to the host.
pub struct SearchTicket(Arc<Request>);

impl SearchTicket {
    /// Cancel only this request. A delayed cancel cannot affect a newer query.
    pub fn cancel(&self) {
        self.0.cancel()
    }

    /// One completion at most. None means pending or already collected.
    pub fn try_take(&self) -> Result<Option<SearchResults>, FileError> {
        let mut slot = self
            .0
            .delivery
            .lock()
            .map_err(|_| FileError::WorkerStopped)?;
        self.0.check()?;
        let Delivery::Pending(receiver) = &*slot else {
            return Ok(None);
        };
        let result = match receiver.try_recv() {
            Ok(value) => value,
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => Err(FileError::WorkerStopped),
        };
        *slot = Delivery::Finished;
        let matches = result?;
        let page = matches.page.clone();
        *slot = Delivery::Ready(Arc::new(matches));
        Ok(Some(SearchResults {
            request: self.0.clone(),
            page,
        }))
    }
}

/// Check at the point of display, including after crossing a host event queue.
#[derive(Clone)]
pub struct SearchResults {
    request: Arc<Request>,
    page: Arc<SearchPage>,
}

impl SearchResults {
    pub fn page(&self) -> Result<&SearchPage, FileError> {
        self.request.check()?;
        Ok(&self.page)
    }
}

struct OpenText {
    path: PathBuf,
    id: FileId,
    // An oversized tab still masks its on-disk version without pinning its text.
    snapshot: Option<Snapshot>,
}

struct Job {
    request: Arc<Request>,
    reply: SyncSender<Reply>,
    explorer: Explorer,
    open: Vec<OpenText>,
    query: FindQuery,
}

pub(super) struct Worker {
    current: Option<Arc<Request>>,
    selected: Option<usize>,
    pending: Arc<Mutex<Option<Job>>>,
    wake: Option<SyncSender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    fn start(scan: impl Fn(&Job) -> Reply + Send + 'static) -> Result<Self, FileError> {
        let pending = Arc::new(Mutex::new(None::<Job>));
        let inbox = pending.clone();
        let (wake, signals) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("rustide-search".into())
            .spawn(move || {
                while signals.recv().is_ok() {
                    // Never hold the queue lock across I/O, scanning or delivery.
                    let Ok(mut guard) = inbox.lock() else { break };
                    let job = guard.take();
                    drop(guard);
                    if let Some(job) = job
                        && job.request.check().is_ok()
                    {
                        let result = scan(&job);
                        if job.request.check().is_ok() {
                            let _ = job.reply.try_send(result);
                        }
                    }
                }
            })?;
        Ok(Self {
            current: None,
            selected: None,
            pending,
            wake: Some(wake),
            thread: Some(thread),
        })
    }

    fn cancel(&mut self) {
        self.selected = None;
        if let Some(request) = self.current.take() {
            request.cancel();
        }
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
    }

    fn submit(
        &mut self,
        explorer: Explorer,
        open: Vec<OpenText>,
        query: FindQuery,
    ) -> Result<SearchTicket, FileError> {
        let (reply, receiver) = mpsc::sync_channel(1);
        let request = Arc::new(Request {
            cancelled: AtomicBool::new(false),
            delivery: Mutex::new(Delivery::Pending(receiver)),
        });
        let job = Job {
            request: request.clone(),
            reply,
            explorer,
            open,
            query,
        };
        *self.pending.lock().map_err(|_| FileError::WorkerStopped)? = Some(job);
        self.current = Some(request.clone());
        // A queued wake already covers the replacement. No request backlog.
        match self
            .wake
            .as_ref()
            .ok_or(FileError::WorkerStopped)?
            .try_send(())
        {
            Ok(()) | Err(TrySendError::Full(())) => Ok(SearchTicket(request)),
            Err(TrySendError::Disconnected(())) => {
                self.cancel();
                Err(FileError::WorkerStopped)
            }
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.cancel();
        self.wake.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Session {
    pub(super) fn current_results(&self) -> Result<SearchResults, FileError> {
        let request = self
            .search
            .as_ref()
            .and_then(|s| s.current.clone())
            .ok_or(FileError::StaleSearch)?;
        let page = request.matches()?.page.clone();
        Ok(SearchResults { request, page })
    }

    pub(super) fn is_current_search(&self, page: &SearchResults) -> bool {
        self.search
            .as_ref()
            .and_then(|s| s.current.as_ref())
            .is_some_and(|r| Arc::ptr_eq(r, &page.request))
            && page.page().is_ok()
    }

    pub(super) fn invalidate_search(&mut self) {
        if let Some(search) = &mut self.search {
            search.cancel();
        }
    }

    /// Explicit, case-sensitive workspace search. Invalid input also retires
    /// the previous request so clearing the field cannot resurrect its hits.
    pub fn search_workspace(&mut self, text: &str) -> Result<SearchTicket, FileError> {
        self.invalidate_commands();
        self.invalidate_search();
        let query = FindQuery::new(text).map_err(FileError::Find)?;
        let mut open = Vec::with_capacity(self.open.len());
        for tab in &self.open {
            let file = &tab.file;
            let path = file
                .path()
                .strip_prefix(self.explorer.root())
                .map_err(|_| FileError::OutsideWorkspace)?;
            let document = file.document();
            let snapshot = (document.text().len() <= crate::workspace::MAX_FILE_BYTES)
                .then(|| document.snapshot());
            open.push(OpenText {
                path: path.to_owned(),
                id: file.file_id(),
                snapshot,
            });
        }
        if self.search.is_none() {
            self.search = Some(Worker::start(scan::run)?);
        }
        self.search
            .as_mut()
            .ok_or(FileError::WorkerStopped)?
            .submit(self.explorer.clone(), open, query)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::{CheckpointState, CloseChoice, RecoveryWorker};
    use std::fs;
    use std::time::{Duration, Instant};

    #[test]
    fn blocked_scan_coalesces_typing_while_the_session_checkpoints() {
        let root = std::env::temp_dir();
        #[cfg(unix)]
        let root = root.canonicalize().unwrap();
        let root = root.join(format!("rustide-search-queue-{}", std::process::id()));
        let project = root.join("project");
        let private = root.join("private");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&project).unwrap();
        fs::create_dir(&private).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::write(project.join("note"), "base").unwrap();
        let mut host = RecoveryWorker::start(&project, &private).unwrap();
        let (ready, started) = mpsc::sync_channel(2);
        let (release, gate) = mpsc::sync_channel(1);
        let wait = Duration::from_secs(15);

        let (id, first) = host
            .submit(move |s| {
                let id = s.open_tab("note").unwrap();
                s.replace(id, 0..4, "draft").unwrap();
                s.search = Some(
                    Worker::start(move |job| {
                        ready.try_send(job.query.text().to_owned()).unwrap();
                        if job.query.text() == "first" {
                            gate.recv_timeout(wait).unwrap();
                            assert!(job.request.check().is_err());
                            // Even a noncooperative, late completion cannot publish.
                            return Err(FileError::NotRegular);
                        }
                        scan::run(job)
                    })
                    .unwrap(),
                );
                (id, s.search_workspace("first").unwrap())
            })
            .unwrap()
            .recv_timeout(wait)
            .unwrap();
        assert_eq!(started.recv_timeout(wait).unwrap(), "first");

        let last = host
            .submit(move |s| {
                for _ in 0..100 {
                    let _obsolete = s.search_workspace("middle").unwrap();
                }
                let ticket = s.search_workspace("draft").unwrap();
                s.service(Instant::now() + Duration::from_secs(6));
                assert!(matches!(s.status(id), Ok(CheckpointState::Protected)));
                ticket
            })
            .unwrap()
            .recv_timeout(wait)
            .unwrap();
        assert!(matches!(first.try_take(), Err(FileError::StaleSearch)));
        assert!(last.try_take().unwrap().is_none());
        release.send(()).unwrap();
        assert_eq!(started.recv_timeout(wait).unwrap(), "draft");
        let until = Instant::now() + wait;
        let results = loop {
            if let Some(done) = last.try_take().unwrap() {
                break done;
            }
            assert!(Instant::now() < until);
            thread::yield_now();
        };
        assert_eq!(results.page().unwrap().hits.len(), 1);
        host.submit(move |s| {
            let close = s.request_close(id).unwrap();
            s.close(close, CloseChoice::Discard).unwrap();
        })
        .unwrap()
        .recv_timeout(wait)
        .unwrap();
        assert!(matches!(results.page(), Err(FileError::StaleSearch)));
        host.shutdown().unwrap();
        assert_eq!(fs::read(project.join("note")).unwrap(), b"base");
        fs::remove_dir_all(root).unwrap();
    }
}
