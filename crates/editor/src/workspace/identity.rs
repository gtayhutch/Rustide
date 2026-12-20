//! Physical identity is scoped to the filesystem and lifetime of an open file.
//! A name, timestamp or hash alone cannot distinguish equal-content replacements.

use super::FileError;
use std::fs::{self, File};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// Platform identity of a disk object. Aliases share it and replacing a file
/// changes it. Use the document ID for edit history across replacement saves.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct FileId {
    volume: u64,
    index: u64,
}

impl FileId {
    // A restart can disprove a match using these bytes. Matching IDs alone
    // never authorize restoration or a write.
    pub(super) fn encoded(self) -> [u8; 16] {
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(&self.volume.to_le_bytes());
        bytes[8..].copy_from_slice(&self.index.to_le_bytes());
        bytes
    }
}

pub(super) struct Info {
    pub id: FileId,
    pub links: u64,
}

impl Info {
    /// A matching ID alone does not rule out a newly inserted link.
    pub fn named_file(path: &Path) -> Result<Self, FileError> {
        super::storage::check_parents(path)?;
        let meta = fs::symlink_metadata(path)?;
        if !meta.is_file() || super::storage::is_link(&meta) {
            return Err(FileError::NotRegular);
        }
        Self::at(path, &meta)
    }

    #[cfg(windows)]
    pub fn of(file: &File) -> Result<Self, FileError> {
        let info = winapi_util::file::information(file)?;
        let index = info.file_index();
        if index == 0 {
            return Err(FileError::IdentityUnavailable);
        }
        Ok(Self {
            id: FileId {
                volume: info.volume_serial_number(),
                index,
            },
            links: info.number_of_links(),
        })
    }

    #[cfg(unix)]
    pub fn of(file: &File) -> Result<Self, FileError> {
        Ok(Self::from_metadata(&file.metadata()?))
    }

    #[cfg(unix)]
    fn from_metadata(meta: &fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            id: FileId {
                volume: meta.dev(),
                index: meta.ino(),
            },
            links: meta.nlink(),
        }
    }

    #[cfg(not(any(windows, unix)))]
    pub fn of(_: &File) -> Result<Self, FileError> {
        Err(FileError::IdentityUnavailable)
    }

    pub fn at(path: &Path, meta: &fs::Metadata) -> Result<Self, FileError> {
        #[cfg(unix)]
        {
            let _ = path;
            Ok(Self::from_metadata(meta))
        }
        #[cfg(not(unix))]
        {
            let _ = meta;
            Self::of(&open_identity(path)?)
        }
    }
}

#[cfg(windows)]
fn open_identity(path: &Path) -> Result<File, FileError> {
    use std::os::windows::fs::OpenOptionsExt;
    // Metadata access only, including directories. Do not traverse the final
    // reparse point. Leave ordinary reads, writes and renames available.
    let file = File::options()
        .access_mode(0)
        .custom_flags(0x0200_0000 | 0x0020_0000)
        .open(path)?;
    if super::storage::is_link(&file.metadata()?) {
        return Err(FileError::NotRegular);
    }
    Ok(file)
}

#[cfg(not(windows))]
fn open_identity(path: &Path) -> Result<File, FileError> {
    Ok(File::open(path)?)
}

/// Keep the original filesystem object alive to prevent immediate ID reuse
/// between a deletion and a later scan. Open documents, roots and a bounded
/// number of disk search results pin it.
pub(super) struct Anchor {
    pub id: FileId,
    multiple_links: AtomicBool,
    _held: File,
}

impl Anchor {
    // A later single name could be a surviving alias. Remember the evidence
    // for this identity's lifetime, including checks made through &FileBuffer.
    pub(super) fn record_multiple_links(&self) {
        self.multiple_links.store(true, Ordering::Relaxed);
    }

    pub(super) fn has_multiple_links(&self) -> bool {
        self.multiple_links.load(Ordering::Relaxed)
    }

    #[cfg(windows)]
    pub(super) fn clone_handle(&self) -> Result<File, FileError> {
        Ok(self._held.try_clone()?)
    }

    pub fn open(path: &Path) -> Result<Self, FileError> {
        let held = open_identity(path)?;
        let info = Info::of(&held)?;
        Ok(Self {
            id: info.id,
            multiple_links: AtomicBool::new(info.links != 1),
            _held: held,
        })
    }

    pub fn checked(path: &Path, handle: &File) -> Result<Self, FileError> {
        let expected = Info::of(handle)?;
        let before = Info::named_file(path)?;
        if before.id != expected.id {
            return Err(FileError::StaleSave);
        }
        let anchor = Self::open(path)?;
        let after = Info::named_file(path)?;
        if anchor.id != expected.id || after.id != expected.id {
            return Err(FileError::StaleSave);
        }
        if expected.links != 1 || before.links != 1 || after.links != 1 {
            anchor.record_multiple_links();
        }
        Ok(anchor)
    }
}
