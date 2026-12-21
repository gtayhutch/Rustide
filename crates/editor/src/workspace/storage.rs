//! Filesystem operations for the workspace. No in-place writes to user files.

use super::{Anchor, Explorer, FileBuffer, FileError, FileId, MAX_FILE_BYTES, identity::Info};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

pub(super) fn check_parents(path: &Path) -> Result<(), FileError> {
    // Walk from the root down. A link in an earlier component redirects
    // even a regular final file, including a staged name during cleanup.
    let mut parent = PathBuf::new();
    let Some(directory) = path.parent() else {
        return Ok(());
    };
    for component in directory.components() {
        parent.push(component);
        if matches!(component, std::path::Component::Normal(_))
            && is_link(&fs::symlink_metadata(&parent)?)
        {
            return Err(FileError::NotRegular);
        }
    }
    Ok(())
}

pub(super) fn local_path(path: &Path) -> Result<PathBuf, FileError> {
    if path.file_name().is_none() {
        return Err(FileError::NotRegular);
    }
    directory_path(path)
}

// Path::file_name and components skip trailing separators and a final ".".
// Require the actual request to end at the file name before resolving it.
pub(super) fn check_file_name(path: &Path) -> Result<(), FileError> {
    let name = path.file_name().ok_or(FileError::NotRegular)?;
    let requested = path.as_os_str().as_encoded_bytes();
    if !requested.ends_with(name.as_encoded_bytes()) {
        return Err(FileError::NotRegular);
    }
    Ok(())
}

pub(super) fn file_path(path: &Path) -> Result<PathBuf, FileError> {
    check_file_name(path)?;
    directory_path(path)
}

#[cfg(windows)]
pub(super) fn check_name(name: &std::ffi::OsStr) -> Result<(), FileError> {
    let name = name.to_string_lossy();
    // Do not allow a nested drive prefix to reset PathBuf::push, or a
    // Win32 device/stream alias to select something other than the entry.
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    if name.contains(':')
        || name.ends_with([' ', '.'])
        || matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        || matches!(
            stem.strip_prefix("COM")
                .or_else(|| stem.strip_prefix("LPT")),
            Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
        )
    {
        return Err(FileError::NotRegular);
    }
    Ok(())
}

#[cfg(windows)]
fn check_names(path: &Path) -> Result<(), FileError> {
    for component in path.components() {
        if let std::path::Component::Normal(name) = component {
            check_name(name)?;
        }
    }
    Ok(())
}

pub(super) fn directory_path(path: &Path) -> Result<PathBuf, FileError> {
    // On Windows absolute() can discard a trailing dot or space. Validate
    // the requested spelling before it can resolve to a different name.
    #[cfg(windows)]
    check_names(path)?;
    let path = std::path::absolute(path)?;
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        if !matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
        {
            return Err(FileError::NotRegular);
        }
        check_names(&path)?;
    }
    check_parents(&path)?;
    Ok(path)
}

pub(super) fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return true;
    }
    metadata.is_symlink()
}

fn regular(metadata: &fs::Metadata) -> Result<(), FileError> {
    if is_link(metadata) || !metadata.is_file() {
        return Err(FileError::NotRegular);
    }
    if metadata.len() > MAX_FILE_BYTES as u64 {
        return Err(FileError::TooLarge);
    }
    Ok(())
}

// Compare the held object without opening a name again or allocating another
// file-sized buffer. A concurrent truncation is a mismatch, never success.
fn matches_bytes(mut file: &File, expected: &[u8]) -> io::Result<bool> {
    if file.metadata()?.len() != expected.len() as u64 {
        return Ok(false);
    }
    file.rewind()?;
    let mut buffer = [0; 8192];
    for chunk in expected.chunks(buffer.len()) {
        if let Err(e) = file.read_exact(&mut buffer[..chunk.len()]) {
            if e.kind() == io::ErrorKind::UnexpectedEof {
                return Ok(false);
            }
            return Err(e);
        }
        if chunk != &buffer[..chunk.len()] {
            return Ok(false);
        }
    }
    Ok(file.metadata()?.len() == expected.len() as u64)
}

pub(super) struct DiskFile {
    // Keep the handle through replacement so cooperating writers cannot both
    // pass their final comparison against the same file.
    handle: File,
    pub(super) id: FileId,
    multiple_links: bool,
    pub(super) bytes: Vec<u8>,
}

