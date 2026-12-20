//! Test prototype. Only one already-open hit on the checkpointed tab may
//! change the view. General callbacks, edits and closes stay in the FIFO.
use super::{FileError, MAX_DELAY, Session, State};
use crate::DocumentId;
use crate::workspace::recovery::probe::{TIMEOUT, transfer};
use crate::workspace::{CommandResult, SearchResults, SearchSource, controls::Platform};
use std::ops::Range;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub(super) struct Navigation {
    pub results: SearchResults,
    pub row: usize,
}

pub(super) struct Selection {
    pub received: Instant,
    pub start: Instant,
    pub end: Instant,
    pub range: Range<usize>,
    pub protected: bool,
}

impl Navigation {
    pub(super) fn run(self, s: &mut Session, id: DocumentId) -> Result<Selection, FileError> {
        let received = Instant::now();
        let hit = self
            .results
            .page()?
            .hits
            .get(self.row)
            .ok_or(FileError::StaleSearch)?;
        let rev = s.file(id)?.document().revision();
        if hit.source != SearchSource::Open(id, rev) || s.active_tab() != Some(id) {
            return Err(FileError::StaleSearch);
        }
        let protected = matches!(s.status(id)?, crate::workspace::CheckpointState::Protected);
        let controls = s.controls(Platform::Windows)?;
        let start = Instant::now();
        let result = s.open_search_result(&controls, &self.results, self.row)?;
        let end = Instant::now();
        assert!(matches!(result, CommandResult::SearchHit { id: selected, .. } if selected == id));
        let view = s.tab(id)?.view();
        Ok(Selection {
            received,
            start,
            end,
            range: view.anchor..view.cursor,
            protected,
        })
    }
}

type Reply = Result<Selection, FileError>;

type Request = (Navigation, SyncSender<Reply>);
type Offer = Arc<Mutex<Option<SyncSender<Request>>>>;

// Admission and completion compete to consume the only sender. Completion
// disconnects the receiver if there was no request. No lock spans I/O.
pub(super) struct Sender(Offer);
pub(super) struct Inbox(Offer, Receiver<Request>);

pub(super) fn channel() -> (Sender, Inbox) {
    let (tx, rx) = mpsc::sync_channel(1);
    let offer = Arc::new(Mutex::new(Some(tx)));
    (Sender(offer.clone()), Inbox(offer, rx))
}

impl Sender {
    pub(super) fn submit(self, nav: Navigation) -> Result<Receiver<Reply>, FileError> {
        self.admit(nav).map_err(|_| FileError::StaleSearch)
    }

    pub(super) fn admit(self, nav: Navigation) -> Result<Receiver<Reply>, Navigation> {
        let mut offer = self.0.lock().unwrap();
        let Some(port) = offer.take() else {
            return Err(nav);
        };
        let (tx, rx) = mpsc::sync_channel(1);
        port.try_send((nav, tx)).map_err(|e| match e {
            mpsc::TrySendError::Full((nav, _)) | mpsc::TrySendError::Disconnected((nav, _)) => nav,
        })?;
        Ok(rx)
    }
}

impl Inbox {
    pub(super) fn service(self, s: &mut Session) -> Option<Instant> {
        let (due, i) = s.next_checkpoint()?;
        assert!(due <= Instant::now());
        match self.checkpoint(s, i) {
            Ok(finished) => {
                s.open[i].state = State::Protected;
                Some(finished)
            }
            Err(error) => {
                s.open[i].state = State::Failed(error);
                None
            }
        }
    }

    fn checkpoint(self, s: &mut Session, i: usize) -> Result<Instant, FileError> {
        let id = s.open[i].file.document().id();
        let reader = s.journal.reader(&s.open[i].file)?;
        let probe = transfer(None);
        let Self(offer, inbox) = self;
        let (validated, finished, probe) = std::thread::scope(|scope| {
            let done = offer.clone();
            let helper = std::thread::Builder::new().spawn_scoped(scope, move || {
                assert!(transfer(probe).is_none());
                let result = reader.validate();
                let finished = Instant::now();
                done.lock().unwrap().take();
                (result, finished, transfer(None))
            })?;
            let request = inbox.recv_timeout(TIMEOUT).ok().or_else(|| {
                // If timeout races admission, drain the accepted request.
                offer.lock().unwrap().take();
                inbox.try_recv().ok()
            });
            if let Some((nav, reply)) = request {
                let now = Instant::now();
                let capped = s.open.iter().any(|item| {
                    matches!(item.state, State::Pending { first, .. } if first + MAX_DELAY <= now)
                });
                let _ = reply.try_send(if capped {
                    Err(FileError::StaleSearch)
                } else {
                    nav.run(s, id)
                });
            }
            helper.join().map_err(|_| FileError::WorkerStopped)
        })?;
        assert!(transfer(probe).is_none());
        validated?.publish(&mut s.journal, &s.open[i].file)?;
        Ok(finished)
    }
}

