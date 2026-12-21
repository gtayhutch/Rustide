//! Replay a failed save and restart. The dedicated host run additionally
//! checks actual filesystem permissions before each start and replacement.
//! Only this test harness invokes tools from the trusted source checkout.
use super::{CloseChoice, FileError, Fixture, RecoveryWorker, run};
use rustide_editor::workspace::FileHost;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn tool(home: bool, path: &Path) -> bool {
    let tools = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools");
    #[cfg(windows)]
    let mut command = {
        let shell = PathBuf::from(std::env::var_os("RUSTIDE_TEST_PWSH").unwrap());
        assert!(shell.is_absolute());
        let mut cmd = Command::new(shell);
        cmd.args(["-NoProfile", "-NonInteractive", "-File"]);
        if home {
            cmd.arg(tools.join("Initialize-RecoveryHome.ps1"))
                .arg("-Parent");
        } else {
            cmd.arg(tools.join("Assert-ReplacementFile.ps1"))
                .arg("-Path");
        }
        cmd
    };
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut cmd = Command::new("/bin/bash");
        cmd.arg("-p").arg(tools.join(if home {
            "initialize-recovery-home-macos.sh"
        } else {
            "assert-replacement-file-macos.sh"
        }));
        cmd
    };
    let result = command.arg(path).output().unwrap();
    if !result.status.success() {
        return false;
    }
    if home {
        let reported = String::from_utf8(result.stdout).unwrap();
        assert!(Path::new(reported.trim_end()) == path.join("Rustide-Recovery-v1"));
    }
    true
}

struct Platform(PathBuf);

impl FileHost for Platform {
    fn private_home(&self) -> Result<PathBuf, FileError> {
        tool(true, &self.0)
            .then(|| self.0.join("Rustide-Recovery-v1"))
            .ok_or(FileError::InvalidRecoveryHome)
    }

    fn check_replacement(&self, path: &Path) -> Result<(), FileError> {
        tool(false, path)
            .then_some(())
            .ok_or(FileError::UnsupportedMetadata)
    }
}

fn provision() -> Fixture {
    let base = if cfg!(windows) {
        "LOCALAPPDATA"
    } else {
        "HOME"
    };
    let parent = PathBuf::from(std::env::var_os(base).unwrap());
    assert!(parent.is_absolute());
    let root = parent.join(format!("rustide-flow-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let dir = Fixture {
        project: root.join("project"),
        home: root.join("Rustide-Recovery-v1"),
        root,
    };
    fs::create_dir(&dir.project).unwrap();
    dir
}

// Metadata outside the portable Rust checks can arrive while a save waits.
#[cfg(windows)]
fn extra_metadata(path: &Path, add: bool) {
    let mut stream = path.as_os_str().to_owned();
    stream.push(":custom");
    if add {
        fs::write(stream, b"extra").unwrap();
    } else {
        assert_eq!(fs::read(&stream).unwrap(), b"extra");
        fs::remove_file(stream).unwrap();
    }
}

#[cfg(target_os = "macos")]
fn extra_metadata(path: &Path, add: bool) {
    let mut command = Command::new("/usr/bin/xattr");
    if add {
        command.args(["-w", "com.example.fixture", "extra"]);
    } else {
        command.args(["-d", "com.example.fixture"]);
    }
    assert!(command.arg(path).output().unwrap().status.success());
}

#[test]
fn failed_save_restart_and_rescue() {
    let native = std::env::var_os("RUSTIDE_TEST_PREFLIGHT").is_some();
    let dir = if native { provision() } else { Fixture::new() };
    const BASE: &str = "\u{feff}base\r\nλ";
    const EDIT: &str = "\u{feff}edit\r\nλ";
    const EXTERNAL: &str = "\u{feff}disk\r\nλ";
    let path = dir.project.join("file");
    fs::write(&path, BASE).unwrap();
    let start = || {
        if native {
            RecoveryWorker::start_with_host(&dir.project, Platform(dir.root.clone())).unwrap()
        } else {
            dir.worker()
        }
    };
    let mut worker = start();
    let id = run(&worker, |s| {
        let id = s.open_disk("file").unwrap();
        s.replace(id, 3..7, "edit").unwrap();
        id
    });
    fs::write(&path, EXTERNAL).unwrap();
    run(&worker, move |s| {
        let close = s.request_close(id).unwrap();
        let Err(FileError::Conflict(conflict)) =
            s.close(close, CloseChoice::SaveAndDiscardRecovery)
        else {
            panic!("expected a conflict");
        };
        assert_eq!(conflict.base.text(), BASE);
        assert_eq!(conflict.local.text(), EDIT);
        assert_eq!(conflict.disk.as_deref(), Some(EXTERNAL.as_bytes()));
        assert!(s.file(id).unwrap().document().is_dirty());
        s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery)
            .unwrap();
    });
    worker.shutdown().unwrap();

    let mut worker = start();
    let copy = dir.project.join("rescued");
    let destination = copy.clone();
    run(&worker, move |s| {
        let preview = s.inspect(0).unwrap().unwrap();
        assert_eq!(preview.saved_text(), BASE);
        assert_eq!(preview.text(), EDIT);
        assert!(matches!(
            s.restore(&preview, "file"),
            Err(FileError::RecoveryMismatch)
        ));
        assert!(matches!(
            preview.save_as(preview.original_path()),
            Err(FileError::DestinationExists)
        ));
        preview.save_as(destination).unwrap();
        assert!(s.inspect(0).unwrap().is_some());
    });
    assert_eq!(fs::read(&copy).unwrap(), EDIT.as_bytes());
    let id = run(&worker, |s| {
        let id = s.open_disk("rescued").unwrap();
        s.replace(id, 3..7, "kept").unwrap();
        id
    });
    if native {
        let pending = run(&worker, move |s| {
            s.file(id).unwrap().prepare_save().unwrap()
        });
        extra_metadata(&copy, true);
        run(&worker, move |s| {
            assert!(matches!(
                s.commit(id, pending),
                Err(FileError::UnsupportedMetadata)
            ));
            assert!(s.file(id).unwrap().document().is_dirty());
        });
        assert_eq!(fs::read(&copy).unwrap(), EDIT.as_bytes());
        extra_metadata(&copy, false);
    }
    run(&worker, move |s| {
        s.close(
            s.request_close(id).unwrap(),
            CloseChoice::SaveAndDiscardRecovery,
        )
        .unwrap();
        let preview = s.inspect(0).unwrap().unwrap();
        s.discard(&preview).unwrap();
        assert!(s.inspect(0).unwrap().is_none());
    });
    worker.shutdown().unwrap();
    if native {
        assert!(tool(false, &copy));
        assert!(tool(true, &dir.root));
    }
    assert_eq!(fs::read(&copy).unwrap(), "\u{feff}kept\r\nλ".as_bytes());
    assert_eq!(fs::read(&path).unwrap(), EXTERNAL.as_bytes());
}
