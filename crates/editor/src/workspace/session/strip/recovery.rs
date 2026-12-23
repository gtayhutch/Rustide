//! Recovery reads are opt-in worker operations. Never poll storage on a
//! normal editor frame. Resolve the exact reviewed record, never a row index.
use super::{FileError, Session, SourceInput, TabAction, TabRequest};
use crate::planning::PlanError;
use crate::workbench::{
    CopyDestination,
    RecoveryDecision::*,
    recovery::{Center, Entry, Receipt},
};
use crate::workspace::{InterruptedPhase, RECOVERY_SLOTS, Recovery, storage::DiskFile};
use std::path::Path;

// Never let path normalization silently change what the developer entered.
// No component of a stored label is used to find a file.
pub(super) fn typed_path(name: &str) -> Result<&Path, FileError> {
    if !CopyDestination::can_display(name)
        || name.contains(':')
        || (!cfg!(windows) && name.contains('\\'))
        || name
            .split(['/', '\\'])
            .any(|s| matches!(s, "" | "." | "..") || s.trim() != s)
    {
        return Err(FileError::OutsideWorkspace);
    }
    Ok(Path::new(name))
}

impl Session {
    /// Capture private recovery items even when there is no open tab.
    /// Damaged stores get independent, inert rows. Live items stay with
    /// their ordinary close and review workflows.
    pub fn recovery_input(&mut self) -> SourceInput {
        self.capture_center("")
    }

    /// Offer explicit review before opening any file named in a draft.
    pub fn restart_input(&mut self) -> Option<SourceInput> {
        (0..RECOVERY_SLOTS)
            .any(|slot| !matches!(self.inspect(slot), Ok(None)))
            .then(|| {
                self.capture_center(
                    "After shutdown, only completed checkpoints survive. Review before restoring.",
                )
            })
    }

    fn capture_center(&mut self, status: &'static str) -> SourceInput {
        let mut entries = Vec::new();
        for slot in 0..RECOVERY_SLOTS {
            let preview = match self.inspect(slot) {
                Ok(Some(preview)) if self.detached(&preview).is_ok() => preview,
                Ok(_) => continue,
                Err(_) => {
                    entries.push(Entry::blocked(
                        "Editor draft",
                        format!("Slot {}", slot + 1),
                        "Could not verify this draft.",
                    ));
                    continue;
                }
            };
            let path = preview
                .original_path()
                .strip_prefix(self.explorer.root())
                .ok()
                .and_then(|p| p.to_str())
                .filter(|name| CopyDestination::can_display(name));
            let mut row = Entry::draft(
                slot,
                path,
                preview.saved_text(),
                preview.text(),
                preview.has_damage(),
            );
            row.receipt = Some(Box::new(Receipt::Draft(preview.into())));
            entries.push(row);
        }
        match self.interrupted_reviews() {
            Ok(notices) => {
                for notice in notices {
                    let phase = match notice.phase() {
                        InterruptedPhase::Running => "Running",
                        InterruptedPhase::Reviewing => "Awaiting review",
                    };
                    let mut row = Entry::notice(notice.attempt_number(), notice.revision(), phase);
                    row.receipt = Some(Box::new(Receipt::Notice(notice)));
                    entries.push(row);
                }
            }
            Err(_) => entries.push(Entry::blocked(
                "Interrupted review",
                "Review notices".into(),
                "Could not verify the review log.",
            )),
        }
        let mut plan = None;
        match self.recovered_outcomes() {
            Ok(outcomes) => {
                if !outcomes.is_empty() {
                    plan = self
                        .plan()
                        .ok()
                        .filter(|board| board.editable().is_ok())
                        .map(Box::new);
                }
                for result in outcomes {
                    let available = plan
                        .as_ref()
                        .is_some_and(|board| board.task(result.task()).is_ok());
                    let mut row = Entry::card(
                        result.task().number(),
                        result.number(),
                        result.revision(),
                        &format!("{:?}", result.outcome()),
                        available,
                    );
                    row.receipt = Some(Box::new(Receipt::Card(result)));
                    entries.push(row);
                }
            }
            Err(_) => entries.push(Entry::blocked(
                "Card outcome",
                "Card history".into(),
                "Could not verify pending results.",
            )),
        }
        let mut input = self.source_input();
        let mut center = Center::new(entries, status);
        center.plan = plan;
        input.center = Some(center);
        input
    }

