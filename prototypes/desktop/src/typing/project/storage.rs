//! Development-only host for New-SyntheticProject.ps1 fixtures.
//! The installed runtime and checkout must be trusted and stable.
use rustide_editor::workspace::{FileError, FileHost};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const SHELL: &str = r"C:\Program Files\PowerShell\7";
const TOOLS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tools/");
const MARK: &[u8] = b"Rustide synthetic project v1";
const LIMIT: u64 = 2048;

pub(super) struct Storage {
    root: PathBuf,
    _lock: File,
}

fn plain(path: &Path, directory: bool) -> io::Result<()> {
    let m = path.symlink_metadata()?;
    if m.file_attributes() & 0x1400 != 0 || !(if directory { m.is_dir() } else { m.is_file() }) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(())
}

fn exact(mut stream: impl Read, expected: &[u8]) -> io::Result<()> {
    let mut bytes = vec![0; expected.len()];
    stream.read_exact(&mut bytes)?;
    if bytes != expected || stream.read(&mut [0])? != 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(())
}

impl Storage {
    pub(super) fn open(folder: &Path) -> io::Result<Self> {
        let invalid = io::ErrorKind::InvalidInput;
        let base = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or(invalid)?);
        let name = folder
            .parent()
            .and_then(Path::file_name)
            .and_then(|s| s.to_str())
            .ok_or(invalid)?;
        let nonce = name.strip_prefix("rustide-b6-").ok_or(invalid)?;
        let root = base.join(name);
        if !base.is_absolute()
            || nonce.len() != 32
            || !nonce
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            || folder.as_os_str() != root.join("project").as_os_str()
        {
            return Err(invalid.into());
        }
        for dir in folder.ancestors() {
            plain(dir, true)?;
        }
        let mark = root.join("fixture");
        plain(&mark, false)?;
        let lock = OpenOptions::new().read(true).share_mode(0).open(&mark)?;
        exact(&lock, MARK)?;
        Ok(Self { root, _lock: lock })
    }
}

impl FileHost for Storage {
    fn private_home(&self) -> Result<PathBuf, FileError> {
        let home = self.root.join("Rustide-Recovery-v1");
        let path = home.to_str().ok_or(FileError::InvalidRecoveryHome)?;
        let expected = format!("{path}\r\n");
        check(
            "Initialize-RecoveryHome.ps1",
            include_bytes!("../../../../../tools/Initialize-RecoveryHome.ps1"),
            "-Parent",
            &self.root,
            expected.as_bytes(),
        )
        .map_err(|_| FileError::InvalidRecoveryHome)?;
        Ok(home)
    }
    fn check_replacement(&self, path: &Path) -> Result<(), FileError> {
        let root = self.root.join("project");
        if ![super::NAME, "src/main.rs", "config/demo.yaml", "demo.toml"]
            .iter()
            .any(|name| {
                path.as_os_str()
                    == root
                        .join(name.replace('/', std::path::MAIN_SEPARATOR_STR))
                        .as_os_str()
            })
        {
            return Err(FileError::OutsideWorkspace);
        }
        check(
            "Assert-ReplacementFile.ps1",
            include_bytes!("../../../../../tools/Assert-ReplacementFile.ps1"),
            "-Path",
            path,
            b"",
        )
        .map_err(|_| FileError::UnsupportedMetadata)
    }
}

fn check(
    name: &str,
    bytes: &[u8],
    parameter: &str,
    value: &Path,
    expected: &[u8],
) -> io::Result<()> {
    let shell = Path::new(SHELL);
    let exe = shell.join("pwsh.exe");
    let script = Path::new(TOOLS).join(name);
    plain(&exe, false)?;
    plain(&script, false)?;
    // Hold the reviewed script read-only through process completion.
    let file = OpenOptions::new().read(true).share_mode(1).open(&script)?;
    exact(&file, bytes)?;
    let mut cmd = Command::new(exe);
    cmd.env_clear()
        .current_dir(shell)
        .creation_flags(0x0800_0000)
        .env("PATH", shell)
        .env("PSModulePath", shell.join("Modules"))
        .env("POWERSHELL_TELEMETRY_OPTOUT", "1")
        .env("POWERSHELL_UPDATECHECK", "Off");
    for key in [
        "SystemRoot",
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
        "TEMP",
        "TMP",
        "ProgramFiles",
        "ProgramData",
    ] {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
    cmd.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-File"])
        .arg(script)
        .arg(parameter)
        .arg(value)
        .arg("-Isolated")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    run(&mut cmd, expected, Duration::from_secs(15))
}

fn run(cmd: &mut Command, expected: &[u8], timeout: Duration) -> io::Result<()> {
    if expected.len() as u64 >= LIMIT {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let start = Instant::now();
    let mut child = cmd.spawn()?;
    // These fixed scripts spawn no children. An overfull pipe stalls the
    // writer until the deadline. Never drain arbitrary diagnostic output.
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() && start.elapsed() < timeout => break,
            Ok(Some(_)) => return Err(io::ErrorKind::PermissionDenied.into()),
            Ok(None) if start.elapsed() < timeout => thread::sleep(Duration::from_millis(10)),
            _ => {
                child.kill()?;
                child.wait()?;
                return Err(io::ErrorKind::TimedOut.into());
            }
        }
    }
    exact(child.stderr.take().ok_or(io::ErrorKind::BrokenPipe)?, b"")?;
    exact(
        child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?,
        expected,
    )
}

#[test]
fn preflight_rejects_unknown_output_failure_and_timeout() {
    assert!(exact(&b"home\r\nextra"[..], b"home\r\n").is_err());
    assert!(exact(&b""[..], b"home\r\n").is_err());
    let test = std::env::current_exe().unwrap();
    let child = || {
        let mut cmd = Command::new(&test);
        cmd.args(["--exact", "no_such_test"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    };
    assert!(run(&mut child(), b"", Duration::from_secs(5)).is_err());
    assert!(run(child().arg("--invalid-option"), b"", Duration::from_secs(5)).is_err());
    assert!(run(&mut child(), b"", Duration::ZERO).is_err());
    assert!(run(&mut child(), &[0; 2048], Duration::from_secs(5)).is_err());
}
