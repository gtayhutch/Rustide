//! Native Windows host for explicitly selected disposable fixtures.
//! Require trusted, stable directories and an ordinary non-impersonating process.
mod policy;
#[cfg(test)]
mod tests;
use policy::Policy;
use rustide_editor::workspace::{FileError, FileHost};
use seaworthy_fsguard::windows::{SecurityDescriptor, create_directory, process_user};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use windows_namespace_request_sys::{
    FileInformationClass, QueryFileInformation, QueryFileInformationByHandle,
};

const MARK: &[u8] = b"Rustide synthetic project v1";
const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const BACKUP_SEMANTICS: u32 = 0x0200_0000;
const DELETE_ON_CLOSE: u32 = 0x0400_0000;
const READ_CONTROL: u32 = 0x20000;
const READ_ATTRIBUTES: u32 = 0x80;
const UNAVAILABLE: u32 = 0x1400; // Reparse point or offline.
const ORDINARY_FILE: u32 = 0x20a6; // Normal, hidden, system, archive, not content indexed.

pub(super) struct Storage {
    root: PathBuf,
    _lock: File,
}

fn refused() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}
fn ensure(ok: bool) -> io::Result<()> {
    if ok { Ok(()) } else { Err(refused()) }
}

fn valid_part(part: &str) -> bool {
    let stem = part
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    let numbered = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|tail| tail.chars().count() == 1 && "0123456789¹²³".contains(tail));
    let alias = stem
        .rsplit_once('~')
        .is_some_and(|(_, n)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    !part.is_empty()
        && !part.ends_with(['.', ' '])
        && !part.contains(|c: char| c < ' ' || r#"/\:*?"<>|"#.contains(c))
        && !matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        && !numbered
        && !alias
}

fn local(path: &Path) -> io::Result<()> {
    let name = path.to_str().ok_or_else(refused)?;
    let root = name.get(..3).ok_or_else(refused)?;
    ensure(
        root.as_bytes()[0].is_ascii_alphabetic()
            && root.ends_with(":\\")
            && name.encode_utf16().count() < 32767
            && name[3..].split('\\').all(valid_part),
    )?;
    ensure(winsafe::GetDriveType(Some(root)) == winsafe::co::DRIVE::FIXED)?;
    let mut filesystem = String::new();
    winsafe::GetVolumeInformation(Some(root), None, None, None, None, Some(&mut filesystem))
        .map_err(|_| refused())?;
    ensure(filesystem == "NTFS")
}

// Open the last component itself. The caller walks from the root down.
fn inspect(path: &Path, directory: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .access_mode(READ_CONTROL | READ_ATTRIBUTES)
        .custom_flags(OPEN_REPARSE_POINT | BACKUP_SEMANTICS)
        .open(path)?;
    let m = file.metadata()?;
    ensure(m.file_attributes() & UNAVAILABLE == 0)?;
    if directory {
        ensure(m.is_dir())?;
    } else {
        ensure(m.is_file() && m.file_attributes() & !ORDINARY_FILE == 0)?;
        ordinary(&file)?;
    }
    Ok(file)
}

fn ordinary(file: &File) -> io::Result<()> {
    let info = QueryFileInformationByHandle::new(file.try_clone()?)
        .perform()
        .map_err(|_| refused())?;
    ensure(info.nNumberOfLinks == 1)?;
    // FileStreamInfo (7). A single default stream fits in 40 bytes.
    // Refuse overflow, unknown records and any second entry without retrying.
    let streams = QueryFileInformation::new(file.try_clone()?, FileInformationClass::from_raw(7))
        .with_capacity(64)
        .perform()
        .map_err(|_| refused())?;
    let size = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
    ensure(default_stream(streams.as_slice(), size))
}

fn default_stream(data: &[u8], size: u64) -> bool {
    data.len() >= 38
        && data[..4] == [0; 4]
        && data[4..8] == 14u32.to_le_bytes()
        && data[8..16] == size.to_le_bytes()
        && data[15] < 128
        && data[23] < 128
        && &data[24..38] == b":\0:\0$\0D\0A\0T\0A\0"
}

fn directories(path: &Path, user: Option<&str>) -> io::Result<()> {
    local(path)?;
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component);
        if !current.is_absolute() {
            continue;
        }
        let entry = inspect(&current, true)?;
        if let Some(user) = user {
            Policy::read(&entry)?.trusted_parent(user, current.parent().is_none())?;
        }
    }
    Ok(())
}