enum Access<'a> {
    Read,
    Snapshot,
    Replace,
    Navigate(&'a dyn Fn() -> Result<(), FileError>),
}

impl DiskFile {
    pub(super) fn read(path: &Path) -> Result<Self, FileError> {
        Self::open(path, Access::Read)
    }

    // Recheck the held bytes and the final name without allocating a
    // second file-sized buffer. The receipt provides no handle of its own.
    pub(super) fn snapshot(
        path: &Path,
        recheck: impl FnOnce() -> Result<(), FileError>,
    ) -> Result<Self, FileError> {
        let file = Self::open(path, Access::Snapshot)?;
        recheck()?;
        if !matches_bytes(&file.handle, &file.bytes)? {
            return Err(FileError::StaleSave);
        }
        if file.anchor(path)?.has_multiple_links() {
            return Err(FileError::MultipleLinks);
        }
        Ok(file)
    }

    pub(super) fn for_navigation(
        path: &Path,
        check: &dyn Fn() -> Result<(), FileError>,
    ) -> Result<Self, FileError> {
        Self::open(path, Access::Navigate(check))
    }

    pub(super) fn for_replacement(path: &Path) -> Result<Self, FileError> {
        Self::open(path, Access::Replace)
    }

    fn open(path: &Path, access: Access<'_>) -> Result<Self, FileError> {
        if let Access::Navigate(check) = access {
            check()?;
        }
        let replacing = matches!(access, Access::Replace);
        #[cfg(test)]
        super::recovery::probe::progress(0);
        let (handle, info) = Self::open_handle(path, replacing)?;
        if matches!(access, Access::Snapshot) && Info::of(&handle)?.links != 1 {
            return Err(FileError::MultipleLinks);
        }
        if let Access::Navigate(check) = access {
            check()?;
        }
        #[cfg(test)]
        super::recovery::probe::stage(super::recovery::probe::Stage::Opened);
        let mut bytes = Vec::with_capacity(info.len() as usize);
        let mut reader = (&handle).take(MAX_FILE_BYTES as u64 + 1);
        #[cfg(test)]
        super::recovery::probe::project_read(path, replacing, &mut reader, &mut bytes)?;
        if let Access::Navigate(check) = access {
            // Cooperate between chunks without holding a search lock over
            // filesystem I/O. The outer reader owns the single size limit.
            const CHUNK: u64 = 64 * 1024;
            loop {
                #[cfg(test)]
                super::recovery::probe::progress(bytes.len());
                check()?;
                if reader.by_ref().take(CHUNK).read_to_end(&mut bytes)? < CHUNK as usize {
                    break;
                }
            }
            check()?;
        } else {
            reader.read_to_end(&mut bytes)?;
        }
        #[cfg(test)]
        super::recovery::probe::progress(bytes.len());
        #[cfg(test)]
        super::recovery::probe::stage(super::recovery::probe::Stage::Read);
        if bytes.len() > MAX_FILE_BYTES {
            return Err(FileError::TooLarge);
        }
        let held = Info::of(&handle)?;
        let named = Info::named_file(path)?;
        if named.id != held.id {
            return Err(FileError::StaleSave);
        }
        #[cfg(test)]
        super::recovery::probe::stage(super::recovery::probe::Stage::Validated);
        Ok(Self {
            handle,
            id: held.id,
            multiple_links: held.links != 1 || named.links != 1,
            bytes,
        })
    }

    pub(super) fn search_handle(path: &Path) -> Result<(File, fs::Metadata), FileError> {
        Self::open_handle(path, false)
    }

    fn open_handle(path: &Path, replacing: bool) -> Result<(File, fs::Metadata), FileError> {
        check_parents(path)?;
        let info = fs::symlink_metadata(path)?;
        regular(&info)?;
        if replacing && info.permissions().readonly() {
            return Err(FileError::ReadOnly);
        }
        let mut options = File::options();
        options.read(true).write(replacing);
        #[cfg(windows)]
        {
            options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
            // Exclude open writers while reading. FILE_SHARE_DELETE is
            // needed only while we hold the destination through rename.
            options.share_mode(if replacing { 0x1 | 0x4 } else { 0x1 });
        }
        let handle = options.open(path)?;
        #[cfg(unix)]
        if replacing {
            handle.try_lock().map_err(io::Error::from)?;
        }
        let info = handle.metadata()?;
        regular(&info)?;
        Ok((handle, info))
    }

