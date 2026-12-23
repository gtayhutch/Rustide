//! A bounded host queue and a single writer. A large idle checkpoint can
//! give one queued operation a turn before committing the latest draft.
use super::{FileError, MAX_DELAY, RECOVERY_SLOTS, Session, State};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::Instant;

#[cfg(test)]
mod busy;
#[cfg(test)]
mod latency;
#[cfg(test)]
mod overlap;
#[cfg(test)]
mod typing;

enum Command {
    Run(Box<dyn FnOnce(&mut Session) + Send>),
    Stop(SyncSender<Result<(), FileError>>),
}

/// Host-owned worker. Run startup and shutdown off the UI thread. Use
/// `submit` for short, bounded host operations and poll the returned receiver.
/// Never submit code supplied by a model or a project.
pub struct RecoveryWorker {
    commands: SyncSender<Command>,
    thread: Option<JoinHandle<()>>,
}

impl RecoveryWorker {
    /// Bind trusted platform checks to every tab, including restored drafts,
    /// search results, and documents rebound by a rename or Save As.
    pub fn start_with_host(
        project: impl AsRef<Path>,
        host: impl crate::workspace::FileHost,
    ) -> Result<Self, FileError> {
        let home = host.private_home()?;
        let mut session = Session::new(project.as_ref(), &home)?;
        session.explorer.host = Some(std::sync::Arc::new(host));
        Self::spawn(session)
    }

    /// Low-level entry for controlled fixtures or independently verified
    /// storage. The caller must verify home privacy and replacement metadata.
    /// Use [`Self::start_with_host`] to enforce these checks within the worker.
    pub fn start(
        project: impl AsRef<Path>,
        verified_home: impl AsRef<Path>,
    ) -> Result<Self, FileError> {
        Self::spawn(Session::new(project.as_ref(), verified_home.as_ref())?)
    }

    fn spawn(session: Session) -> Result<Self, FileError> {
        let (commands, receiver) = mpsc::sync_channel(RECOVERY_SLOTS);
        let thread = thread::Builder::new()
            .name("rustide-workspace".into())
            .spawn(move || serve(session, receiver))?;
        Ok(Self {
            commands,
            thread: Some(thread),
        })
    }

    /// Non-blocking submission. Keep unsent input on queue pressure. Dropping
    /// a reply receiver does not cancel an already accepted operation.
    pub fn submit<T: Send + 'static>(
        &self,
        request: impl FnOnce(&mut Session) -> T + Send + 'static,
    ) -> Result<Receiver<T>, FileError> {
        let (reply, result) = mpsc::sync_channel(1);
        self.commands
            .try_send(Command::Run(Box::new(move |session| {
                let _ = reply.send(request(session));
            })))
            .map_err(|e| match e {
                TrySendError::Full(_) => FileError::QueueFull,
                TrySendError::Disconnected(_) => FileError::WorkerStopped,
            })?;
        Ok(result)
    }

    /// Close every document and resolve detached card outcomes first.
    pub fn shutdown(&mut self) -> Result<(), FileError> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.commands
            .send(Command::Stop(tx))
            .map_err(|_| FileError::WorkerStopped)?;
        rx.recv().map_err(|_| FileError::WorkerStopped)??;
        self.thread
            .take()
            .ok_or(FileError::WorkerStopped)?
            .join()
            .map_err(|_| FileError::WorkerStopped)
    }
}

// Count both texts in the record. No copying or scanning is needed.
const LARGE_CHECKPOINT_BYTES: usize = 16 * 1024 * 1024;

struct DueDraft {
    id: crate::DocumentId,
    first: Instant,
    due: Instant,
}

fn large_due(session: &Session, now: Instant) -> Option<DueDraft> {
    let (due, index) = session.next_checkpoint()?;
    let item = &session.open[index];
    let document = item.file.document();
    if due > now || document.saved.text().len() + document.text().len() < LARGE_CHECKPOINT_BYTES {
        return None;
    }
    let State::Pending { first, .. } = item.state else {
        return None;
    };
    Some(DueDraft {
        id: document.id(),
        first,
        due,
    })
}

// Apply this to both priority requests and the ordinary operation between
// writes, which can also arrive after a large draft's deadline.
fn run_command(session: &mut Session, run: impl FnOnce(&mut Session), draft: Option<DueDraft>) {
    run(session);
    // The operation can edit, close or save. Honor a cancelled timer. If the
    // original draft is still pending, an edit cannot buy a second delay.
    if let Some(DueDraft { id, first, due }) = draft
        && let Some(item) = session
            .open
            .iter_mut()
            .find(|item| item.file.document().id() == id)
        && let State::Pending {
            first: start,
            due: next,
        } = &mut item.state
        && *start == first
    {
        *next = due;
    }
}