    pub(super) fn recovery_request(
        &mut self,
        request: TabRequest,
    ) -> (Result<(), FileError>, SourceInput) {
        if let Err(error) = self.check_strip(&request) {
            let mut input = self.source_input();
            input.notice = Some(crate::workbench::SourceNotice::Stale);
            return (Err(error), input);
        }
        let mut page = request.recovery;
        let result = self.resolve_item(request.action, page.as_deref_mut());
        if result.is_ok() && request.action == TabAction::Resolve(Restore) {
            let mut input = self.source_input();
            input.reveal = true;
            return (Ok(()), input);
        }
        let status = match (&result, request.action) {
            (Ok(()), TabAction::Resolve(Rescue)) => {
                "New workspace file created. Private draft kept."
            }
            (Ok(()), TabAction::Resolve(Acknowledge)) => "Notice cleared. No run resumed.",
            (Ok(()), TabAction::Resolve(Publish)) => "Result recorded. Reload the board.",
            (Ok(()), TabAction::Resolve(Discard)) => "Private item discarded.",
            (Ok(()), _) => "",
            (Err(FileError::StaleView | FileError::StaleRecovery), _) => {
                "Item changed. Review the refreshed list."
            }
            (Err(FileError::InvalidJournal | FileError::InvalidRecoveryHome), _) => {
                "Cannot verify private storage. Review the recovery data."
            }
            (
                Err(FileError::AlreadyOpen | FileError::DestinationExists),
                TabAction::PrepareRescue | TabAction::Resolve(Rescue),
            ) => "Name taken or reserved. Choose a different name.",
            (Err(_), TabAction::PrepareRescue) => "Use a new name in an existing workspace folder.",
            (Err(_), TabAction::Resolve(Rescue)) => {
                "Could not create file. Check the folder and retry."
            }
            (Err(FileError::UnsupportedText), TabAction::Resolve(InspectDisk)) => {
                "Unsupported disk text. Use Compare for the saved baseline."
            }
            (Err(FileError::TooLarge), TabAction::Resolve(InspectDisk)) => {
                "Disk file exceeds 16 MiB. Compare remains available."
            }
            (Err(FileError::StaleSave), TabAction::Resolve(InspectDisk)) => {
                "File changed during the read. Select Read disk again."
            }
            (Err(FileError::Io(e)), TabAction::Resolve(InspectDisk))
                if e.kind() == std::io::ErrorKind::NotFound =>
            {
                "File missing. Use Compare for the saved baseline."
            }
            (Err(_), TabAction::Resolve(InspectDisk)) => {
                "Cannot verify the disk file. Compare remains available."
            }
            (Err(FileError::AlreadyOpen), _) => "Close the open file before restoring.",
            (Err(FileError::SessionFull), _) => "Close a tab before restoring.",
            (Err(_), TabAction::Resolve(Restore)) => {
                "Cannot verify original. Use Rescue for a new file."
            }
            (Err(FileError::UnsavedAttempts), _) => "Check earlier results and history limits.",
            (Err(_), TabAction::Resolve(Publish)) => "Check saved history before retrying.",
            (Err(_), _) => "Check private storage before retrying.",
        };
        let keep = match (&result, request.action, page.as_deref_mut()) {
            (
                Ok(()),
                TabAction::CompareDraft
                | TabAction::PrepareRescue
                | TabAction::Resolve(InspectDisk),
                Some(_),
            ) => true,
            (
                Err(
                    FileError::StaleRecovery
                    | FileError::InvalidJournal
                    | FileError::InvalidRecoveryHome,
                ),
                TabAction::Resolve(InspectDisk),
                _,
            ) => false,
            (Err(_), TabAction::Resolve(InspectDisk), Some(center)) => {
                center.finish_draft(status);
                true
            }
            (
                Err(
                    FileError::AlreadyOpen
                    | FileError::DestinationExists
                    | FileError::OutsideWorkspace
                    | FileError::NotRegular
                    | FileError::ScanLimit,
                ),
                TabAction::PrepareRescue,
                Some(center),
            ) => {
                center.retry_path(status);
                true
            }
            (
                Err(
                    FileError::RecoveryMismatch
                    | FileError::Io(_)
                    | FileError::AlreadyOpen
                    | FileError::SessionFull,
                ),
                TabAction::Resolve(Restore),
                Some(center),
            )
            | (Ok(()), TabAction::Resolve(Rescue), Some(center)) => {
                center.finish_draft(status);
                true
            }
            _ => false,
        };
        let mut input = if keep {
            let mut input = self.source_input();
            input.center = page.map(|center| *center);
            input
        } else {
            drop(page);
            self.capture_center(status)
        };
        if let (Some(position), Some((_, view))) = (request.position, &mut input.file) {
            *view = position;
        }
        (result, input)
    }