fn nonce(text: &str) -> bool {
    text.len() == 32
        && text
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn private(path: &Path, user: &str, root: bool, directory: bool) -> io::Result<()> {
    Policy::read(&inspect(path, directory)?)?.private(user, root, directory)
}

fn recovery(parent: &Path) -> io::Result<PathBuf> {
    let user = process_user().map_err(|_| refused())?.ok_or_else(refused)?;
    ensure(
        user.starts_with("S-1-")
            && user.len() <= 184
            && user[4..].bytes().all(|b| b.is_ascii_digit() || b == b'-'),
    )?;
    directories(parent, Some(&user))?;
    let home = parent.join("Rustide-Recovery-v1");
    match home.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            // Supply the protected ACL at creation, never tighten an existing tree.
            let sd = SecurityDescriptor::from_sddl(&format!("O:{user}D:P(A;OICI;FA;;;{user})"))?;
            create_directory(&home, &sd)?;
        }
        result => {
            result?;
        }
    }
    private(&home, &user, true, true)?;
    for (i, store) in fs::read_dir(&home)?.enumerate() {
        let store = store?;
        ensure(
            i < 256
                && store
                    .file_name()
                    .to_str()
                    .and_then(|name| name.strip_prefix("workspace-"))
                    .is_some_and(nonce),
        )?;
        let dir = store.path();
        private(&dir, &user, false, true)?;
        for (j, entry) in fs::read_dir(dir)?.enumerate() {
            let entry = entry?;
            ensure(
                j < 13
                    && matches!(
                        entry.file_name().to_str(),
                        Some(
                            "journal"
                                | "attempts"
                                | "outcomes"
                                | "plan-a"
                                | "plan-b"
                                | "0a"
                                | "0b"
                                | "1a"
                                | "1b"
                                | "2a"
                                | "2b"
                                | "3a"
                                | "3b"
                        )
                    ),
            )?;
            private(&entry.path(), &user, false, false)?;
        }
    }
    Ok(home)
}

fn replacement(path: &Path) -> io::Result<()> {
    local(path)?;
    let parent = path.parent().ok_or_else(refused)?;
    directories(parent, None)?;
    let file = inspect(path, false)?;
    let original = Policy::read(&file)?;
    original.inherited()?;
    check_sibling(parent, &original)
}

fn check_sibling(parent: &Path, original: &Policy) -> io::Result<()> {
    // A move can preserve old inherited permissions. Compare the actual
    // owner, group and ACL with inheritance in this directory today.
    let sibling = parent.join(format!(".rustide-check-{:032x}", super::worker::nonce()?));
    let probe = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(DELETE_ON_CLOSE | OPEN_REPARSE_POINT)
        .open(&sibling)?;
    let fresh = Policy::read(&probe)?;
    drop(probe);
    ensure(!sibling.try_exists()? && original == &fresh)
}

impl Storage {
    pub(super) fn open(folder: &Path) -> io::Result<Self> {
        let base = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or_else(refused)?);
        let root = folder.parent().ok_or_else(refused)?;
        let name = root
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(refused)?;
        ensure(
            name.strip_prefix("rustide-b6-").is_some_and(nonce)
                && folder.as_os_str() == base.join(name).join("project").as_os_str(),
        )?;
        directories(folder, None)?;
        let mut lock = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .custom_flags(OPEN_REPARSE_POINT)
            .open(root.join("fixture"))?;
        ensure(lock.metadata()?.file_attributes() & !ORDINARY_FILE == 0)?;
        ordinary(&lock)?;
        let mut bytes = [0u8; MARK.len()];
        lock.read_exact(&mut bytes)?;
        ensure(bytes == MARK && lock.read(&mut [0])? == 0)?;
        Ok(Self {
            root: root.to_owned(),
            _lock: lock,
        })
    }
}

impl FileHost for Storage {
    fn private_home(&self) -> Result<PathBuf, FileError> {
        recovery(&self.root).map_err(|_| FileError::InvalidRecoveryHome)
    }
    fn check_replacement(&self, path: &Path) -> Result<(), FileError> {
        let root = self.root.join("project");
        if ![
            super::NAME,
            r"src\main.rs",
            r"config\demo.yaml",
            "demo.toml",
        ]
        .iter()
        .any(|name| path.as_os_str() == root.join(name).as_os_str())
        {
            return Err(FileError::OutsideWorkspace);
        }
        replacement(path).map_err(|_| FileError::UnsupportedMetadata)
    }
}