fn serve(mut session: Session, commands: Receiver<Command>) {
    let mut may_yield = true;
    loop {
        let now = Instant::now();
        let mut held = None;
        if may_yield
            && let Some(draft) = large_due(&session, now)
            && !session.open.iter().any(
                |item| matches!(item.state, State::Pending { first, .. } if first + MAX_DELAY <= now),
            )
            && let Ok(command) = commands.try_recv()
        {
            match command {
                Command::Run(run) => run_command(&mut session, run, Some(draft)),
                // Shutdown stays behind the scheduled write.
                stop => held = Some(stop),
            }
        }
        session.service(Instant::now());
        let deadline = session.due();
        let command = match (held, deadline) {
            (Some(stop), _) => stop,
            (None, Some(due)) => {
                match commands.recv_timeout(due.saturating_duration_since(Instant::now())) {
                    Ok(command) => command,
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
            (None, None) => match commands.recv() {
                Ok(command) => command,
                Err(_) => break,
            },
        };
        // A request already admitted after a deadline counts as its turn,
        // including one received just as recv_timeout was expiring.
        let now = Instant::now();
        may_yield = deadline.is_none_or(|due| due > now);
        match command {
            Command::Run(run) => {
                let draft = large_due(&session, now);
                run_command(&mut session, run, draft);
            }
            Command::Stop(reply) => {
                if !session.open.is_empty() {
                    let _ = reply.send(Err(FileError::FilesOpen));
                } else if !session.detached_reviews.is_empty() {
                    let _ = reply.send(Err(FileError::UnsavedAttempts));
                } else {
                    let _ = reply.send(Ok(()));
                    return;
                }
            }
        }
    }
    // Abandoned host. Never save to the project or clear a recovery on drop.
    session.stop_responses();
    while let Some(due) = session.due() {
        session.service(due);
    }
}

#[cfg(test)]
fn workspace_fixture(label: &str) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    use std::fs;

    let root = std::env::temp_dir();
    #[cfg(unix)]
    let root = root.canonicalize().unwrap();
    let root = root.join(format!("rustide-{label}-{}", std::process::id()));
    let project = root.join("project");
    let home = root.join("home");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&project).unwrap();
    fs::create_dir(&home).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
    }
    (root, project, home)
}

