//! Lazy directory listings and explicit, identity-based move discovery.

use super::identity::{Anchor, Info};
use super::{FileBuffer, FileError, FileId, storage};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// A single listing succeeds completely or fails without partial results.
pub const MAX_DIRECTORY_ENTRIES: usize = 4096;
/// Total entry budget for one explicit search, including directories.
pub const MAX_SCAN_ENTRIES: usize = 16_384;
const MAX_DEPTH: usize = 32;

/// Directories sort first, then files, followed by non-traversable entries.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum EntryKind {
    Directory,
    File,
    Link,
    Other,
}

/// A snapshot of one name. Revalidate on use since a listing can become stale.
pub struct Entry {
    /// Relative path under the selected root, with native filename encoding.
    pub path: PathBuf,
    pub kind: EntryKind,
    /// Only regular files and directories receive an identity.
    pub id: Option<FileId>,
    pub(super) multiple_links: bool,
}

/// Result of an explicit search for the open file within this root.
#[derive(Debug, Eq, PartialEq)]
pub enum Location {
    Unchanged,
    /// Unique candidate relative to the root. Following it requires confirmation.
    Moved(PathBuf),
    Missing,
    /// A hard link or multiple matches preclude a unique move.
    Ambiguous,
}

/// One selected folder. Opening it does not read children or execute any code.
#[derive(Clone)]
pub struct Explorer {
    root: PathBuf,
    anchor: Arc<Anchor>,
    pub(super) host: Option<Arc<dyn super::FileHost>>,
}

impl Explorer {
    /// Open a directory without traversing its descendants.
    pub fn open(root: impl AsRef<Path>) -> Result<Self, FileError> {
        let root = storage::directory_path(root.as_ref())?;
        check_directory(&root)?;
        let anchor = Arc::new(Anchor::open(&root)?);
        Ok(Self {
            root,
            anchor,
            host: None,
        })
    }

    /// Absolute root selected for this session.
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub(super) fn resolve(&self, relative: &Path, directory: bool) -> Result<PathBuf, FileError> {
        if relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
        {
            return Err(FileError::OutsideWorkspace);
        }
        if relative.components().count() > MAX_DEPTH {
            return Err(FileError::ScanLimit);
        }
        if !directory {
            storage::check_file_name(relative)?;
        }
        storage::check_parents(&self.root)?;
        check_directory(&self.root)?;
        if Info::at(&self.root, &fs::symlink_metadata(&self.root)?)?.id != self.anchor.id {
            return Err(FileError::OutsideWorkspace);
        }
        let mut path = self.root.clone();
        let mut parts = relative
            .components()
            .filter_map(|part| match part {
                Component::Normal(name) => Some(name),
                _ => None,
            })
            .peekable();
        while let Some(name) = parts.next() {
            #[cfg(windows)]
            storage::check_name(name)?;
            path.push(name);
            if directory || parts.peek().is_some() {
                check_directory(&path)?;
            }
        }
        Ok(path)
    }

    /// List one level, sorted by kind then by native path. Use `""` for the root.
    pub fn list(&self, relative: impl AsRef<Path>) -> Result<Vec<Entry>, FileError> {
        self.list_bounded(relative.as_ref(), MAX_DIRECTORY_ENTRIES)
    }

    fn list_bounded(&self, relative: &Path, limit: usize) -> Result<Vec<Entry>, FileError> {
        self.list_checked(relative, limit, || Ok(()))
    }

    pub(super) fn list_checked(
        &self,
        relative: &Path,
        limit: usize,
        check: impl Fn() -> Result<(), FileError>,
    ) -> Result<Vec<Entry>, FileError> {
        let folder = self.resolve(relative, true)?;
        let mut entries = Vec::new();
        for item in fs::read_dir(&folder)? {
            check()?;
            if entries.len() == limit {
                return Err(FileError::ScanLimit);
            }
            let item = item?;
            #[cfg(windows)]
            storage::check_name(&item.file_name())?;
            let path = item.path();
            let meta = fs::symlink_metadata(&path)?;
            let kind = if storage::is_link(&meta) {
                EntryKind::Link
            } else if meta.is_dir() {
                EntryKind::Directory
            } else if meta.is_file() {
                EntryKind::File
            } else {
                EntryKind::Other
            };
            let info = match kind {
                EntryKind::File | EntryKind::Directory => Some(Info::at(&path, &meta)?),
                _ => None,
            };
            entries.push(Entry {
                path: relative.join(item.file_name()),
                kind,
                id: info.as_ref().map(|i| i.id),
                multiple_links: info.is_some_and(|i| i.links != 1),
            });
        }
        entries.sort_unstable_by(|a, b| (a.kind, &a.path).cmp(&(b.kind, &b.path)));
        Ok(entries)
    }

