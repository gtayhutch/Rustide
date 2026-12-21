//! Bind a journal to a workspace without deriving paths from project contents.
use super::{FileError, RecoveryJournal};
use crate::workspace::{Anchor, Explorer, FileId, identity::Info, recovery, storage};
use std::fs;
use std::path::{Component, Path, PathBuf};

// Match the host preflight. A full home must still allow existing drafts
// to be recovered. The trusted host serializes provisioning across workspaces.
const MAX_STORES: usize = 256;

fn directories(path: &Path) -> Result<Vec<FileId>, FileError> {
    let mut ids = Vec::new();
    let mut cursor = PathBuf::new();
    for part in path.components() {
        cursor.push(part);
        if matches!(part, Component::Prefix(_)) {
            continue;
        }
        if !matches!(part, Component::RootDir | Component::Normal(_)) {
            return Err(FileError::InvalidRecoveryHome);
        }
        let meta = fs::symlink_metadata(&cursor)?;
        if !meta.is_dir() || storage::is_link(&meta) {
            return Err(FileError::InvalidRecoveryHome);
        }
        ids.push(Info::at(&cursor, &meta)?.id);
    }
    Ok(ids)
}

pub(super) fn open(explorer: &Explorer, home: &Path) -> Result<RecoveryJournal, FileError> {
    if !home.is_absolute() {
        return Err(FileError::InvalidRecoveryHome);
    }
    let root = explorer.resolve(Path::new(""), true)?;
    let home = storage::local_path(home)?;
    let project_ids = directories(&root)?;
    let home_ids = directories(&home)?;
    let project = *project_ids.last().ok_or(FileError::InvalidRecoveryHome)?;
    let private = home_ids.last().ok_or(FileError::InvalidRecoveryHome)?;
    // Compare filesystem identities too, including Windows case and short names.
    if project_ids.contains(private) || home_ids.contains(&project) {
        return Err(FileError::InvalidRecoveryHome);
    }
    let parent = Anchor::open(&home)?;
    if parent.id != *private {
        return Err(FileError::InvalidRecoveryHome);
    }
    recovery::check_private(&fs::symlink_metadata(&home)?)
        .map_err(|_| FileError::InvalidRecoveryHome)?;
    let directory = home.join(format!(
        "workspace-{:032x}",
        u128::from_be_bytes(project.encoded())
    ));
    let journal = match fs::symlink_metadata(&directory) {
        Ok(_) => RecoveryJournal::open(directory),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            for (index, entry) in fs::read_dir(&home)?.enumerate() {
                entry?;
                if index + 1 == MAX_STORES {
                    return Err(FileError::InvalidRecoveryHome);
                }
            }
            RecoveryJournal::create(directory)
        }
        Err(e) => Err(e.into()),
    }?;
    journal.bind_home(parent, project)
}