    fn resolve_item(
        &mut self,
        action: TabAction,
        resolution: Option<&mut Center>,
    ) -> Result<(), FileError> {
        if action == TabAction::Recovery {
            return Ok(());
        }
        let item = resolution.ok_or(FileError::StaleRecovery)?;
        let receipt = item.receipt().ok_or(FileError::StaleRecovery)?;
        if matches!(
            action,
            TabAction::CompareDraft | TabAction::Resolve(InspectDisk)
        ) && let Receipt::Draft(preview) = receipt
        {
            self.detached(preview)?;
            self.journal.check_preview(preview)?;
            let disk = if action == TabAction::Resolve(InspectDisk) {
                Some(self.draft_disk(preview, &item.typed)?)
            } else {
                None
            };
            item.compare(preview.clone(), disk);
            return Ok(());
        }
        if action == TabAction::PrepareRescue
            && let Receipt::Draft(preview) = receipt
        {
            let destination = self.propose_rescue(preview, &item.typed)?;
            item.review_destination(destination);
            return Ok(());
        }
        let TabAction::Resolve(decision) = action else {
            return Err(FileError::StaleView);
        };
        match (receipt, decision) {
            (Receipt::Draft(preview), Rescue) => self.rescue_draft(
                item.destination.as_ref().ok_or(FileError::StaleView)?,
                preview,
            ),
            (Receipt::Draft(preview), Restore) => self.restore(preview, &item.typed).map(|_| ()),
            (Receipt::Draft(preview), Discard) => self.discard(preview),
            (Receipt::Notice(notice), Acknowledge) => self.acknowledge_interruption(notice),
            (Receipt::Card(result), Publish) => self
                .publish_recovered_outcome(
                    item.plan.as_deref().ok_or(FileError::StaleRecovery)?,
                    result,
                )
                .map_err(history_error),
            (Receipt::Card(result), Discard) => self
                .discard_recovered_outcome(result)
                .map_err(history_error),
            _ => Err(FileError::StaleRecovery),
        }
    }

    // Compare a separately selected workspace file. This path never
    // attaches a document or treats a replacement as a restore candidate.
    fn draft_disk(&mut self, preview: &Recovery, name: &str) -> Result<(String, bool), FileError> {
        let relative = typed_path(name)?;
        let path = self.explorer.resolve(relative, false)?;
        if path.as_os_str() != preview.original_path().as_os_str() {
            return Err(FileError::RecoveryMismatch);
        }
        let disk = DiskFile::snapshot(&path, || {
            self.journal.check_preview(preview)?;
            self.explorer.validate_path(&path)
        })?;
        let text = String::from_utf8(disk.bytes).map_err(|_| FileError::UnsupportedText)?;
        crate::workspace::validate(&text)?;
        Ok((text, !preview.identifies(disk.id)))
    }
}

fn history_error(error: PlanError) -> FileError {
    match error {
        PlanError::Storage(error) => error,
        PlanError::Stale | PlanError::UnknownTask => FileError::StaleRecovery,
        PlanError::ReviewUnavailable | PlanError::Limit => FileError::UnsavedAttempts,
        _ => FileError::InvalidJournal,
    }
}