    /// Read one explicitly selected regular file under this root.
    pub fn open_file(&self, relative: impl AsRef<Path>) -> Result<FileBuffer, FileError> {
        self.open_file_with(relative.as_ref(), storage::DiskFile::read)
    }

    pub(super) fn open_file_with(
        &self,
        relative: &Path,
        read: impl FnOnce(&Path) -> Result<storage::DiskFile, FileError>,
    ) -> Result<FileBuffer, FileError> {
        let mut file = FileBuffer::open_with(&self.resolve(relative, false)?, read)?;
        file.workspace = Some(self.clone());
        Ok(file)
    }

    /// Recheck the selected root and each directory even if the leaf
    /// has exactly the same identity and bytes as before.
    pub(super) fn validate_path(&self, absolute: &Path) -> Result<(), FileError> {
        let relative = absolute
            .strip_prefix(&self.root)
            .map_err(|_| FileError::OutsideWorkspace)?;
        self.resolve(relative, false)?;
        Ok(())
    }

    /// Search on demand, never following links. Incomplete scans return an
    /// error instead of suggesting a move from incomplete evidence.
    pub fn locate(&self, file: &FileBuffer) -> Result<Location, FileError> {
        let original = file
            .path()
            .strip_prefix(&self.root)
            .map_err(|_| FileError::OutsideWorkspace)?;
        let mut folders = vec![PathBuf::new()];
        let mut remaining = MAX_SCAN_ENTRIES;
        let mut candidate = None;
        while let Some(folder) = folders.pop() {
            let entries = self.list_bounded(&folder, remaining.min(MAX_DIRECTORY_ENTRIES))?;
            remaining -= entries.len();
            for entry in entries {
                if entry.kind == EntryKind::Directory {
                    folders.push(entry.path);
                } else if entry.kind == EntryKind::File && entry.id == Some(file.file_id()) {
                    if entry.multiple_links || candidate.is_some() {
                        file.anchor.record_multiple_links();
                    }
                    if file.anchor.has_multiple_links() {
                        return Ok(Location::Ambiguous);
                    }
                    candidate = Some(entry.path);
                }
            }
        }
        Ok(match candidate {
            None => Location::Missing,
            Some(path) if path == original => Location::Unchanged,
            Some(path) => Location::Moved(path),
        })
    }

    /// Confirm a suggested move after rescanning. Keep the previous baseline
    /// so an external content change still requires conflict resolution.
    pub fn follow_rename(
        &self,
        file: &mut FileBuffer,
        relative: impl AsRef<Path>,
    ) -> Result<(), FileError> {
        let relative = relative.as_ref();
        let path = self.resolve(relative, false)?;
        file.check_workspace(&path)?;
        if !matches!(self.locate(file)?, Location::Moved(found) if found == relative) {
            return Err(FileError::UnconfirmedRename);
        }
        let meta = fs::symlink_metadata(&path)?;
        if !meta.is_file() || storage::is_link(&meta) {
            return Err(FileError::UnconfirmedRename);
        }
        let info = Info::at(&path, &meta)?;
        if info.id != file.file_id() {
            return Err(FileError::UnconfirmedRename);
        }
        if info.links != 1 {
            file.anchor.record_multiple_links();
            return Err(FileError::UnconfirmedRename);
        }
        file.path = path;
        Ok(())
    }
}

fn check_directory(path: &Path) -> Result<(), FileError> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || storage::is_link(&meta) {
        return Err(FileError::OutsideWorkspace);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listing_at_the_budget_is_complete_and_overflow_fails() {
        let root = std::env::temp_dir().join(format!("rustide-list-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        #[cfg(unix)]
        let root = root.canonicalize().unwrap();
        let explorer = Explorer::open(&root).unwrap();
        fs::write(root.join("a"), b"").unwrap();
        assert_eq!(explorer.list_bounded(Path::new(""), 1).unwrap().len(), 1);
        fs::write(root.join("b"), b"").unwrap();
        assert!(matches!(
            explorer.list_bounded(Path::new(""), 1),
            Err(FileError::ScanLimit)
        ));
        drop(explorer);
        fs::remove_file(root.join("a")).unwrap();
        fs::remove_file(root.join("b")).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