#[test]
fn unverified_approval_preserves_history_and_expires_preexisting_close_decisions() {
    use crate::agent::{Call, Failure, Limits, Part, Scripted, State as RunState};
    use crate::workspace::recovery::probe::{SyncFault, fail_next_sync};
    use crate::workspace::{CloseChoice, ReviewError};
    use std::fs;
    for (label, prior, fault) in [
        ("lost-sync", false, SyncFault::LostReply),
        ("truncated-sync", true, SyncFault::Truncated),
    ] {
        let (root, project, home) = workspace_fixture(label);
        fs::write(project.join("file"), "base").unwrap();
        let mut s = Session::new(&project, &home).unwrap();
        let id = s.open_tab("file").unwrap();
        if prior {
            s.replace(id, 0..0, "older ").unwrap();
            s.service(s.due().unwrap());
            assert!(matches!(s.open[0].state, State::Protected));
        }
        let stale = s.request_close(id).unwrap();
        let tab = s.tab(id).unwrap();
        let at = tab.view().cursor;
        let before = s.file(id).unwrap().document().snapshot();
        let history = s.file(id).unwrap().document().undo_depth();
        let call = Call {
            id: 1,
            document: id,
            revision: before.revision(),
            range: at..at,
            bytes: 4,
        };
        let provider = Scripted::new([
            Part::ProposeEdit(call),
            Part::Replacement("new ".into()),
            Part::Complete,
            Part::Complete,
        ]);
        let review = s
            .start_review(&tab, "insert", provider, Limits::default())
            .unwrap();
        for _ in 0..12 {
            if s.review_panel(review).unwrap().state != RunState::Running {
                break;
            }
            s.advance_review(review).unwrap();
        }
        let panel = s.review_panel(review).unwrap();
        s.focus_review(panel.focus_target()).unwrap();
        let proposal = panel.diff.unwrap().id();
        fail_next_sync(fault);
        let result = s.accept_review(&s.tab(id).unwrap(), review, proposal);
        assert!(matches!(
            result,
            Err(ReviewError::File(
                FileError::InvalidJournal | FileError::Io(_)
            ))
        ));
        assert_eq!(
            s.review_panel(review).unwrap().state,
            RunState::Failed(Failure::RecoveryFailed)
        );
        assert!(
            s.accept_review(&s.tab(id).unwrap(), review, proposal)
                .is_err()
        );
        let doc = s.file(id).unwrap().document();
        assert_eq!(doc.revision(), before.revision());
        assert_eq!(doc.text(), before.text());
        assert_eq!(doc.undo_depth(), history);
        assert!(matches!(
            s.close(stale, CloseChoice::Discard),
            Err(FileError::StaleClose)
        ));
        assert!(s.request_close(id).unwrap().has_recovery());
        drop(s);
        let mut s = Session::new(&project, &home).unwrap();
        assert!(s.active_tab().is_none());
        let draft = s.inspect(0).unwrap().unwrap();
        assert_eq!(draft.has_damage(), prior);
        assert_eq!(draft.text(), if prior { "older base" } else { "new base" });
        assert_eq!(fs::read(project.join("file")).unwrap(), b"base");
        drop(s);
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn both_editor_save_routes_refuse_an_unverified_checkpoint() {
    use crate::workbench::{Input, Key, TabDecision, Target, Workbench};
    use crate::workspace::recovery::probe::{SyncFault, fail_next_sync};
    use std::fs;
    for (label, closing, fault) in [
        ("save-sync", false, SyncFault::LostReply),
        ("close-sync", true, SyncFault::Truncated),
    ] {
        let (root, project, home) = workspace_fixture(label);
        fs::write(project.join("file"), "base").unwrap();
        let mut s = Session::new(&project, &home).unwrap();
        let id = s.open_tab("file").unwrap();
        s.replace(id, 0..0, "older ").unwrap();
        s.service(s.due().unwrap());
        s.replace(id, 0..0, "latest ").unwrap();
        let mut ui =
            Workbench::from_source(s.source_input().prepare_editor().unwrap(), 680, 360).unwrap();
        let input = if closing {
            ui.request_editor_close().unwrap();
            Input::Activate(Target::Decision(TabDecision::Save))
        } else {
            Input::Key(Key::Save)
        };
        ui.dispatch(ui.capture(input).unwrap()).unwrap();
        fail_next_sync(fault);
        let (result, page) = s.apply_editor_request(ui.take_tab_request().unwrap());
        assert!(result.is_err());
        assert_eq!(fs::read(project.join("file")).unwrap(), b"base");
        assert_eq!(s.active_tab(), Some(id));
        ui.set_source(page.prepare_editor().unwrap());
        assert_eq!(ui.source_row(0).unwrap().text, Some("latest older base"));
        drop(s);
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn checkpoint_arriving_during_a_graphical_close_requires_a_new_decision() {
    use crate::workbench::{Input, Key, TabDecision, Target, Workbench};
    use std::fs;
    let (root, project, home) = workspace_fixture("prompt-checkpoint");
    fs::write(project.join("file"), "base").unwrap();
    let mut s = Session::new(&project, &home).unwrap();
    let id = s.open_tab("file").unwrap();
    s.replace(id, 0..0, "draft ").unwrap();
    let mut ui = Workbench::from_tabs(s.tab_strip(), 480, 320).unwrap();
    let close = ui.capture(Input::Key(Key::CloseTab)).unwrap();
    assert!(ui.dispatch(close).unwrap().is_none());
    s.service(s.due().unwrap());
    let discard = ui
        .capture(Input::Activate(Target::Decision(TabDecision::Discard)))
        .unwrap();
    assert!(ui.dispatch(discard).unwrap().is_none());
    assert!(matches!(
        s.apply_tab_request(ui.take_tab_request().unwrap()),
        Err(FileError::StaleClose)
    ));
    assert_eq!(s.active_tab(), Some(id));
    assert_eq!(s.inspect(0).unwrap().unwrap().text(), "draft base");
    drop(s);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_large_idle_checkpoint_yields_once_and_writes_the_latest_pending_text() {
    use super::{CheckpointState, IDLE};
    use std::fs;

    let (root, project, home) = workspace_fixture("large-due");
    let base = "a".repeat(8 * 1024 * 1024);
    fs::write(project.join("file"), &base).unwrap();
    // Edit again, undo to clean, or leave the draft at its five-second cap.
    for (age, change) in [(IDLE, "c"), (IDLE, "a"), (MAX_DELAY, "b")] {
        let mut session = Session::new(&project, &home).unwrap();
        let id = session.open_tab("file").unwrap();
        session.replace(id, 0..1, "b").unwrap();
        let due = Instant::now();
        session.open[0].state = State::Pending {
            first: due - age,
            due,
        };
        let (tx, queue) = mpsc::sync_channel(2);
        let (report, replies) = mpsc::sync_channel(2);
        let first = report.clone();
        tx.send(Command::Run(Box::new(move |s| {
            first
                .send(matches!(s.status(id).unwrap(), CheckpointState::Protected))
                .unwrap();
            if change != "b" {
                s.replace(id, 0..1, change).unwrap();
            }
        })))
        .unwrap();
        tx.send(Command::Run(Box::new(move |s| {
            let protected = match s.status(id).unwrap() {
                CheckpointState::Protected => true,
                CheckpointState::Clean => false,
                _ => panic!("the second request bypassed a due checkpoint"),
            };
            report.send(protected).unwrap();
        })))
        .unwrap();
        drop(tx);
        serve(session, queue);
        let observed = [replies.recv().unwrap(), replies.recv().unwrap()];
        let mut session = Session::new(&project, &home).unwrap();
        let preview = session.inspect(0).unwrap();
        if change == "a" {
            assert!(preview.is_none());
        } else {
            let preview = preview.unwrap();
            assert!(preview.text().strip_prefix(change) == Some(&base[1..]));
            assert!(preview.saved_text() == base);
            session.discard(&preview).unwrap();
        }
        assert_eq!(observed, [age == MAX_DELAY, change != "a"]);
    }
    assert!(fs::read_to_string(project.join("file")).unwrap() == base);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn editing_a_due_large_draft_between_writes_does_not_restart_its_idle_timer() {
    use super::{CheckpointState, IDLE};
    use std::fs;
    use std::time::Duration;

    let (root, project, home) = workspace_fixture("between-writes");
    fs::write(project.join("small"), "base").unwrap();
    fs::write(project.join("large"), "x".repeat(8 * 1024 * 1024)).unwrap();
    let mut session = Session::new(&project, &home).unwrap();
    let small = session.open_tab("small").unwrap();
    let large = session.open_tab("large").unwrap();
    session.replace(small, 0..1, "a").unwrap();
    session.replace(large, 0..1, "b").unwrap();
    let now = Instant::now();
    for (item, due) in session
        .open
        .iter_mut()
        .zip([now - Duration::from_millis(1), now])
    {
        item.state = State::Pending {
            first: due - IDLE,
            due,
        };
    }
    let (tx, queue) = mpsc::sync_channel(2);
    tx.send(Command::Run(Box::new(move |s| {
        assert!(matches!(
            s.status(small).unwrap(),
            CheckpointState::Protected
        ));
        assert!(matches!(s.status(large).unwrap(), CheckpointState::Pending));
        s.replace(large, 0..1, "c").unwrap();
    })))
    .unwrap();
    let (report, reply) = mpsc::sync_channel(1);
    tx.send(Command::Run(Box::new(move |s| {
        report
            .send(matches!(
                s.status(large).unwrap(),
                CheckpointState::Protected
            ))
            .unwrap();
    })))
    .unwrap();
    drop(tx);
    serve(session, queue);
    let mut session = Session::new(&project, &home).unwrap();
    let draft = session.inspect(1).unwrap().unwrap();
    drop(session);
    fs::remove_dir_all(root).unwrap();
    assert!(
        reply.recv().unwrap(),
        "the second operation beat the large write"
    );
    assert!(draft.text().starts_with('c'));
}

#[test]
fn queued_request_gets_a_turn_between_due_writes_and_disconnect_drains_all() {
    use super::CheckpointState;
    use std::fs;
    let (root, project, home) = workspace_fixture("due");
    let mut session = Session::new(&project, &home).unwrap();
    let names = ["one", "two", "three", "four"];
    let ids = names.map(|name| {
        fs::write(project.join(name), "base").unwrap();
        let id = session.open_tab(name).unwrap();
        session.replace(id, 0..4, name).unwrap();
        id
    });
    // Inject expired deadlines. The last tab has waited the longest.
    let later = Instant::now();
    let first = later - std::time::Duration::from_millis(1);
    for (i, item) in session.open.iter_mut().enumerate() {
        item.state = State::Pending {
            first,
            due: if i == 3 { first } else { later },
        };
    }
    let (commands, queue) = mpsc::sync_channel(1);
    let (report, reply) = mpsc::sync_channel(1);
    commands
        .send(Command::Run(Box::new(move |s| {
            let protected =
                ids.map(|id| matches!(s.status(id).unwrap(), CheckpointState::Protected));
            report.send(protected).unwrap();
            s.replace(ids[1], 0..3, "newer").unwrap();
        })))
        .unwrap();
    drop(commands);
    serve(session, queue);
    let mut session = Session::new(&project, &home).unwrap();
    let mut saved: Vec<_> = (0..RECOVERY_SLOTS)
        .map(|slot| session.inspect(slot).unwrap().unwrap().text().to_owned())
        .collect();
    saved.sort();
    drop(session);
    for name in names {
        assert_eq!(fs::read(project.join(name)).unwrap(), b"base");
    }
    fs::remove_dir_all(root).unwrap();
    assert_eq!(reply.recv().unwrap(), [false, false, false, true]);
    assert_eq!(saved, ["four", "newer", "one", "three"]);
}

#[test]
fn failed_outcome_writes_never_reapply_an_edit_or_undo_a_published_board() {
    use crate::agent::{Call, Limits, Part, Scripted, State as RunState};
    use crate::planning::Outcome;
    use crate::workspace::recovery::outcomes::fault;
    use crate::workspace::{CardContext, CardRunOptions, ReviewError};
    use std::fs;
    for (label, after_sync) in [("outcome-short", false), ("outcome-lost", true)] {
        let (root, project, home) = workspace_fixture(label);
        fs::write(project.join("file"), "base").unwrap();
        let mut s = Session::new(&project, &home).unwrap();
        let mut p = s.plan().unwrap();
        let task = p.create("Title", "Edit").unwrap();
        s.save_plan(&mut p).unwrap();
        let id = s.open_tab("file").unwrap();
        let tab = s.tab(id).unwrap();
        let at = tab.view().cursor;
        let before = s.file(id).unwrap().document().snapshot();

        let call = Call {
            id: 1,
            document: id,
            revision: before.revision(),
            range: at..at,
            bytes: 4,
        };
        let provider = Scripted::new([
            Part::ProposeEdit(call),
            Part::Replacement("new ".into()),
            Part::Complete,
            Part::Complete,
        ]);
        let options =
            CardRunOptions::new("Offline", provider, CardContext::Caret, Limits::default())
                .unwrap();
        let focus = p.focus_card(task).unwrap();
        let review = s
            .prepare_card_run(&p, focus, &tab, options)
            .unwrap()
            .confirm(&mut s, &p)
            .unwrap();
        for _ in 0..12 {
            if s.review_panel(review).unwrap().state != RunState::Running {
                break;
            }
            s.advance_review(review).unwrap();
        }
        let panel = s.review_panel(review).unwrap();
        s.focus_review(panel.focus_target()).unwrap();
        let proposal = panel.diff.unwrap().id();

        fault::arm(after_sync);
        assert!(matches!(
            s.accept_review(&s.tab(id).unwrap(), review, proposal),
            Err(ReviewError::AcceptedHistoryPending(_))
        ));
        assert!(
            s.accept_review(&s.tab(id).unwrap(), review, proposal)
                .is_err()
        );
        assert_eq!(s.review_panel(review).unwrap().state, RunState::Accepted);
        assert_eq!(s.file(id).unwrap().document().undo_depth(), 1);
        assert_eq!(s.inspect(0).unwrap().unwrap().text(), "new base");
        assert_eq!(
            s.journal.pending_outcomes().unwrap().len(),
            usize::from(after_sync)
        );
        assert!(s.recovered_outcomes().unwrap().is_empty());
        assert_eq!(s.interrupted_reviews().unwrap().len(), 1);
        s.retry_card_outcome(review).unwrap();
        s.retry_card_outcome(review).unwrap();
        assert_eq!(s.journal.pending_outcomes().unwrap().len(), 1);
        assert_eq!(s.file(id).unwrap().document().undo_depth(), 1);
        assert!(s.plan().unwrap().task(task).unwrap().attempts().is_empty());
        if after_sync {
            fault::arm(false)
        }
        s.save_plan(&mut p).unwrap();
        assert_eq!(s.take_review_cleanup_error().is_some(), after_sync);
        assert!(s.retry_card_outcome(review).is_err());
        drop(s);
        let mut s = Session::new(&project, &home).unwrap();
        let p = s.plan().unwrap();
        assert_eq!(p.task(task).unwrap().attempts().len(), 1);
        assert_eq!(
            p.task(task).unwrap().attempts()[0].outcome(),
            Outcome::Accepted
        );
        if after_sync {
            let row = s.recovered_outcomes().unwrap().pop().unwrap();
            s.publish_recovered_outcome(&p, &row).unwrap();
            assert_eq!(s.plan().unwrap().task(task).unwrap().attempts().len(), 1);
        }
        assert!(s.recovered_outcomes().unwrap().is_empty());
        assert_eq!(fs::read(project.join("file")).unwrap(), b"base");
        drop(s);
        fs::remove_dir_all(root).unwrap();
    }
}