    pub(super) fn anchor(&self, path: &Path) -> Result<Anchor, FileError> {
        let anchor = Anchor::checked(path, &self.handle)?;
        self.observe_links(&anchor);
        Ok(anchor)
    }

    pub(super) fn observe_links(&self, anchor: &Anchor) {
        if self.id == anchor.id && self.multiple_links {
            anchor.record_multiple_links();
        }
    }

    pub(super) fn check_replacement(
        &self,
        binding: &FileBuffer,
    ) -> Result<fs::Metadata, FileError> {
        if self.id != binding.file_id() {
            return Err(FileError::StaleSave);
        }
        if self.multiple_links || Info::of(&self.handle)?.links != 1 {
            binding.anchor.record_multiple_links();
            return Err(FileError::MultipleLinks);
        }
        let meta = self.handle.metadata()?;
        if meta.permissions().readonly() {
            return Err(FileError::ReadOnly);
        }
        check_metadata(&meta)?;
        #[cfg(windows)]
        check_zone_marker(binding.path())?;
        Ok(meta)
    }
}

pub(super) struct Staged {
    path: PathBuf,
    parent: Explorer,
    handle: Option<File>,
    published_by_rename: bool,
}

impl Staged {
    fn create(target: &Path) -> Result<Self, FileError> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let parent = Explorer::open(target.parent().ok_or(FileError::NotRegular)?)?;
        let mut options = OpenOptions::new();
        options.create_new(true).read(true).write(true);
        // Deny ordinary readers as well as writers until we release the
        // staging handle. Metadata-only identity checks remain possible.
        #[cfg(windows)]
        options.share_mode(0);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        for _ in 0..32 {
            let serial = NEXT.fetch_add(1, Ordering::Relaxed);
            let name = format!(".rustide-{}-{serial}.tmp", std::process::id());
            let path = target.with_file_name(name);
            if path.as_os_str().eq_ignore_ascii_case(target.as_os_str()) {
                continue;
            }
            match options.open(&path) {
                Ok(file) => {
                    return Ok(Self {
                        path,
                        parent,
                        handle: Some(file),
                        published_by_rename: false,
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        Err(io::Error::from(io::ErrorKind::AlreadyExists).into())
    }

    pub(super) fn write(target: &Path, text: &str) -> Result<Self, FileError> {
        Self::write_with(target, |file| {
            file.write_all(text.as_bytes())?;
            file.sync_all()
        })
    }

    fn write_with(
        target: &Path,
        write: impl FnOnce(&mut File) -> io::Result<()>,
    ) -> Result<Self, FileError> {
        let mut staged = Self::create(target)?;
        if !staged.owns_name() {
            return Err(FileError::ChangedTemporaryFile);
        }
        let file = staged.handle.as_mut().expect("newly created file");
        if Info::of(file)?.links != 1 {
            return Err(FileError::MultipleLinks);
        }
        write(file)?;
        Ok(staged)
    }

    fn owns_name(&self) -> bool {
        // Even the original inode can be moved into a different directory
        // that has taken over the same path. Keep the parent pinned as well.
        if self.parent.validate_path(&self.path).is_err() {
            return false;
        }
        let Some(held) = self.handle.as_ref().and_then(|f| Info::of(f).ok()) else {
            return false;
        };
        fs::symlink_metadata(&self.path).is_ok_and(|meta| {
            meta.is_file()
                && !is_link(&meta)
                && Info::at(&self.path, &meta).is_ok_and(|named| named.id == held.id)
        })
    }

    pub(super) fn verify(&self, text: &str) -> Result<(), FileError> {
        if !self.owns_name() {
            return Err(FileError::ChangedTemporaryFile);
        }
        let file = self.handle.as_ref().expect("staged file");
        if Info::of(file)?.links != 1 {
            return Err(FileError::MultipleLinks);
        }
        if !matches_bytes(file, text.as_bytes())? {
            return Err(FileError::ChangedTemporaryFile);
        }
        Ok(())
    }

    pub(super) fn replace(
        self,
        binding: &FileBuffer,
        disk: &DiskFile,
        text: &str,
        prepared: &fs::Metadata,
    ) -> Result<Anchor, FileError> {
        // A pending edit must not silently acquire different permissions
        // while waiting for commit. Copy only the checked, original values.
        verify_metadata(prepared, &disk.check_replacement(binding)?)?;
        if binding.path().parent() != Some(self.parent.root()) || !self.owns_name() {
            return Err(FileError::ChangedTemporaryFile);
        }
        let file = self.handle.as_ref().expect("staged file");
        if Info::of(file)?.links != 1 {
            return Err(FileError::MultipleLinks);
        }
        let anchor = Anchor::checked(&self.path, file)?;
        preserve_metadata(prepared, file)?;
        file.sync_all()?;
        self.publish_replacement(binding, disk, text, anchor, prepared)
    }

    fn publish_replacement(
        mut self,
        binding: &FileBuffer,
        disk: &DiskFile,
        text: &str,
        anchor: Anchor,
        prepared: &fs::Metadata,
    ) -> Result<Anchor, FileError> {
        // Comparison and metadata sync can take time. Recheck both held
        // files before the final name checks. These are still separate I/O.
        self.verify(text)?;
        #[cfg(unix)]
        if !matches_bytes(&disk.handle, &disk.bytes)? {
            return Err(FileError::StaleSave);
        }
        let target = binding.path();
        binding.check_workspace(target)?;
        let named = Info::named_file(target)?;
        if named.id != disk.id || named.id != binding.file_id() {
            return Err(FileError::StaleSave);
        }
        if named.links != 1 {
            binding.anchor.record_multiple_links();
            return Err(FileError::MultipleLinks);
        }
        verify_metadata(prepared, &disk.check_replacement(binding)?)?;
        let staged = self.handle.as_ref().expect("staged file");
        verify_metadata(prepared, &staged.metadata()?)?;
        if !self.owns_name() || Info::of(staged)?.links != 1 {
            return Err(FileError::ChangedTemporaryFile);
        }
        #[cfg(windows)]
        {
            // Release the handle that denies deletion for rename. Retain
            // the checked identity for safe cleanup if the rename fails.
            self.handle = Some(anchor.clone_handle()?);
        }
        fs::rename(&self.path, target)?;
        self.published_by_rename = true;
        Ok(anchor)
    }

    pub(super) fn publish_new(
        self,
        target: &Path,
        text: &str,
        workspace: Option<&Explorer>,
    ) -> Result<Anchor, FileError> {
        self.verify(text)?;
        let file = self.handle.as_ref().expect("staged file");
        check_copy_permissions(file)?;
        let anchor = Anchor::checked(&self.path, file)?;
        if let Some(workspace) = workspace {
            workspace.validate_path(target)?;
        }
        self.link_copy(target, text, anchor, workspace)
    }

    fn link_copy(
        self,
        target: &Path,
        text: &str,
        anchor: Anchor,
        workspace: Option<&Explorer>,
    ) -> Result<Anchor, FileError> {
        // A same-inode rewrite can pass the identity and link-count checks
        // while we establish the anchor and validate the destination.
        self.verify(text)?;
        // The final byte comparison can outlast a workspace root swap.
        // Pinning the immediate parent alone cannot detect that move.
        if let Some(workspace) = workspace {
            workspace.validate_path(target)?;
        }
        let file = self.handle.as_ref().expect("staged file");
        check_copy_permissions(file)?;
        let named = Info::named_file(&self.path)?;
        if target.parent() != Some(self.parent.root())
            || named.id != anchor.id
            || named.links != 1
            || !self.owns_name()
        {
            return Err(FileError::ChangedTemporaryFile);
        }
        // Link the fully written file under a fresh name. Never fall back to
        // an overwriting rename when hard links are unavailable.
        match fs::hard_link(&self.path, target) {
            Ok(()) => Ok(anchor),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(FileError::DestinationExists),
            Err(e) => Err(e.into()),
        }
    }
}

// Save As must leave the owner able to reopen and edit a private copy.
fn check_copy_permissions(file: &File) -> Result<(), FileError> {
    let meta = file.metadata()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.mode() & 0o7777 != 0o600 {
            return Err(FileError::UnsupportedMetadata);
        }
    }
    if meta.permissions().readonly() {
        return Err(FileError::ReadOnly);
    }
    Ok(())
}

#[cfg(windows)]
fn check_zone_marker(path: &Path) -> Result<(), FileError> {
    // Replacing the unnamed data stream would also discard this security
    // label. Query its presence without reading or logging URLs in the stream.
    let mut stream = path.as_os_str().to_os_string();
    stream.push(":Zone.Identifier");
    match File::options()
        .access_mode(0)
        .custom_flags(0x0020_0000)
        .open(stream)
    {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err(FileError::UnsupportedMetadata),
    }
}

// Run before creating a sibling and again at commit. Owner and group
// compatibility can only be established once the sibling exists.
fn check_metadata(meta: &fs::Metadata) -> Result<(), FileError> {
    #[cfg(windows)]
    {
        // Read-only and reparse points are checked separately. Do not
        // silently drop encryption, compression, sparse data or offline state.
        const BASIC: u32 = 0x2 | 0x4 | 0x20 | 0x80 | 0x2000;
        if meta.file_attributes() & !BASIC != 0 {
            return Err(FileError::UnsupportedMetadata);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.mode() & 0o7000 != 0 {
            return Err(FileError::UnsupportedMetadata);
        }
    }
    Ok(())
}

fn preserve_metadata(meta: &fs::Metadata, staged: &File) -> Result<(), FileError> {
    check_metadata(meta)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTimesExt;
        staged.set_times(fs::FileTimes::new().set_created(meta.created()?))?;
        staged.set_permissions(meta.permissions())?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let fresh = staged.metadata()?;
        if meta.uid() != fresh.uid() || meta.gid() != fresh.gid() {
            return Err(FileError::UnsupportedMetadata);
        }
        staged.set_permissions(meta.permissions())?;
    }
    verify_metadata(meta, &staged.metadata()?)
}

// Copying metadata and comparing file contents can both take time. Recheck
// supported properties from the held objects without reapplying stale modes.
fn verify_metadata(original: &fs::Metadata, staged: &fs::Metadata) -> Result<(), FileError> {
    check_metadata(original)?;
    check_metadata(staged)?;
    #[cfg(windows)]
    {
        const PRESERVE: u32 = 0x2 | 0x4 | 0x2000;
        if (staged.file_attributes() ^ original.file_attributes()) & PRESERVE != 0
            || staged.created()? != original.created()?
        {
            return Err(FileError::UnsupportedMetadata);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if original.uid() != staged.uid()
            || original.gid() != staged.gid()
            || staged.permissions() != original.permissions()
        {
            return Err(FileError::UnsupportedMetadata);
        }
    }
    Ok(())
}

impl Drop for Staged {
    fn drop(&mut self) {
        if !self.published_by_rename {
            // The parent or the staged name may now refer to a different
            // object. Prefer leaving an orphan to deleting an unrelated file.
            if !self.owns_name() {
                return;
            }
            drop(self.handle.take());
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rustide-{label}-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        #[cfg(unix)]
        let dir = dir.canonicalize().unwrap();
        dir
    }

    #[test]
    fn snapshot_rechecks_the_receipt_and_rejects_links_before_delivery() {
        let dir = fixture("disk-reference");
        let path = dir.join("file");
        fs::write(&path, "saved").unwrap();
        let expired = DiskFile::snapshot(&path, || Err(FileError::StaleRecovery));
        assert!(matches!(expired, Err(FileError::StaleRecovery)));
        fs::hard_link(&path, dir.join("alias")).unwrap();
        let aliased = DiskFile::snapshot(&path, || panic!("linked snapshot reached recheck"));
        fs::remove_dir_all(dir).unwrap();
        assert!(matches!(aliased, Err(FileError::MultipleLinks)));
    }

    #[test]
    #[cfg(unix)]
    fn snapshot_rejects_a_same_size_rewrite_or_identical_replacement_during_recheck() {
        let dir = fixture("disk-reference-drift");
        let path = dir.join("file");
        fs::write(&path, "saved").unwrap();
        let rewritten = DiskFile::snapshot(&path, || {
            fs::write(&path, "newer")?;
            Ok(())
        });
        assert!(matches!(rewritten, Err(FileError::StaleSave)));
        let replaced = DiskFile::snapshot(&path, || {
            fs::rename(&path, dir.join("old"))?;
            fs::write(&path, "newer")?;
            Ok(())
        });
        fs::remove_dir_all(dir).unwrap();
        assert!(matches!(replaced, Err(FileError::StaleSave)));
    }

    #[test]
    #[cfg(unix)]
    fn save_as_rechecks_the_root_after_the_copy_directory_moves_intact() {
        let dir = fixture("copy-root");
        let root = dir.join("project");
        let old = dir.join("old");
        fs::create_dir_all(root.join("sub")).unwrap();
        let workspace = Explorer::open(&root).unwrap();
        let target = root.join("sub/copy");
        let staged = Staged::write(&target, "draft").unwrap();
        let anchor = Anchor::checked(&staged.path, staged.handle.as_ref().unwrap()).unwrap();
        workspace.validate_path(&target).unwrap();

        // Simulate a root swap after destination validation. The staged
        // name, contents and immediate parent still pass all their checks.
        fs::rename(&root, &old).unwrap();
        fs::create_dir(&root).unwrap();
        fs::rename(old.join("sub"), root.join("sub")).unwrap();
        staged.verify("draft").unwrap();
        let result = staged.link_copy(&target, "draft", anchor, Some(&workspace));
        let published = target.exists();
        drop(workspace);
        fs::remove_dir_all(dir).unwrap();
        assert!(!published);
        assert!(matches!(result, Err(FileError::OutsideWorkspace)));
    }

    #[test]
    #[cfg(unix)]
    fn save_as_refuses_a_same_size_rewrite_after_anchor_validation() {
        let dir = fixture("copy-rewrite");
        let target = dir.join("copy");
        let staged = Staged::write(&target, "draft").unwrap();
        staged.verify("draft").unwrap();
        let anchor = Anchor::checked(&staged.path, staged.handle.as_ref().unwrap()).unwrap();
        let path = staged.path.clone();
        fs::write(&path, "other").unwrap();
        let result = staged.link_copy(&target, "draft", anchor, None);
        let published = target.exists();
        if published {
            fs::remove_file(&target).unwrap();
        }
        fs::remove_dir(dir).unwrap();
        assert!(matches!(result, Err(FileError::ChangedTemporaryFile)));
        assert!(!published);
        assert!(!path.exists());
    }

    #[test]
    fn a_staged_copy_can_only_be_published_in_its_original_directory() {
        let dir = fixture("stage-sibling");
        let other = dir.join("other");
        fs::create_dir(&other).unwrap();
        let target = other.join("copy");
        let stage = Staged::write(&dir.join("copy"), "draft").unwrap();
        let path = stage.path.clone();
        assert!(matches!(
            stage.publish_new(&target, "draft", None),
            Err(FileError::ChangedTemporaryFile)
        ));
        assert!(!target.exists());
        assert!(!path.exists());
        fs::remove_dir(other).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn returning_the_same_staged_inode_to_a_replaced_parent_is_not_ownership() {
        let root = fixture("replaced-parent");
        let dir = root.join("chosen");
        let old = root.join("old");
        fs::create_dir(&dir).unwrap();
        let target = dir.join("copy");
        let staged = Staged::write(&target, "draft").unwrap();
        let path = staged.path.clone();
        fs::rename(&dir, &old).unwrap();
        fs::create_dir(&dir).unwrap();
        fs::rename(old.join(path.file_name().unwrap()), &path).unwrap();
        let result = staged.publish_new(&target, "draft", None);
        let published = target.exists();
        let remaining = fs::read(&path);
        if published {
            fs::remove_file(target).unwrap();
        }
        if remaining.is_ok() {
            fs::remove_file(path).unwrap();
        }
        fs::remove_dir(old).unwrap();
        fs::remove_dir(dir).unwrap();
        fs::remove_dir(root).unwrap();
        assert!(matches!(result, Err(FileError::ChangedTemporaryFile)));
        assert!(!published);
        assert_eq!(remaining.unwrap(), b"draft");
    }

    #[test]
    fn cancelling_after_a_name_change_cannot_remove_an_unrelated_file() {
        let dir = fixture("stale-stage");
        let unrelated = dir.join("unrelated");
        fs::write(&unrelated, "keep").unwrap();
        let mut staged = Staged::write(&dir.join("target"), "draft").unwrap();
        // Model a changed path lookup even on systems that deny a directory
        // rename while the original staged handle is open.
        let original = std::mem::replace(&mut staged.path, unrelated.clone());
        let verification = staged.verify("draft");
        drop(staged);
        let result = fs::read(&unrelated);
        fs::remove_file(original).unwrap();
        if result.is_ok() {
            fs::remove_file(unrelated).unwrap();
        }
        fs::remove_dir(dir).unwrap();
        assert_eq!(result.unwrap(), b"keep");
        assert!(matches!(verification, Err(FileError::ChangedTemporaryFile)));
    }

    #[test]
    #[cfg(unix)]
    fn a_swapped_symlink_to_the_same_file_cannot_become_an_anchor() {
        let dir = fixture("anchor-symlink");
        let target = dir.join("note");
        let original = dir.join("moved");
        fs::write(&target, "base").unwrap();
        let disk = DiskFile::read(&target).unwrap();
        fs::rename(&target, &original).unwrap();
        std::os::unix::fs::symlink(&original, &target).unwrap();
        let anchor = disk.anchor(&target);
        fs::remove_file(target).unwrap();
        fs::remove_file(original).unwrap();
        fs::remove_dir(dir).unwrap();
        assert!(matches!(anchor, Err(FileError::NotRegular)));
    }

    #[cfg(unix)]
    #[test]
    fn save_as_requires_private_and_reopenable_staging_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = fixture("save-as-mode");
        let target = dir.join("copy");
        for mode in [0o644, 0o200, 0o400, 0o000, 0o700] {
            let staged = Staged::write(&target, "draft").unwrap();
            fs::set_permissions(&staged.path, fs::Permissions::from_mode(mode)).unwrap();
            let result = staged.publish_new(&target, "draft", None);
            let published = target.exists();
            if published {
                fs::remove_file(&target).unwrap();
            }
            assert!(matches!(result, Err(FileError::UnsupportedMetadata)));
            assert!(!published);
        }
        fs::remove_dir(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn replacement_refuses_mode_drift_after_metadata_copy() {
        use std::os::unix::fs::PermissionsExt;
        let dir = fixture("mode-drift");
        let target = dir.join("file");
        for change_source in [true, false] {
            fs::write(&target, "base").unwrap();
            fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
            let binding = FileBuffer::open(&target).unwrap();
            let disk = DiskFile::for_replacement(&target).unwrap();
            let stage = Staged::write(&target, "draft").unwrap();
            let file = stage.handle.as_ref().unwrap();
            let anchor = Anchor::checked(&stage.path, file).unwrap();
            let prepared = disk.handle.metadata().unwrap();
            preserve_metadata(&prepared, file).unwrap();
            file.sync_all().unwrap();
            if change_source {
                fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
            } else {
                file.set_permissions(fs::Permissions::from_mode(0o644))
                    .unwrap();
            }
            let result = stage.publish_replacement(&binding, &disk, "draft", anchor, &prepared);
            assert!(matches!(result, Err(FileError::UnsupportedMetadata)));
            assert_eq!(fs::read(&target).unwrap(), b"base");
            assert_eq!(
                fs::metadata(&target).unwrap().permissions().mode() & 0o7777,
                if change_source { 0o600 } else { 0o640 }
            );
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        }
        fs::remove_file(target).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    #[cfg(windows)]
    fn replacement_refuses_changed_creation_time_after_metadata_copy() {
        use std::os::windows::fs::FileTimesExt;
        let dir = fixture("creation-drift");
        let target = dir.join("file");
        fs::write(&target, "base").unwrap();
        let binding = FileBuffer::open(&target).unwrap();
        let disk = DiskFile::for_replacement(&target).unwrap();
        let stage = Staged::write(&target, "draft").unwrap();
        let file = stage.handle.as_ref().unwrap();
        let anchor = Anchor::checked(&stage.path, file).unwrap();
        let prepared = disk.handle.metadata().unwrap();
        preserve_metadata(&prepared, file).unwrap();
        file.set_times(fs::FileTimes::new().set_created(std::time::SystemTime::UNIX_EPOCH))
            .unwrap();
        file.sync_all().unwrap();
        let result = stage.publish_replacement(&binding, &disk, "draft", anchor, &prepared);
        drop(disk);
        drop(binding);
        let bytes = fs::read(&target).unwrap();
        fs::remove_file(target).unwrap();
        fs::remove_dir(dir).unwrap();
        assert!(matches!(result, Err(FileError::UnsupportedMetadata)));
        assert_eq!(bytes, b"base");
    }

    #[test]
    fn a_target_link_first_seen_at_publication_prevents_later_move_confirmation() {
        let dir = fixture("late-target-link");
        let target = dir.join("source");
        let alias = dir.join("other");
        fs::write(&target, "base").unwrap();
        let mut binding = FileBuffer::open(&target).unwrap();
        let disk = DiskFile::for_replacement(&target).unwrap();
        let stage = Staged::write(&target, "draft").unwrap();
        let file = stage.handle.as_ref().unwrap();
        let anchor = Anchor::checked(&stage.path, file).unwrap();
        let prepared = disk.handle.metadata().unwrap();
        preserve_metadata(&prepared, file).unwrap();
        file.sync_all().unwrap();
        fs::hard_link(&target, &alias).unwrap();
        let result = stage.publish_replacement(&binding, &disk, "draft", anchor, &prepared);
        drop(disk);
        fs::remove_file(&target).unwrap();
        let explorer = Explorer::open(&dir).unwrap();
        let follow = explorer.follow_rename(&mut binding, "other");
        let bytes = fs::read(&alias).unwrap();
        drop((explorer, binding));
        fs::remove_file(alias).unwrap();
        fs::remove_dir(dir).unwrap();
        assert!(matches!(result, Err(FileError::MultipleLinks)));
        assert!(matches!(follow, Err(FileError::UnconfirmedRename)));
        assert_eq!(bytes, b"base");
    }

    #[test]
    fn replacement_rechecks_staged_bytes_after_the_first_verification() {
        let dir = fixture("late-stage");
        let target = dir.join("source");
        fs::write(&target, "base").unwrap();
        let binding = FileBuffer::open(&target).unwrap();
        let stage = Staged::write(&target, "draft").unwrap();
        stage.verify("draft").unwrap();
        let disk = DiskFile::for_replacement(&target).unwrap();
        // Simulate a late same-length change even on systems that exclude
        // other writers while the staging handle is held.
        let mut writer = stage.handle.as_ref().unwrap();
        writer.rewind().unwrap();
        writer.write_all(b"other").unwrap();
        let result = stage.replace(&binding, &disk, "draft", &disk.handle.metadata().unwrap());
        drop(disk);
        drop(binding);
        let contents = fs::read(&target).unwrap();
        fs::remove_file(target).unwrap();
        fs::remove_dir(dir).unwrap();
        assert!(matches!(result, Err(FileError::ChangedTemporaryFile)));
        assert_eq!(contents, b"base");
    }

    #[cfg(unix)]
    #[test]
    fn a_noncooperating_writer_after_comparison_keeps_its_bytes() {
        let dir = fixture("late-external");
        let target = dir.join("source");
        fs::write(&target, "base").unwrap();
        let binding = FileBuffer::open(&target).unwrap();
        let stage = Staged::write(&target, "draft").unwrap();
        let disk = DiskFile::for_replacement(&target).unwrap();
        fs::write(&target, "late").unwrap();
        let result = stage.replace(&binding, &disk, "draft", &disk.handle.metadata().unwrap());
        let contents = fs::read(&target).unwrap();
        fs::remove_file(target).unwrap();
        fs::remove_dir(dir).unwrap();
        assert!(matches!(result, Err(FileError::StaleSave)));
        assert_eq!(contents, b"late");
    }

    #[test]
    fn staged_verification_checks_the_tail_even_at_equal_length() {
        let dir = fixture("verify");
        let target = dir.join("source");
        let prefix = "x".repeat(8192);
        let stage = Staged::write(&target, &format!("{prefix}a")).unwrap();
        assert!(matches!(
            stage.verify(&format!("{prefix}b")),
            Err(FileError::ChangedTemporaryFile)
        ));
        drop(stage);
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn partial_and_unsynced_writes_remove_only_the_staged_name() {
        let dir = fixture("failed-write");
        let target = dir.join("source");
        fs::write(&target, b"original").unwrap();
        for (bytes, reason) in [
            (&b"par"[..], io::ErrorKind::StorageFull),
            (&b"complete but unsynced"[..], io::ErrorKind::Other),
        ] {
            let result = Staged::write_with(&target, |file| {
                file.write_all(bytes)?;
                Err(reason.into())
            });
            assert!(matches!(result, Err(FileError::Io(e)) if e.kind() == reason));
            assert_eq!(fs::read(&target).unwrap(), b"original");
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        }
        fs::remove_file(target).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
