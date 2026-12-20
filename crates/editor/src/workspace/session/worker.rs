//! A bounded host queue and a single writer. Check timers before each command,
//! including when the producer never lets the queue go idle.
use super::{FileError, RECOVERY_SLOTS, Session};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::Instant;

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
    /// Explicit opt-in. The trusted host must verify the private home before
    /// every start, including Windows ACLs. Never take it from project settings.
    pub fn start(
        project: impl AsRef<Path>,
        verified_home: impl AsRef<Path>,
    ) -> Result<Self, FileError> {
        let session = Session::new(project.as_ref(), verified_home.as_ref())?;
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

fn serve(mut session: Session, commands: Receiver<Command>) {
    loop {
        session.service(Instant::now());
        let command = match session.due() {
            Some(due) => match commands.recv_timeout(due.saturating_duration_since(Instant::now()))
            {
                Ok(command) => command,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
            },
            None => match commands.recv() {
                Ok(command) => command,
                Err(_) => break,
            },
        };
        match command {
            Command::Run(run) => run(&mut session),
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
    while let Some(due) = session.due() {
        session.service(due);
    }
}

#[test]
fn queued_request_gets_a_turn_between_due_writes_and_disconnect_drains_all() {
    use super::{CheckpointState, State};
    use std::fs;
    let root = std::env::temp_dir();
    #[cfg(unix)]
    let root = root.canonicalize().unwrap();
    let root = root.join(format!("rustide-due-{}", std::process::id()));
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
