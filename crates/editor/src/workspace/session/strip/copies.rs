//! Separate a read-only comparison, a destination proposal and the one
//! command allowed to create a new name. Nothing here rebinds the editor.
use super::{Arc, FileError, Session, SourceInput, TabAction, TabRequest};
use crate::workbench::{CopyPlan, FileViewInput};
use crate::workspace::{Explorer, storage::Staged};
use std::path::Path;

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
                    let target = self.copy_target(relative)?;
                    let parent =
                        Explorer::open(target.parent().ok_or(FileError::OutsideWorkspace)?)?;
                    let name = target
                        .strip_prefix(self.explorer.root())
                        .map_err(|_| FileError::OutsideWorkspace)?;
                    let relative = name.to_str().ok_or(FileError::UnsupportedText)?;
                    if !CopyPlan::can_display(relative) {
                        return Err(FileError::UnsupportedText);
                    }
                    Ok(FileViewInput::Copy(CopyPlan {
                        tab,
                        relative: relative.to_owned(),
                        parent: Some(parent),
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
        let dots =
            |s: &std::ffi::OsStr| s.as_encoded_bytes().iter().filter(|&&b| b == b'.').count();
        for item in &self.open {
            let bound = item.file.path();
            let old = bound.file_name().ok_or(FileError::NotRegular)?;
            if old.eq_ignore_ascii_case(name)
                || (!(old.is_ascii() && name.is_ascii()) && dots(old) == dots(name))
            {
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
        let parent = plan.parent.ok_or(FileError::StaleView)?;
        let target = self.copy_target(Path::new(&plan.relative))?;
        parent.validate_path(&target)?;
        let file = &self.open.get(tab).ok_or(FileError::StaleView)?.file;
        let text = file.document().text();
        crate::workspace::validate(text)?;
        let staged = Staged::write(&target, text)?;
        parent.validate_path(&target)?;
        staged.publish_new(&target, text, Some(&self.explorer))?;
        self.invalidate_search();
        Ok(())
    }
}
