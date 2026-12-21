//! Separate a read-only comparison, a destination proposal and the one
//! command allowed to create a new name. Nothing here rebinds the editor.
use super::{Arc, FileError, Session, SourceInput, TabAction, TabRequest};
use crate::workbench::{CopyDestination, CopyPlan, FileViewInput};
use crate::workspace::{Explorer, Recovery, storage::Staged};
use std::path::Path;

// Missing paths have no identity to compare. Account for case aliases and
// volume-specific Unicode normalization without opening a recorded path.
fn possible_alias(a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> bool {
    let dots = |s: &std::ffi::OsStr| s.as_encoded_bytes().iter().filter(|&&b| b == b'.').count();
    a.eq_ignore_ascii_case(b) || (!(a.is_ascii() && b.is_ascii()) && dots(a) == dots(b))
}

impl Session {
    pub(super) fn check_strip(&self, request: &TabRequest) -> Result<(), FileError> {
        let binding = request.binding.as_ref().ok_or(FileError::StaleView)?;
        if !Arc::ptr_eq(&binding.command, &self.command_epoch)
            || binding.rows.len() != self.open.len()
            || binding.rows.iter().zip(&self.open).any(|(row, item)| {
                row.id() != item.file.document().id()
                    || !Arc::ptr_eq(&row.generation, &item.generation)
            })
        {
            return Err(FileError::StaleView);
        }
        Ok(())
    }

    /// Optional trusted host selection, relative to the workspace. Return
    /// a confirmation page only. A picker result never authorizes a write.
    pub fn prepare_copy_at(
        &self,
        request: TabRequest,
        relative: impl AsRef<Path>,
    ) -> Result<SourceInput, FileError> {
        if !matches!(request.action, TabAction::PrepareCopy(_)) {
            return Err(FileError::StaleView);
        }
        let position = request.position;
        let extra = self.file_view(request, Some(relative.as_ref()))?;
        let mut input = self.source_input();
        if let (Some(position), Some((_, view))) = (position, &mut input.file) {
            *view = position;
        }
        input.extra = Some(extra);
        Ok(input)
    }

    pub(super) fn file_view(
        &self,
        request: TabRequest,
        destination: Option<&Path>,
    ) -> Result<FileViewInput, FileError> {
        self.check_strip(&request)?;
        match request.action {
            TabAction::Compare(tab) => {
                let file = &self.open.get(tab).ok_or(FileError::StaleView)?.file;
                let local = file.document().snapshot();
                let (disk, replaced) = match file.check_disk() {
                    Ok(()) => (
                        Some(file.document().saved.text().as_bytes().to_vec()),
                        false,
                    ),
                    Err(FileError::Conflict(c)) => {
                        (c.disk, c.disk_id.is_some_and(|id| id != file.file_id()))
                    }
                    Err(e) => return Err(e),
                };
                Ok(FileViewInput::Compare {
                    tab,
                    local,
                    disk,
                    replaced,
                })
            }
            TabAction::PrepareCopy(tab) => {
                let file = &self.open.get(tab).ok_or(FileError::StaleView)?.file;
                let propose = |relative: &Path| -> Result<FileViewInput, FileError> {
                    Ok(FileViewInput::Copy(CopyPlan {
                        tab,
                        destination: self.propose_destination(relative)?,
                    }))
                };
                if let Some(path) = destination {
                    return propose(path);
                }
                let relative = file
                    .path()
                    .strip_prefix(self.explorer.root())
                    .map_err(|_| FileError::OutsideWorkspace)?;
                for n in 1..=32 {
                    let mut path = relative.as_os_str().to_owned();
                    path.push(".copy");
                    if n > 1 {
                        path.push(format!("-{n}"));
                    }
                    match propose(Path::new(&path)) {
                        Err(FileError::AlreadyOpen | FileError::DestinationExists) => continue,
                        other => return other,
                    }
                }
                Err(FileError::DestinationExists)
            }
            _ => Err(FileError::StaleView),
        }
    }

    fn propose_destination(&self, relative: &Path) -> Result<CopyDestination, FileError> {
        let target = self.copy_target(relative)?;
        let parent = Explorer::open(target.parent().ok_or(FileError::OutsideWorkspace)?)?;
        let name = target
            .strip_prefix(self.explorer.root())
            .map_err(|_| FileError::OutsideWorkspace)?;
        let relative = name
            .to_str()
            .filter(|name| CopyDestination::can_display(name))
            .ok_or(FileError::UnsupportedText)?;
        Ok(CopyDestination {
            relative: relative.to_owned(),
            parent: Some(parent),
        })
    }

    pub(super) fn propose_rescue(
        &mut self,
        preview: &Recovery,
        name: &str,
    ) -> Result<CopyDestination, FileError> {
        self.detached(preview)?;
        self.journal.check_preview(preview)?;
        // Never let path normalization silently change what the developer
        // entered. No component of the stored label is used to find a file.
        if !CopyDestination::can_display(name)
            || name.contains(':')
            || (!cfg!(windows) && name.contains('\\'))
            || name
                .split(['/', '\\'])
                .any(|s| matches!(s, "" | "." | "..") || s.trim() != s)
        {
            return Err(FileError::OutsideWorkspace);
        }
        let relative = Path::new(name);
        let original = preview
            .original_path()
            .strip_prefix(self.explorer.root())
            .map_err(|_| FileError::OutsideWorkspace)?;
        // Even if the original disappeared, reserve its spelling. Require
        // a distinct leaf at the same depth to cover parent aliases.
        if relative.components().count() == original.components().count()
            && possible_alias(
                relative.file_name().ok_or(FileError::NotRegular)?,
                original.file_name().ok_or(FileError::NotRegular)?,
            )
        {
            return Err(FileError::DestinationExists);
        }
        self.propose_destination(relative)
    }

    fn copy_target(&self, relative: &Path) -> Result<std::path::PathBuf, FileError> {
        if relative.as_os_str().len() > 512 {
            return Err(FileError::ScanLimit);
        }
        let target = self.explorer.resolve(relative, false)?;
        self.check_available(&target, None)?;
        // A missing file still belongs to its tab. A parent may be spelled
        // through another alias. For Unicode names, case folding alone cannot
        // rule out volume-specific normalization. Require a distinct number
        // of dot separators in that case (the suggested suffix adds one).
        let name = target.file_name().ok_or(FileError::NotRegular)?;
        for item in &self.open {
            let bound = item.file.path();
            let old = bound.file_name().ok_or(FileError::NotRegular)?;
            if possible_alias(old, name) {
                if bound.as_os_str().eq_ignore_ascii_case(target.as_os_str()) {
                    return Err(FileError::AlreadyOpen);
                }
                self.explorer.validate_path(bound)?;
                if std::fs::symlink_metadata(bound).is_err() {
                    return Err(FileError::AlreadyOpen);
                }
            }
        }
        match std::fs::symlink_metadata(&target) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(target),
            Err(e) => Err(e.into()),
            Ok(_) => Err(FileError::DestinationExists),
        }
    }

    pub(super) fn create_copy(&mut self, tab: usize, plan: CopyPlan) -> Result<(), FileError> {
        if tab != plan.tab {
            return Err(FileError::StaleView);
        }
        let file = &self.open.get(tab).ok_or(FileError::StaleView)?.file;
        let snapshot = file.document().snapshot();
        self.publish_copy(&plan.destination, snapshot.text(), None)
    }

    pub(super) fn rescue_draft(
        &mut self,
        destination: &CopyDestination,
        draft: &Recovery,
    ) -> Result<(), FileError> {
        self.detached(draft)?;
        self.journal.check_preview(draft)?;
        self.publish_copy(destination, draft.text(), Some(draft))
    }

    fn publish_copy(
        &mut self,
        destination: &CopyDestination,
        text: &str,
        draft: Option<&Recovery>,
    ) -> Result<(), FileError> {
        let parent = destination.parent.as_ref().ok_or(FileError::StaleView)?;
        crate::workspace::validate(text)?;
        let target = self.copy_target(Path::new(&destination.relative))?;
        parent.validate_path(&target)?;
        let staged = Staged::write(&target, text)?;
        if let Some(preview) = draft {
            self.journal.check_preview(preview)?;
        }
        parent.validate_path(&target)?;
        staged.publish_new(&target, text, Some(&self.explorer))?;
        self.invalidate_search();
        Ok(())
    }
}
