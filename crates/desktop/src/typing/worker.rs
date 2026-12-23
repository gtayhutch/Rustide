//! One coordinator waits for workspace replies and prepares the view.
//! The window thread only enqueues input and receives completed pages.
use super::{Profile, Reply, Request, project};
use rustide_editor::{
    workbench::{SourcePage, TypingRequest},
    workspace::{CloseChoice, FileError, MAX_FILE_BYTES, RecoveryWorker},
};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{self, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{SystemTime, UNIX_EPOCH},
};
use winit::event_loop::EventLoopProxy;

pub(super) type Job = JoinHandle<Result<(), &'static str>>;
pub(super) const NAME: &str = "practice.txt";

fn sample_name(profile: Profile) -> &'static str {
    // Exercise the visible-line tokenizer in every release latency fixture.
    match profile {
        Profile::Small | Profile::Lines | Profile::Large => "practice.rs",
        _ => NAME,
    }
}

// Concurrent fixtures can observe the same Windows clock tick. Still
// require exclusive creation, including across process restarts.
pub(super) fn nonce() -> io::Result<u128> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let clock = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let serial = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    Ok((clock << 64) | (u128::from(std::process::id()) << 32) | u128::from(serial))
}

// No command-line paths. Refuse collisions, never reuse another session's
// files, and discard only this synthetic exercise after orderly shutdown.
pub(super) struct PracticeFiles(pub(super) PathBuf);
impl PracticeFiles {
    pub(super) fn create(profile: Profile) -> io::Result<Self> {
        if profile == Profile::Project {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let dir = std::env::temp_dir().join(format!("rustide-practice-{:032x}", nonce()?));
        fs::create_dir(&dir)?;
        let files = Self(dir);
        let project = files.0.join("project");
        fs::create_dir(&project)?;
        fs::create_dir(files.0.join("home"))?;
        let mut file = File::create_new(project.join(sample_name(profile)))?;
        let sample = match profile {
            Profile::Practice | Profile::Compose => concat!(
                "\r\nType on the first line or select text to replace it.\r\n\r\n",
                "Try: café   日本語   مرحبا   👨‍👩‍👧‍👦\r\n",
                "\tIndent this line with Tab or Shift+Tab.\r\n"
            )
            .to_owned(),
            Profile::Small => "\nShort sample.\n".to_owned(),
            Profile::Burst | Profile::Project => String::new(),
            Profile::Lines => "\n".to_owned() + &"fn sample() {}\n".repeat(99_998),
            Profile::Large => {
                "\n".to_owned() + &format!("{}\n", "x".repeat(255)).repeat(MAX_FILE_BYTES / 256 - 8)
            }
        };
        file.write_all(sample.as_bytes())?;
        Ok(files)
    }
}

impl Drop for PracticeFiles {
    fn drop(&mut self) {
        if let (Ok(root), Ok(dir)) = (std::env::temp_dir().canonicalize(), self.0.canonicalize())
            && dir.parent() == Some(root.as_path())
            && dir.file_name() == self.0.file_name()
        {
            let _ = fs::remove_dir_all(&dir);
        }
    }
}

pub(super) fn resolve(
    worker: &RecoveryWorker,
    request: &TypingRequest,
    measure: bool,
) -> Result<SourcePage, Reply> {
    prepare(worker, request, measure, false)
}

pub(super) fn prepare(
    worker: &RecoveryWorker,
    request: &TypingRequest,
    measure: bool,
    project: bool,
) -> Result<SourcePage, Reply> {
    let sent = std::time::Instant::now();
    loop {
        let current = request.clone();
        match worker.submit(move |s| s.apply_typing(current)) {
            Ok(reply) => {
                let input = reply
                    .recv()
                    .map_err(|_| Reply::Stopped)?
                    .map_err(|_| Reply::Refused)?;
                let received = std::time::Instant::now();
                let page = if project {
                    input.prepare_editor()
                } else {
                    input.prepare()
                }
                .map_err(|_| Reply::Stopped)?;
                if measure {
                    println!(
                        "stages {} {}",
                        received.duration_since(sent).as_micros(),
                        received.elapsed().as_micros()
                    );
                }
                return Ok(page);
            }
            // Only the coordinator may wait. Keep the same binding while the
            // workspace is full, and do not begin the next request.
            Err(FileError::QueueFull) => thread::park_timeout(std::time::Duration::from_millis(1)),
            Err(_) => return Err(Reply::Stopped),
        }
    }
}

pub(super) fn start(
    profile: Profile,
    folder: Option<PathBuf>,
    proxy: EventLoopProxy<Reply>,
) -> Result<(SyncSender<Request>, Job), &'static str> {
    let (send, requests) = mpsc::sync_channel(1);
    let job = thread::Builder::new()
        .name("rustide-prepare".into())
        .spawn(move || {
            let result = match (profile, folder) {
                (Profile::Project, Some(folder)) => project::serve(&folder, &proxy, requests),
                (Profile::Project, None) | (_, Some(_)) => Err("invalid project selection"),
                (_, None) => serve(profile, &proxy, requests),
            };
            if result.is_err() {
                let _ = proxy.send_event(Reply::Stopped);
            }
            result
        })
        .map_err(|_| "could not start practice worker")?;
    Ok((send, job))
}

fn serve(
    profile: Profile,
    proxy: &EventLoopProxy<Reply>,
    requests: mpsc::Receiver<Request>,
) -> Result<(), &'static str> {
    let files = PracticeFiles::create(profile).map_err(|_| "practice setup failed")?;
    let mut worker = RecoveryWorker::start(files.0.join("project"), files.0.join("home"))
        .map_err(|_| "practice storage unavailable")?;
    let (id, input) = worker
        .submit(move |s| {
            let id = s.open_tab(sample_name(profile))?;
            Ok::<_, FileError>((id, s.typing_input()?))
        })
        .map_err(|_| "worker unavailable")?
        .recv()
        .map_err(|_| "worker stopped")?
        .map_err(|_| "practice open failed")?;
    let initial = input.prepare().map_err(|_| "practice layout failed")?;
    if proxy.send_event(Reply::Page(Box::new(initial))).is_ok() {
        for request in requests {
            let Request::Type(request) = request else {
                return Err("files disabled for practice");
            };
            let event = match resolve(
                &worker,
                &request,
                matches!(profile, Profile::Small | Profile::Lines | Profile::Large),
            ) {
                Ok(page) => Reply::Page(Box::new(page)),
                Err(e) => e,
            };
            if proxy.send_event(event).is_err() {
                break;
            }
        }
    }
    worker
        .submit(move |s| s.close(s.request_close(id)?, CloseChoice::Discard))
        .map_err(|_| "could not enqueue practice close")?
        .recv()
        .map_err(|_| "worker stopped")?
        .map_err(|_| "practice close failed")?;
    worker.shutdown().map_err(|_| "practice shutdown failed")?;
    Ok(())
}
