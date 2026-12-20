use rustide_editor::workspace::{RecoveryWorker, Session};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

pub struct Fixture {
    pub root: PathBuf,
    pub project: PathBuf,
    pub home: PathBuf,
}

impl Fixture {
    pub fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "rustide-session-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        #[cfg(unix)]
        let root = root.canonicalize().unwrap();
        let project = root.join("project");
        let home = root.join("private");
        fs::create_dir(&project).unwrap();
        fs::create_dir(&home).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fs::write(project.join("file"), "base").unwrap();
        Self {
            root,
            project,
            home,
        }
    }

    pub fn worker(&self) -> RecoveryWorker {
        RecoveryWorker::start(&self.project, &self.home).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

pub fn run<T: Send + 'static>(
    worker: &RecoveryWorker,
    op: impl FnOnce(&mut Session) -> T + Send + 'static,
) -> T {
    worker
        .submit(op)
        .unwrap()
        .recv_timeout(std::time::Duration::from_secs(15))
        .unwrap()
}