#[test]
fn stale_validation_cannot_replace_a_new_revision_or_another_generation() {
    use crate::workspace::CloseChoice;
    use std::fs;
    let (root, project, home) = super::workspace_fixture("old-validation");
    fs::write(project.join("file"), "base").unwrap();
    let mut s = Session::new(&project, &home).unwrap();
    let id = s.open_tab("file").unwrap();
    s.replace(id, 0..1, "1").unwrap();
    s.service(s.due().unwrap());
    let validated = |s: &mut Session| {
        s.journal
            .reader(&s.open[0].file)
            .unwrap()
            .validate()
            .unwrap()
    };
    let old = validated(&mut s);
    s.replace(id, 0..1, "2").unwrap();
    assert!(matches!(
        old.publish(&mut s.journal, &s.open[0].file),
        Err(FileError::InvalidJournal)
    ));
    assert_eq!(s.inspect(0).unwrap().unwrap().text(), "1ase");
    let old = validated(&mut s);
    s.service(s.due().unwrap());
    assert!(matches!(
        old.publish(&mut s.journal, &s.open[0].file),
        Err(FileError::InvalidJournal)
    ));
    let old = validated(&mut s);
    s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery)
        .unwrap();
    drop(s);
    let mut s = Session::new(&project, &home).unwrap();
    fs::write(project.join("other"), "other").unwrap();
    s.open_tab("other").unwrap();
    assert!(matches!(
        old.publish(&mut s.journal, &s.open[0].file),
        Err(FileError::InvalidJournal)
    ));
    assert_eq!(s.inspect(0).unwrap().unwrap().text(), "2ase");
    drop(s);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn cancelled_disk_conflicting_and_capped_hits_do_not_disturb_recovery() {
    use std::fs;
    let (root, project, home) = super::workspace_fixture("refuse-validation");
    let path = project.join("draft");
    fs::write(&path, "base hit").unwrap();
    fs::write(project.join("other"), "disk-only").unwrap();
    let mut s = Session::new(&project, &home).unwrap();
    let id = s.open_tab("draft").unwrap();
    s.replace(id, 0..1, "0").unwrap();
    s.service(s.due().unwrap());
    for (reason, mark) in [
        ("cancel", "1"),
        ("disk", "2"),
        ("cap", "3"),
        ("conflict", "4"),
    ] {
        s.replace(id, 0..1, mark).unwrap();
        let view = s.tab(id).unwrap().view();
        let query = if reason == "disk" { "disk-only" } else { "hit" };
        let ticket = s.search_workspace(query).unwrap();
        let until = Instant::now() + TIMEOUT;
        let results = loop {
            if let Some(results) = ticket.try_take().unwrap() {
                break results;
            }
            assert!(Instant::now() < until);
            std::thread::yield_now();
        };
        assert_eq!(results.page().unwrap().hits.len(), 1);
        let (port, inbox) = channel();
        let reply = port.submit(Navigation { results, row: 0 }).unwrap();
        let due = Instant::now();
        let mut first = due;
        match reason {
            "cancel" => ticket.cancel(),
            "cap" => first -= MAX_DELAY,
            "conflict" => fs::write(&path, "external").unwrap(),
            _ => {}
        }
        s.open[0].state = State::Pending { first, due };
        assert!(inbox.service(&mut s).is_some());
        assert!(matches!(
            reply.recv_timeout(TIMEOUT),
            Ok(Err(FileError::StaleSearch))
        ));
        assert_eq!(s.tab(id).unwrap().view(), view);
        assert_eq!(s.tabs().len(), 1);
        assert_eq!(
            s.inspect(0).unwrap().unwrap().text(),
            format!("{mark}ase hit")
        );
    }
    assert_eq!(fs::read(&path).unwrap(), b"external");
    // No navigation arrives. A size failure must not advertise protection,
    // lose the preceding checkpoint or discard the oversized live edit.
    let limit = crate::workspace::MAX_FILE_BYTES;
    let added = "a".repeat(limit / 2);
    s.replace(id, 0..0, &added).unwrap();
    s.replace(id, 0..0, &added[7..]).unwrap();
    let due = Instant::now();
    s.open[0].state = State::Pending { first: due, due };
    let (_port, inbox) = channel();
    assert!(inbox.service(&mut s).is_none());
    assert!(matches!(
        s.open[0].state,
        State::Failed(FileError::TooLarge)
    ));
    assert_eq!(s.file(id).unwrap().document().text().len(), limit + 1);
    drop(s);
    let mut reopened = Session::new(&project, &home).unwrap();
    let preview = reopened.inspect(0).unwrap().unwrap();
    assert!(!preview.has_damage());
    assert_eq!(preview.text(), "4ase hit");
    assert_eq!(preview.saved_text(), "base hit");
    assert_eq!(fs::read(&path).unwrap(), b"external");
    drop(reopened);
    fs::remove_dir_all(root).unwrap();
}
